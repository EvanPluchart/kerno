//! Every command each server's table lets a read-only connection run
//! without asking (`Read`), run through a read-only Kerno console as the
//! `kerno` user (whose server would take any write), on throwaway keys of
//! every type in database 3: after each, `DBSIZE`, every key's `DUMP` and
//! `PTTL` are unchanged and no key's idle time was reset. A write hiding
//! behind a `readonly` flag is found by measuring, not by reading the flags.
//! A binary of its own: `DBSIZE` counts the whole database, which the
//! other tests change.

mod common;

use std::time::Duration;

use common::{Scratch, args, connect, kv, targets};
use kerno_core::config::ConnectParams;
use kerno_core::keyvalue::{CommandClass, CommandInfo, RespValue};

/// The throwaway keys: name suffix, the commands that make it, and
/// whether the server has them (a module's).
fn key_types(target: &str) -> Vec<(&'static str, Vec<Vec<String>>)> {
    let mut types = vec![
        ("string", vec![vec!["SET", "{k}", "hello"]]),
        ("hash", vec![vec!["HSET", "{k}", "f", "v", "g", "w"]]),
        ("list", vec![vec!["RPUSH", "{k}", "a", "b", "c"]]),
        ("set", vec![vec!["SADD", "{k}", "a", "b", "c"]]),
        ("zset", vec![vec!["ZADD", "{k}", "1", "a", "2", "b"]]),
        (
            "stream",
            vec![
                vec!["XADD", "{k}", "1-1", "f", "v"],
                vec!["XGROUP", "CREATE", "{k}", "g", "0"],
            ],
        ),
        // A fresh HyperLogLog: its cached count is not computed yet, which
        // PFCOUNT would write (verified, M13).
        ("hll", vec![vec!["PFADD", "{k}", "a", "b", "c"]]),
        ("geo", vec![vec!["GEOADD", "{k}", "2.35", "48.85", "paris"]]),
    ];
    if target == "kerno-redis8" {
        types.extend([
            (
                "json",
                vec![vec!["JSON.SET", "{k}", "$", "{\"a\":[1],\"s\":\"t\"}"]],
            ),
            ("bloom", vec![vec!["BF.ADD", "{k}", "a"]]),
            ("cuckoo", vec![vec!["CF.ADD", "{k}", "a"]]),
            (
                "series",
                vec![vec![
                    "TS.ADD",
                    "{k}",
                    "1",
                    "1.5",
                    "LABELS",
                    "kerno_sweep",
                    "1",
                ]],
            ),
            (
                "topk",
                vec![
                    vec!["TOPK.RESERVE", "{k}", "3"],
                    vec!["TOPK.ADD", "{k}", "a"],
                ],
            ),
            ("cms", vec![vec!["CMS.INITBYDIM", "{k}", "10", "2"]]),
            (
                "tdigest",
                vec![
                    vec!["TDIGEST.CREATE", "{k}"],
                    vec!["TDIGEST.ADD", "{k}", "1", "2"],
                ],
            ),
        ]);
    }
    types
        .into_iter()
        .map(|(name, commands)| {
            let commands = commands
                .into_iter()
                .map(|words| words.into_iter().map(str::to_string).collect())
                .collect();
            (name, commands)
        })
        .collect()
}

/// Lines for the reads whose arguments the arity alone cannot give (`{k}`
/// is the key), tried besides [`call`]'s.
fn by_hand(name: &str) -> &'static [&'static [&'static str]] {
    match name {
        "geosearch" => &[&[
            "GEOSEARCH",
            "{k}",
            "FROMLONLAT",
            "0",
            "0",
            "BYRADIUS",
            "1",
            "km",
        ]],
        "georadius_ro" => &[&["GEORADIUS_RO", "{k}", "2.35", "48.85", "1", "km"]],
        "georadiusbymember_ro" => &[&["GEORADIUSBYMEMBER_RO", "{k}", "paris", "1", "km"]],
        "httl" | "hpttl" | "hexpiretime" | "hpexpiretime" => {
            &[&["{name}", "{k}", "FIELDS", "1", "f"]]
        }
        "sintercard" | "zintercard" | "sdiffcard" | "sunioncard" => &[&["{name}", "1", "{k}"]],
        "zdiff" | "zinter" | "zunion" => &[&["{name}", "1", "{k}"]],
        "zlexcount" | "zrangebylex" => &[&["{name}", "{k}", "-", "+"]],
        "zrevrangebylex" => &[&["{name}", "{k}", "+", "-"]],
        "xinfo|consumers" => &[&["XINFO", "CONSUMERS", "{k}", "g"]],
        "xpending" => &[&["XPENDING", "{k}", "g"]],
        "xread" => &[&["XREAD", "STREAMS", "{k}", "0"]],
        "json.arrlen" | "json.strlen" => &[&["{name}", "{k}", "$"]],
        "json.arrindex" => &[&["JSON.ARRINDEX", "{k}", "$.a", "1"]],
        "json.debug" => &[&["JSON.DEBUG", "MEMORY", "{k}"]],
        "ts.mget" => &[&["TS.MGET", "FILTER", "kerno_sweep=1"]],
        "ts.mrange" | "ts.mrevrange" => &[&["{name}", "-", "+", "FILTER", "kerno_sweep=1"]],
        "ts.queryindex" => &[&["TS.QUERYINDEX", "kerno_sweep=1"]],
        "ts.nrange" | "ts.nrevrange" => &[&["{name}", "{k}", "-", "+"]],
        "tdigest.byrank" | "tdigest.byrevrank" | "tdigest.cdf" | "tdigest.quantile"
        | "tdigest.rank" | "tdigest.revrank" => &[&["{name}", "{k}", "0"]],
        "tdigest.trimmed_mean" => &[&["TDIGEST.TRIMMED_MEAN", "{k}", "0.1", "0.9"]],
        "topk.query" | "topk.count" | "cms.query" => &[&["{name}", "{k}", "a"]],
        _ => &[],
    }
}

/// [`by_hand`]'s lines for `info`, with its name and the key put in.
fn lines_by_hand(info: &CommandInfo, key: &[u8]) -> Vec<Vec<Vec<u8>>> {
    by_hand(&info.name)
        .iter()
        .map(|line| {
            line.iter()
                .map(|word| match *word {
                    "{k}" => key.to_vec(),
                    "{name}" => info.name.as_bytes().to_vec(),
                    word => word.as_bytes().to_vec(),
                })
                .collect()
        })
        .collect()
}

/// A call of `info` with every argument `0` but its keys, which are `key`:
/// the shortest line its arity allows, keys where its legacy positions say.
fn call(info: &CommandInfo, key: &[u8]) -> Vec<Vec<u8>> {
    let mut line: Vec<Vec<u8>> = info
        .name
        .split('|')
        .map(|w| w.as_bytes().to_vec())
        .collect();
    let start = line.len() as i64;
    let total = info.arity.unsigned_abs().max(line.len() as u64) as i64;
    let (first, last, step) = info.keys;
    let last = if last < 0 { total + last } else { last };
    for at in start..total {
        let is_key = first > 0 && at >= first && at <= last && step > 0 && (at - first) % step == 0;
        line.push(if is_key { key.to_vec() } else { b"0".to_vec() });
    }
    line
}

/// What is measured: the database's size, then each key's bytes, time to
/// live and idle seconds.
async fn measure(
    measurer: &dyn kerno_core::keyvalue::KeyValue,
    keys: &[Vec<u8>],
) -> (RespValue, Vec<(RespValue, RespValue)>, Vec<i64>) {
    let mut questions = vec![args(&["DBSIZE"])];
    for key in keys {
        questions.push(vec![b"DUMP".to_vec(), key.clone()]);
        questions.push(vec![b"PTTL".to_vec(), key.clone()]);
        questions.push(vec![b"OBJECT".to_vec(), b"IDLETIME".to_vec(), key.clone()]);
    }
    let answers = measurer.run_many(3, &questions, false).await.unwrap();
    let mut state = Vec::new();
    let mut idle = Vec::new();
    for chunk in answers[1..].chunks(3) {
        state.push((chunk[0].clone(), chunk[1].clone()));
        idle.push(match &chunk[2] {
            RespValue::Int(seconds) => *seconds,
            other => panic!("OBJECT IDLETIME answered {other:?}"),
        });
    }
    (answers[0].clone(), state, idle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_read_leaves_the_keys_as_they_were() {
    for target in targets() {
        let types = key_types(target.name);
        let keys: Vec<Vec<u8>> = types
            .iter()
            .map(|(name, _)| format!("kerno_test:sweep:{name}").into_bytes())
            .collect();
        // `0` is what every other argument is: a key a command could make.
        let mut scratch_keys: Vec<&[u8]> = keys.iter().map(Vec::as_slice).collect();
        scratch_keys.push(b"0");
        let _scratch = Scratch::new(&target, &scratch_keys);
        let writer = connect(&target.params).await;
        for ((_, commands), key) in types.iter().zip(&keys) {
            for words in commands {
                let line: Vec<Vec<u8>> = words
                    .iter()
                    .map(|word| match word.as_str() {
                        "{k}" => key.clone(),
                        word => word.as_bytes().to_vec(),
                    })
                    .collect();
                kv(&writer).run(3, &line, true).await.unwrap();
            }
        }
        writer.close().await;
        // The measurer and the console are read-only: CLIENT NO-TOUCH on.
        let read_only = ConnectParams {
            read_only: true,
            ..target.params.clone()
        };
        let measurer = connect(&read_only).await;
        let session = connect(&read_only).await;
        let console = kv(&session).console(3).await.unwrap();
        let table = kv(&session).commands().clone();
        let mut reads: Vec<&CommandInfo> = table
            .commands()
            .filter(|info| {
                let line = call(info, b"k");
                console.classify(&line) == CommandClass::Read
            })
            .collect();
        reads.sort_by(|a, b| a.name.cmp(&b.name));
        // Idle times count whole seconds: let every key idle for two.
        tokio::time::sleep(Duration::from_millis(2100)).await;
        let (size, before, _) = measure(kv(&measurer), &keys).await;
        let mut ran = 0;
        let mut never = Vec::new();
        let mut changed = Vec::new();
        for info in &reads {
            let mut succeeded = false;
            let lines = keys
                .iter()
                .flat_map(|key| std::iter::once(call(info, key)).chain(lines_by_hand(info, key)));
            for line in lines {
                // Every line is checked by the classifier as it is sent.
                if console.classify(&line) != CommandClass::Read {
                    continue;
                }
                let reply =
                    tokio::time::timeout(Duration::from_secs(10), console.run(&line, false))
                        .await
                        .unwrap_or_else(|_| panic!("{}: {} did not end", target.name, info.name));
                succeeded |= reply.is_ok();
                let (now_size, now, idle) = measure(kv(&measurer), &keys).await;
                let shown: Vec<String> = line
                    .iter()
                    .map(|arg| arg.escape_ascii().to_string())
                    .collect();
                if now_size != size {
                    changed.push(format!(
                        "{}: DBSIZE {size:?} → {now_size:?}",
                        shown.join(" ")
                    ));
                }
                for ((was, is), (key, idle)) in before.iter().zip(&now).zip(keys.iter().zip(&idle))
                {
                    let key = String::from_utf8_lossy(key);
                    if was != is {
                        changed.push(format!("{}: {key} changed", shown.join(" ")));
                    }
                    if *idle < 1 {
                        changed.push(format!("{}: {key}'s idle time reset", shown.join(" ")));
                    }
                }
            }
            if succeeded {
                ran += 1;
            } else {
                never.push(info.name.clone());
            }
        }
        console.close().await;
        println!(
            "{}: {} reads, {ran} ran on at least one key; never ran: {}",
            target.name,
            reads.len(),
            never.join(" ")
        );
        assert!(changed.is_empty(), "{}: {changed:#?}", target.name);
        // The floor: most reads really ran (an error reply proves nothing).
        assert!(
            ran * 10 >= reads.len() * 8,
            "{}: {ran} of {}",
            target.name,
            reads.len()
        );
    }
}
