//! What a console's lines need beside the classifier (K90, part R3,
//! D-171): the passwords a line may hold, masked before it is shown, stored
//! or kept, and the server's own documentation of its commands (`COMMAND
//! DOCS`), read for completion.

use std::collections::HashMap;

use super::{RespValue, cli_line, cli_split};

/// What a masked argument becomes.
pub const MASK: &str = "***";

/// Whether a parameter's name says its value is a password: it names
/// `auth` or `pass` (`requirepass`, `masterauth`, Valkey's `primaryauth`,
/// `tls-key-file-pass`, Sentinel's `auth-pass` and `sentinel-pass`), any
/// case. Fail closed: a parameter of a later release with such a name is
/// masked too. The one list: the console's masking and the
/// administration's configuration view (D-175) both read it.
pub fn names_a_secret(name: &[u8]) -> bool {
    let name = name.to_ascii_lowercase();
    name.windows(4)
        .any(|word| word == b"auth" || word == b"pass")
}

/// `args` with every password masked; `None` when it holds none. By each
/// command's own shape (K90 review, D-180), so that a key, a field or a
/// value that is the word `auth` is never masked (`DEL auth k`, `HSET h auth
/// v`): only the commands that take a password are read for one. `AUTH`:
/// every argument. `HELLO`: everything after its `AUTH` (from its third
/// word). `MIGRATE`: after an `AUTH` or `AUTH2` among its options (from its
/// seventh word) up to `KEYS`. Valkey's `CLUSTER MIGRATESLOTS`: after each
/// `AUTH` up to the next `SLOTSRANGE`. `ACL SETUSER`: the rules `>pw <pw
/// #hash !hash` and any argument that is no rule. `CONFIG SET`, `SENTINEL
/// SET`, `SENTINEL CONFIG SET` and the search module's `FT.CONFIG SET`: the
/// value of a parameter whose name says it is a password. Fail closed where
/// Kerno cannot know the shape: `MODULE` (a module's own arguments) and a
/// command neither server lists ([`is_known_command`]) are masked after
/// their first `AUTH` or `AUTH2` word, as every command was before. Words
/// compare without ASCII case, as the server's.
pub fn mask_secrets(args: &[Vec<u8>]) -> Option<Vec<Vec<u8>>> {
    let word = |at: usize, name: &str| {
        args.get(at)
            .is_some_and(|w| w.eq_ignore_ascii_case(name.as_bytes()))
    };
    let login = |at: usize| word(at, "auth") || word(at, "auth2");
    let mut hidden = vec![false; args.len()];
    // The arguments from `from` on, until `stop` says one ends the password's part.
    fn hide_from(hidden: &mut [bool], from: usize, stop: impl Fn(usize) -> bool) {
        for (at, hide) in hidden.iter_mut().enumerate().skip(from) {
            if stop(at) {
                break;
            }
            *hide = true;
        }
    }
    let never = |_: usize| false;
    let name = (args.first())
        .map(|first| first.to_ascii_lowercase())
        .unwrap_or_default();
    // `ACL SETUSER`'s `>pw` rules keep their mark.
    let mut marked = Vec::new();
    match name.as_slice() {
        b"auth" => hide_from(&mut hidden, 1, never),
        // From its first argument, whatever its protocol version says: a
        // line the server refuses (`HELLO AUTH u pw`) still holds the password.
        b"hello" => {
            if let Some(at) = (1..args.len()).find(|&at| login(at)) {
                hide_from(&mut hidden, at + 1, never);
            }
        }
        // `MIGRATE host port key db timeout [options]`: read by its shape only
        // when the line has it (numbers where the server takes numbers);
        // otherwise everything after its first `AUTH` or `AUTH2` word.
        b"migrate" if !migrate_shape(args) => {
            if let Some(at) = (1..args.len()).find(|&at| login(at)) {
                hide_from(&mut hidden, at + 1, never);
            }
        }
        b"migrate" => {
            // Its options end at `KEYS`: what follows are key names. The
            // password after `AUTH` (two words after `AUTH2`) is hidden
            // whatever it is, "keys" included, and so is anything up to `KEYS`.
            let mut at = 6;
            while at < args.len() && !word(at, "keys") {
                if !login(at) {
                    at += 1;
                    continue;
                }
                let takes = if word(at, "auth2") { 2 } else { 1 };
                let first = at + 1;
                at = first;
                while at < args.len() && (at < first + takes || !word(at, "keys")) {
                    hidden[at] = true;
                    at += 1;
                }
            }
        }
        // Valkey's `CLUSTER MIGRATESLOTS … AUTH user pw`: the two words after
        // `AUTH` whatever they are ("slotsrange" included), then anything up
        // to the next `SLOTSRANGE`. Any other subcommand (a misspelt one
        // included) is masked after its first word that could log in.
        b"cluster" => {
            let from = if word(1, "migrateslots") { 2 } else { 1 };
            let mut at = from;
            while at < args.len() {
                if !(word(at, "auth") || (from == 1 && word(at, "auth2"))) {
                    at += 1;
                    continue;
                }
                let first = at + 1;
                at = first;
                let stop = |at: usize| from == 2 && word(at, "slotsrange");
                while at < args.len() && (at < first + 2 || !stop(at)) {
                    hidden[at] = true;
                    at += 1;
                }
            }
        }
        // A rule's mark on the user's name too: `ACL SETUSER >pw` lacks it.
        b"acl" if word(1, "setuser") => {
            if args.get(2).is_some_and(|user| is_rule_secret(user)) {
                marked.push(2);
            }
            for (at, rule) in args.iter().enumerate().skip(3) {
                match rule.first() {
                    Some(b'>' | b'<' | b'#' | b'!') => marked.push(at),
                    // Patterns, commands, selectors, and the rules' own words.
                    Some(b'~' | b'%' | b'&' | b'+' | b'-' | b'(') => {}
                    _ if ACL_WORDS
                        .iter()
                        .any(|w| rule.eq_ignore_ascii_case(w.as_bytes())) => {}
                    // Anything else is no rule: a password typed without its
                    // `>`, or with it inside one argument ("on >pw"), which the
                    // server's error quotes back (K90 review, D-179).
                    _ => hidden[at] = true,
                }
            }
        }
        // A script: its text, when it names `auth` or `pass`
        // (`redis.call('AUTH', …)`, `CONFIG SET requirepass`), masked whole,
        // as Kerno does not read Lua (the server refuses `AUTH` in a script,
        // but the text is kept); its arguments (after its keys) are the
        // script's own, which Kerno cannot know: fail closed after a word
        // that could log in. Its keys are keys.
        b"eval" | b"eval_ro" | b"evalsha" | b"evalsha_ro" | b"fcall" | b"fcall_ro" => {
            let keys = (args.get(2))
                .and_then(|count| std::str::from_utf8(count).ok()?.parse::<usize>().ok());
            // A body where its shape puts it (`EVAL` and `EVAL_RO`: the
            // first argument); without a key count, any argument could be it.
            let bodies = match (name.as_slice(), keys) {
                (b"eval" | b"eval_ro", Some(_)) => 1..2,
                (_, Some(_)) => 1..1,
                (_, None) => 1..args.len(),
            };
            for at in bodies.filter(|&at| names_a_secret(&args[at])) {
                hidden[at] = true;
            }
            let values = 3usize.saturating_add(keys.unwrap_or(0));
            if let Some(at) = (values..args.len()).find(|&at| login(at)) {
                hide_from(&mut hidden, at + 1, never);
            }
        }
        // `SCRIPT LOAD body`, `FUNCTION LOAD [REPLACE] body`: every argument
        // after `LOAD` that names a secret (the body, wherever a malformed line
        // put it).
        b"script" | b"function" if word(1, "load") => {
            for at in (2..args.len()).filter(|&at| names_a_secret(&args[at])) {
                hidden[at] = true;
            }
        }
        // `CONFIG SET`, `SENTINEL SET`, `SENTINEL CONFIG SET`, `FT.CONFIG
        // SET`: the word after any argument whose name says it is a password,
        // read without pairing (an odd count, a value that is a parameter's
        // name, shifts no password into sight). Only the subcommands that
        // only read are left alone; a misspelt one is read as a `SET`.
        b"config" | b"ft.config" | b"_ft.config" | b"sentinel" => {
            let reads = ["get", "help", "resetstat", "rewrite"]
                .iter()
                .any(|sub| word(1, sub))
                || (name == b"sentinel" && word(1, "config") && word(2, "get"));
            if !reads {
                for at in (2..args.len()).filter(|&at| names_a_secret(&args[at])) {
                    if at + 1 < args.len() {
                        hidden[at + 1] = true;
                    }
                }
            }
        }
        // Another `ACL` subcommand (a misspelt `SETUSER` included): a rule's
        // password marks keep theirs.
        b"acl" => {
            for at in (2..args.len()).filter(|&at| is_rule_secret(&args[at])) {
                marked.push(at);
            }
        }
        known if known != b"module" && is_known_command(known) => {}
        // A module's arguments, or a command Kerno does not know: fail
        // closed, everything after the first word that could log in.
        _ => {
            if let Some(at) = (1..args.len()).find(|&at| login(at)) {
                hide_from(&mut hidden, at + 1, never);
            }
        }
    }
    if !hidden.contains(&true) && marked.is_empty() {
        return None;
    }
    let mut masked = args.to_vec();
    for (at, arg) in masked.iter_mut().enumerate() {
        if hidden[at] {
            *arg = MASK.as_bytes().to_vec();
        } else if marked.contains(&at) {
            arg.truncate(1);
            arg.extend_from_slice(MASK.as_bytes());
        }
    }
    Some(masked)
}

/// Whether an `ACL` argument is a password rule: `>pw`, `<pw`, `#hash`,
/// `!hash`.
fn is_rule_secret(arg: &[u8]) -> bool {
    matches!(arg.first(), Some(b'>' | b'<' | b'#' | b'!'))
}

/// Whether a `MIGRATE` line has the command's shape: at least its five
/// arguments, with numbers where the server takes its port, database and
/// time-out. Only then are its options read from its seventh word.
fn migrate_shape(args: &[Vec<u8>]) -> bool {
    let number = |at: usize| {
        (args.get(at)).is_some_and(|arg| !arg.is_empty() && arg.iter().all(u8::is_ascii_digit))
    };
    args.len() >= 6 && number(2) && number(4) && number(5)
}

/// Whether `name` (lower case) is a top-level command of either server:
/// one whose arguments the masks know ([`mask_secrets`], D-180).
pub fn is_known_command(name: &[u8]) -> bool {
    std::str::from_utf8(name).is_ok_and(|name| KNOWN_COMMANDS.binary_search(&name).is_ok())
}

/// Every top-level command of Valkey 9.2.1 and Redis 8.12.0 (with the
/// modules it ships), and `SENTINEL`, in lower case and byte order (D-180),
/// read from both servers' `COMMAND LIST`: a test fails when either lists
/// one this table lacks. Of them only `AUTH`, `HELLO`, `MIGRATE`, `CLUSTER
/// MIGRATESLOTS` take a password by both servers' `COMMAND DOCS` (another
/// test checks it), and `ACL SETUSER`, `CONFIG SET`, `SENTINEL` and
/// `FT.CONFIG SET` hold one in a value.
const KNOWN_COMMANDS: &[&str] = &[
    "_ft.config",
    "_ft.debug",
    "acl",
    "append",
    "arcount",
    "ardel",
    "ardelrange",
    "arget",
    "argetrange",
    "argrep",
    "arinfo",
    "arinsert",
    "arlastitems",
    "arlen",
    "armget",
    "armset",
    "arnext",
    "arop",
    "arring",
    "arscan",
    "arseek",
    "arset",
    "asking",
    "auth",
    "backup",
    "bf.add",
    "bf.card",
    "bf.debug",
    "bf.exists",
    "bf.info",
    "bf.insert",
    "bf.loadchunk",
    "bf.madd",
    "bf.mexists",
    "bf.reserve",
    "bf.scandump",
    "bgrewriteaof",
    "bgsave",
    "bitcount",
    "bitfield",
    "bitfield_ro",
    "bitop",
    "bitpos",
    "bitrangeintarray",
    "bless",
    "blmove",
    "blmovem",
    "blmpop",
    "blpop",
    "brpop",
    "brpoplpush",
    "bzmove",
    "bzmpop",
    "bzpopmax",
    "bzpopmin",
    "cf.add",
    "cf.addnx",
    "cf.compact",
    "cf.count",
    "cf.debug",
    "cf.del",
    "cf.exists",
    "cf.info",
    "cf.insert",
    "cf.insertnx",
    "cf.loadchunk",
    "cf.mexists",
    "cf.reserve",
    "cf.scandump",
    "client",
    "cluster",
    "clusterscan",
    "cms.incrby",
    "cms.info",
    "cms.initbydim",
    "cms.initbyprob",
    "cms.merge",
    "cms.query",
    "command",
    "commandlog",
    "config",
    "copy",
    "dbsize",
    "debug",
    "decr",
    "decrby",
    "del",
    "delex",
    "delifeq",
    "digest",
    "discard",
    "dump",
    "echo",
    "eval",
    "eval_ro",
    "evalsha",
    "evalsha_ro",
    "exec",
    "exists",
    "expire",
    "expireat",
    "expiretime",
    "failover",
    "fcall",
    "fcall_ro",
    "flushall",
    "flushdb",
    "ft._aliasaddifnx",
    "ft._aliasdelifx",
    "ft._alterifnx",
    "ft._createifnx",
    "ft._dropifx",
    "ft._dropindexifx",
    "ft._list",
    "ft.add",
    "ft.aggregate",
    "ft.aliasadd",
    "ft.aliasdel",
    "ft.aliaslist",
    "ft.aliasupdate",
    "ft.alter",
    "ft.config",
    "ft.create",
    "ft.cursor",
    "ft.del",
    "ft.dictadd",
    "ft.dictdel",
    "ft.dictdump",
    "ft.drop",
    "ft.dropindex",
    "ft.explain",
    "ft.explaincli",
    "ft.get",
    "ft.hybrid",
    "ft.info",
    "ft.mget",
    "ft.profile",
    "ft.safeadd",
    "ft.search",
    "ft.spellcheck",
    "ft.sugadd",
    "ft.sugdel",
    "ft.sugget",
    "ft.suglen",
    "ft.synadd",
    "ft.syndump",
    "ft.synupdate",
    "ft.tagvals",
    "function",
    "geoadd",
    "geodist",
    "geohash",
    "geopos",
    "georadius",
    "georadius_ro",
    "georadiusbymember",
    "georadiusbymember_ro",
    "geosearch",
    "geosearchstore",
    "get",
    "getbit",
    "getdel",
    "getex",
    "getrange",
    "getset",
    "hdel",
    "hello",
    "hexists",
    "hexpire",
    "hexpireat",
    "hexpiretime",
    "hget",
    "hgetall",
    "hgetdel",
    "hgetex",
    "himport",
    "hincrby",
    "hincrbyfloat",
    "hkeys",
    "hlen",
    "hmget",
    "hmset",
    "hotkeys",
    "hpersist",
    "hpexpire",
    "hpexpireat",
    "hpexpiretime",
    "hpttl",
    "hrandfield",
    "hscan",
    "hset",
    "hsetex",
    "hsetnx",
    "hstrlen",
    "httl",
    "hvals",
    "incr",
    "incrby",
    "incrbyfloat",
    "increx",
    "info",
    "json.arrappend",
    "json.arrindex",
    "json.arrinsert",
    "json.arrlen",
    "json.arrpop",
    "json.arrtrim",
    "json.clear",
    "json.debug",
    "json.del",
    "json.forget",
    "json.get",
    "json.merge",
    "json.mget",
    "json.mset",
    "json.numincrby",
    "json.nummultby",
    "json.numpowby",
    "json.objkeys",
    "json.objlen",
    "json.resp",
    "json.set",
    "json.strappend",
    "json.strlen",
    "json.toggle",
    "json.type",
    "keys",
    "lastsave",
    "latency",
    "lcs",
    "lindex",
    "linsert",
    "llen",
    "lmove",
    "lmovem",
    "lmpop",
    "lolwut",
    "lpop",
    "lpos",
    "lpush",
    "lpushx",
    "lrange",
    "lrem",
    "lset",
    "ltrim",
    "memory",
    "mget",
    "migrate",
    "module",
    "monitor",
    "move",
    "mset",
    "msetex",
    "msetnx",
    "multi",
    "object",
    "persist",
    "pexpire",
    "pexpireat",
    "pexpiretime",
    "pfadd",
    "pfcount",
    "pfdebug",
    "pfmerge",
    "pfselftest",
    "phdel",
    "phget",
    "phgetall",
    "phmget",
    "phmset",
    "phpathcount",
    "phpathdel",
    "phpathexists",
    "phpathscan",
    "phprefixes",
    "phscan",
    "phset",
    "ping",
    "psetex",
    "psubscribe",
    "psync",
    "pttl",
    "publish",
    "pubsub",
    "punsubscribe",
    "quit",
    "randomkey",
    "readonly",
    "readwrite",
    "rename",
    "renamenx",
    "replconf",
    "replicaof",
    "reset",
    "restore",
    "restore-asking",
    "role",
    "rpop",
    "rpoplpush",
    "rpush",
    "rpushx",
    "sadd",
    "saddex",
    "save",
    "scan",
    "scard",
    "script",
    "sdiff",
    "sdiffcard",
    "sdiffstore",
    "search.clusterinfo",
    "search.clusterrefresh",
    "select",
    "sentinel",
    "set",
    "setbit",
    "setex",
    "setnx",
    "setrange",
    "sexpire",
    "sexpireat",
    "sexpiretime",
    "shutdown",
    "sinter",
    "sintercard",
    "sinterstore",
    "sismember",
    "slaveof",
    "slowlog",
    "smembers",
    "smismember",
    "smove",
    "sort",
    "sort_ro",
    "spersist",
    "spexpire",
    "spexpireat",
    "spexpiretime",
    "spop",
    "spttl",
    "spublish",
    "srandmember",
    "srem",
    "sscan",
    "ssubscribe",
    "strlen",
    "sttl",
    "subscribe",
    "substr",
    "sunion",
    "sunioncard",
    "sunionstore",
    "sunsubscribe",
    "swapdb",
    "sync",
    "tdigest.add",
    "tdigest.byrank",
    "tdigest.byrevrank",
    "tdigest.cdf",
    "tdigest.create",
    "tdigest.info",
    "tdigest.max",
    "tdigest.merge",
    "tdigest.min",
    "tdigest.quantile",
    "tdigest.rank",
    "tdigest.reset",
    "tdigest.revrank",
    "tdigest.trimmed_mean",
    "time",
    "timeseries.clusterset",
    "timeseries.refreshcluster",
    "topk.add",
    "topk.count",
    "topk.incrby",
    "topk.info",
    "topk.list",
    "topk.query",
    "topk.reserve",
    "touch",
    "trimslots",
    "ts.add",
    "ts.alter",
    "ts.create",
    "ts.createrule",
    "ts.decrby",
    "ts.del",
    "ts.deleterule",
    "ts.get",
    "ts.incrby",
    "ts.info",
    "ts.madd",
    "ts.mget",
    "ts.mrange",
    "ts.mrevrange",
    "ts.nrange",
    "ts.nrevrange",
    "ts.queryindex",
    "ts.querylabels",
    "ts.range",
    "ts.read",
    "ts.revrange",
    "ttl",
    "type",
    "unlink",
    "unsubscribe",
    "unwatch",
    "vadd",
    "vcard",
    "vdim",
    "vemb",
    "vgetattr",
    "vinfo",
    "vismember",
    "vlinks",
    "vrandmember",
    "vrange",
    "vrem",
    "vsetattr",
    "vsim",
    "wait",
    "waitaof",
    "watch",
    "xack",
    "xackdel",
    "xadd",
    "xautoclaim",
    "xcfgset",
    "xclaim",
    "xdel",
    "xdelex",
    "xgroup",
    "xidmprecord",
    "xinfo",
    "xlen",
    "xnack",
    "xpending",
    "xrange",
    "xread",
    "xreadgroup",
    "xrevrange",
    "xsetid",
    "xtrim",
    "zadd",
    "zcard",
    "zcount",
    "zdiff",
    "zdiffstore",
    "zincrby",
    "zinter",
    "zintercard",
    "zinterstore",
    "zlexcount",
    "zmove",
    "zmovemember",
    "zmpop",
    "zmscore",
    "zpopmax",
    "zpopmin",
    "zrandmember",
    "zrange",
    "zrangebylex",
    "zrangebyscore",
    "zrangestore",
    "zrank",
    "zrem",
    "zremrangebylex",
    "zremrangebyrank",
    "zremrangebyscore",
    "zrevrange",
    "zrevrangebylex",
    "zrevrangebyscore",
    "zrevrank",
    "zscan",
    "zscore",
    "zunion",
    "zunionstore",
];

/// The rules of `ACL SETUSER` that are words, on both servers: any other
/// argument that starts with none of the rules' marks is masked.
const ACL_WORDS: [&str; 14] = [
    "on",
    "off",
    "nopass",
    "resetpass",
    "reset",
    "allkeys",
    "resetkeys",
    "allchannels",
    "resetchannels",
    "allcommands",
    "nocommands",
    "skip-sanitize-payload",
    "sanitize-payload",
    "clearselectors",
];

/// The words of a line that may hold a password, beside a parameter name
/// that says so ([`names_a_secret`]).
const SECRET_WORDS: [&str; 6] = ["hello", "migrate", "acl", "setuser", "config", "sentinel"];

/// Whether a line `redis-cli` cannot read may hold a password: one of its
/// words, quotes and backslashes dropped and `\xHH` read, is a command or
/// parameter of [`mask_secrets`] or names `auth` or `pass`.
fn may_hold_a_secret(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut plain = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = (bytes[at] == b'\\' && bytes.get(at + 1) == Some(&b'x'))
            .then(|| bytes.get(at + 2..at + 4))
            .flatten()
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        match (hex, bytes[at]) {
            (Some(value), _) => {
                plain.push(value);
                at += 4;
                continue;
            }
            (None, b'"' | b'\'' | b'\\') => {}
            (None, byte) => plain.push(byte),
        }
        at += 1;
    }
    plain.split(u8::is_ascii_whitespace).any(|word| {
        names_a_secret(word)
            || SECRET_WORDS
                .iter()
                .any(|w| word.eq_ignore_ascii_case(w.as_bytes()))
    })
}

/// Whether a line holds a space the console's split does not split on (a
/// no-break space pasted from a page, a vertical tab: one word to it, and no
/// command the server knows) around a word that may be a password's command
/// or parameter: what the user meant may hold a password (K90 review,
/// D-179).
fn odd_space_secret(line: &str) -> bool {
    let odd = |c: char| c.is_whitespace() && !c.is_ascii_whitespace();
    line.contains(odd) && may_hold_a_secret(&line.replace(odd, " "))
}

/// A console's text as it may be kept (the tab's text stored for the next
/// launch, a line shown): each line that holds a password masked, and a
/// line that cannot be read, or holds a space the split does not take,
/// that may hold one replaced whole by [`MASK`].
pub fn mask_text(text: &str) -> String {
    text.split('\n')
        .map(|line| match cli_split(line) {
            // First, whatever `mask_secrets` finds: an odd space can glue a
            // parameter to the value before it and hide a second password.
            _ if odd_space_secret(line) => MASK.to_string(),
            Ok(args) => match mask_secrets(&args) {
                Some(masked) => cli_line(&masked),
                None => line.to_string(),
            },
            Err(_) if may_hold_a_secret(line) => MASK.to_string(),
            Err(_) => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One command's documentation, as `COMMAND DOCS` gives it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandDoc {
    /// What it does, in the server's sentence.
    pub summary: String,
    /// Its arguments as `redis-cli` writes them (`key field [field ...]`).
    pub arguments: String,
    /// Its subcommands' names, in upper case (`LIST`, `INFO`).
    pub subcommands: Vec<String>,
}

/// The server's documentation of its commands, by lower-case name (a
/// subcommand as `client|list`). Empty when the server has no `COMMAND
/// DOCS` (before Redis 7): completion then offers the names alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandDocs {
    docs: HashMap<String, CommandDoc>,
}

impl CommandDocs {
    /// The documentation in a `COMMAND DOCS` reply (a map in RESP3, a flat
    /// list of pairs in RESP2). What cannot be read is left out.
    pub fn from_reply(reply: &RespValue) -> Self {
        let mut docs = Self::default();
        docs.add_all(reply, None);
        docs
    }

    fn add_all(&mut self, reply: &RespValue, container: Option<&str>) -> Vec<String> {
        let mut names = Vec::new();
        for (name, doc) in pairs(reply) {
            let Some(name) = name.text() else { continue };
            let name = name.to_ascii_lowercase();
            // A subcommand is named `container|sub`.
            let short = match container {
                Some(container) => name
                    .strip_prefix(&format!("{container}|"))
                    .unwrap_or(&name)
                    .to_string(),
                None => name.clone(),
            };
            let subcommands = match doc.field("subcommands") {
                Some(subs) if container.is_none() => self.add_all(subs, Some(&name)),
                _ => Vec::new(),
            };
            let arguments = doc
                .field("arguments")
                .and_then(RespValue::items)
                .map(|args| {
                    args.iter()
                        .map(argument)
                        .filter(|text| !text.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            self.docs.insert(
                name,
                CommandDoc {
                    summary: doc
                        .field("summary")
                        .and_then(RespValue::text)
                        .unwrap_or_default()
                        .to_string(),
                    arguments,
                    subcommands,
                },
            );
            names.push(short.to_ascii_uppercase());
        }
        names.sort();
        names
    }

    /// Whether the server documented nothing.
    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    /// The documentation of `name` (`hset`, `client|list`), any case.
    pub fn get(&self, name: &str) -> Option<&CommandDoc> {
        self.docs.get(&name.to_ascii_lowercase())
    }

    /// The commands documented, subcommands left out, in upper case and in
    /// order.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = (self.docs.keys())
            .filter(|name| !name.contains('|'))
            .map(|name| name.to_ascii_uppercase())
            .collect();
        names.sort();
        names
    }
}

/// The pairs of a map, or of a flat list of pairs.
fn pairs(value: &RespValue) -> Vec<(&RespValue, &RespValue)> {
    match value {
        RespValue::Map(pairs) => pairs.iter().map(|(k, v)| (k, v)).collect(),
        RespValue::Array(flat) => flat
            .chunks(2)
            .filter(|pair| pair.len() == 2)
            .map(|pair| (&pair[0], &pair[1]))
            .collect(),
        _ => Vec::new(),
    }
}

/// One argument of `COMMAND DOCS` as `redis-cli` writes it: `[COUNT
/// count]`, `key [key ...]`, `NX | XX`.
fn argument(arg: &RespValue) -> String {
    let text = |field: &str| {
        arg.field(field)
            .and_then(RespValue::text)
            .unwrap_or_default()
    };
    let flags: Vec<&str> = (arg.field("flags").and_then(RespValue::items))
        .map(|flags| flags.iter().filter_map(RespValue::text).collect())
        .unwrap_or_default();
    let nested = |separator: &str| {
        (arg.field("arguments").and_then(RespValue::items))
            .map(|args| {
                args.iter()
                    .map(argument)
                    .collect::<Vec<_>>()
                    .join(separator)
            })
            .unwrap_or_default()
    };
    let token = text("token");
    let mut shown = match text("type") {
        "pure-token" => token.to_string(),
        kind => {
            let inner = match kind {
                "block" => nested(" "),
                "oneof" => nested(" | "),
                _ => match text("display_text") {
                    "" => text("name").to_string(),
                    display => display.to_string(),
                },
            };
            match token {
                "" => inner,
                token => format!("{token} {inner}"),
            }
        }
    };
    if flags.contains(&"multiple") {
        shown = format!("{shown} [{shown} ...]");
    }
    if flags.contains(&"optional") {
        shown = format!("[{shown}]");
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<Vec<u8>> {
        cli_split(line).unwrap()
    }

    fn masked(line: &str) -> Option<String> {
        mask_secrets(&args(line)).map(|args| cli_line(&args))
    }

    /// Each way a line holds a password, masked; the rest of the line kept;
    /// a line with none left alone. Seen failing per form with its branch
    /// taken out (`hunter2` shown).
    #[test]
    fn a_password_in_a_line_is_masked() {
        for (line, shown) in [
            ("AUTH hunter2", "AUTH ***"),
            ("auth kerno hunter2", "auth *** ***"),
            ("HELLO 3 AUTH kerno hunter2", "HELLO 3 AUTH *** ***"),
            (
                "hello 3 auth kerno hunter2 setname x",
                "hello 3 auth *** *** *** ***",
            ),
            (
                "MIGRATE h 6379 k 0 5000 COPY AUTH hunter2",
                "MIGRATE h 6379 k 0 5000 COPY AUTH ***",
            ),
            // D-180: the keys after KEYS are keys, masked no more (D-171
            // masked them too, "*** *** ***").
            (
                "MIGRATE h 6379 \"\" 0 5000 AUTH2 kerno hunter2 KEYS auth a",
                "MIGRATE h 6379 \"\" 0 5000 AUTH2 *** *** KEYS auth a",
            ),
            (
                "ACL SETUSER ada on >hunter2 ~* +@all",
                "ACL SETUSER ada on \">***\" \"~*\" +@all",
            ),
            (
                "acl setuser ada <hunter2 #abc !def",
                "acl setuser ada \"<***\" \"#***\" \"!***\"",
            ),
            (
                "CONFIG SET maxmemory 1mb requirepass hunter2",
                "CONFIG SET maxmemory 1mb requirepass ***",
            ),
            ("config set masterauth hunter2", "config set masterauth ***"),
        ] {
            let shown_args = args(shown);
            let got = masked(line).unwrap_or_else(|| panic!("{line}: not masked"));
            assert!(!got.contains("hunter2"), "{line}: {got}");
            assert_eq!(args(&got), shown_args, "{line}");
        }
        for clean in [
            "GET auth",
            "HGET user:1 password",
            "CONFIG SET maxmemory 1mb",
            "CONFIG GET requirepass",
            "ACL SETUSER ada on",
        ] {
            assert_eq!(masked(clean), None, "{clean}");
        }
    }

    /// The review of R3's first commit: each way a password still reached
    /// the history, masked now (fail closed: everything after an `AUTH` or
    /// `AUTH2` word, a value whose parameter names `auth` or `pass`).
    #[test]
    fn the_review_s_holes_are_closed() {
        for line in [
            // A client name or user called "auth" before the real AUTH.
            "HELLO 3 SETNAME auth AUTH kerno hunter2",
            "HELLO 3 AUTH auth hunter2",
            // Valkey's name for masterauth, several pairs, any case.
            "CONFIG SET primaryauth hunter2",
            "config set maxmemory 1mb PrimaryAuth hunter2 requirepass hunter2",
            "CONFIG SET some-new-pass hunter2",
            // Sentinel's passwords.
            "SENTINEL SET mymaster auth-pass hunter2",
            "SENTINEL SET mymaster quorum 2 auth-pass hunter2",
            "SENTINEL CONFIG SET sentinel-pass hunter2",
            // Valkey 9's slot migration logs in to the target.
            "CLUSTER MIGRATESLOTS SLOTSRANGE 0 10 NODE abc AUTH kerno hunter2",
            "MIGRATE h 6379 auth 0 5000 AUTH hunter2",
            "MIGRATE h 6379 \"\" 0 5000 COPY REPLACE AUTH2 kerno hunter2 KEYS a b",
        ] {
            let got = masked(line).unwrap_or_else(|| panic!("{line}: not masked"));
            assert!(!got.contains("hunter2"), "{line}: {got}");
        }
        // Names, not secrets.
        for clean in ["CONFIG SET primaryuser repl", "CONFIG SET masteruser repl"] {
            assert_eq!(masked(clean), None, "{clean}");
        }
        // Lines redis-cli cannot read: masked whole when a word of them
        // could be a password's command or parameter, quotes and escapes
        // read through.
        for unreadable in [
            "\"AUTH\" hunter2\"",
            "'auth' kerno 'hunter2",
            "\"\\x41UTH\" kerno \"hunter2",
            "CONFIG SET requirepass \"hunter2",
            "SENTINEL SET m auth-pass 'hunter2",
            "x \"y\" HELLO 3 AUTH kerno 'hunter2",
        ] {
            assert!(cli_split(unreadable).is_err(), "{unreadable}");
            let kept = mask_text(unreadable);
            assert!(!kept.contains("hunter2"), "{unreadable}: {kept}");
        }
        assert_eq!(mask_text("GET \"open"), "GET \"open");
    }

    /// The K90 review (D-179): a line whose spaces are not the split's (a
    /// no-break space pasted from a page, a vertical tab, an em space) is
    /// one word, no command, refused, yet the user's password: masked whole
    /// when a word of it may be a password's command or parameter. Seen
    /// failing with `odd_space_secret` false (`hunter2` kept).
    #[test]
    fn a_password_behind_an_odd_space_is_masked() {
        for line in [
            "AUTH\u{a0}kerno\u{a0}hunter2",
            "AUTH\u{b}kerno hunter2",
            "CONFIG\u{2003}SET requirepass hunter2",
            "ACL\u{a0}SETUSER ada on >hunter2",
            "HELLO\u{a0}3 AUTH kerno hunter2",
        ] {
            assert!(cli_split(line).is_ok(), "{line:?}");
            let kept = mask_text(line);
            assert!(!kept.contains("hunter2"), "{line:?}: {kept}");
        }
        for clean in ["GET\u{a0}key", "SET k \"a\u{a0}b\""] {
            assert_eq!(mask_text(clean), clean, "{clean:?}");
        }
    }

    /// The coordinator's review of D-179: an odd space beside a password
    /// that `mask_secrets` masks hides a second one from it (a parameter
    /// glued to the value before it is read as a value): such a line is
    /// masked whole, whatever `mask_secrets` found. Seen failing with the
    /// odd-space rule consulted only when `mask_secrets` found nothing.
    #[test]
    fn an_odd_space_beside_a_masked_password_masks_the_line() {
        for line in [
            "CONFIG SET requirepass a\u{a0}masterauth hunter2",
            "CONFIG SET masterauth x maxmemory 1mb\u{a0}requirepass hunter2",
            "ACL SETUSER ada >x ~*\u{a0}>hunter2",
        ] {
            assert_eq!(mask_text(line), MASK, "{line:?}");
        }
    }

    /// The K90 review (D-179): an `ACL SETUSER` argument that is no rule is
    /// masked: a password typed without its `>`, or with it inside one
    /// argument, which the server's error quotes back ("Error in ACL
    /// SETUSER modifier '…'"). The rules themselves stay. Seen failing with
    /// the last arm kept as it was (`hunter2` shown).
    #[test]
    fn an_acl_argument_that_is_no_rule_is_masked() {
        for (line, shown) in [
            ("ACL SETUSER ada on hunter2", "ACL SETUSER ada on ***"),
            ("ACL SETUSER ada \"on >hunter2\"", "ACL SETUSER ada ***"),
            (
                "acl setuser ada ON resetpass allkeys ~app:* %R~r:* &ch +@all -flushall \"(~x +get)\" hunter2",
                "acl setuser ada ON resetpass allkeys ~app:* %R~r:* &ch +@all -flushall \"(~x +get)\" ***",
            ),
        ] {
            let got = masked(line).unwrap_or_else(|| panic!("{line}: not masked"));
            assert_eq!(args(&got), args(shown), "{line}");
        }
        assert_eq!(masked("ACL SETUSER ada on nopass ~* +@all"), None);
    }

    /// D-180: masking knows each command's shape. A key, a field, a value or
    /// a client name that is the word `auth` is never masked where the
    /// command takes no password; a password stays masked where it does;
    /// a command Kerno does not know (a module's) and `MODULE` stay fail
    /// closed. Seen failing with the shape's match taken out (every line
    /// masked after its first `auth` word, as D-171: `DEL auth "***" "***"`).
    #[test]
    fn only_a_command_that_takes_a_password_is_masked() {
        for clean in [
            "DEL auth k1 k2",
            "SET auth v",
            "SET k auth",
            "HSET h auth x role admin",
            "GET auth",
            "LPUSH auth2 a",
            "CLIENT SETNAME auth",
            "MIGRATE h 6379 auth 0 5000",
            "CONFIG GET auth*",
            "EVAL \"return 1\" 1 auth",
            "SENTINEL MONITOR mymaster 127.0.0.1 6379 2",
            "CONFIG GET requirepass",
            "SCRIPT LOAD \"return 1\"",
        ] {
            assert_eq!(masked(clean), None, "{clean}");
            assert_eq!(mask_text(clean), clean, "{clean}");
        }
        for (line, shown) in [
            (
                "MIGRATE h 6379 auth 0 5000 AUTH hunter2 KEYS auth",
                "MIGRATE h 6379 auth 0 5000 AUTH *** KEYS auth",
            ),
            (
                "MIGRATE h 6379 \"\" 0 5000 AUTH kerno hunter2 KEYS a",
                "MIGRATE h 6379 \"\" 0 5000 AUTH *** *** KEYS a",
            ),
            // A password that is the word KEYS is still a password.
            (
                "MIGRATE h 6379 \"\" 0 5000 AUTH2 u keys KEYS a",
                "MIGRATE h 6379 \"\" 0 5000 AUTH2 *** *** KEYS a",
            ),
            (
                "CLUSTER MIGRATESLOTS SLOTSRANGE 0 10 NODE n1 AUTH kerno hunter2 SLOTSRANGE 11 20 NODE n2",
                "CLUSTER MIGRATESLOTS SLOTSRANGE 0 10 NODE n1 AUTH *** *** SLOTSRANGE 11 20 NODE n2",
            ),
            (
                "FT.CONFIG SET SOME-PASS hunter2",
                "FT.CONFIG SET SOME-PASS ***",
            ),
            (
                "MYMODULE.LOGIN host AUTH kerno hunter2",
                "MYMODULE.LOGIN host AUTH *** ***",
            ),
            (
                "MODULE LOAD /m.so auth hunter2",
                "MODULE LOAD /m.so auth ***",
            ),
            ("AUTH auth", "AUTH ***"),
            // A script that names AUTH or a password parameter (the attack
            // of D-179's "not tried").
            (
                "EVAL \"return redis.call('AUTH', 'kerno', 'hunter2')\" 0",
                "EVAL *** 0",
            ),
            (
                "eval_ro \"redis.call('config','set','requirepass','hunter2')\" 1 k",
                "eval_ro *** 1 k",
            ),
            (
                "FUNCTION LOAD REPLACE \"#!lua name=l\\nredis.call('AUTH','hunter2')\"",
                "FUNCTION LOAD REPLACE ***",
            ),
            // A script's own arguments, after its keys, fail closed.
            (
                "EVALSHA abc 1 auth x AUTH hunter2",
                "EVALSHA abc 1 auth x AUTH ***",
            ),
            ("FCALL f 0 AUTH2 u hunter2", "FCALL f 0 AUTH2 *** ***"),
        ] {
            let got = masked(line).unwrap_or_else(|| panic!("{line}: not masked"));
            assert_eq!(args(&got), args(shown), "{line}");
        }
        assert!(is_known_command(b"hset") && is_known_command(b"_ft.config"));
        assert!(!is_known_command(b"mymodule.login") && !is_known_command(b"HSET"));
        let mut sorted = KNOWN_COMMANDS.to_vec();
        sorted.sort_unstable();
        assert_eq!(sorted, KNOWN_COMMANDS, "binary search needs byte order");
    }

    /// The coordinator's review of D-180: inside a command that can take a
    /// password, a line that is not exactly the expected shape, or whose
    /// password is one of the shape's own words, is still masked. Seen
    /// failing as first written: `HELLO AUTH u pw` and `MIGRATE host AUTH
    /// pw` shown (searched from the protocol's offsets), `AUTH slotsrange`
    /// shown in `CLUSTER MIGRATESLOTS`, `SCRIPT LOAD` never read, `CONFIG SET
    /// maxmemory requirepass pw` (odd pairs) and `ACL SETUSER >pw` shown.
    #[test]
    fn a_malformed_line_of_a_password_command_stays_masked() {
        for line in [
            "HELLO AUTH u hunter2",
            "HELLO 3x AUTH u hunter2",
            "HELLO auth2 hunter2",
            "MIGRATE host AUTH hunter2",
            "MIGRATE h 6379 k 0 AUTH hunter2",
            "MIGRATE h port k 0 5000 AUTH hunter2",
            "CLUSTER MIGRATESLOTS SLOTSRANGE 0 1 NODE n AUTH slotsrange hunter2",
            "CLUSTER MIGRATESLOTS SLOTSRANGE 0 1 NODE n AUTH u slotsrange x hunter2",
            "CLUSTER MIGRATESLOT SLOTSRANGE 0 1 NODE n AUTH u hunter2",
            "SCRIPT LOAD \"redis.call('AUTH', 'hunter2')\"",
            "FUNCTION LOAD REPLACE \"#!lua name=l\\n-- hunter2 pass\" extra",
            "EVAL x \"redis.call('AUTH','hunter2')\" 0",
            "CONFIG SET maxmemory requirepass hunter2",
            "CONFIG SET requirepass",
            "CONFIG SETT requirepass hunter2",
            "SENTINEL SET m quorum auth-pass hunter2",
            "SENTINEL CONFIG SET sentinel-pass hunter2",
            "ACL SETUSER >hunter2",
            "ACL SETUSR ada on >hunter2",
        ] {
            let got = mask_text(line);
            assert!(!got.contains("hunter2"), "{line}: {got}");
        }
        // The shape still holds where the line has it: the next group's
        // words after the two of AUTH are not secrets.
        assert_eq!(
            masked("CLUSTER MIGRATESLOTS SLOTSRANGE 0 1 NODE n AUTH u pw SLOTSRANGE 2 3 NODE m"),
            Some("CLUSTER MIGRATESLOTS SLOTSRANGE 0 1 NODE n AUTH \"***\" \"***\" SLOTSRANGE 2 3 NODE m".into())
        );
    }

    /// The text kept for the next launch: masked lines, and an unreadable
    /// line that may hold a password cut to its command.
    #[test]
    fn a_console_s_text_is_kept_without_its_passwords() {
        let text = "GET a\nAUTH kerno hunter2\nAUTH \"hunter2\nGET \"open";
        let kept = mask_text(text);
        assert!(!kept.contains("hunter2"), "{kept}");
        assert_eq!(kept, "GET a\nAUTH \"***\" \"***\"\n***\nGET \"open");
    }

    fn bulk(text: &str) -> RespValue {
        RespValue::Bulk(text.as_bytes().to_vec())
    }

    fn map(pairs: Vec<(&str, RespValue)>) -> RespValue {
        RespValue::Map(pairs.into_iter().map(|(k, v)| (bulk(k), v)).collect())
    }

    fn arg(fields: Vec<(&str, RespValue)>) -> RespValue {
        map(fields)
    }

    /// The server's documentation read into hints as redis-cli writes
    /// them, subcommands named under their container. Seen failing with the
    /// `optional` flag ignored (`COUNT count` without brackets).
    #[test]
    fn the_server_s_documentation_gives_names_and_hints() {
        let flags = |words: &[&str]| {
            RespValue::Set(
                words
                    .iter()
                    .map(|w| RespValue::Simple(w.to_string()))
                    .collect(),
            )
        };
        let reply = map(vec![
            (
                "xread",
                map(vec![
                    ("summary", bulk("Returns messages from streams.")),
                    (
                        "arguments",
                        RespValue::Array(vec![
                            arg(vec![
                                ("name", bulk("count")),
                                ("type", bulk("integer")),
                                ("display_text", bulk("count")),
                                ("token", bulk("COUNT")),
                                ("flags", flags(&["optional"])),
                            ]),
                            arg(vec![
                                ("name", bulk("streams")),
                                ("type", bulk("block")),
                                ("token", bulk("STREAMS")),
                                (
                                    "arguments",
                                    RespValue::Array(vec![
                                        arg(vec![
                                            ("name", bulk("key")),
                                            ("type", bulk("key")),
                                            ("flags", flags(&["multiple"])),
                                        ]),
                                        arg(vec![
                                            ("name", bulk("id")),
                                            ("type", bulk("string")),
                                            ("flags", flags(&["multiple"])),
                                        ]),
                                    ]),
                                ),
                            ]),
                        ]),
                    ),
                ]),
            ),
            (
                "client",
                map(vec![
                    ("summary", bulk("A container.")),
                    (
                        "subcommands",
                        map(vec![
                            ("client|list", map(vec![("summary", bulk("Lists."))])),
                            (
                                "client|kill",
                                map(vec![(
                                    "arguments",
                                    RespValue::Array(vec![arg(vec![
                                        ("name", bulk("mode")),
                                        ("type", bulk("oneof")),
                                        (
                                            "arguments",
                                            RespValue::Array(vec![
                                                arg(vec![
                                                    ("name", bulk("yes")),
                                                    ("type", bulk("pure-token")),
                                                    ("token", bulk("YES")),
                                                ]),
                                                arg(vec![
                                                    ("name", bulk("no")),
                                                    ("type", bulk("pure-token")),
                                                    ("token", bulk("NO")),
                                                ]),
                                            ]),
                                        ),
                                    ])]),
                                )]),
                            ),
                        ]),
                    ),
                ]),
            ),
        ]);
        let docs = CommandDocs::from_reply(&reply);
        assert_eq!(docs.names(), ["CLIENT", "XREAD"]);
        let xread = docs.get("XREAD").unwrap();
        assert_eq!(xread.summary, "Returns messages from streams.");
        assert_eq!(
            xread.arguments,
            "[COUNT count] STREAMS key [key ...] id [id ...]"
        );
        assert_eq!(docs.get("client").unwrap().subcommands, ["KILL", "LIST"]);
        assert_eq!(docs.get("CLIENT|KILL").unwrap().arguments, "YES | NO");
        assert_eq!(docs.get("client|list").unwrap().summary, "Lists.");
        assert!(CommandDocs::from_reply(&RespValue::Nil).is_empty());
    }
}
