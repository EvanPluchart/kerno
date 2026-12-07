//! What the administration tab reads of a Redis or Valkey server (K90,
//! part R5, D-175), as the lists of `admin::tab` take them: `INFO
//! everything` by section with the figures read first on top, `CLIENT LIST`
//! with Kerno's own connections marked, the slow log (`SLOWLOG GET`, or
//! Valkey's `COMMANDLOG GET`) with every password masked, `CONFIG GET *`
//! with the secret parameters masked, and the databases of `INFO keyspace`.
//! Each read is one of the door's fixed reads ([`super::allowed_admin`]);
//! the one write, `CLIENT KILL ID`, is the tab's, through [`super::ask`].
//! Nothing here is shown, kept or copied unmasked: a secret is masked as it
//! is parsed, before any list holds it.

use std::borrow::Cow;
use std::future::Future;

use kerno_core::keyvalue::{AdminRead, MASK, RespValue, cli_quote, mask_secrets, names_a_secret};
use kerno_core::result::Column;
use kerno_core::{Error, Result, TypeKind};

use super::{LOG_COUNT, Reader};
use crate::admin::tab::{Pane, duration_text};

/// The name Kerno's connections give themselves (`CLIENT SETNAME`, the
/// driver's): rows so named are marked as Kerno's, whichever Kerno opened
/// them (another window or instance names its own the same).
pub const KERNO_NAME: &str = "kerno";

/// Which log the slow log view reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Log {
    /// `SLOWLOG GET 128` (Redis, and Valkey before 8.1).
    Slowlog,
    /// Valkey's `COMMANDLOG GET 128 <kind>`, one of
    /// [`super::COMMANDLOG_KINDS`].
    Commandlog(&'static str),
}

impl Log {
    /// What its third column holds: a duration, or a size.
    fn measures_time(self) -> bool {
        matches!(self, Log::Slowlog | Log::Commandlog("slow"))
    }

    /// What the menu calls it.
    pub fn label(self) -> &'static str {
        match self {
            Log::Slowlog | Log::Commandlog("slow") => "Slow commands",
            Log::Commandlog("large-request") => "Large requests",
            Log::Commandlog(_) => "Large replies",
        }
    }
}

/// One list, as the administration's grid takes it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Option<String>>>,
}

impl Table {
    fn new(columns: &[(&str, TypeKind)]) -> Self {
        Self {
            columns: (columns.iter())
                .map(|(name, kind)| Column::new(*name, "", *kind))
                .collect(),
            rows: Vec::new(),
        }
    }
}

/// What one read gives the tab: its list, and for the Server view the
/// figures shown on top.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Read {
    pub table: Table,
    pub summary: Option<Vec<(&'static str, String)>>,
}

/// The text of a reply: `INFO` and `CLIENT LIST` are verbatim texts in
/// RESP3, bulk strings in RESP2 (bytes that are not UTF-8 shown replaced).
fn text(reply: &RespValue) -> Option<Cow<'_, str>> {
    match reply {
        RespValue::Bulk(bytes) => Some(String::from_utf8_lossy(bytes)),
        other => other.text().map(Cow::Borrowed),
    }
}

/// The bytes of a string-like reply.
fn bytes(reply: &RespValue) -> Vec<u8> {
    match reply {
        RespValue::Bulk(bytes) => bytes.clone(),
        RespValue::Int(number) => number.to_string().into_bytes(),
        other => other.text().unwrap_or_default().as_bytes().to_vec(),
    }
}

fn number(reply: Option<&RespValue>) -> Option<i64> {
    match reply? {
        RespValue::Int(number) => Some(*number),
        other => text(other)?.trim().parse().ok(),
    }
}

fn unexpected(what: &str, reply: &RespValue) -> Error {
    // Its shape, never its bytes: a hostile server's reply may be megabytes
    // (D-181).
    Error::Protocol(format!("{what} answered {}", reply.shape()))
}

/// Reads the list of `pane` (one of the Redis panes), on the database the
/// tab's session opened on.
pub fn read(reader: &Reader, pane: Pane, log: Log) -> impl Future<Output = Result<Read>> + 'static {
    let reader = reader.clone();
    async move {
        let db = reader.database();
        let admin = |read: AdminRead| reader.admin(db, read);
        let table = match pane {
            Pane::RedisServer => {
                let reply = admin(AdminRead::Info(Some("everything".into()))).await?;
                let lines = info_lines(&text(&reply).ok_or_else(|| unexpected("INFO", &reply))?);
                return Ok(Read {
                    summary: Some(summary(&lines, &reader.server())),
                    table: info_table(lines),
                });
            }
            Pane::RedisClients => {
                let own = reader
                    .run(db, vec![b"CLIENT".to_vec(), b"ID".to_vec()])
                    .await?;
                let reply = admin(AdminRead::ClientList).await?;
                let list = text(&reply).ok_or_else(|| unexpected("CLIENT LIST", &reply))?;
                clients(&list, number(Some(&own)))
            }
            Pane::RedisSlowLog => {
                let reply = match log {
                    Log::Slowlog => admin(AdminRead::SlowlogGet(LOG_COUNT)).await?,
                    Log::Commandlog(kind) => {
                        admin(AdminRead::CommandlogGet(LOG_COUNT, kind.into())).await?
                    }
                };
                slow_log(&reply, log)?
            }
            Pane::RedisConfig => configuration(&admin(AdminRead::ConfigGet("*".into())).await?)?,
            Pane::RedisDatabases => {
                let reply = admin(AdminRead::Info(Some("keyspace".into()))).await?;
                databases(&text(&reply).ok_or_else(|| unexpected("INFO keyspace", &reply))?)
            }
            other => return Err(Error::Unsupported(format!("{other:?} of a Redis server"))),
        };
        Ok(Read {
            table,
            summary: None,
        })
    }
}

// Server ---------------------------------------------------------------------------

/// `INFO`'s text as (section, field, value), in the server's order: a
/// section's `# Name` heads its lines, a line is `field:value` (a line
/// without `:` is kept whole as a field). A list, not a map: Redis 8 has a
/// `module:` line per module.
pub fn info_lines(text: &str) -> Vec<(String, String, String)> {
    let mut section = String::new();
    let mut lines = Vec::new();
    for line in text.lines().map(|line| line.trim_end_matches('\r')) {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('#') {
            section = name.trim().to_string();
            continue;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        lines.push((section.clone(), field.to_string(), value.to_string()));
    }
    lines
}

fn info_table(lines: Vec<(String, String, String)>) -> Table {
    let mut table = Table::new(&[
        ("section", TypeKind::Text),
        ("field", TypeKind::Text),
        ("value", TypeKind::Text),
    ]);
    // A module's configuration comes through `INFO` too (Redis 8's
    // `search_runtime_configurations`): a field whose name says pass or auth
    // is masked as the configuration's are (the one list; its counters,
    // `cmdstat_auth`, `errorstat_WRONGPASS`, are masked with it).
    table.rows = (lines.into_iter())
        .map(|(section, field, value)| {
            let value = match names_a_secret(field.as_bytes()) && !value.is_empty() {
                true => MASK.to_string(),
                false => value,
            };
            vec![Some(section), Some(field), Some(value)]
        })
        .collect();
    table
}

/// A Unix time in seconds as `2026-12-01 10:20:30 UTC`.
fn utc(seconds: i64) -> String {
    kerno_core::format::unix_time_hint(&seconds.to_string())
        .and_then(|hint| Some(hint.split_once(" \u{2192} ")?.1.to_string()))
        .unwrap_or_else(|| seconds.to_string())
}

/// The figures a person reads first, from `INFO`'s fields: the server and
/// its mode, how long it has run, its clients, its memory with the limit
/// and the eviction policy, its operations and hit rate, its role and
/// replicas, its last save. A field the server does not give is left out.
pub fn summary(lines: &[(String, String, String)], server: &str) -> Vec<(&'static str, String)> {
    let field = |name: &str| {
        (lines.iter())
            .find(|(_, field, _)| field == name)
            .map(|(_, _, value)| value.as_str())
    };
    let int = |name: &str| field(name).and_then(|value| value.trim().parse::<i64>().ok());
    let size = |name: &str| int(name).map(|bytes| kerno_core::format::byte_size(bytes as u64));
    let mut out = Vec::new();
    // Valkey says `server_mode`, Redis `redis_mode`.
    let mode = field("server_mode").or_else(|| field("redis_mode"));
    out.push((
        "Server",
        match mode {
            Some(mode) => format!("{server}, {mode}"),
            None => server.to_string(),
        },
    ));
    if let Some(uptime) = int("uptime_in_seconds") {
        out.push(("Up for", duration_text(uptime.max(0) as u64 * 1_000_000)));
    }
    if let Some(clients) = int("connected_clients") {
        let blocked = int("blocked_clients").filter(|blocked| *blocked > 0);
        out.push((
            "Clients",
            match blocked {
                Some(blocked) => format!("{clients} connected, {blocked} blocked"),
                None => format!("{clients} connected"),
            },
        ));
    }
    if let Some(used) = size("used_memory") {
        out.push((
            "Memory used",
            match size("used_memory_peak") {
                Some(peak) => format!("{used} (peak {peak})"),
                None => used,
            },
        ));
    }
    let limit = match int("maxmemory") {
        Some(0) => Some("no limit".to_string()),
        Some(_) => size("maxmemory"),
        None => None,
    };
    let policy = field("maxmemory_policy");
    if limit.is_some() || policy.is_some() {
        out.push((
            "Memory limit",
            match (limit, policy) {
                (Some(limit), Some(policy)) => format!("{limit}, eviction policy {policy}"),
                (Some(limit), None) => limit,
                (None, Some(policy)) => format!("eviction policy {policy}"),
                (None, None) => String::new(),
            },
        ));
    }
    if let Some(ops) = int("instantaneous_ops_per_sec") {
        out.push(("Operations", format!("{ops} per second")));
    }
    if let (Some(hits), Some(misses)) = (int("keyspace_hits"), int("keyspace_misses")) {
        out.push((
            "Hit rate",
            match hits + misses {
                0 => "no key read yet".to_string(),
                // Cut, not rounded: 100.0 % only when nothing was missed.
                all => format!(
                    "{:.1} % ({hits} hits, {misses} misses)",
                    (hits as f64 * 1000.0 / all as f64).floor() / 10.0
                ),
            },
        ));
    }
    if let Some(role) = field("role") {
        let replicas = int("connected_slaves").unwrap_or(0);
        let words = match role {
            "master" => match replicas {
                1 => "primary, 1 replica".to_string(),
                n => format!("primary, {n} replicas"),
            },
            "slave" => {
                let primary = match (field("master_host"), field("master_port")) {
                    (Some(host), Some(port)) => format!(" of {host}:{port}"),
                    _ => String::new(),
                };
                let link = field("master_link_status")
                    .map(|status| format!(", link {status}"))
                    .unwrap_or_default();
                format!("replica{primary}{link}")
            }
            other => other.to_string(),
        };
        out.push(("Role", words));
    }
    // `rdb_last_save_time` is the start's time when nothing was saved.
    let saved = match (int("rdb_saves"), int("rdb_last_save_time")) {
        (Some(0), _) => Some("none since the server started".to_string()),
        (_, Some(time)) => Some(match field("rdb_last_bgsave_status") {
            Some("ok") => format!("{}, succeeded", utc(time)),
            Some(status) => format!("{}, the last background save: {status}", utc(time)),
            None => utc(time),
        }),
        _ => None,
    };
    if let Some(saved) = saved {
        let aof = match int("aof_enabled") {
            Some(1) => "; append-only file on",
            _ => "",
        };
        out.push(("Last save", format!("{saved}{aof}")));
    }
    out
}

// Clients --------------------------------------------------------------------------

/// The words of `CLIENT LIST`'s flags, from the servers' documentation; a
/// letter Kerno does not know is shown as it is.
fn flag_word(letter: char) -> Cow<'static, str> {
    Cow::Borrowed(match letter {
        'A' => "closing as soon as possible",
        'b' => "blocked",
        'c' => "closing after its reply",
        'd' => "watched key changed",
        'e' => "never evicted",
        'i' => "waiting for disk",
        'M' => "primary",
        'O' => "monitor",
        'P' => "subscriber",
        'r' => "read-only (cluster)",
        'S' => "replica",
        'u' => "unblocked",
        'U' => "Unix socket",
        'x' => "in MULTI",
        't' => "tracking",
        'R' => "tracking target gone",
        'B' => "broadcast tracking",
        'T' => "no-touch",
        'N' => return Cow::Borrowed(""),
        other => return Cow::Owned(other.to_string()),
    })
}

/// `CLIENT LIST`'s flags in words: `Nb` is "blocked".
pub fn flags_text(flags: &str) -> String {
    (flags.chars().map(flag_word))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// `CLIENT LIST`'s text as a list, `own` (this tab's connection, by
/// `CLIENT ID`) marked as the tab's and connections named [`KERNO_NAME`] as
/// Kerno's. A line is `field=value` pairs separated by spaces.
pub fn clients(text: &str, own: Option<i64>) -> Table {
    let mut table = Table::new(&[
        ("id", TypeKind::Integer),
        ("address", TypeKind::Text),
        ("name", TypeKind::Text),
        ("user", TypeKind::Text),
        ("database", TypeKind::Integer),
        ("age_seconds", TypeKind::Integer),
        ("idle_seconds", TypeKind::Integer),
        ("flags", TypeKind::Text),
        ("command", TypeKind::Text),
        ("memory_bytes", TypeKind::Integer),
        ("opened_by", TypeKind::Text),
        ("this_session", TypeKind::Boolean),
    ]);
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let fields: Vec<(&str, &str)> = (line.split(' '))
            .filter_map(|pair| pair.split_once('='))
            .collect();
        let get = |name: &str| {
            (fields.iter())
                .find(|(field, _)| *field == name)
                .map(|(_, value)| value.to_string())
        };
        let id = get("id");
        let this = own.is_some() && id.as_deref() == own.map(|own| own.to_string()).as_deref();
        let name = get("name").filter(|name| !name.is_empty());
        let opened_by = match (this, name.as_deref()) {
            (true, _) => Some("this tab".to_string()),
            (false, Some(KERNO_NAME)) => Some("Kerno".to_string()),
            _ => None,
        };
        table.rows.push(vec![
            id,
            get("addr"),
            name,
            get("user"),
            get("db"),
            get("age"),
            get("idle"),
            get("flags").map(|flags| flags_text(&flags)),
            get("cmd").map(|cmd| cmd.replace('|', " ").to_ascii_uppercase()),
            get("tot-mem"),
            opened_by,
            Some(if this { "t" } else { "f" }.to_string()),
        ]);
    }
    table
}

// Slow log -------------------------------------------------------------------------

/// An argument the server cut: `"…... (52 more bytes)"` is its first bytes
/// and how many it left out; `... (4 more arguments)` stands for the
/// arguments past the 32 it keeps.
fn cut(arg: &[u8]) -> Option<(&[u8], &[u8])> {
    let at = arg.windows(5).rposition(|window| window == b"... (")?;
    let tail = &arg[at + 5..];
    let digits = tail.iter().take_while(|byte| byte.is_ascii_digit()).count();
    let rest = &tail[digits..];
    (digits > 0 && (rest == b" more bytes)" || rest == b" more arguments)"))
        .then_some((&arg[..at], &arg[at + 4..]))
}

/// A logged command as `redis-cli` reads it, its passwords masked first
/// (the console's `mask_secrets`: a slow `AUTH`, `CONFIG SET requirepass`,
/// `HELLO … AUTH` or `ACL SETUSER >pw` is logged with its argument by a
/// server that does not redact it); an argument the server cut shows what
/// it kept, then what it left out.
pub fn logged_command(args: &[Vec<u8>]) -> String {
    let masked = mask_secrets(args).unwrap_or_else(|| args.to_vec());
    (masked.iter())
        .map(|arg| match cut(arg) {
            Some(([], left)) => format!("\u{2026}{}", String::from_utf8_lossy(left)),
            Some((kept, left)) => {
                format!(
                    "{}\u{2026}{}",
                    cli_quote(kept),
                    String::from_utf8_lossy(left)
                )
            }
            None => cli_quote(arg),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `SLOWLOG GET`'s or `COMMANDLOG GET`'s entries: id, time, duration (or
/// size), arguments, then the client's address and name (Redis 4 and
/// later, Valkey), then the original argument count and the CPU time
/// (Redis 8.10 and later): fields read by position, at least four.
pub fn slow_log(reply: &RespValue, log: Log) -> Result<Table> {
    let entries = reply.items().ok_or_else(|| unexpected("the log", reply))?;
    let measure = match log.measures_time() {
        true => "duration_us",
        false => "size_bytes",
    };
    let extra = (entries.iter()).any(|entry| entry.items().is_some_and(|fields| fields.len() > 6));
    let mut columns = vec![
        ("id", TypeKind::Integer),
        ("time", TypeKind::Text),
        (measure, TypeKind::Integer),
        ("command", TypeKind::Text),
        ("client", TypeKind::Text),
        ("client_name", TypeKind::Text),
    ];
    if extra {
        columns.extend([
            ("arguments", TypeKind::Integer),
            ("cpu_us", TypeKind::Integer),
        ]);
    }
    let mut table = Table::new(&columns);
    for entry in entries {
        let fields = match entry.items() {
            Some(fields) if fields.len() >= 4 => fields,
            _ => return Err(unexpected("an entry of the log", entry)),
        };
        let args: Vec<Vec<u8>> = (fields[3].items())
            .ok_or_else(|| unexpected("an entry's arguments", &fields[3]))?
            .iter()
            .map(bytes)
            .collect();
        let string = |at: usize| {
            fields
                .get(at)
                .and_then(text)
                .map(Cow::into_owned)
                .filter(|text| !text.is_empty())
        };
        let mut row = vec![
            number(fields.first()).map(|id| id.to_string()),
            number(fields.get(1)).map(utc),
            number(fields.get(2)).map(|value| value.to_string()),
            Some(logged_command(&args)),
            string(4),
            string(5),
        ];
        if extra {
            row.push(number(fields.get(6)).map(|count| count.to_string()));
            row.push(number(fields.get(7)).map(|cpu| cpu.to_string()));
        }
        table.rows.push(row);
    }
    Ok(table)
}

// Configuration --------------------------------------------------------------------

/// `CONFIG GET *` (a map in RESP3, a flat list of pairs in RESP2) as a
/// list sorted by name, the value of every parameter whose name says it
/// holds a password masked (`names_a_secret`, the console's list): an empty
/// one stays empty, since it hides nothing.
pub fn configuration(reply: &RespValue) -> Result<Table> {
    let pairs: Vec<(&RespValue, &RespValue)> = match reply {
        RespValue::Map(pairs) => pairs.iter().map(|(name, value)| (name, value)).collect(),
        RespValue::Array(flat) if flat.len() % 2 == 0 => {
            flat.chunks(2).map(|pair| (&pair[0], &pair[1])).collect()
        }
        other => return Err(unexpected("CONFIG GET", other)),
    };
    let mut rows: Vec<Vec<Option<String>>> = (pairs.into_iter())
        .map(|(name, value)| {
            let name = bytes(name);
            let value = bytes(value);
            let shown = match names_a_secret(&name) && !value.is_empty() {
                true => MASK.to_string(),
                false => String::from_utf8_lossy(&value).into_owned(),
            };
            vec![
                Some(String::from_utf8_lossy(&name).into_owned()),
                Some(shown),
            ]
        })
        .collect();
    rows.sort();
    let mut table = Table::new(&[("parameter", TypeKind::Text), ("value", TypeKind::Text)]);
    table.rows = rows;
    Ok(table)
}

// Databases ------------------------------------------------------------------------

/// `INFO keyspace`'s databases: keys, keys with an expiry, their average
/// time to live (`keys=`, `expires=`, `avg_ttl=` only: the rest differs
/// between the servers).
pub fn databases(text: &str) -> Table {
    let mut table = Table::new(&[
        ("database", TypeKind::Integer),
        ("keys", TypeKind::Integer),
        ("expires", TypeKind::Integer),
        ("average TTL_ms", TypeKind::Integer),
    ]);
    for (_, field, value) in info_lines(text) {
        let Some(db) = field
            .strip_prefix("db")
            .filter(|db| db.parse::<u32>().is_ok())
        else {
            continue;
        };
        let get = |name: &str| {
            (value.split(','))
                .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
                .map(str::to_string)
        };
        table.rows.push(vec![
            Some(db.to_string()),
            get("keys"),
            get("expires"),
            get("avg_ttl"),
        ]);
    }
    table
}

// Refusals -------------------------------------------------------------------------

/// What gives a user `pane`'s list: the permission named in the refusal.
fn permission(pane: Pane, log: Log) -> &'static str {
    match (pane, log) {
        (Pane::RedisClients, _) => "+client|list",
        (Pane::RedisSlowLog, Log::Commandlog(_)) => "+commandlog|get",
        (Pane::RedisSlowLog, _) => "+slowlog|get",
        (Pane::RedisConfig, _) => "+config|get",
        _ => "+info",
    }
}

/// The words for a list the server's user may not read (`NOPERM`): what
/// the server refused, and what permission gives it. `None` for any other
/// error.
pub fn refusal(pane: Pane, log: Log, error: &Error) -> Option<String> {
    let Error::Db(db) = error else {
        return None;
    };
    if db.code.as_deref() != Some("NOPERM") {
        return None;
    }
    let permission = permission(pane, log);
    let admin = match permission {
        "+info" => "",
        _ => ", part of @admin",
    };
    Some(format!(
        "{} A user with {permission}{admin} sees this list: grant it to this user (ACL \
         SETUSER <user> {permission}), or connect as a user who has it.",
        db.message
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bulk(text: &str) -> RespValue {
        RespValue::Bulk(text.as_bytes().to_vec())
    }

    fn args(words: &[&str]) -> Vec<Vec<u8>> {
        words.iter().map(|w| w.as_bytes().to_vec()).collect()
    }

    const INFO: &str = "# Server\r\nredis_version:7.2.4\r\nserver_name:valkey\r\n\
        valkey_version:9.2.1\r\nserver_mode:standalone\r\nuptime_in_seconds:19856\r\n\r\n\
        # Clients\r\nconnected_clients:3\r\nblocked_clients:1\r\n\r\n# Memory\r\n\
        used_memory:94237440\r\nused_memory_peak:112261872\r\nmaxmemory:0\r\n\
        maxmemory_policy:noeviction\r\n\r\n# Persistence\r\nrdb_last_save_time:1796118162\r\n\
        rdb_last_bgsave_status:ok\r\nrdb_saves:0\r\naof_enabled:0\r\n\r\n# Stats\r\n\
        instantaneous_ops_per_sec:7\r\nkeyspace_hits:3\r\nkeyspace_misses:1\r\n\r\n\
        # Replication\r\nrole:master\r\nconnected_slaves:0\r\n\r\n# Modules\r\n\
        module:name=bf,ver=81200\r\nmodule:name=search,ver=81201\r\n\r\n# Brand new\r\n\
        a_field_kerno_does_not_know:42\r\nno colon here\r\n";

    /// `INFO`'s lines by section, an unknown field kept as it is, both
    /// `module:` lines kept; the figures on top read from them. Seen
    /// failing with a map of fields (one module line left).
    #[test]
    fn info_is_read_by_section_and_summed_up() {
        let lines = info_lines(INFO);
        let modules: Vec<_> = (lines.iter())
            .filter(|(section, field, _)| section == "Modules" && field == "module")
            .collect();
        assert_eq!(modules.len(), 2);
        assert!(lines.contains(&(
            "Brand new".into(),
            "a_field_kerno_does_not_know".into(),
            "42".into()
        )));
        assert!(lines.contains(&("Brand new".into(), "no colon here".into(), String::new())));
        let summary = summary(&lines, "Valkey 9.2.1");
        let said = |label: &str| {
            (summary.iter())
                .find(|(name, _)| *name == label)
                .map(|(_, value)| value.clone())
                .unwrap_or_else(|| panic!("{label}: {summary:?}"))
        };
        assert_eq!(said("Server"), "Valkey 9.2.1, standalone");
        assert_eq!(said("Up for"), "5 h 30 m");
        assert_eq!(said("Clients"), "3 connected, 1 blocked");
        assert_eq!(said("Memory used"), "90 MB (peak 107 MB)");
        assert_eq!(said("Memory limit"), "no limit, eviction policy noeviction");
        assert_eq!(said("Operations"), "7 per second");
        assert_eq!(said("Hit rate"), "75.0 % (3 hits, 1 misses)");
        assert_eq!(said("Role"), "primary, 0 replicas");
        assert_eq!(said("Last save"), "none since the server started");
        // Redis says `redis_mode`; a save that happened has its time.
        let redis = INFO
            .replace("server_mode", "redis_mode")
            .replace("rdb_saves:0", "rdb_saves:2")
            .replace("maxmemory:0", "maxmemory:1073741824")
            .replace("keyspace_hits:3", "keyspace_hits:0")
            .replace("keyspace_misses:1", "keyspace_misses:0");
        let figures = super::summary(&info_lines(&redis), "Redis 8.12.0");
        assert!(figures.contains(&("Server", "Redis 8.12.0, standalone".into())));
        assert!(figures.contains(&("Memory limit", "1.0 GB, eviction policy noeviction".into())));
        assert!(figures.contains(&("Hit rate", "no key read yet".into())));
        // A rate a hair under 100 % is not shown as 100 % (seen in the
        // captures: 804 misses read "100.0 %").
        let near = INFO
            .replace("keyspace_hits:3", "keyspace_hits:7130652")
            .replace("keyspace_misses:1", "keyspace_misses:804");
        let near = super::summary(&info_lines(&near), "Valkey 9.2.1");
        assert!(
            near.contains(&("Hit rate", "99.9 % (7130652 hits, 804 misses)".into())),
            "{near:?}"
        );
        assert!(
            figures.contains(&("Last save", "2026-12-01 09:42:42 UTC, succeeded".into())),
            "{figures:?}"
        );
    }

    /// A module's setting that `INFO` carries is masked in the Server list
    /// when its name says pass or auth, as the configuration's are; the
    /// figures on top keep theirs. Seen failing with the mask left out.
    #[test]
    fn info_never_shows_a_secret() {
        let text = "# search_runtime_configurations\r\nsearch_oss_global_password:hunter2\r\n\
                    search_timeout:500\r\n# Stats\r\nacl_access_denied_auth:12\r\n";
        let table = info_table(info_lines(text));
        assert!(!format!("{table:?}").contains("hunter2"), "{table:?}");
        let value = |field: &str| {
            (table.rows.iter())
                .find(|row| row[1].as_deref() == Some(field))
                .and_then(|row| row[2].clone())
        };
        assert_eq!(value("search_oss_global_password").as_deref(), Some(MASK));
        assert_eq!(value("acl_access_denied_auth").as_deref(), Some(MASK));
        assert_eq!(value("search_timeout").as_deref(), Some("500"));
    }

    /// `CLIENT LIST` as a list: flags in words (an unknown letter kept),
    /// the command in words, this tab's connection and Kerno's marked.
    #[test]
    fn clients_are_listed_with_kerno_s_own_marked() {
        let list = "id=7 addr=127.0.0.1:5000 laddr=127.0.0.1:6379 fd=8 name=kerno age=12 \
                    idle=0 flags=N db=0 cmd=client|list user=kerno tot-mem=17050\n\
                    id=9 addr=10.0.0.2:41000 laddr=x fd=9 name= age=3600 idle=59 flags=bxZ \
                    db=3 cmd=blpop user=app tot-mem=2048\n\
                    id=11 addr=10.0.0.3:41000 laddr=x fd=10 name=kerno age=1 idle=1 flags=N \
                    db=0 cmd=scan user=kerno tot-mem=1\n";
        let table = clients(list, Some(7));
        let column = |name: &str| {
            (table.columns.iter())
                .position(|column| column.name == name)
                .unwrap()
        };
        let cell = |row: usize, name: &str| table.rows[row][column(name)].clone();
        assert_eq!(table.rows.len(), 3);
        assert_eq!(cell(0, "opened_by").as_deref(), Some("this tab"));
        assert_eq!(cell(0, "this_session").as_deref(), Some("t"));
        assert_eq!(cell(0, "command").as_deref(), Some("CLIENT LIST"));
        assert_eq!(cell(0, "flags").as_deref(), Some(""));
        assert_eq!(cell(1, "opened_by"), None);
        assert_eq!(cell(1, "name"), None);
        assert_eq!(cell(1, "flags").as_deref(), Some("blocked, in MULTI, Z"));
        assert_eq!(cell(1, "database").as_deref(), Some("3"));
        assert_eq!(cell(1, "memory_bytes").as_deref(), Some("2048"));
        assert_eq!(cell(2, "opened_by").as_deref(), Some("Kerno"));
        assert_eq!(cell(2, "this_session").as_deref(), Some("f"));
        // No id of its own read: nothing is this tab's.
        let table = clients(list, None);
        assert!(
            table
                .rows
                .iter()
                .all(|row| row[column("this_session")].as_deref() == Some("f"))
        );
    }

    fn entry(fields: Vec<RespValue>) -> RespValue {
        RespValue::Array(fields)
    }

    fn logged(words: &[&str]) -> RespValue {
        RespValue::Array(words.iter().map(|w| bulk(w)).collect())
    }

    /// The slow log by position: Valkey's 6 fields and Redis 8.10's 8; the
    /// command as redis-cli reads it, cut arguments shown cut, every
    /// password masked. Seen failing with `mask_secrets` left out (the
    /// password shown) and with the cut read as an argument (`"tonu...
    /// (52 more bytes)"` quoted whole).
    #[test]
    fn the_slow_log_shows_commands_cut_and_masked() {
        let reply = RespValue::Array(vec![
            entry(vec![
                RespValue::Int(5),
                RespValue::Int(1796137722),
                RespValue::Int(138633),
                logged(&["AUTH", "kerno", "hunter2-secret"]),
                bulk("127.0.0.1:1"),
                bulk("kerno"),
                RespValue::Int(3),
                RespValue::Int(1200),
            ]),
            entry(vec![
                RespValue::Int(4),
                RespValue::Int(1796137700),
                RespValue::Int(20000),
                logged(&["CONFIG", "SET", "requirepass", "hunter2-secret"]),
                bulk("127.0.0.1:2"),
                bulk(""),
            ]),
            entry(vec![
                RespValue::Int(3),
                RespValue::Int(1796137600),
                RespValue::Int(30000),
                logged(&[
                    "EVAL",
                    "while true do... (52 more bytes)",
                    "0",
                    "AUTH",
                    "hunter2",
                ]),
                bulk("127.0.0.1:3"),
                bulk("app"),
            ]),
        ]);
        let table = slow_log(&reply, Log::Slowlog).unwrap();
        let names: Vec<&str> = table.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "id",
                "time",
                "duration_us",
                "command",
                "client",
                "client_name",
                "arguments",
                "cpu_us"
            ]
        );
        let commands: Vec<String> = (table.rows.iter())
            .map(|row| row[3].clone().unwrap())
            .collect();
        assert_eq!(
            commands,
            [
                "AUTH \"***\" \"***\"",
                "CONFIG SET requirepass \"***\"",
                "EVAL \"while true do\"\u{2026}(52 more bytes) 0 AUTH \"***\""
            ]
        );
        assert!(!format!("{table:?}").contains("hunter2"));
        assert_eq!(table.rows[0][1].as_deref(), Some("2026-12-01 15:08:42 UTC"));
        assert_eq!(table.rows[0][6].as_deref(), Some("3"));
        assert_eq!(table.rows[1][5], None, "an empty name");
        assert_eq!(table.rows[1][6], None, "a 6-field entry has no count");
        // Every other place a password goes.
        for (line, shown) in [
            (
                &["HELLO", "3", "AUTH", "u", "pw"][..],
                "HELLO 3 AUTH \"***\" \"***\"",
            ),
            (
                &["ACL", "SETUSER", "bob", "on", ">pw"],
                "ACL SETUSER bob on \">***\"",
            ),
            (
                &[
                    "MIGRATE", "h", "1", "", "0", "5", "AUTH2", "u", "pw", "KEYS", "k",
                ],
                // D-180: the keys after KEYS are keys, no longer masked.
                "MIGRATE h 1 \"\" 0 5 AUTH2 \"***\" \"***\" KEYS k",
            ),
            (
                &["CONFIG", "SET", "masterauth", "pw... (9 more bytes)"],
                "CONFIG SET masterauth \"***\"",
            ),
            (
                &["GET", "k", "... (4 more arguments)"],
                "GET k \u{2026}(4 more arguments)",
            ),
        ] {
            assert_eq!(logged_command(&args(line)), shown, "{line:?}");
        }
        // Valkey's large-request log measures bytes.
        let large = slow_log(&RespValue::Array(vec![]), Log::Commandlog("large-request")).unwrap();
        assert_eq!(large.columns[2].name, "size_bytes");
        assert!(slow_log(&bulk("nope"), Log::Slowlog).is_err());
    }

    /// D-181: `AUTH` inside a transaction or a script, as a slow log can show
    /// it (a fake server's replies: the real servers write `(redacted)` for
    /// `AUTH`'s arguments and refuse `AUTH` inside a script): the transaction's
    /// own `AUTH`, a script body that calls it, a function called with one,
    /// and the redacted form, each without the password. Held: nothing to
    /// fix.
    #[test]
    fn a_password_inside_a_transaction_or_a_script_is_masked_in_the_slow_log() {
        let reply = RespValue::Array(
            [
                &["MULTI"][..],
                &["AUTH", "kerno", "kerno_test_in_multi"],
                &["AUTH", "(redacted)", "(redacted)"],
                &["EXEC"],
                &[
                    "EVAL",
                    "return redis.call('AUTH', 'kerno', 'kerno_test_in_eval')",
                    "0",
                ],
                &["EVAL_RO", "redis.call('auth','kerno_test_in_eval_ro')", "0"],
                &[
                    "SCRIPT",
                    "LOAD",
                    "return redis.pcall('AUTH','kerno_test_in_load')",
                ],
                &["FCALL", "login", "0", "AUTH", "kerno_test_in_fcall"],
                &["EVALSHA", "0123", "0", "AUTH", "kerno_test_in_evalsha"],
            ]
            .iter()
            .enumerate()
            .map(|(at, words)| {
                entry(vec![
                    RespValue::Int(at as i64),
                    RespValue::Int(1796137722),
                    RespValue::Int(20000),
                    logged(words),
                    bulk("127.0.0.1:1"),
                    bulk(""),
                ])
            })
            .collect(),
        );
        let table = slow_log(&reply, Log::Slowlog).unwrap();
        let shown = format!("{table:?}");
        assert!(!shown.contains("kerno_test_in"), "{shown}");
        assert_eq!(table.rows.len(), 9);
    }

    /// `CONFIG GET *`, map or flat: sorted, every secret parameter masked
    /// (the console's list, fail closed), an empty one left empty. The real
    /// servers only set `requirepass` (the UI test); the others are here.
    /// Seen failing with the mask left out.
    #[test]
    fn the_configuration_never_holds_a_secret() {
        let secret = "hunter2-secret";
        let names = [
            "requirepass",
            "masterauth",
            "primaryauth",
            "tls-key-file-pass",
            "tls-client-key-file-pass",
            "a-future-module-password",
            "Some-AUTH-thing",
        ];
        let mut pairs: Vec<(RespValue, RespValue)> = names
            .iter()
            .map(|name| (bulk(name), bulk(secret)))
            .collect();
        pairs.push((bulk("maxmemory"), bulk("0")));
        pairs.push((bulk("masteruser"), bulk("replicator")));
        pairs.push((bulk("primaryauth-empty-pass"), bulk("")));
        let flat = RespValue::Array(
            (pairs.iter())
                .flat_map(|(name, value)| [name.clone(), value.clone()])
                .collect(),
        );
        for reply in [RespValue::Map(pairs), flat] {
            let table = configuration(&reply).unwrap();
            assert!(!format!("{table:?}").contains(secret), "{table:?}");
            let value = |name: &str| {
                (table.rows.iter())
                    .find(|row| row[0].as_deref() == Some(name))
                    .and_then(|row| row[1].clone())
            };
            for name in names {
                assert_eq!(value(name).as_deref(), Some(MASK), "{name}");
            }
            assert_eq!(value("masteruser").as_deref(), Some("replicator"));
            assert_eq!(value("primaryauth-empty-pass").as_deref(), Some(""));
            assert_eq!(
                table.rows[0][0].as_deref(),
                Some("Some-AUTH-thing"),
                "sorted"
            );
        }
        assert!(configuration(&RespValue::Array(vec![bulk("odd")])).is_err());
    }

    /// `INFO keyspace`'s three figures per database, both servers' lines.
    #[test]
    fn databases_come_from_the_keyspace() {
        let table = databases(
            "# Keyspace\r\ndb0:keys=100029,expires=20002,avg_ttl=66668788,\
             keys_with_volatile_items=1\r\ndb2:keys=1001,expires=0,avg_ttl=0,subexpiry=0\r\n",
        );
        assert_eq!(
            table.rows,
            [
                ["0", "100029", "20002", "66668788"]
                    .map(|t| Some(t.to_string()))
                    .to_vec(),
                ["2", "1001", "0", "0"]
                    .map(|t| Some(t.to_string()))
                    .to_vec(),
            ]
        );
    }

    /// `NOPERM` says what was refused and what permission gives it, per
    /// view; `INFO` names `+info`. Any other error is not a refusal.
    #[test]
    fn a_refused_list_names_the_permission_that_gives_it() {
        let noperm = Error::Db(Box::new(kerno_core::DbError {
            message: "The server's user “ro” may not run CLIENT LIST on this server.".into(),
            code: Some("NOPERM".into()),
            ..kerno_core::DbError::default()
        }));
        let said = refusal(Pane::RedisClients, Log::Slowlog, &noperm).unwrap();
        assert!(
            said.starts_with("The server's user “ro” may not run CLIENT LIST"),
            "{said}"
        );
        assert!(said.contains("+client|list, part of @admin"), "{said}");
        for (pane, log, permission) in [
            (Pane::RedisSlowLog, Log::Slowlog, "+slowlog|get"),
            (
                Pane::RedisSlowLog,
                Log::Commandlog("slow"),
                "+commandlog|get",
            ),
            (Pane::RedisConfig, Log::Slowlog, "+config|get"),
            (Pane::RedisServer, Log::Slowlog, "+info"),
            (Pane::RedisDatabases, Log::Slowlog, "+info"),
        ] {
            let said = refusal(pane, log, &noperm).unwrap();
            assert!(
                said.contains(&format!("ACL SETUSER <user> {permission})")),
                "{said}"
            );
        }
        assert!(
            refusal(Pane::RedisServer, Log::Slowlog, &noperm)
                .unwrap()
                .contains("+info sees")
        );
        let other = Error::Closed("gone".into());
        assert_eq!(refusal(Pane::RedisClients, Log::Slowlog, &other), None);
    }
}
