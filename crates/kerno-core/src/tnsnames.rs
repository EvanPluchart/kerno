//! Oracle's `tnsnames.ora`: its aliases, listed in the new-connection dialog
//! as `~/.ssh/config` hosts are, and each alias's connect descriptor, read into
//! the dialog's fields by [`crate::config::parse_oracle_connect_string`], the
//! same parser as a pasted descriptor (K89 O5c, D-178). Kerno never hands an
//! alias to the driver: it connects to one address itself (D-163), so an alias
//! the parser cannot map onto host, port and service or SID is refused in its
//! words when picked.
//!
//! The file's syntax, as Oracle Net reads it: `alias = (DESCRIPTION=…)`, several
//! aliases before one `=` separated by commas, an entry going on over as many
//! lines as its brackets stay open, `#` starting a comment to the end of the
//! line, `IFILE = path` including another file (relative to the including
//! file's folder). Names are compared without case, as Oracle does.

use std::path::{Path, PathBuf};

/// Largest file read: a `tnsnames.ora` is a few kilobytes; a bigger one is
/// refused rather than read into memory.
pub const MAX_FILE: u64 = 1024 * 1024;

/// Deepest chain of `IFILE`s followed (and the end of a loop of them).
const MAX_INCLUDES: usize = 8;

/// Deepest nesting of brackets in one entry; a descriptor has five or six.
const MAX_DEPTH: usize = 32;

/// Where Oracle's tools look for `tnsnames.ora`, given as values so that
/// tests choose them ([`TnsEnv::from_process`] reads the process's).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TnsEnv {
    /// `TNS_ADMIN`: the folder of Oracle Net's files.
    pub tns_admin: Option<PathBuf>,
    /// `ORACLE_HOME`: its `network/admin` folder.
    pub oracle_home: Option<PathBuf>,
    /// The user's home: its `.tnsnames.ora`.
    pub home: Option<PathBuf>,
}

impl TnsEnv {
    /// The process's `TNS_ADMIN` and `ORACLE_HOME`, and the user's home.
    pub fn from_process() -> TnsEnv {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        TnsEnv {
            tns_admin: var("TNS_ADMIN"),
            oracle_home: var("ORACLE_HOME"),
            home: crate::home::dir(),
        }
    }

    /// The files looked for, in order: `$TNS_ADMIN/tnsnames.ora`,
    /// `$ORACLE_HOME/network/admin/tnsnames.ora`, `~/.tnsnames.ora`.
    pub fn candidates(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        if let Some(dir) = &self.tns_admin {
            files.push(dir.join("tnsnames.ora"));
        }
        if let Some(home) = &self.oracle_home {
            files.push(home.join("network").join("admin").join("tnsnames.ora"));
        }
        if let Some(home) = &self.home {
            files.push(home.join(".tnsnames.ora"));
        }
        files
    }

    /// The first of [`TnsEnv::candidates`] that exists: the file Oracle's
    /// own client would read.
    pub fn file(&self) -> Option<PathBuf> {
        self.candidates().into_iter().find(|file| file.is_file())
    }
}

/// One alias of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TnsAlias {
    /// The name as the file writes it.
    pub name: String,
    /// Its connect descriptor, or why it cannot be used (defined twice, not a
    /// descriptor), in words.
    pub target: Result<String, String>,
}

/// The aliases of `file` and the files it includes, in the file's order, or
/// why the file cannot be read at all.
pub fn read(file: &Path) -> Result<Vec<TnsAlias>, String> {
    let mut entries: Vec<(String, String, Result<String, String>)> = Vec::new();
    let mut visited = Vec::new();
    read_file(file, 0, &mut visited, &mut entries)?;
    // A name defined twice: Oracle's tools would take one of the two, and
    // which is not the user's to guess.
    let mut aliases: Vec<TnsAlias> = Vec::new();
    for (index, (name, _, target)) in entries.iter().enumerate() {
        if aliases
            .iter()
            .any(|seen| seen.name.eq_ignore_ascii_case(name))
        {
            continue;
        }
        let places: Vec<&str> = entries[index..]
            .iter()
            .filter(|(other, _, _)| other.eq_ignore_ascii_case(name))
            .map(|(_, place, _)| place.as_str())
            .collect();
        let target = if places.len() > 1 {
            Err(format!(
                "“{name}” is defined more than once ({}): remove all but one",
                places.join(", ")
            ))
        } else {
            target.clone()
        };
        aliases.push(TnsAlias {
            name: name.clone(),
            target,
        });
    }
    Ok(aliases)
}

fn read_file(
    file: &Path,
    depth: usize,
    visited: &mut Vec<PathBuf>,
    out: &mut Vec<(String, String, Result<String, String>)>,
) -> Result<(), String> {
    let shown = file.display().to_string();
    if depth > MAX_INCLUDES {
        return Err(format!(
            "{shown}: more than {MAX_INCLUDES} files included one in another"
        ));
    }
    let canonical = file.canonicalize().unwrap_or_else(|_| file.to_path_buf());
    if visited.contains(&canonical) {
        return Err(format!("{shown} includes itself (an IFILE loop)"));
    }
    visited.push(canonical);
    let bytes = read_bounded(file).map_err(|error| format!("{shown}{error}"))?;
    let text = String::from_utf8_lossy(&bytes);
    let dir = file.parent().unwrap_or(Path::new("."));
    for entry in entries(&text).map_err(|error| format!("{shown}: {error}"))? {
        let place = format!("{shown} line {}", entry.line);
        if entry.names.len() == 1 && entry.names[0].eq_ignore_ascii_case("IFILE") {
            let included = entry.value.trim().trim_matches(['"', '\'']);
            if cfg!(windows)
                && let Some(why) = include_refusal(included, &dir.to_string_lossy())
            {
                return Err(format!("{place}: {why}"));
            }
            let path = Path::new(included);
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                dir.join(path)
            };
            read_file(&path, depth + 1, visited, out)?;
            continue;
        }
        let target = if entry.value.starts_with('(') {
            Ok(entry.value.clone())
        } else {
            Err(format!(
                "“{}” ({place}) is not a connect descriptor in brackets",
                entry.names[0]
            ))
        };
        for name in entry.names {
            out.push((name, place.clone(), target.clone()));
        }
    }
    visited.pop();
    Ok(())
}

/// The file at `path`, opened once: refused unless that handle is a file (a
/// device or a pipe has no size: `/dev/zero` passed a size check made on the
/// path and is read without end), and never more than [`MAX_FILE`] bytes
/// read, whatever its size said (D-182). The error follows the file's name.
fn read_bounded(path: &Path) -> Result<Vec<u8>, String> {
    // Asked of the path first: opening a pipe would wait for a writer.
    // ponytail: a pipe put in the file's place between this and the open
    // still blocks the open; `O_NONBLOCK` would need a new dependency.
    // D-186: refused BEFORE the open (the open came first: a pipe given as
    // the file, or included, held the read without end).
    let named = std::fs::metadata(path).map_err(|error| format!(": {error}"))?;
    if !named.is_file() {
        return Err(" is not a file".into());
    }
    let file = std::fs::File::open(path).map_err(|error| format!(": {error}"))?;
    let opened = file.metadata().map_err(|error| format!(": {error}"))?;
    if !opened.is_file() {
        return Err(" is not a file".into());
    }
    read_limited(file)
}

/// At most [`MAX_FILE`] bytes of `reader`, or why not.
fn read_limited(reader: impl std::io::Read) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut reader.take(MAX_FILE + 1), &mut bytes)
        .map_err(|error| format!(": {error}"))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(format!(
            " is larger than {} KiB: a tnsnames.ora that large is not read",
            MAX_FILE / 1024
        ));
    }
    Ok(bytes)
}

/// Why the file `IFILE = written` names, in a file of the folder `dir`, is
/// not read, the way Windows reads paths (D-182): one that names another
/// computer or a device (`\\host\share`, `\\?\UNC\…`, `\\.\pipe\…`, `\??\…`,
/// a drive-relative `C:x`, `NUL`) is opened over the network or as the
/// device. The rule is [`crate::local_path::is_local_file`]'s allow-list: on
/// the path as written when it is not relative, else on where it leads from
/// a folder of this computer (an include beside a file the user's own setup
/// put on a share stays on that share). Pure: tested on every system.
fn include_refusal(written: &str, dir: &str) -> Option<String> {
    use crate::local_path::{LOCAL_FILE, is_local_file};
    let relative = !written.starts_with(['/', '\\']) && written.as_bytes().get(1) != Some(&b':');
    let joined = format!("{}\\{written}", dir.trim_end_matches(['/', '\\']));
    let local = if relative {
        !is_local_file(dir) || is_local_file(&joined)
    } else {
        is_local_file(written)
    };
    (!local).then(|| {
        format!(
            "IFILE “{written}” is not a file of this computer, and Kerno opens no file of \
             another computer (Windows would log in there with your account): use {LOCAL_FILE}"
        )
    })
}

/// One `names = value` of the file.
struct Entry {
    names: Vec<String>,
    value: String,
    /// Where it starts, from 1.
    line: usize,
}

/// The entries of the text: comments removed, each value whole across its
/// lines.
fn entries(text: &str) -> Result<Vec<Entry>, String> {
    let mut found = Vec::new();
    // The entry being read: its names, its value so far, its line, and how
    // many brackets are open.
    let mut current: Option<(Vec<String>, String, usize)> = None;
    let mut depth = 0usize;
    for (index, raw) in text.lines().enumerate() {
        let line_no = index + 1;
        let line = raw.split('#').next().unwrap_or_default();
        if line.trim().is_empty() {
            continue;
        }
        let continues = depth > 0
            || (current.is_some() && line.starts_with([' ', '\t']))
            || current
                .as_ref()
                .is_some_and(|(_, value, _)| value.trim().is_empty());
        let rest = if continues {
            line
        } else {
            if let Some((names, value, at)) = current.take() {
                found.push(finish(names, value, at)?);
            }
            let Some((names, value)) = line.split_once('=') else {
                return Err(format!("line {line_no} is not “alias = (DESCRIPTION=…)”"));
            };
            let names: Vec<String> = names
                .split(',')
                .map(|name| name.trim().to_string())
                .collect();
            if names.iter().any(|name| {
                name.is_empty()
                    || name.contains(|c: char| c.is_whitespace() || "()=\"'".contains(c))
            }) {
                return Err(format!("line {line_no} does not start with an alias name"));
            }
            current = Some((names, String::new(), line_no));
            value
        };
        let (_, value, _) = current
            .as_mut()
            .ok_or_else(|| format!("line {line_no} continues no entry"))?;
        for c in rest.chars() {
            match c {
                '(' => {
                    depth += 1;
                    if depth > MAX_DEPTH {
                        return Err(format!(
                            "line {line_no}: brackets nested more than {MAX_DEPTH} deep"
                        ));
                    }
                }
                ')' => {
                    depth = depth
                        .checked_sub(1)
                        .ok_or_else(|| format!("line {line_no} closes a bracket never opened"))?;
                }
                _ => {}
            }
            value.push(c);
        }
        value.push(' ');
    }
    if depth > 0 {
        return Err("a bracket is never closed".into());
    }
    if let Some((names, value, at)) = current {
        found.push(finish(names, value, at)?);
    }
    Ok(found)
}

fn finish(names: Vec<String>, value: String, line: usize) -> Result<Entry, String> {
    let value = value.trim().to_string();
    if value.is_empty() {
        return Err(format!("“{}” (line {line}) has no value", names[0]));
    }
    Ok(Entry { names, value, line })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{TlsMode, parse_connection_url};

    fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    fn target<'a>(aliases: &'a [TnsAlias], name: &str) -> &'a Result<String, String> {
        &aliases
            .iter()
            .find(|alias| alias.name == name)
            .unwrap_or_else(|| panic!("no alias {name} in {aliases:?}"))
            .target
    }

    /// Every shape Oracle Net writes: one line, several lines with any
    /// indentation, two names for one entry, comments (whole lines and after
    /// a value), an include relative to the file, and the descriptor read
    /// by the dialog's own parser.
    #[test]
    fn aliases_are_read_with_their_descriptors() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "more.ora",
            "# included\nINCLUDED=(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=inc.example)(PORT=1599))(CONNECT_DATA=(SID=INC)))\n",
        );
        let file = write(
            dir.path(),
            "tnsnames.ora",
            "# Kerno's test file\n\
             ONE = (DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=one.example)(PORT=1522))(CONNECT_DATA=(SERVICE_NAME=svc1)))\n\
             \n\
             two.world, TWO_ALT =\n\
             \x20 (DESCRIPTION =\n\
             \t(ADDRESS = (PROTOCOL = TCPS)(HOST = two.example)(PORT = 2484)) # the TLS port\n\
             \x20   (CONNECT_DATA =\n\
             \x20     (SERVER = DEDICATED)\n\
             \x20     (SERVICE_NAME = svc2)\n\
             \x20   )\n\
             \x20 )\n\
             IFILE = more.ora\n",
        );
        let aliases = read(&file).unwrap();
        let names: Vec<&str> = aliases.iter().map(|alias| alias.name.as_str()).collect();
        assert_eq!(names, ["ONE", "two.world", "TWO_ALT", "INCLUDED"]);
        let one = parse_connection_url(target(&aliases, "ONE").as_ref().unwrap()).unwrap();
        assert_eq!(one.host.as_deref(), Some("one.example"));
        assert_eq!(
            (one.port, one.database.as_deref()),
            (Some(1522), Some("svc1"))
        );
        let two = parse_connection_url(target(&aliases, "TWO_ALT").as_ref().unwrap()).unwrap();
        assert_eq!(two.host.as_deref(), Some("two.example"));
        assert_eq!(two.tls_mode, Some(TlsMode::VerifyFull));
        assert_eq!(two.database.as_deref(), Some("svc2"));
        assert_eq!(target(&aliases, "two.world"), target(&aliases, "TWO_ALT"));
        let included =
            parse_connection_url(target(&aliases, "INCLUDED").as_ref().unwrap()).unwrap();
        assert_eq!(included.options.get("sid").map(String::as_str), Some("INC"));
    }

    /// What the parser cannot map is refused when picked, in its words, never
    /// half read: several addresses, a failover list, a key Kerno does not
    /// read; and a name defined twice is refused, naming both places.
    #[test]
    fn what_cannot_be_used_is_refused_in_words() {
        let dir = tempfile::tempdir().unwrap();
        let file = write(
            dir.path(),
            "tnsnames.ora",
            "TWO_HOSTS = (DESCRIPTION=(ADDRESS_LIST=(ADDRESS=(PROTOCOL=TCP)(HOST=a)(PORT=1521))\n\
             \x20 (ADDRESS=(PROTOCOL=TCP)(HOST=b)(PORT=1521)))(CONNECT_DATA=(SERVICE_NAME=s)))\n\
             FAILOVER = (DESCRIPTION=(FAILOVER=on)(ADDRESS=(PROTOCOL=TCP)(HOST=a)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=s)))\n\
             CERT_DN = (DESCRIPTION=(ADDRESS=(PROTOCOL=TCPS)(HOST=a)(PORT=2484))(CONNECT_DATA=(SERVICE_NAME=s))(SECURITY=(SSL_SERVER_CERT_DN=\"CN=a\")))\n\
             TWICE = (DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=first)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=s)))\n\
             twice = (DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=second)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=s)))\n\
             EZ = host:1521/service\n",
        );
        let aliases = read(&file).unwrap();
        let refused = |name: &str| -> String {
            match target(&aliases, name) {
                Ok(descriptor) => parse_connection_url(descriptor)
                    .expect_err(name)
                    .to_string(),
                Err(why) => why.clone(),
            }
        };
        // The parser stops at the first key named twice (PROTOCOL, before HOST).
        let two_hosts = refused("TWO_HOSTS");
        assert!(two_hosts.contains("more than one protocol"), "{two_hosts}");
        assert!(
            refused("FAILOVER").contains("FAILOVER"),
            "{}",
            refused("FAILOVER")
        );
        assert!(
            refused("CERT_DN").contains("SSL_SERVER_CERT_DN"),
            "{}",
            refused("CERT_DN")
        );
        let twice = refused("TWICE");
        assert!(
            twice.contains("more than once")
                && twice.contains("line 5")
                && twice.contains("line 6"),
            "{twice}"
        );
        assert_eq!(
            aliases
                .iter()
                .filter(|a| a.name.eq_ignore_ascii_case("twice"))
                .count(),
            1
        );
        assert!(
            refused("EZ").contains("not a connect descriptor"),
            "{}",
            refused("EZ")
        );
    }

    /// Hostile files: a host named in a comment and another in the entry,
    /// brackets nested past reason or never closed, an include loop, a file
    /// over the size read, one just under it read in full and quickly.
    #[test]
    fn hostile_files_are_read_safely() {
        let dir = tempfile::tempdir().unwrap();
        let comment = write(
            dir.path(),
            "comment.ora",
            "# DB = (DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=evil.example)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=s)))\n\
             DB = (DESCRIPTION= # (HOST=evil.example)\n\
             \x20 (ADDRESS=(PROTOCOL=TCP)(HOST=good.example)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=s)))\n",
        );
        let aliases = read(&comment).unwrap();
        assert_eq!(aliases.len(), 1);
        let db = parse_connection_url(aliases[0].target.as_ref().unwrap()).unwrap();
        assert_eq!(db.host.as_deref(), Some("good.example"));

        let deep = format!("DEEP = {}x{}\n", "(A=".repeat(40), ")".repeat(40));
        let deep = write(dir.path(), "deep.ora", &deep);
        assert!(read(&deep).unwrap_err().contains("nested"));
        let open = write(
            dir.path(),
            "open.ora",
            "OPEN = (DESCRIPTION=(ADDRESS=(HOST=a)\n",
        );
        assert!(read(&open).unwrap_err().contains("never closed"));
        let closed = write(dir.path(), "closed.ora", "X = (A=1))\n");
        assert!(read(&closed).unwrap_err().contains("never opened"));

        write(dir.path(), "a.ora", "IFILE = b.ora\n");
        let b = write(dir.path(), "b.ora", "IFILE = a.ora\n");
        assert!(read(&b).unwrap_err().contains("IFILE loop"));

        let big = write(dir.path(), "big.ora", &"#".repeat(MAX_FILE as usize + 1));
        assert!(read(&big).unwrap_err().contains("not read"));
        let entry = "A0 = (DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=h)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=s)))\n";
        let mut text = String::new();
        let mut n = 0;
        while text.len() + entry.len() + 8 < MAX_FILE as usize {
            text.push_str(&entry.replacen("A0", &format!("A{n}"), 1));
            n += 1;
        }
        let full = write(dir.path(), "full.ora", &text);
        let started = std::time::Instant::now();
        assert_eq!(read(&full).unwrap().len(), n);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(read(&dir.path().join("missing.ora")).is_err());

        // D-182: a device has no size (a size check made on the path passed
        // `/dev/zero`, which is read without end), and what is read is
        // bounded whatever the size said.
        #[cfg(unix)]
        for device in ["/dev/null", "/dev/zero"] {
            let ora = write(dir.path(), "device.ora", &format!("IFILE = {device}\n"));
            assert!(
                read(&ora).unwrap_err().contains("is not a file"),
                "{device}"
            );
        }
        // D-186 (the other review's question): the file itself, not only an
        // include, goes through the same open: a device or a pipe given as
        // the top-level file is refused at once, before any read or wait.
        // Found here: the open came before the kind check, and a pipe held
        // the read without end (the mutation: that order back).
        #[cfg(unix)]
        {
            for device in ["/dev/null", "/dev/zero"] {
                assert!(
                    read(Path::new(device))
                        .unwrap_err()
                        .contains("is not a file"),
                    "{device}"
                );
            }
            let pipe = dir.path().join("pipe.ora");
            let made = std::process::Command::new("mkfifo").arg(&pipe).status();
            if made.is_ok_and(|status| status.success()) {
                let include = write(dir.path(), "via.ora", "IFILE = pipe.ora\n");
                for file in [pipe.clone(), include] {
                    let (sent, got) = std::sync::mpsc::channel();
                    let reading = file.clone();
                    std::thread::spawn(move || {
                        let _ = sent.send(read(&reading));
                    });
                    let outcome = got.recv_timeout(std::time::Duration::from_secs(5));
                    if outcome.is_err() {
                        // Free the blocked reader before failing.
                        let _ = std::fs::OpenOptions::new().write(true).open(&pipe);
                    }
                    let outcome = outcome.expect("the pipe was opened and waited on");
                    assert!(
                        outcome.unwrap_err().contains("is not a file"),
                        "{}",
                        file.display()
                    );
                }
            }
        }
        let longer = std::io::Read::take(std::io::repeat(b'#'), MAX_FILE + 10);
        assert!(read_limited(longer).unwrap_err().contains("not read"));
        assert_eq!(read_limited(&b"# ok"[..]).unwrap(), b"# ok");
    }

    /// D-182: an `IFILE` is judged the way Windows reads paths, by
    /// `local_path`'s allow-list (Windows only, where a share is logged in
    /// to; the rule runs on every system).
    #[test]
    fn an_include_on_another_computer_is_refused_the_windows_way() {
        let admin = r"C:\oracle\network\admin";
        for local in [
            "b.ora",
            r"..\common\b.ora",
            r"D:\oracle\tnsnames.ora",
            "c:/oracle/b.ora",
        ] {
            assert_eq!(include_refusal(local, admin), None, "{local}");
        }
        for other in [
            r"\\files\share\t.ora",
            "//files/share/t.ora",
            r"/\files\share\t.ora",
            r"\\?\UNC\files\share\t.ora",
            r"\\.\pipe\x",
            r"\??\UNC\files\share\t.ora",
            r"\oracle\t.ora",
            "C:t.ora",
            "NUL",
            r"sub\com1.ora",
            "t.ora:stream",
        ] {
            let why = include_refusal(other, admin).unwrap_or_else(|| panic!("{other}"));
            assert!(why.contains("not a file of this computer"), "{why}");
        }
        // Beside a file the user's own setup keeps on a share: that share.
        assert_eq!(include_refusal("b.ora", r"\\files\oracle\admin"), None);
        assert!(include_refusal(r"\\other\x\t.ora", r"\\files\oracle\admin").is_some());
    }

    /// `TNS_ADMIN` first, then `ORACLE_HOME`'s `network/admin`, then
    /// `~/.tnsnames.ora`; the first that exists is the file read.
    #[test]
    fn the_file_is_looked_for_where_oracle_looks() {
        let dir = tempfile::tempdir().unwrap();
        let (admin, oracle_home, home) = (
            dir.path().join("admin"),
            dir.path().join("oh"),
            dir.path().join("home"),
        );
        std::fs::create_dir_all(oracle_home.join("network").join("admin")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let env = TnsEnv {
            tns_admin: Some(admin.clone()),
            oracle_home: Some(oracle_home.clone()),
            home: Some(home.clone()),
        };
        assert_eq!(env.candidates().len(), 3);
        assert_eq!(env.file(), None);
        write(&home, ".tnsnames.ora", "");
        assert_eq!(env.file(), Some(home.join(".tnsnames.ora")));
        let in_home = write(
            &oracle_home.join("network").join("admin"),
            "tnsnames.ora",
            "",
        );
        assert_eq!(env.file(), Some(in_home));
        std::fs::create_dir_all(&admin).unwrap();
        let in_admin = write(&admin, "tnsnames.ora", "");
        assert_eq!(env.file(), Some(in_admin));
        assert!(TnsEnv::default().candidates().is_empty());
    }
}
