//! The classifier on the command tables of both test servers, saved as
//! they sent them (`tests/fixtures/redis/command.*.resp3`) and read by the
//! crate's own parser and Kerno's value mapping: the path a session takes.

use kerno_core::keyvalue::{CommandClass, CommandTable, RespValue};

use crate::value::resp;

const SERVERS: [(&str, &[u8]); 2] = [
    (
        "Valkey 9.2.1",
        include_bytes!("../../../tests/fixtures/redis/command.valkey-9.2.1.resp3"),
    ),
    (
        "Redis 8.12.0",
        include_bytes!("../../../tests/fixtures/redis/command.redis-8.12.0.resp3"),
    ),
];

fn tables() -> Vec<(&'static str, CommandTable)> {
    SERVERS
        .iter()
        .map(|(name, bytes)| {
            let reply = resp(redis::parse_redis_value(bytes).expect("a whole RESP3 reply"));
            let count = reply.items().map_or(0, <[RespValue]>::len) as i64;
            let table = CommandTable::from_reply(&reply, count);
            assert_eq!(table.broken(), None, "{name}");
            (*name, table)
        })
        .collect()
}

fn args(words: &[&str]) -> Vec<Vec<u8>> {
    words.iter().map(|w| w.as_bytes().to_vec()).collect()
}

#[derive(Debug, PartialEq, Eq)]
enum Is {
    Read,
    Local,
    Write,
    Asks,
    Refused,
}

fn is(class: &CommandClass) -> Is {
    match class {
        CommandClass::Read => Is::Read,
        CommandClass::ConnectionLocal => Is::Local,
        CommandClass::Write => Is::Write,
        CommandClass::Dangerous(_) => Is::Asks,
        CommandClass::Refused(_) => Is::Refused,
    }
}

/// The plan's list ("Safety rules"), on both servers: what each command is
/// on a read-only connection, then on a read-write one.
#[test]
fn the_safety_rules_hold_on_both_tables() {
    use Is::*;
    let cases: &[(&[&str], Is, Is)] = &[
        (&["GET", "k"], Read, Read),
        (&["get", "k"], Read, Read),
        (&["GeT", "k"], Read, Read),
        (&["SCAN", "0", "COUNT", "1000"], Read, Read),
        (&["HGETALL", "k"], Read, Read),
        (&["XREAD", "BLOCK", "0", "STREAMS", "s", "$"], Read, Read),
        (&["OBJECT", "ENCODING", "k"], Read, Read),
        (&["object", "idletime", "k"], Read, Read),
        (&["MEMORY", "USAGE", "k"], Read, Read),
        (&["BITFIELD_RO", "k", "GET", "u8", "0"], Read, Read),
        // Readonly, but its key spec writes (the cached count).
        (&["PFCOUNT", "k"], Refused, Write),
        // Its only effect is the access time NO-TOUCH does not keep.
        (&["TOUCH", "k"], Refused, Write),
        (&["SET", "k", "v"], Refused, Write),
        (&["GETEX", "k"], Refused, Write),
        (&["BITFIELD", "k", "GET", "u8", "0"], Refused, Write),
        (&["SORT", "k"], Refused, Asks),
        (&["SORT_RO", "k"], Asks, Asks),
        (&["KEYS", "*"], Asks, Asks),
        (&["EVAL", "return 1", "0"], Refused, Asks),
        (&["EVALSHA", "abc", "0"], Refused, Asks),
        (&["FCALL", "f", "0"], Refused, Asks),
        // D-180: a read-only script asks on a read-write connection too.
        (&["EVAL_RO", "return 1", "0"], Asks, Asks),
        (&["EVALSHA_RO", "abc", "0"], Asks, Asks),
        (&["FCALL_RO", "f", "0"], Asks, Asks),
        (&["MULTI"], Refused, Write),
        (&["EXEC"], Refused, Write),
        (&["WATCH", "k"], Refused, Local),
        (&["UNWATCH"], Refused, Local),
        (&["FLUSHDB"], Refused, Asks),
        (&["FLUSHALL"], Refused, Asks),
        (&["CONFIG", "SET", "maxmemory", "1"], Refused, Asks),
        (&["CONFIG", "GET", "databases"], Refused, Asks),
        (&["CLIENT", "KILL", "ID", "1"], Refused, Asks),
        (&["SHUTDOWN"], Refused, Asks),
        (&["DEBUG", "SLEEP", "0"], Refused, Asks),
        (&["SWAPDB", "0", "1"], Refused, Asks),
        (&["DEL", "a"], Refused, Write),
        (&["DEL", "a", "b"], Refused, Asks),
        (&["UNLINK", "a", "b", "c"], Refused, Asks),
        (&["PUBLISH", "c", "m"], Refused, Asks),
        // Connection-local, before the dangerous rule (INFO is @dangerous).
        (&["INFO"], Local, Local),
        (&["INFO", "keyspace"], Local, Local),
        (&["PING"], Local, Local),
        (&["DBSIZE"], Local, Local),
        (&["COMMAND", "DOCS", "get"], Local, Local),
        (&["CLIENT", "ID"], Local, Local),
        (&["client", "info"], Local, Local),
        (&["CLIENT", "SETNAME", "x"], Local, Local),
        (&["HELLO"], Local, Local),
        (&["CLIENT", "NO-TOUCH", "on"], Local, Local),
        (&["CLIENT", "NO-TOUCH", "off"], Refused, Local),
        // Refused on every connection.
        (&["AUTH", "kerno", "pw"], Refused, Refused),
        (&["AUTH", "pw"], Refused, Refused),
        (&["HELLO", "3", "AUTH", "kerno", "pw"], Refused, Refused),
        (&["HELLO", "2"], Refused, Refused),
        (&["RESET"], Refused, Refused),
        (&["QUIT"], Refused, Refused),
        (&["SELECT", "1"], Refused, Refused),
        (&["CLIENT", "REPLY", "OFF"], Refused, Refused),
        (&["client", "reply", "skip"], Refused, Refused),
        (&["MONITOR"], Refused, Refused),
        (&["SUBSCRIBE", "c"], Refused, Refused),
        (&["PSUBSCRIBE", "c*"], Refused, Refused),
        (&["SSUBSCRIBE", "c"], Refused, Refused),
        (&["SYNC"], Refused, Refused),
        (&["PSYNC", "?", "-1"], Refused, Refused),
        (&["REPLCONF", "listening-port", "1"], Refused, Refused),
        // Names the server does not know as written.
        (&["NOSUCHCOMMAND"], Refused, Refused),
        (&["CLIENT|LIST"], Refused, Refused),
        (&["CLIENT", "NOSUCHSUB"], Refused, Refused),
        (&["OBJECT", "NOSUCH", "k"], Refused, Refused),
        (&["GET\0", "k"], Refused, Refused),
        (&["GET ", "k"], Refused, Refused),
        // The Kelvin sign, which Unicode folds to `k`: not ASCII `KEYS`.
        (&["\u{212a}EYS", "*"], Refused, Refused),
        (&[], Refused, Refused),
    ];
    for (server, table) in tables() {
        for (words, read_only, read_write) in cases {
            let line = args(words);
            for (ro, expected) in [(true, read_only), (false, read_write)] {
                let class = table.classify(&line, ro);
                assert_eq!(
                    &is(&class),
                    expected,
                    "{server}, {words:?}, read-only {ro}: {class:?}"
                );
            }
        }
        // A command name that is not UTF-8 names nothing.
        let class = table.classify(&[b"GET\xff".to_vec(), b"k".to_vec()], true);
        assert_eq!(is(&class), Is::Refused, "{server}: {class:?}");
    }
}

/// What only Redis 8 has: its modules' names in upper case, compared
/// without case; the vector-set reads whose key specs write; `_FT.DEBUG`'s
/// subcommands, flagged `readonly` with no category of their own, under a
/// container in `@admin` and `@dangerous`.
#[test]
fn redis_8_s_modules_are_read_from_its_table() {
    use Is::*;
    let (_, table) = tables().remove(1);
    let cases: &[(&[&str], Is, Is)] = &[
        (&["JSON.GET", "k"], Read, Read),
        (&["json.get", "k"], Read, Read),
        (&["TS.RANGE", "k", "-", "+"], Read, Read),
        (&["BF.EXISTS", "k", "a"], Read, Read),
        (&["JSON.SET", "k", "$", "1"], Refused, Write),
        (&["VCARD", "k"], Refused, Write),
        (&["vsim", "k", "ELE", "a"], Refused, Write),
        (&["VEMB", "k", "a"], Refused, Write),
        (&["VADD", "k", "VALUES", "1", "0.5", "a"], Refused, Write),
        (&["FT.GET", "i", "d"], Refused, Write),
        (&["FT._LIST"], Refused, Write),
        (&["_FT.DEBUG", "SET_MAX_INDEXES", "1"], Refused, Asks),
        (&["_ft.debug", "gc_forceinvoke", "i"], Refused, Asks),
        (&["FT.CONFIG", "GET", "*"], Refused, Write),
        // Flagged `readonly`, but in no `@read`: a read-only user may not
        // run them either.
        (&["FT.SYNDUMP", "i"], Refused, Write),
        (&["FT.INFO", "i"], Refused, Write),
        (&["FT.EXPLAIN", "i", "q"], Refused, Write),
        (&["search.CLUSTERINFO"], Refused, Write),
        (&["timeseries.CLUSTERSET"], Refused, Write),
    ];
    for (words, read_only, read_write) in cases {
        for (ro, expected) in [(true, read_only), (false, read_write)] {
            let class = table.classify(&args(words), ro);
            assert_eq!(
                &is(&class),
                expected,
                "{words:?}, read-only {ro}: {class:?}"
            );
        }
    }
}

/// The reasons say what the user needs to know, and what holds a shared
/// connection is refused there.
#[test]
fn refusals_say_why_and_shared_connections_stay_free() {
    for (server, table) in tables() {
        let why = |words: &[&str], ro| match table.classify(&args(words), ro) {
            CommandClass::Refused(why) | CommandClass::Dangerous(why) => why,
            other => panic!("{server}: {words:?} is {other:?}"),
        };
        assert!(why(&["PFCOUNT", "k"], true).contains("Kerno's own list"));
        assert!(why(&["TOUCH", "k"], true).contains("Kerno's own list"));
        assert!(why(&["SET", "k", "v"], true).contains("read-only"));
        assert!(why(&["NOSUCH"], false).contains("not in this server's command table"));
        assert!(why(&["CLIENT", "NOSUCH"], false).contains("CLIENT has no subcommand"));
        assert!(why(&["EVAL_RO", "return 1", "0"], true).contains("holds the whole server"));
        assert!(why(&["EVAL_RO", "return 1", "0"], false).contains("holds the whole server"));
        assert!(why(&["DEL", "a", "b"], false).contains("deletes 2 keys"));
        for holds in [
            &["BLPOP", "k", "0"][..],
            &["XREAD", "BLOCK", "0", "STREAMS", "s", "$"],
            &["WAIT", "0", "0"],
            &["MULTI"],
            &["EXEC"],
            &["WATCH", "k"],
            &["EVAL_RO", "return 1", "0"],
            &["FCALL", "f", "0"],
            &["CLIENT", "TRACKING", "on"],
            &["CLIENT", "NO-TOUCH", "off"],
            &["PUBLISH", "c", "m"],
        ] {
            assert!(
                table.holds_its_connection(&args(holds)).is_some(),
                "{server}: {holds:?}"
            );
        }
        for free in [
            &["GET", "k"][..],
            &["SCAN", "0"],
            &["CLIENT", "KILL", "ID", "1"],
        ] {
            assert_eq!(
                table.holds_its_connection(&args(free)),
                None,
                "{server}: {free:?}"
            );
        }
    }
}

/// A reply cut short or a count that differs refuses everything but the
/// connection-local commands (the careful side).
#[test]
fn a_table_cut_short_trusts_nothing() {
    for (server, bytes) in SERVERS {
        let reply = resp(redis::parse_redis_value(bytes).unwrap());
        let mut entries = reply.items().unwrap().to_vec();
        let count = entries.len() as i64;
        let wrong_count = CommandTable::from_reply(&reply, count + 1);
        entries.pop();
        let cut = CommandTable::from_reply(&RespValue::Array(entries.clone()), count);
        // An entry without its key specifications (as before Redis 7).
        if let Some(RespValue::Array(fields)) = entries.first_mut() {
            fields.truncate(7);
        }
        let short = CommandTable::from_reply(&RespValue::Array(entries.clone()), count - 1);
        for table in [wrong_count, cut, short] {
            assert!(table.broken().is_some(), "{server}");
            assert!(matches!(
                table.classify(&args(&["GET", "k"]), true),
                CommandClass::Refused(_)
            ));
            assert_eq!(
                table.classify(&args(&["PING"]), true),
                CommandClass::ConnectionLocal
            );
        }
    }
}

/// D-180 (the review's open questions 2 and 6), by both servers' tables:
/// a dangerous command that changes nothing (`CONFIG GET`, `ACL LIST`,
/// `ACL GETUSER`, `KEYS`, `SLOWLOG GET`) is told from one that writes, and
/// what makes the server write a file or load code is said. Seen failing
/// with `changes_nothing` reading Kerno's list alone, not the table
/// (`EVAL_RO` counted as changing nothing).
#[test]
fn what_changes_nothing_and_what_the_server_does_on_its_machine() {
    use kerno_core::keyvalue::server_side_effect;
    for (server, table) in tables() {
        for reads in [
            &["CONFIG", "GET", "requirepass"][..],
            &["ACL", "LIST"],
            &["ACL", "GETUSER", "kerno"],
            &["KEYS", "*"],
            &["SLOWLOG", "GET", "10"],
        ] {
            assert!(table.changes_nothing(&args(reads)), "{server}: {reads:?}");
        }
        for writes in [
            &["CONFIG", "SET", "maxmemory", "1"][..],
            &["FLUSHALL"],
            &["EVAL", "return 1", "0"],
            &["EVAL_RO", "return 1", "0"],
            &["SET", "k", "v"],
            &["SAVE"],
            &["NOSUCH"],
        ] {
            assert!(
                !table.changes_nothing(&args(writes)),
                "{server}: {writes:?}"
            );
        }
    }
    for line in [
        &["CONFIG", "SET", "dir", "/tmp"][..],
        &["config", "set", "maxmemory", "1", "DBFILENAME", "x"],
        &["CONFIG", "SET", "appendfilename", "x"],
        &["SAVE"],
        &["BGSAVE"],
        &["BGREWRITEAOF"],
        &["DEBUG", "RELOAD"],
        &["MODULE", "LOAD", "/m.so"],
        &["MODULE", "LOADEX", "/m.so"],
        &["REPLICAOF", "host", "6379"],
        &["SLAVEOF", "host", "6379"],
    ] {
        assert!(server_side_effect(&args(line)).is_some(), "{line:?}");
    }
    for line in [
        &["CONFIG", "SET", "maxmemory", "dir"][..],
        &["REPLICAOF", "NO", "ONE"],
        &["MODULE", "LIST"],
        &["GET", "dir"],
    ] {
        assert!(server_side_effect(&args(line)).is_none(), "{line:?}");
    }
}
