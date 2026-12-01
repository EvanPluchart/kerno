//! What a console's lines need beside the classifier (K90, part R3,
//! D-171): the passwords a line may hold, masked before it is shown, stored
//! or kept, and the server's own documentation of its commands (`COMMAND
//! DOCS`), read for completion.

use std::collections::HashMap;

use super::{RespValue, cli_line, cli_split};

/// What a masked argument becomes.
pub const MASK: &str = "***";

/// The configuration parameters whose value is a password.
const SECRET_PARAMETERS: [&str; 4] = [
    "requirepass",
    "masterauth",
    "tls-key-file-pass",
    "tls-client-key-file-pass",
];

/// `args` with every password masked (`AUTH`, `HELLO … AUTH user pw`,
/// `MIGRATE … AUTH pw` / `AUTH2 user pw`, `ACL SETUSER … >pw <pw #hash
/// !hash`, `CONFIG SET requirepass pw` and the other password parameters);
/// `None` when it holds none. Words compare without ASCII case, as the
/// server's.
pub fn mask_secrets(args: &[Vec<u8>]) -> Option<Vec<Vec<u8>>> {
    let word = |at: usize, name: &str| {
        args.get(at)
            .is_some_and(|w| w.eq_ignore_ascii_case(name.as_bytes()))
    };
    let mut masked = args.to_vec();
    let mut hide = |at: usize, keep: usize| {
        if let Some(arg) = masked.get_mut(at) {
            let mut kept = arg[..keep.min(arg.len())].to_vec();
            kept.extend_from_slice(MASK.as_bytes());
            *arg = kept;
        }
    };
    if word(0, "auth") {
        // `AUTH password` or `AUTH user password`: the last one.
        if args.len() >= 2 {
            hide(args.len() - 1, 0);
        }
    } else if word(0, "hello") {
        if let Some(at) = (1..args.len()).find(|&at| word(at, "auth")) {
            hide(at + 2, 0);
        }
    } else if word(0, "migrate") {
        // host port key db timeout, then the options until KEYS.
        for at in 6..args.len() {
            if word(at, "keys") {
                break;
            }
            if word(at, "auth") {
                hide(at + 1, 0);
            } else if word(at, "auth2") {
                hide(at + 2, 0);
            }
        }
    } else if word(0, "acl") && word(1, "setuser") {
        for (at, rule) in args.iter().enumerate().skip(3) {
            if matches!(rule.first(), Some(b'>' | b'<' | b'#' | b'!')) {
                hide(at, 1);
            }
        }
    } else if word(0, "config") && word(1, "set") {
        for at in (2..args.len()).step_by(2) {
            if SECRET_PARAMETERS.iter().any(|name| word(at, name)) {
                hide(at + 1, 0);
            }
        }
    }
    (masked != args).then_some(masked)
}

/// The commands whose line may hold a password, by their first word.
const SECRET_COMMANDS: [&str; 5] = ["auth", "hello", "migrate", "acl", "config"];

/// A console's text as it may be kept (the tab's text stored for the next
/// launch): each line that holds a password masked, and a line that cannot
/// be read but starts with a command that may hold one cut to that word.
pub fn mask_text(text: &str) -> String {
    text.split('\n')
        .map(|line| match cli_split(line) {
            Ok(args) => match mask_secrets(&args) {
                Some(masked) => cli_line(&masked),
                None => line.to_string(),
            },
            Err(_) => {
                let first = line.split_whitespace().next().unwrap_or_default();
                match SECRET_COMMANDS
                    .iter()
                    .any(|name| first.eq_ignore_ascii_case(name))
                {
                    true => format!("{first} {MASK}"),
                    false => line.to_string(),
                }
            }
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
            ("auth kerno hunter2", "auth kerno ***"),
            ("HELLO 3 AUTH kerno hunter2", "HELLO 3 AUTH kerno ***"),
            (
                "hello 3 auth kerno hunter2 setname x",
                "hello 3 auth kerno *** setname x",
            ),
            (
                "MIGRATE h 6379 k 0 5000 COPY AUTH hunter2",
                "MIGRATE h 6379 k 0 5000 COPY AUTH ***",
            ),
            (
                "MIGRATE h 6379 \"\" 0 5000 AUTH2 kerno hunter2 KEYS auth a",
                "MIGRATE h 6379 \"\" 0 5000 AUTH2 kerno *** KEYS auth a",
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
            "MIGRATE h 6379 auth 0 5000",
            "ACL SETUSER ada on",
        ] {
            assert_eq!(masked(clean), None, "{clean}");
        }
    }

    /// The text kept for the next launch: masked lines, and an unreadable
    /// line that may hold a password cut to its command.
    #[test]
    fn a_console_s_text_is_kept_without_its_passwords() {
        let text = "GET a\nAUTH kerno hunter2\nAUTH \"hunter2\nGET \"open";
        let kept = mask_text(text);
        assert!(!kept.contains("hunter2"), "{kept}");
        assert_eq!(kept, "GET a\nAUTH kerno \"***\"\nAUTH ***\nGET \"open");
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
