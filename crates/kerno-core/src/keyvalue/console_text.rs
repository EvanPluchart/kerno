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

/// `args` with every password masked; `None` when it holds none. Fail
/// closed (the review of D-171): everything after the command `AUTH`, and
/// after any later `AUTH` or `AUTH2` word (`HELLO … AUTH user pw`, `MIGRATE
/// … AUTH pw` / `AUTH2 user pw`, Valkey's `CLUSTER MIGRATESLOTS … AUTH user
/// pw`; a key or client name "auth" before it masks more, never less); the
/// rules `>pw <pw #hash !hash` of `ACL SETUSER`; the value of a parameter
/// whose name says it is a password in `CONFIG SET`, `SENTINEL SET` and
/// `SENTINEL CONFIG SET` (several pairs each). Words compare without ASCII
/// case, as the server's.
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
    let login = match word(0, "auth") {
        true => Some(0),
        false => (1..args.len()).find(|&at| word(at, "auth") || word(at, "auth2")),
    };
    if let Some(at) = login {
        for each in at + 1..args.len() {
            hide(each, 0);
        }
    }
    if word(0, "acl") && word(1, "setuser") {
        for (at, rule) in args.iter().enumerate().skip(3) {
            match rule.first() {
                Some(b'>' | b'<' | b'#' | b'!') => hide(at, 1),
                // Patterns, commands, selectors, and the rules' own words.
                Some(b'~' | b'%' | b'&' | b'+' | b'-' | b'(') => {}
                _ if ACL_WORDS
                    .iter()
                    .any(|w| rule.eq_ignore_ascii_case(w.as_bytes())) => {}
                // Anything else is no rule: a password typed without its
                // `>`, or with it inside one argument ("on >pw"), which the
                // server's error quotes back (K90 review, D-179).
                _ => hide(at, 0),
            }
        }
    }
    // Where the parameter and value pairs start.
    let pairs = if word(0, "config") && word(1, "set") {
        Some(2)
    } else if word(0, "sentinel") && (word(1, "set") || (word(1, "config") && word(2, "set"))) {
        Some(3)
    } else {
        None
    };
    if let Some(first) = pairs {
        for at in (first..args.len()).step_by(2) {
            if names_a_secret(&args[at]) {
                hide(at + 1, 0);
            }
        }
    }
    (masked != args).then_some(masked)
}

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
            (
                "MIGRATE h 6379 \"\" 0 5000 AUTH2 kerno hunter2 KEYS auth a",
                "MIGRATE h 6379 \"\" 0 5000 AUTH2 *** *** *** *** ***",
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
