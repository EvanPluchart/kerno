//! The connection dialog: create or edit a saved connection, fill it from
//! a URL, test it, save it.

use gpui_kit::TestSupportExt as _;
use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{
    Input, InputEditsEvent, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::radio::RadioGroup;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::text::TextView;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, PathPromptOptions, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div, px,
};
use kerno_core::Error;
use kerno_core::config::{DatabasesShown, Engine, Secrets, SshClient, TlsMode};
use kerno_core::environment;
use kerno_core::error::{Explained, explain};
use kerno_core::ssh::SshError;
use kerno_core::storage::SavedConnection;
use kerno_core::tnsnames::TnsAlias;

use super::form::{
    COMMIT_MODES, ConnectionForm, Field, FieldError, ORACLE_ROLES, PasswordChoice, SshAuthKind,
};
use super::manager::{Connections, TestReport};
use crate::engine_logo::engine_logo;
use crate::state::AppState;
use crate::theme;

/// The parts of the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    General,
    Tls,
    Ssh,
    Advanced,
}

const SECTIONS: [(Section, &str); 4] = [
    (Section::General, "General"),
    (Section::Tls, "SSL / TLS"),
    (Section::Ssh, "SSH tunnel"),
    (Section::Advanced, "Advanced"),
];

/// What "Test connection" last found.
enum TestState {
    NotRun,
    Running,
    Passed(TestReport),
    Failed(Explained),
    /// The SSH server is not known yet: the user decides.
    UnknownHost {
        host: String,
        port: u16,
        algorithm: String,
        fingerprint: String,
    },
}

/// The server's databases, offered by the Database field.
enum DatabaseList {
    /// Not asked for yet, or the fields changed since.
    Unknown,
    /// Asked for while the host, the port or the user is missing.
    Incomplete,
    Loading,
    Listed(Vec<String>),
    Failed(Explained),
}

/// The CA file's placeholder: Oracle's driver adds the file to the public
/// authorities it trusts, the others use it alone (D-155; review of K89 O4,
/// D-166).
fn ca_placeholder(engine: Engine) -> &'static str {
    match engine {
        Engine::Oracle => "Public authorities; a file here is added to them",
        _ => "System trust store when empty",
    }
}

/// The Database field's placeholder: PostgreSQL always opens a database.
fn database_placeholder(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => "the server's default (often postgres)",
        Engine::MySql | Engine::MariaDb => "Default database (optional)",
        // A database file has no Database field: it is the file.
        Engine::Sqlite => "",
        // The login's default database when empty (often master).
        Engine::SqlServer => "the login's default (often master)",
        // A service name (a pluggable database's), or a SID (D-163).
        Engine::Oracle => "FREEPDB1, ORCLPDB1, …",
        // A Redis database is a number (K90, D-164).
        Engine::Redis => "the server's default (0)",
    }
}

/// The User field's placeholder: Redis's is optional (K90, D-164).
fn user_placeholder(engine: Engine) -> &'static str {
    match engine {
        Engine::Redis => "the server's default user when empty",
        _ => "",
    }
}

/// The URL field's placeholder: the chosen engine's scheme and standard
/// port (K21: a MySQL form showed a `postgres://` example).
fn url_placeholder(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => "postgres://user:password@host:5432/database",
        Engine::MySql => "mysql://user:password@host:3306/database",
        Engine::MariaDb => "mariadb://user:password@host:3306/database",
        // No URL fills a database file's form (sqlite:// is still to come).
        Engine::Sqlite => "",
        Engine::SqlServer => "sqlserver://user:password@host:1433/database",
        // Kerno's own form; a JDBC URL or a descriptor fills too (D-163).
        Engine::Oracle => "oracle://user:password@host:1521/service",
        // rediss:// (or valkeys://) for TLS (K90, D-164).
        Engine::Redis => "redis://user:password@host:6379/0",
    }
}

/// What the password row says for a SQL Server login (D-158): where a user
/// would look for the other ways of logging in.
const SQL_LOGIN_ONLY: &str = "A SQL Server login and its password. Windows authentication and \
                              Kerberos are not available in Kerno.";

/// What a careful SQL Server connection says under Read-only (D-158): SQL
/// Server has no read-only session.
pub const SQL_SERVER_READ_ONLY: &str = "SQL Server has no read-only session: Kerno refuses what \
                                        it reads as a write, but a function or procedure of the \
                                        database can still write. The real limit is the login's \
                                        rights: use a login that may only read.";

/// What a careful Oracle connection says under Read-only (D-155, D-159,
/// D-163): how far the refusal and the read-only session go.
pub const ORACLE_READ_ONLY: &str = "A read-only Oracle connection is Kerno's refusal plus, on \
                                    Oracle 23ai, the server's read-only session: a function \
                                    already in the database can still write (an autonomous \
                                    transaction), sequences still move and the network can still \
                                    be reached. Before 23ai there is no read-only session at all. \
                                    The guarantee is a read-only user (ALTER USER … READ ONLY on \
                                    23ai) or one without write privileges.";

/// What the password row says for an Oracle user (D-163, D-178): where the
/// other ways in are.
const ORACLE_PASSWORD_HINT: &str = "An Oracle user and its password. A tnsnames.ora alias fills \
                                    the fields from the menu beside Host; a wallet folder goes \
                                    on the TLS tab.";

/// What Oracle's TLS tab says of its files and of Stop (D-155, D-163,
/// D-178).
const ORACLE_TLS_FILES: &str = "One of three: a CA file (PEM), added to the public authorities \
                                (it does not replace them); a client certificate and its key \
                                (PEM, the key unencrypted PKCS #8); or a wallet folder that \
                                holds ewallet.pem (its key may be encrypted: give the wallet \
                                password). Where a key is given, Oracle's driver checks the \
                                server's certificate against the public authorities only. \
                                cwallet.sso and ewallet.p12 are not read. TCPS through an SSH \
                                tunnel is not available. Over TCPS, Stop needs the ALTER SYSTEM \
                                privilege: without it only disconnecting stops a statement.";

/// What a Redis connection says under Read-only (D-173).
pub const REDIS_READ_ONLY: &str = "Kerno refuses writes; for the server to refuse them too, \
                                   connect as a user without write permission.";

/// What SQL Server's TLS tab says of the CA file (D-154).
const SQL_SERVER_CA_FILE: &str = "For SQL Server the CA file holds one certificate (.pem, .crt \
                                  or .der): a file of several is not read.";

/// What the Entra ID choice says: what the command must print and how the
/// token travels.
const ENTRA_NOTE: &str = "The command prints a Microsoft Entra ID access token (the Azure CLI's \
                          below), sent in place of a SQL login; the user field is not used. \
                          TLS is set to verify-full: a token goes only to a server whose \
                          certificate is checked, so that no one in between can take it.";

/// What the URL field says under it: how it fills the form (K21: a first
/// user did not see that Fill fills the fields below).
const URL_HINT: &str =
    "Paste a URL, or click Fill to use the clipboard's: it fills the fields below.";

/// What Fill says with nothing typed and no URL in the clipboard.
const NO_URL: &str =
    "Nothing to fill from: paste or type a connection URL here (the clipboard holds none).";

/// What the URL field says once a URL filled the form, until it changes.
const URL_FILLED: &str = "Filled from the URL: check the fields below.";

/// Whether an edit of the URL field fills the form by itself: one edit put
/// in more than one character at once (a paste; typing puts in one), and
/// the field now holds a URL with a host, or something with a scheme that
/// cannot be read, whose reason Fill would show. A typed or partial URL
/// waits for Fill or Enter.
fn fills_on_paste(inserted: usize, text: &str) -> bool {
    inserted > 1
        && (text.contains("://")
            || kerno_core::config::parse_oracle_connect_string(text.trim()).is_some())
        && kerno_core::config::parse_connection_url(text)
            .map_or(true, |parsed| parsed.host.is_some())
}

/// The text fields. Everything else lives in [`ConnectionForm`].
struct Inputs {
    engine_filter: Entity<InputState>,
    name: Entity<InputState>,
    group: Entity<InputState>,
    url: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    /// SQL Server: the named instance.
    instance: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    database: Entity<InputState>,
    /// SQLite: the database file.
    file: Entity<InputState>,
    options: Entity<TextareaState>,
    default_schema: Entity<InputState>,
    init_sql: Entity<TextareaState>,
    ca_file: Entity<InputState>,
    cert_file: Entity<InputState>,
    key_file: Entity<InputState>,
    ssh_host: Entity<InputState>,
    ssh_port: Entity<InputState>,
    ssh_user: Entity<InputState>,
    ssh_password: Entity<InputState>,
    ssh_key_file: Entity<InputState>,
    ssh_key_passphrase: Entity<InputState>,
    /// Oracle: the wallet folder and its password (D-178).
    wallet: Entity<InputState>,
    wallet_password: Entity<InputState>,
    ssh_agent_socket: Entity<InputState>,
    ssh_keepalive: Entity<InputState>,
    ssh_jump: Entity<InputState>,
    command_program: Entity<InputState>,
    command_args: Entity<TextareaState>,
    command_timeout: Entity<InputState>,
    rds_profile: Entity<InputState>,
    rds_region: Entity<InputState>,
    op_reference: Entity<InputState>,
}

/// What "Run now" of the password command last found: the length of its
/// output, never the output.
enum RunState {
    NotRun,
    Running,
    Printed(usize),
    Failed(Explained),
}

/// The dialog's view.
pub struct ConnectionDialog {
    connections: Entity<Connections>,
    /// Id of the connection being edited; `None` for a new one.
    editing: Option<String>,
    /// The choices that are not text: engine, colour, environment, modes.
    form: ConnectionForm,
    inputs: Inputs,
    section: Section,
    errors: Vec<FieldError>,
    test: TestState,
    /// An SSH host key the user agreed to trust while testing.
    trusted_fingerprint: Option<String>,
    running_test: Option<Task<()>>,
    databases: DatabaseList,
    /// Lists the databases once the fields settle; replaced on each change.
    listing: Option<Task<()>>,
    /// Probing the client folder chosen on the Advanced tab.
    choosing_client: Option<Task<()>>,
    /// The `Host` aliases of the user's SSH configuration (OpenSSH).
    ssh_aliases: Vec<String>,
    /// Reading them, off the UI thread.
    loading_aliases: Option<Task<()>>,
    /// Oracle's `tnsnames.ora` read for its aliases (D-178): the file, and
    /// its aliases or why it could not be read; `None` before it is read or
    /// when no file was found.
    tns: Option<(std::path::PathBuf, Result<Vec<TnsAlias>, String>)>,
    /// Reading it, off the UI thread.
    loading_tns: Option<Task<()>>,
    /// "Run now" of the password command (J3).
    run: RunState,
    running_command: Option<Task<()>>,
    /// The last URL filled the form; said under the field until it changes.
    url_filled: bool,
    /// The password read from where saved passwords are, when the dialog
    /// opened on a saved connection and the field was not typed in since:
    /// any other one in the field was typed here (K56).
    stored_password: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl ConnectionDialog {
    /// Opens the dialog for a new connection, or for `existing` with its
    /// secrets.
    pub fn open(
        connections: Entity<Connections>,
        existing: Option<(SavedConnection, Secrets)>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let title = match &existing {
            // One opened from a URL (J4) is saved here for the first time.
            Some((saved, _)) if connections.read(cx).is_unsaved(&saved.id) => {
                "Save connection".to_string()
            }
            Some((saved, _)) => format!("Edit “{}”", saved.config.name),
            None => "New connection".to_string(),
        };
        let view = cx.new(|cx| Self::new(connections, existing, None, window, cx));
        Self::show(view, title, window, cx);
    }

    /// Opens the dialog for a new connection of `engine` (the main
    /// toolbar's engine list).
    pub fn open_for_engine(
        connections: Entity<Connections>,
        engine: Engine,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = cx.new(|cx| {
            let mut dialog = Self::new(connections, None, None, window, cx);
            dialog.pick_engine(engine, window, cx);
            dialog
        });
        Self::show(view, "New connection".into(), window, cx);
    }

    /// Opens the dialog for a new connection in `folder`.
    pub fn open_in(
        connections: Entity<Connections>,
        folder: String,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = cx.new(|cx| Self::new(connections, None, Some(folder), window, cx));
        Self::show(view, "New connection".into(), window, cx);
    }

    fn show(view: Entity<Self>, title: String, window: &mut Window, cx: &mut App) {
        window.open_dialog(cx, move |dialog, _, _| {
            let view = view.clone();
            dialog
                .title(
                    div()
                        .child(SharedString::from(title.clone()))
                        .test_text(title.clone()),
                )
                .w(px(720.))
                // Enter in a field must not close a half-filled form.
                .on_ok(|_, _, _| false)
                .content(move |content, _, _| content.child(view.clone()))
        });
    }

    fn new(
        connections: Entity<Connections>,
        existing: Option<(SavedConnection, Secrets)>,
        folder: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // A connection opened from a URL (J4) has no saved password yet.
        let stored_password = match &existing {
            Some((saved, secrets)) if !connections.read(cx).is_unsaved(&saved.id) => secrets
                .password
                .as_ref()
                .map(|password| password.expose().to_string()),
            _ => None,
        };
        let (editing, mut form) = match &existing {
            Some((saved, secrets)) => (
                Some(saved.id.clone()),
                ConnectionForm::from_saved(&saved.config, secrets),
            ),
            None => (None, ConnectionForm::new(Engine::Postgres)),
        };
        if editing.is_none() {
            // A new connection starts as its environment says.
            let environments = &AppState::get(cx).settings.environments;
            form.read_only = environment::environment(environments, &form.environment)
                .rules
                .read_only;
        }
        if let Some(folder) = folder {
            form.group = folder;
        }
        // J2: a new connection goes through the system's OpenSSH when there
        // is one (its default authentication is the agent, not a password).
        let openssh = connections.read(cx).openssh().cloned();
        // Oracle's tnsnames.ora, where its own client would find it (D-178).
        let tns_file = connections.read(cx).tns_env().file();
        if editing.is_none() && openssh.is_some() {
            form.set_ssh_client(SshClient::OpenSsh);
        }
        let mut text = |value: &str, placeholder: &'static str| {
            let value = value.to_string();
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let engine_filter = text("", "Search engines");
        let name = text(&form.name, "A name for the sidebar");
        let group = text(&form.group, "No folder");
        let url = text("", url_placeholder(form.engine));
        let host = text(&form.host, "localhost");
        let port = text(&form.port, "");
        let instance = text(&form.instance, "default instance");
        let user = text(&form.user, user_placeholder(form.engine));
        let database = text(&form.database, database_placeholder(form.engine));
        let file = text(&form.file, "~/data/shop.db");
        let ca_file = text(&form.ca_file, ca_placeholder(form.engine));
        let wallet = text(&form.wallet, "A folder that holds ewallet.pem");
        let cert_file = text(&form.cert_file, "Client certificate (optional)");
        let key_file = text(&form.key_file, "Client key (optional)");
        let ssh_host = text(&form.ssh_host, "bastion.example.com");
        let ssh_port = text(&form.ssh_port, ssh_port_placeholder(form.ssh_client));
        let ssh_user = text(&form.ssh_user, ssh_user_placeholder(form.ssh_client));
        let ssh_jump = text(&form.ssh_jump, "user@jump.example.com:22 (optional)");
        let ssh_key_file = text(&form.ssh_key_file, "~/.ssh/id_ed25519");
        let ssh_agent_socket = text(&form.ssh_agent_socket, "SSH_AUTH_SOCK when empty");
        let ssh_keepalive = text(&form.ssh_keepalive, "30");
        let default_schema = text(&form.default_schema, "public");
        let command_program = text(
            &form.command_program,
            "vault, /usr/local/bin/get-db-password",
        );
        let command_timeout = text(&form.command_timeout, "10");
        let rds_profile = text(&form.rds_profile, "default profile when empty");
        let rds_region = text(&form.rds_region, "us-east-1");
        let op_reference = text(&form.op_reference, "op://vault/item/password");
        let mut secret = |value: &str| {
            let value = value.to_string();
            cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .default_value(value)
            })
        };
        let password = secret(&form.password);
        let ssh_password = secret(&form.ssh_password);
        let ssh_key_passphrase = secret(&form.ssh_key_passphrase);
        let wallet_password = secret(&form.wallet_password);
        let options_text = form.options.clone();
        let options = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 10)
                .placeholder("application_name=kerno")
                .default_value(options_text)
        });
        let args_text = form.command_args.clone();
        let command_args = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder(
                    "One argument per line; ${host} ${port} ${user} ${database} are replaced",
                )
                .default_value(args_text)
        });
        let init_text = form.init_sql.clone();
        let init_sql = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder("SET TIME ZONE 'UTC';")
                .default_value(init_text)
        });

        // Enter in the URL field fills the form from it.
        let fill_on_enter = cx.subscribe_in(&url, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.apply_url(window, cx);
            }
        });
        // A pasted URL fills the form at once (K21); a typed one waits.
        let fill_on_paste = cx.subscribe_in(
            &url,
            window,
            |this, input, event: &InputEditsEvent, window, cx| {
                let inserted = event
                    .edits()
                    .iter()
                    .map(|(edit, _)| edit.new_end_byte.saturating_sub(edit.start_byte))
                    .max()
                    .unwrap_or(0);
                this.url_filled = false;
                let text = input.read(cx).value().to_string();
                if fills_on_paste(inserted, &text) {
                    this.apply_url(window, cx);
                }
            },
        );
        let refilter = cx.observe(&engine_filter, |_, _, cx| cx.notify());
        // What reaches the server changed: the list read before is another
        // server's or another login's. It is read again only when asked
        // for: nothing is sent to a server while the user types.
        let mut subscriptions = vec![fill_on_enter, fill_on_paste, refilter];
        subscriptions.push(cx.subscribe(&password, |this, _, event, _| {
            if matches!(event, InputEvent::Change) {
                this.stored_password = None;
            }
        }));
        // SQL Server: `host\INSTANCE` in Host goes to the two fields.
        subscriptions.push(
            cx.subscribe_in(&host, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::Change)
                    && this.form.engine == Engine::SqlServer
                    && this.inputs.host.read(cx).value().contains('\\')
                {
                    let mut form = this.read_form(cx);
                    form.split_instance();
                    this.show_form(form, window, cx);
                }
            }),
        );
        for input in [&host, &port, &instance, &user, &password] {
            subscriptions.push(cx.subscribe(input, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.forget_databases(cx);
                }
            }));
        }

        Self {
            connections,
            editing,
            form,
            inputs: Inputs {
                engine_filter,
                name,
                group,
                url,
                host,
                port,
                instance,
                user,
                password,
                database,
                file,
                options,
                default_schema,
                init_sql,
                ca_file,
                cert_file,
                key_file,
                ssh_host,
                ssh_port,
                ssh_user,
                ssh_password,
                ssh_key_file,
                ssh_key_passphrase,
                wallet,
                wallet_password,
                ssh_agent_socket,
                ssh_keepalive,
                ssh_jump,
                command_program,
                command_args,
                command_timeout,
                rds_profile,
                rds_region,
                op_reference,
            },
            section: Section::General,
            errors: Vec::new(),
            test: TestState::NotRun,
            trusted_fingerprint: None,
            running_test: None,
            databases: DatabaseList::Unknown,
            listing: None,
            choosing_client: None,
            run: RunState::NotRun,
            running_command: None,
            url_filled: false,
            stored_password,
            ssh_aliases: Vec::new(),
            loading_aliases: openssh.and_then(|env| {
                let file = env.aliases_from?;
                let home = kerno_core::home::dir();
                let reading = crate::bridge::spawn_blocking(cx, move || {
                    kerno_core::openssh::host_aliases(&file, home.as_deref())
                });
                Some(cx.spawn(async move |this, cx| {
                    let aliases = reading.await;
                    let _ = this.update(cx, |this, cx| {
                        this.ssh_aliases = aliases;
                        this.loading_aliases = None;
                        cx.notify();
                    });
                }))
            }),
            tns: None,
            loading_tns: tns_file.map(|file| Self::read_tns(file, cx)),
            _subscriptions: subscriptions,
        }
    }

    /// Reads `file`'s aliases off the UI thread (D-178).
    fn read_tns(file: std::path::PathBuf, cx: &mut Context<Self>) -> Task<()> {
        let path = file.clone();
        let reading = crate::bridge::spawn_blocking(cx, move || kerno_core::tnsnames::read(&path));
        cx.spawn(async move |this, cx| {
            let aliases = reading.await;
            let _ = this.update(cx, |this, cx| {
                this.tns = Some((file, aliases));
                this.loading_tns = None;
                cx.notify();
            });
        })
    }

    /// Reads another `tnsnames.ora` than the one found (the alias menu's
    /// "Choose a tnsnames.ora…"; the UI tests call it with their file).
    pub(crate) fn use_tns_file(&mut self, file: std::path::PathBuf, cx: &mut Context<Self>) {
        self.loading_tns = Some(Self::read_tns(file, cx));
    }

    /// Fills the fields from a `tnsnames.ora` alias, through the parser a
    /// pasted descriptor goes through: what it refuses is said under Host
    /// and nothing is changed (D-178).
    fn pick_alias(&mut self, alias: TnsAlias, window: &mut Window, cx: &mut Context<Self>) {
        self.errors.retain(|error| error.field != Field::Host);
        let mut form = self.read_form(cx);
        let filled = alias
            .target
            .and_then(|descriptor| form.apply_url(&descriptor).map_err(|error| error.message));
        match filled {
            Ok(()) => {
                if form.name.trim().is_empty() {
                    form.name = alias.name.clone();
                    let name = alias.name.clone();
                    self.inputs
                        .name
                        .update(cx, |input, cx| input.set_value(name, window, cx));
                }
                self.show_form(form, window, cx);
            }
            Err(why) => self.errors.push(FieldError {
                field: Field::Host,
                message: format!("The alias “{}” cannot be used: {why}", alias.name),
            }),
        }
        cx.notify();
    }

    /// Asks for a `tnsnames.ora` to read aliases from.
    fn choose_tns_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picking = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Read its aliases".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picking.await
                && let Some(file) = paths.into_iter().next()
            {
                let _ = this.update(cx, |this, cx| this.use_tns_file(file, cx));
            }
        })
        .detach();
    }

    /// The menu of a `tnsnames.ora`'s aliases beside Oracle's Host field,
    /// with "Choose a tnsnames.ora…" at its end.
    fn tns_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let aliases = match &self.tns {
            Some((_, Ok(aliases))) => aliases.clone(),
            _ => Vec::new(),
        };
        let view = cx.entity();
        Button::new("conn-oracle-alias")
            .outline()
            .dropdown_caret(true)
            .label("tnsnames.ora")
            .tooltip(
                "Fill the fields from an alias of a tnsnames.ora (found in TNS_ADMIN, \
                 ORACLE_HOME/network/admin or ~/.tnsnames.ora, or chosen here)",
            )
            .dropdown_menu(move |mut menu: PopupMenu, _, _| {
                for alias in &aliases {
                    let (view, alias) = (view.clone(), alias.clone());
                    menu = menu.item(
                        PopupMenuItem::new(SharedString::from(alias.name.clone())).on_click(
                            move |_, window, cx| {
                                let alias = alias.clone();
                                view.update(cx, |this, cx| this.pick_alias(alias, window, cx));
                            },
                        ),
                    );
                }
                if !aliases.is_empty() {
                    menu = menu.separator();
                }
                let view = view.clone();
                menu.item(PopupMenuItem::new("Choose a tnsnames.ora…").on_click(
                    move |_, window, cx| {
                        view.update(cx, |this, cx| this.choose_tns_file(window, cx));
                    },
                ))
            })
            .into_any_element()
    }

    /// Where the aliases come from, under Oracle's target choice; nothing
    /// when no file was found (the menu offers to choose one, and its
    /// tooltip says where Kerno looked).
    fn tns_note(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let home = kerno_core::home::dir();
        let (text, problem) = match &self.tns {
            None => return None,
            Some((file, Ok(aliases))) => (
                format!(
                    "{} alias{} in {}: a picked alias fills host, port, service or SID and TLS.",
                    aliases.len(),
                    if aliases.len() == 1 { "" } else { "es" },
                    kerno_core::home::display(file, home.as_deref())
                ),
                false,
            ),
            Some((_, Err(why))) => (format!("tnsnames.ora not read: {why}"), true),
        };
        let note = div()
            .id("conn-oracle-tns")
            .test_support()
            .text_xs()
            .text_color(if problem {
                cx.theme().danger
            } else {
                cx.theme().muted_foreground
            })
            .child(SharedString::from(text.clone()))
            .test_text(text);
        Some(note.into_any_element())
    }

    /// Switches the SSH client, with the fields that follow it.
    fn set_ssh_client(&mut self, client: SshClient, window: &mut Window, cx: &mut Context<Self>) {
        let mut form = self.read_form(cx);
        form.set_ssh_client(client);
        let (port, user) = (&self.inputs.ssh_port, &self.inputs.ssh_user);
        if port.read(cx).value().as_ref() != form.ssh_port {
            let value = form.ssh_port.clone();
            port.update(cx, |input, cx| input.set_value(value, window, cx));
        }
        port.update(cx, |input, cx| {
            input.set_placeholder(ssh_port_placeholder(client), window, cx)
        });
        user.update(cx, |input, cx| {
            input.set_placeholder(ssh_user_placeholder(client), window, cx)
        });
        self.form = form;
        self.test = TestState::NotRun;
        cx.notify();
    }

    /// Drops the databases listed for other values of the fields.
    fn forget_databases(&mut self, cx: &mut Context<Self>) {
        self.listing = None;
        if !matches!(self.databases, DatabaseList::Unknown) {
            self.databases = DatabaseList::Unknown;
            cx.notify();
        }
    }

    /// Lists the server's databases for the Database field. Only when the
    /// user asks for it: it logs in with what the fields hold, and a host
    /// half typed must never be sent a password.
    fn list_databases(&mut self, cx: &mut Context<Self>) {
        let form = ConnectionForm {
            // Not needed to reach the server.
            name: "-".into(),
            ..self.read_form(cx)
        };
        let filled = [&form.host, &form.port, &form.user]
            .iter()
            .all(|value| !value.trim().is_empty());
        let built = if filled { form.build().ok() } else { None };
        let Some((config, secrets)) = built else {
            self.listing = None;
            self.databases = DatabaseList::Incomplete;
            cx.notify();
            return;
        };
        let trusted = self.trusted_fingerprint.clone();
        self.databases = DatabaseList::Loading;
        cx.notify();
        let listing =
            self.connections
                .read(cx)
                .list_databases(config.clone(), secrets, trusted, cx);
        self.listing = Some(cx.spawn(async move |this, cx| {
            let outcome = listing.await;
            let _ = this.update(cx, |this, cx| {
                this.databases = match outcome {
                    Ok(names) => DatabaseList::Listed(names),
                    Err(error) => DatabaseList::Failed(explain(&error.to_string(), &config)),
                };
                cx.notify();
            });
        }));
    }

    /// The form with what the text fields hold now.
    fn read_form(&self, cx: &App) -> ConnectionForm {
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let i = &self.inputs;
        ConnectionForm {
            name: value(&i.name),
            group: value(&i.group),
            host: value(&i.host),
            port: value(&i.port),
            instance: value(&i.instance),
            user: value(&i.user),
            password: value(&i.password),
            database: value(&i.database),
            file: value(&i.file),
            options: i.options.read(cx).value().to_string(),
            default_schema: value(&i.default_schema),
            init_sql: i.init_sql.read(cx).value().to_string(),
            ca_file: value(&i.ca_file),
            cert_file: value(&i.cert_file),
            key_file: value(&i.key_file),
            ssh_host: value(&i.ssh_host),
            ssh_port: value(&i.ssh_port),
            ssh_user: value(&i.ssh_user),
            ssh_password: value(&i.ssh_password),
            ssh_key_file: value(&i.ssh_key_file),
            ssh_key_passphrase: value(&i.ssh_key_passphrase),
            wallet: value(&i.wallet),
            wallet_password: value(&i.wallet_password),
            ssh_agent_socket: value(&i.ssh_agent_socket),
            ssh_keepalive: value(&i.ssh_keepalive),
            ssh_jump: value(&i.ssh_jump),
            command_program: value(&i.command_program),
            command_args: i.command_args.read(cx).value().to_string(),
            command_timeout: value(&i.command_timeout),
            rds_profile: value(&i.rds_profile),
            rds_region: value(&i.rds_region),
            op_reference: value(&i.op_reference),
            ..self.form.clone()
        }
    }

    /// Shows `form` in the fields.
    fn show_form(&mut self, form: ConnectionForm, window: &mut Window, cx: &mut Context<Self>) {
        let mut set = |input: &Entity<InputState>, value: &str| {
            if input.read(cx).value().as_ref() != value {
                let value = value.to_string();
                input.update(cx, |input, cx| input.set_value(value, window, cx));
            }
        };
        let i = &self.inputs;
        set(&i.host, &form.host);
        set(&i.port, &form.port);
        set(&i.instance, &form.instance);
        set(&i.user, &form.user);
        set(&i.password, &form.password);
        set(&i.database, &form.database);
        set(&i.file, &form.file);
        set(&i.wallet, &form.wallet);
        // A file engine has only the General and Advanced tabs.
        if form.engine.is_file() && matches!(self.section, Section::Tls | Section::Ssh) {
            self.section = Section::General;
        }
        let placeholder = database_placeholder(form.engine);
        i.database.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
        let placeholder = url_placeholder(form.engine);
        i.url.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
        let placeholder = user_placeholder(form.engine);
        i.user.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
        let placeholder = ca_placeholder(form.engine);
        i.ca_file.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
        if i.options.read(cx).value().as_ref() != form.options {
            let options = form.options.clone();
            i.options
                .update(cx, |input, cx| input.set_value(options, window, cx));
        }
        self.form = form;
        self.test = TestState::NotRun;
        self.forget_databases(cx);
        cx.notify();
    }

    fn pick_engine(&mut self, engine: Engine, window: &mut Window, cx: &mut Context<Self>) {
        let mut form = self.read_form(cx);
        form.set_engine(engine);
        self.show_form(form, window, cx);
    }

    fn apply_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut url = self.inputs.url.read(cx).value().to_string();
        self.errors.retain(|error| error.field != Field::Url);
        // Fill on an empty field takes the URL in the clipboard: one click
        // pastes and fills (the owner's test of 2026-11-20: "if I click it
        // with nothing, it does not paste what my clipboard holds").
        if url.trim().is_empty() {
            url = cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap_or_default()
                .trim()
                .to_string();
            if !url.contains("://") {
                self.errors.push(FieldError {
                    field: Field::Url,
                    message: NO_URL.into(),
                });
                cx.notify();
                return;
            }
        }
        let mut form = self.read_form(cx);
        match form.apply_url(&url) {
            Ok(()) => {
                self.show_form(form, window, cx);
                self.inputs
                    .url
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.url_filled = true;
            }
            Err(error) => {
                self.errors.push(error);
                cx.notify();
            }
        }
    }

    /// Validates; on failure shows the errors and the first section that has one.
    fn validated(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(kerno_core::ConnectionConfig, Secrets)> {
        match self.read_form(cx).build() {
            Ok(built) => {
                self.errors.clear();
                cx.notify();
                Some(built)
            }
            Err(errors) => {
                if let Some(first) = errors.first() {
                    self.section = section_of(first.field);
                }
                self.errors = errors;
                cx.notify();
                None
            }
        }
    }

    fn run_test(&mut self, cx: &mut Context<Self>) {
        let Some((config, secrets)) = self.validated(cx) else {
            return;
        };
        self.test = TestState::Running;
        let tested = config.clone();
        let password = self.inputs.password.read(cx).value();
        let typed =
            !password.is_empty() && self.stored_password.as_deref() != Some(password.as_ref());
        let testing = self.connections.read(cx).test(
            config,
            secrets,
            self.trusted_fingerprint.clone(),
            typed,
            cx,
        );
        self.running_test = Some(cx.spawn(async move |this, cx| {
            let outcome = testing.await;
            let _ = this.update(cx, |this, cx| {
                this.test = match outcome {
                    Ok(report) => TestState::Passed(report),
                    Err(Error::Ssh(error)) => match *error {
                        SshError::UnknownHostKey {
                            host,
                            port,
                            algorithm,
                            fingerprint,
                        } => TestState::UnknownHost {
                            host,
                            port,
                            algorithm,
                            fingerprint,
                        },
                        other => {
                            TestState::Failed(explain(&Error::from(other).to_string(), &tested))
                        }
                    },
                    Err(error) => TestState::Failed(explain(&error.to_string(), &tested)),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save(&mut self, connect: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((config, secrets)) = self.validated(cx) else {
            return;
        };
        let id = self.editing.clone();
        let trusted = self.trusted_fingerprint.clone();
        self.connections.update(cx, |connections, cx| {
            connections.save(id, config, secrets, trusted, connect, cx);
        });
        window.close_dialog(cx);
    }

    fn browse(
        &mut self,
        input: Entity<InputState>,
        prompt: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picking = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Ok(Some(paths))) = picking.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = input.update_in(cx, |input, window, cx| {
                    input.set_value(path.display().to_string(), window, cx);
                });
            }
        })
        .detach();
    }

    /// "New file…": a save panel, then an empty database at the chosen path.
    /// A file that is there already is kept as it is and opened, never
    /// emptied: the panel's "Replace?" cannot wipe a database.
    fn new_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picking = crate::save_panel::ask(
            crate::save_panel::SaveKind::DatabaseFile,
            None,
            Some("database.db".into()),
            cx,
        );
        let input = self.inputs.file.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = picking.await else {
                return;
            };
            let making = this.update(cx, |_, cx| {
                let path = path.clone();
                crate::bridge::spawn_blocking(cx, move || kerno_sqlite::new_database_file(&path))
            });
            let Ok(making) = making else {
                return;
            };
            let outcome = making.await;
            let _ = input.update_in(cx, |input, window, cx| {
                use gpui_kit::component::notification::Notification;
                match outcome {
                    Ok(made) => {
                        input.set_value(path.display().to_string(), window, cx);
                        if !made {
                            window.push_notification(
                                Notification::info(SharedString::from(format!(
                                    "{} is there already: Kerno opens it as it is, nothing \
                                     was replaced.",
                                    path.display()
                                ))),
                                cx,
                            );
                        }
                    }
                    Err(error) => window.push_notification(
                        Notification::warning(SharedString::from(format!(
                            "Could not make {}: {error}.",
                            path.display()
                        ))),
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    /// The tabs of the engine: a database file has no TLS or SSH tunnel.
    fn sections(&self) -> Vec<(Section, &'static str)> {
        SECTIONS
            .into_iter()
            .filter(|(section, _)| {
                !self.form.engine.is_file()
                    || matches!(section, Section::General | Section::Advanced)
            })
            .collect()
    }

    /// The General tab's fields of a database file: the file, chosen or
    /// made, in place of the server's fields.
    fn render_file(&self, cx: &mut Context<Self>) -> AnyElement {
        let target = self.inputs.file.clone();
        let control = h_flex()
            .gap_2()
            .child(Input::new(&self.inputs.file).id("conn-file").flex_1())
            .child(
                Button::new("conn-file-browse")
                    .outline()
                    .label("Choose…")
                    .tooltip("Open an existing database file")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.browse(target.clone(), "Open", window, cx);
                    })),
            )
            .child(
                Button::new("conn-file-new")
                    .outline()
                    .label("New file…")
                    .tooltip("Make an empty database file")
                    .on_click(cx.listener(|this, _, window, cx| this.new_file(window, cx))),
            );
        self.field("Database file", Some(Field::File), control, cx)
    }

    // Rendering ---------------------------------------------------------------

    fn error_for(&self, field: Field) -> Option<SharedString> {
        self.errors
            .iter()
            .find(|error| error.field == field)
            .map(|error| SharedString::from(error.message.clone()))
    }

    /// A labelled field with its error, if any, underneath.
    /// The existing folders, to fill the folder field. A new folder is
    /// typed there (`Work/Clients`).
    /// The environments of the settings, each with its colour; picking one
    /// for a new connection also sets its read-only default.
    fn environment_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let environments = AppState::get(cx).settings.environments.clone();
        let dark = cx.theme().is_dark();
        let muted = cx.theme().muted_foreground;
        let known = environments
            .iter()
            .any(|def| def.id == self.form.environment);
        let chips = environments
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, def)| {
                let selected = def.id == self.form.environment;
                let dot = def.color(dark).map(|color| {
                    div()
                        .flex_none()
                        .size(px(8.))
                        .rounded_full()
                        .bg(gpui_kit::rgb(color))
                });
                theme::chip(("conn-env", index), selected)
                    .small()
                    .child(
                        h_flex()
                            .gap_1()
                            .children(dot)
                            .child(SharedString::from(def.name.clone())),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.form.environment = def.id.clone();
                        if this.editing.is_none() {
                            this.form.read_only = def.rules.read_only;
                        }
                        cx.notify();
                    }))
            });
        // What the chosen environment does (C5), beside its chips: the
        // General tab is tall already, so the line takes no row of its own.
        let rules = environment::describe(environment::environment(
            &environments,
            &self.form.environment,
        ));
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted)
                            .child("Environment"),
                    )
                    .child(
                        Button::new("conn-env-edit")
                            .ghost()
                            .xsmall()
                            .label("Edit environments…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                crate::settings_view::SettingsView::open(
                                    this.connections.clone(),
                                    crate::settings_view::Section::Environments,
                                    window,
                                    cx,
                                )
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(h_flex().flex_none().gap_1().children(chips))
                    .child(
                        div()
                            .id("conn-env-rules")
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted)
                            .child(SharedString::from(rules.clone()))
                            .test_text(rules),
                    ),
            )
            .when(!known, |this| {
                this.child(
                    div()
                        .id("conn-env-unknown")
                        .test_support()
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(SharedString::from(format!(
                            "Unknown environment “{}”: its rules are local's until you pick one.",
                            self.form.environment
                        ))),
                )
            })
    }

    fn folder_picker(&self, cx: &App) -> impl IntoElement {
        let folders = self.connections.read(cx).folders(cx);
        let input = self.inputs.group.clone();
        Button::new("conn-folder-pick")
            .outline()
            .dropdown_caret(true)
            .tooltip("Pick a folder, or type a new one like Work/Clients")
            .dropdown_menu(move |mut menu: PopupMenu, _, _| {
                for folder in std::iter::once(None).chain(folders.iter().cloned().map(Some)) {
                    let input = input.clone();
                    let label = folder.clone().unwrap_or_else(|| "No folder".into());
                    menu = menu.item(PopupMenuItem::new(SharedString::from(label)).on_click(
                        move |_, window, cx| {
                            let value = folder.clone().unwrap_or_default();
                            input.update(cx, |input, cx| input.set_value(value, window, cx));
                        },
                    ));
                }
                menu
            })
    }

    /// The server's databases, to fill the Database field (still free
    /// text): a button that lists them, then the list to pick from.
    fn database_picker(&self, cx: &Context<Self>) -> AnyElement {
        let DatabaseList::Listed(names) = &self.databases else {
            return Button::new("conn-database-load")
                .outline()
                .label("List…")
                .loading(matches!(self.databases, DatabaseList::Loading))
                .tooltip("Connect with the fields above and list the server's databases")
                .on_click(cx.listener(|this, _, _, cx| this.list_databases(cx)))
                .into_any_element();
        };
        let names = names.clone();
        let input = self.inputs.database.clone();
        Button::new("conn-database-list")
            .outline()
            .dropdown_caret(true)
            .disabled(names.is_empty())
            .tooltip("Pick one of the server's databases")
            .dropdown_menu(move |mut menu: PopupMenu, _, _| {
                for name in &names {
                    let (input, value) = (input.clone(), name.clone());
                    menu = menu.item(
                        PopupMenuItem::new(SharedString::from(name.clone())).on_click(
                            move |_, window, cx| {
                                let value = value.clone();
                                input.update(cx, |input, cx| input.set_value(value, window, cx));
                            },
                        ),
                    );
                }
                menu
            })
            .into_any_element()
    }

    /// PostgreSQL: which databases the tree shows (K62), DBeaver's "Show
    /// all databases" as a choice of three.
    fn databases_shown_picker(&self, cx: &Context<Self>) -> impl IntoElement {
        let chosen = self.form.databases_shown;
        let view = cx.entity();
        Button::new("conn-databases-shown")
            .outline()
            .dropdown_caret(true)
            .label(SharedString::from(format!(
                "Databases shown: {}",
                chosen.label()
            )))
            .tooltip("Which of the server's databases the tree and the database pickers show")
            .dropdown_menu(move |mut menu: PopupMenu, _, _| {
                for option in DatabasesShown::ALL {
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(option.label())
                            .checked(option == chosen)
                            .on_click(move |_, _, cx| {
                                view.update(cx, |this, cx| {
                                    this.form.databases_shown = option;
                                    cx.notify();
                                })
                            }),
                    );
                }
                menu
            })
    }

    /// What the listing of the databases found, under the field.
    fn render_databases(&self, cx: &App) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        match &self.databases {
            DatabaseList::Unknown | DatabaseList::Listed(_) => div().into_any_element(),
            DatabaseList::Incomplete => div()
                .id("conn-database-incomplete")
                .test_support()
                .text_xs()
                .text_color(muted)
                .child("Fill in the host, the port and the user to list the databases.")
                .into_any_element(),
            DatabaseList::Loading => div()
                .id("conn-database-loading")
                .test_support()
                .text_xs()
                .text_color(muted)
                .child("Listing the server's databases…")
                .into_any_element(),
            DatabaseList::Failed(explained) => {
                let text = format!(
                    "The databases could not be listed. {} {}",
                    explained.headline, explained.next_step
                );
                let text = SharedString::from(text.trim_end().to_string());
                div()
                    .id("conn-database-failed")
                    .test_support()
                    .text_xs()
                    .text_color(muted)
                    .child(text.clone())
                    .test_text(text)
                    .into_any_element()
            }
        }
    }

    fn field(
        &self,
        label: &'static str,
        error: Option<Field>,
        control: impl IntoElement,
        cx: &App,
    ) -> AnyElement {
        let message = error.and_then(|field| self.error_for(field));
        v_flex()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(control)
            .when_some(message, |this, message| {
                this.child(
                    div()
                        .id("conn-field-error")
                        .test_support()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(message.clone())
                        .test_text(message),
                )
            })
            .into_any_element()
    }

    fn file_field(
        &self,
        label: &'static str,
        field: Field,
        id: &'static str,
        input: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = input.clone();
        let control = h_flex()
            .gap_2()
            .child(Input::new(input).id(id).flex_1())
            .child(
                Button::new(SharedString::from(format!("{id}-browse")))
                    .outline()
                    .label("Browse…")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.browse(target.clone(), "Choose", window, cx);
                    })),
            );
        self.field(label, Some(field), control, cx)
    }

    fn render_engines(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let filter = self.inputs.engine_filter.read(cx).value().to_lowercase();
        let engines: Vec<Engine> = Engine::ALL
            .into_iter()
            .filter(|engine| {
                let words = format!(
                    "{} {}",
                    engine.label(),
                    card_subtitle(*engine).unwrap_or_default()
                );
                words.to_lowercase().contains(filter.trim())
            })
            .collect();
        let theme = cx.theme();
        v_flex()
            .gap_2()
            .child(
                Input::new(&self.inputs.engine_filter)
                    .id("engine-filter")
                    .small(),
            )
            .when(engines.is_empty(), |this| {
                this.child(div().text_sm().text_color(theme.muted_foreground).child(
                    "No engine matches. Kerno speaks PostgreSQL, MySQL, MariaDB, SQLite, \
                             SQL Server, Oracle, and Redis and Valkey.",
                ))
            })
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    // A card with a subtitle (Redis) is taller: the others
                    // of its row take its height.
                    .items_stretch()
                    .children(engines.into_iter().map(|engine| {
                        let selected = engine == self.form.engine;
                        h_flex()
                            .id(SharedString::from(format!("engine-{}", engine_key(engine))))
                            .test_support()
                            // Four engines on one row of the 720 px dialog;
                            // a card with its Preview tag grows to hold it.
                            .min_w(px(152.))
                            .p_2()
                            .gap_2()
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(if selected {
                                theme.primary
                            } else {
                                theme.border
                            })
                            .when(selected, |this| this.bg(theme.accent))
                            .cursor_pointer()
                            .hover(|style| style.bg(theme.accent))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.pick_engine(engine, window, cx)
                            }))
                            .child(
                                // The engine's own logo, with clear space around it;
                                // where the vendor allows none, the glyph says why (D-183).
                                div()
                                    .id(SharedString::from(format!(
                                        "engine-glyph-{}",
                                        engine_key(engine)
                                    )))
                                    .test_support()
                                    .flex_none()
                                    .p_1()
                                    .when_some(crate::engine_logo::no_logo(engine), |this, why| {
                                        this.aria_description(why).tooltip(move |window, cx| {
                                            gpui_kit::component::tooltip::Tooltip::new(why)
                                                .build(window, cx)
                                        })
                                    })
                                    .child(engine_logo(engine, px(24.), cx)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_sm().child(engine.label()))
                                    .children(card_subtitle(engine).map(|line| {
                                        div()
                                            .id(SharedString::from(format!(
                                                "engine-subtitle-{}",
                                                engine_key(engine)
                                            )))
                                            .test_support()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(line)
                                            .test_text(line)
                                    })),
                            )
                            .when(crate::engine_logo::is_preview(engine), |this| {
                                this.child(preview_tag(engine, cx))
                            })
                    })),
            )
    }

    fn render_general(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let store = &AppState::get(cx).secrets;
        let saved_in = store.is_persistent().then(|| store.name());
        let swatch = |key: Option<&'static str>, cx: &mut Context<Self>| {
            let id = SharedString::from(format!("color-{}", key.unwrap_or("none")));
            theme::swatch(id, key, self.form.color.as_deref() == key, cx).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.form.color = key.map(str::to_string);
                    cx.notify();
                },
            ))
        };
        let mut swatches = vec![swatch(None, cx)];
        for (key, _, _) in theme::TAG_COLORS {
            swatches.push(swatch(Some(key), cx));
        }
        let environments = self.environment_picker(cx).into_any_element();
        // A database file: the file in place of the server's fields, which
        // are hidden, not disabled (D-102).
        let file_engine = self.form.engine.is_file();
        let oracle = self.form.engine == Engine::Oracle;
        let password = (!file_engine).then(|| self.render_password(saved_in, cx));
        let file_field = file_engine.then(|| self.render_file(cx));

        v_flex()
            .gap_3()
            .when(!file_engine, |this| {
                this.child(
                // The hint sits on the label's line: the dialog grows no
                // taller (its buttons stay in a short window).
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_baseline()
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Fill from a connection URL"),
                            )
                            .child({
                                let hint = SharedString::from(if self.url_filled {
                                    URL_FILLED
                                } else {
                                    URL_HINT
                                });
                                div()
                                    .id("conn-url-hint")
                                    .test_support()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(hint.clone())
                                    .test_text(hint)
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Input::new(&self.inputs.url).id("conn-url").flex_1())
                            .child(
                                Button::new("conn-url-apply")
                                    .outline()
                                    .label("Fill")
                                    .tooltip(
                                        "Fill the fields below from the URL typed here, or from \
                                         the clipboard when this is empty; the fields it does \
                                         not name keep their values",
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.apply_url(window, cx)
                                    })),
                            ),
                    )
                    .children(self.error_for(Field::Url).map(|message| {
                        div()
                            .id("conn-field-error")
                            .test_support()
                            .text_xs()
                            .text_color(cx.theme().danger)
                            .child(message)
                    })),
            )
            })
            .child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(div().flex_1().min_w_0().child(self.field(
                        "Name",
                        None,
                        Input::new(&self.inputs.name).id("conn-name"),
                        cx,
                    )))
                    .child(
                        div().w(px(240.)).child(
                            self.field(
                                "Folder",
                                None,
                                h_flex()
                                    .gap_1()
                                    .child(Input::new(&self.inputs.group).id("conn-group").flex_1())
                                    .child(self.folder_picker(cx)),
                                cx,
                            ),
                        ),
                    )
                    .child(self.field("Colour", None, h_flex().gap_1().children(swatches), cx)),
            )
            .child(environments)
            .children(file_field)
            .when(!file_engine, |this| {
                this.child(
                    h_flex()
                        .gap_3()
                        .items_start()
                        // `min_w_0`: an alias's refusal wraps under the field
                        // rather than widening the row past the dialog.
                        .child(
                            div().flex_1().min_w_0().child(
                                self.field(
                                    "Host",
                                    Some(Field::Host),
                                    h_flex()
                                        .gap_1()
                                        .child(
                                            Input::new(&self.inputs.host).id("conn-host").flex_1(),
                                        )
                                        .when(oracle, |this| this.child(self.tns_picker(cx))),
                                    cx,
                                ),
                            ),
                        )
                        // A named instance, found through SQL Browser; also
                        // split from `host\INSTANCE` typed in Host.
                        .when(self.form.engine == Engine::SqlServer, |this| {
                            this.child(div().w(px(180.)).child(self.field(
                                "Instance",
                                Some(Field::Instance),
                                Input::new(&self.inputs.instance).id("conn-instance"),
                                cx,
                            )))
                        })
                        .child(div().w(px(120.)).child(self.field(
                            "Port",
                            Some(Field::Port),
                            Input::new(&self.inputs.port).id("conn-port"),
                            cx,
                        ))),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .items_start()
                        .child(div().flex_1().child(self.field(
                            "User",
                            Some(Field::User),
                            Input::new(&self.inputs.user).id("conn-user"),
                            cx,
                        )))
                        .when(!self.form.password_choice.runs_a_command(), |this| {
                            this.child(
                                div().flex_1().child(
                                    self.field(
                                        "Password",
                                        None,
                                        Input::new(&self.inputs.password)
                                            .id("conn-password")
                                            .mask_toggle(),
                                        cx,
                                    ),
                                ),
                            )
                        }),
                )
                .children(password)
                .when(oracle, |this| this.child(self.render_oracle_target(cx)))
                .child(
                    self.field(
                        match (oracle, self.form.oracle_sid) {
                            (false, _) => "Database",
                            (true, false) => "Service name",
                            (true, true) => "SID",
                        },
                        Some(Field::Database),
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().flex_1().child(
                                        Input::new(&self.inputs.database).id("conn-database"),
                                    ))
                                    // Oracle's databases are listed once
                                    // connected to one: its service. A
                                    // Redis database is a number: no list.
                                    .when(!oracle && self.form.engine.is_sql(), |this| {
                                        this.child(self.database_picker(cx))
                                    })
                                    // Beside the field, not under it: the
                                    // tab grows no taller (K56).
                                    .when(self.form.engine == Engine::Postgres, |this| {
                                        this.child(self.databases_shown_picker(cx))
                                    }),
                            )
                            .child(self.render_databases(cx)),
                        cx,
                    ),
                )
            })
            .child(
                Switch::new("conn-read-only")
                    .label(if file_engine {
                        "Read-only: block writes here and open the file for reading only"
                    } else if matches!(self.form.engine, Engine::SqlServer | Engine::Redis) {
                        // No read-only session on SQL Server (D-154) or Redis
                        // (D-162).
                        "Read-only: Kerno refuses here what it reads as a write"
                    } else if oracle {
                        // Oracle 23ai's session; none before it (D-155).
                        "Read-only: Kerno refuses writes here, and Oracle 23ai opens a read-only \
                         session"
                    } else {
                        "Read-only: block writes here and open sessions read-only on the server"
                    })
                    .checked(self.form.read_only)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.form.read_only = *checked;
                        cx.notify();
                    })),
            )
            // What read-only means for Redis, said where it is switched.
            .when(self.form.engine == Engine::Redis, |this| {
                this.child(
                    div()
                        .id("conn-redis-read-only")
                        .test_support()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(REDIS_READ_ONLY)
                        .test_text(REDIS_READ_ONLY),
                )
            })
            .when_some(self.read_only_limit(cx), |this, limit| {
                this.child(
                    div()
                        .id("conn-read-only-limit")
                        .test_support()
                        .w_full()
                        .text_xs()
                        .text_color(cx.theme().warning)
                        .child(limit)
                        .test_text(limit),
                )
            })
    }

    /// Oracle: whether the Database field is a service name or a SID, and
    /// the role of an administrative connection (D-163).
    fn render_oracle_target(&self, cx: &mut Context<Self>) -> AnyElement {
        let role = self.form.role.clone();
        let view = cx.entity();
        // What the role is, said under it once picked (D-168).
        let note = (!role.is_empty()).then(|| {
            let note = format!(
                "{} Every write on it is asked twice, as on production, whatever its \
                 environment.",
                kerno_core::environment::role_note(&role)
            );
            div()
                .id("conn-oracle-role-note")
                .test_support()
                .text_xs()
                .text_color(cx.theme().warning)
                .child(SharedString::from(note.clone()))
                .test_text(note)
        });
        let choices = h_flex()
            .id("conn-oracle-target")
            .test_support()
            .gap_3()
            .items_center()
            .child(
                RadioGroup::horizontal("conn-oracle-target-choice")
                    .children(["Service name", "SID"])
                    .selected_index(Some(usize::from(self.form.oracle_sid)))
                    .on_click(cx.listener(|this, index: &usize, _, cx| {
                        this.form.oracle_sid = *index == 1;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("conn-oracle-role")
                    .outline()
                    .dropdown_caret(true)
                    .label(SharedString::from(match role.as_str() {
                        "" => "Role: none".to_string(),
                        role => format!("Role: {role}"),
                    }))
                    .tooltip(
                        "SYSDBA or SYSOPER: an administrative connection, as SQL*Plus's AS SYSDBA",
                    )
                    .dropdown_menu(move |mut menu: PopupMenu, _, _| {
                        for option in ORACLE_ROLES {
                            let view = view.clone();
                            menu = menu.item(
                                PopupMenuItem::new(if option.is_empty() { "None" } else { option })
                                    .checked(option == role)
                                    .on_click(move |_, _, cx| {
                                        view.update(cx, |this, cx| {
                                            this.form.role = option.to_string();
                                            cx.notify();
                                        })
                                    }),
                            );
                        }
                        menu
                    }),
            );
        v_flex()
            .gap_1()
            .child(choices)
            .children(note)
            .children(self.tns_note(cx))
            .into_any_element()
    }

    /// What a careful connection (read-only, or an environment that asks
    /// before writes) says of how far Kerno's refusal goes, on the servers
    /// where it is less than it sounds (D-158, D-163).
    fn read_only_limit(&self, cx: &App) -> Option<&'static str> {
        let limit = match self.form.engine {
            Engine::SqlServer => SQL_SERVER_READ_ONLY,
            Engine::Oracle => ORACLE_READ_ONLY,
            _ => return None,
        };
        let environments = &AppState::get(cx).settings.environments;
        let rules = &environment::environment(environments, &self.form.environment).rules;
        (self.form.read_only || rules.read_only || rules.confirm_writes_twice).then_some(limit)
    }

    /// Where the password comes from (J3), as DBeaver's Authentication
    /// list: the choice beside the fields of each, the command line as it
    /// will run with "Run now", and its confirmation when it came from an
    /// imported file. Kept to a few lines: the General tab is tall already.
    fn render_password(
        &self,
        saved_in: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let choice = self.form.password_choice;
        let engine = self.form.engine;
        let view = cx.entity();
        let picker = Button::new("conn-password-source")
            .outline()
            .label(choice.label(saved_in))
            .dropdown_caret(true)
            .tooltip("Where the password comes from")
            .dropdown_menu(move |mut menu: PopupMenu, _, _| {
                for option in PasswordChoice::choices(engine) {
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(option.label(saved_in))
                            .checked(option == choice)
                            .on_click(move |_, _, cx| {
                                view.update(cx, |this, cx| {
                                    this.form.set_password_choice(option);
                                    this.run = RunState::NotRun;
                                    cx.notify();
                                })
                            }),
                    );
                }
                // Where a user of SQL Server looks for them (D-158).
                if engine == Engine::SqlServer {
                    menu = menu.separator().item(
                        PopupMenuItem::new("Windows authentication and Kerberos: not available")
                            .disabled(true),
                    );
                }
                menu
            });
        let theme = cx.theme();
        let (muted, warning, success) = (theme.muted_foreground, theme.warning, theme.success);
        let mono = theme.mono_font_family.clone();
        let note = |id: &'static str, text: String, color| {
            div()
                .id(id)
                .test_support()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(color)
                .child(text.clone())
                .test_text(text)
        };
        // Windows: libpq's file is in %APPDATA%, and MySQL has no per-user
        // option file there that Kerno reads (D-136).
        let file = match self.form.engine {
            Engine::Postgres if cfg!(windows) => Some(r"%APPDATA%\postgresql\pgpass.conf"),
            Engine::Postgres => Some("~/.pgpass"),
            Engine::MySql | Engine::MariaDb if cfg!(windows) => None,
            Engine::MySql | Engine::MariaDb => Some("~/.my.cnf"),
            // Not drawn for a database file, which has no password.
            Engine::Sqlite => None,
            // SQL Server's clients keep no password file of the user's.
            Engine::SqlServer => None,
            // Oracle's clients keep their passwords in a wallet (K89).
            Engine::Oracle => None,
            // Redis has no password file (K90).
            Engine::Redis => None,
        };
        let fields = match choice {
            PasswordChoice::Keychain => note(
                "conn-password-hint",
                match file {
                    Some(file) => format!(
                        "Left empty, Kerno reads {file}, as the {} tools do.",
                        self.form.engine.label()
                    ),
                    None if engine == Engine::SqlServer => SQL_LOGIN_ONLY.into(),
                    None if engine == Engine::Oracle => ORACLE_PASSWORD_HINT.into(),
                    None => "Left empty, Kerno connects without a password.".into(),
                },
                muted,
            )
            .into_any_element(),
            PasswordChoice::Ask => note(
                "conn-password-hint",
                "Kerno will ask for the password each time it connects.".into(),
                muted,
            )
            .into_any_element(),
            PasswordChoice::Command | PasswordChoice::EntraToken => h_flex()
                .gap_2()
                .flex_1()
                .child(
                    Input::new(&self.inputs.command_program)
                        .id("conn-password-program")
                        .flex_1(),
                )
                .child(
                    div().w(px(72.)).child(
                        Input::new(&self.inputs.command_timeout)
                            .id("conn-password-timeout")
                            .suffix("s"),
                    ),
                )
                .into_any_element(),
            // Each field with its small label, as the dialog's others.
            PasswordChoice::RdsIam => {
                let labelled = |label: &'static str, input: Input| {
                    v_flex()
                        .flex_1()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(muted)
                                .child(label),
                        )
                        .child(input)
                };
                h_flex()
                    .gap_2()
                    .flex_1()
                    .child(labelled(
                        "Region",
                        Input::new(&self.inputs.rds_region).id("conn-rds-region"),
                    ))
                    .child(labelled(
                        "Profile",
                        Input::new(&self.inputs.rds_profile).id("conn-rds-profile"),
                    ))
                    .into_any_element()
            }
            PasswordChoice::OnePassword => Input::new(&self.inputs.op_reference)
                .id("conn-op-reference")
                .flex_1()
                .into_any_element(),
        };
        let errors = [
            Field::PasswordSource,
            Field::PasswordProgram,
            Field::PasswordTimeout,
            Field::RdsRegion,
            Field::OpReference,
        ]
        .into_iter()
        .find_map(|field| self.error_for(field));
        let mut block = v_flex().gap_1().child(
            self.field(
                "Password from",
                None,
                // Beside labelled fields, the picker lines up with them.
                h_flex()
                    .gap_2()
                    .when(choice == PasswordChoice::RdsIam, |row| row.items_end())
                    .child(picker)
                    .child(fields),
                cx,
            ),
        );
        if choice.takes_a_command_line() {
            block = block.child(Textarea::new(&self.inputs.command_args));
        }
        if let Some(message) = errors {
            block = block.child(
                div()
                    .id("conn-field-error")
                    .test_support()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(message),
            );
        }
        if !choice.runs_a_command() {
            return block.into_any_element();
        }
        let form = self.read_form(cx);
        let line = format!("Runs: {}", form.command_display().unwrap_or_default());
        let unconfirmed = form.command_unconfirmed;
        let running = matches!(self.run, RunState::Running);
        let printed = match &self.run {
            RunState::Printed(length) => Some(note(
                "conn-password-run-result",
                format!(
                    "printed {length} character{} (not shown)",
                    if *length == 1 { "" } else { "s" }
                ),
                success,
            )),
            _ => None,
        };
        // The whole line, wrapped, never cut: it is what the user confirms.
        block = block
            .child(
                div()
                    .id("conn-password-command-line")
                    .test_support()
                    .w_full()
                    .text_xs()
                    .font_family(mono)
                    .child(line.clone())
                    .test_text(line),
            )
            // The token goes over TLS only: say what the SSL tab now holds.
            .when(choice == PasswordChoice::RdsIam, |block| {
                let text = match form.tls_mode {
                    TlsMode::Disable | TlsMode::Prefer => "AWS RDS IAM sends its token over TLS \
                                                            only: choose “require” on the SSL / \
                                                            TLS tab."
                        .to_string(),
                    TlsMode::Require => "TLS is required for an IAM token: the SSL mode was set \
                                         to “require” (SSL / TLS tab)."
                        .to_string(),
                    mode => format!(
                        "TLS is required for an IAM token: the SSL mode stays “{}”.",
                        mode.as_str()
                    ),
                };
                block.child(note("conn-rds-tls", text, muted))
            })
            .when(choice == PasswordChoice::EntraToken, |block| {
                block.child(note("conn-entra-note", ENTRA_NOTE.into(), muted))
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("conn-password-run")
                            .outline()
                            .xsmall()
                            .label("Run now")
                            .loading(running)
                            .disabled(running || unconfirmed)
                            .on_click(cx.listener(|this, _, _, cx| this.run_command(cx))),
                    )
                    .children(printed),
            );
        if let RunState::Failed(explained) = &self.run {
            block = block.child(render_failure("conn-password-run-failed", explained, cx));
        }
        if unconfirmed {
            block = block.child(
                h_flex()
                    .id("conn-password-unconfirmed")
                    .test_support()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(warning)
                            .child("From an imported file: it runs only once you confirm it."),
                    )
                    .child(
                        Button::new("conn-password-confirm")
                            .outline()
                            .xsmall()
                            .label("I trust this command")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.form.command_unconfirmed = false;
                                cx.notify();
                            })),
                    ),
            );
        }
        block.into_any_element()
    }

    /// Runs the password command once and reports how long its output is
    /// (the output itself is dropped at once, off the UI thread).
    fn run_command(&mut self, cx: &mut Context<Self>) {
        let Some((config, _)) = self.validated(cx) else {
            return;
        };
        let env = self.connections.read(cx).password_env().cloned();
        let tested = config.clone();
        self.run = RunState::Running;
        let running = crate::bridge::spawn(cx, async move {
            // The core's own path: an unconfirmed command does not run.
            let resolved = kerno_core::password::resolve(&config, None, None, env.as_ref()).await?;
            Ok::<_, Error>(
                resolved
                    .password
                    .map_or(0, |printed| printed.expose().chars().count()),
            )
        });
        self.running_command = Some(cx.spawn(async move |this, cx| {
            let outcome = running.await;
            let _ = this.update(cx, |this, cx| {
                this.run = match outcome {
                    Ok(length) => RunState::Printed(length),
                    Err(error) => RunState::Failed(explain(&error.to_string(), &tested)),
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_tls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = TlsMode::ALL
            .iter()
            .position(|mode| *mode == self.form.tls_mode);
        let sql_server = self.form.engine == Engine::SqlServer;
        let oracle = self.form.engine == Engine::Oracle;
        let redis = self.form.engine == Engine::Redis;
        let explanation = match (self.form.tls_mode, sql_server) {
            // What Oracle's driver does with each level (D-155).
            (TlsMode::Disable | TlsMode::Prefer, _) if oracle => {
                "Plain TCP: statements and rows travel unencrypted. Oracle's TLS (TCPS) listens \
                 on a port of its own, so prefer has nothing to try first."
            }
            (_, _) if oracle => {
                "TCPS, on the server's TCPS port (often 2484). Oracle's driver checks the \
                 certificate and the host name at every TLS level: require and verify-ca are \
                 verify-full here."
            }
            // What Redis's driver does with each level (D-162): TLS has a
            // port of its own, and a plain connection never turns to TLS.
            (TlsMode::Disable, _) if redis => {
                "Never use TLS: the password and every key and value travel unencrypted."
            }
            (TlsMode::Prefer, _) if redis => {
                "No TLS, as disable: a Redis server cannot turn a plain connection into TLS. \
                 Choose require (or a verifying mode) for TLS."
            }
            (TlsMode::Require, _) if redis => {
                "TLS, on the port the server gives it (its own, not the plain one: set it on the \
                 General tab). The certificate is not checked."
            }
            (TlsMode::VerifyCa, _) if redis => {
                "TLS on the server's TLS port, and a certificate signed by the CA file below or a \
                 trusted authority. The host name is not checked."
            }
            // What SQL Server's driver does with each level (D-154).
            (TlsMode::Disable, true) => {
                "Never use TLS: the login, its password included, is sent unencrypted (unless \
                 the server forces encryption)."
            }
            (TlsMode::Prefer | TlsMode::Require, true) => {
                "TLS for the whole session. The certificate is not checked."
            }
            (TlsMode::VerifyCa, true) => {
                "Require TLS and a certificate signed by the CA file below or a trusted \
                 authority. SQL Server's driver checks the host name too: verify-ca is \
                 verify-full here."
            }
            (TlsMode::Disable, false) => "Never use TLS.",
            (TlsMode::Prefer, false) => {
                "Use TLS when the server offers it. The certificate is not checked."
            }
            (TlsMode::Require, false) => "Require TLS. The certificate is not checked.",
            (TlsMode::VerifyCa, false) => {
                "Require TLS and a certificate signed by a trusted authority."
            }
            (TlsMode::VerifyFull, _) => {
                "As verify-ca, and the certificate must match the host name."
            }
        };
        v_flex()
            .gap_3()
            .child(
                self.field(
                    "Mode",
                    None,
                    RadioGroup::horizontal("conn-tls-mode")
                        .children(TlsMode::ALL.map(TlsMode::as_str))
                        .selected_index(mode)
                        .on_click(cx.listener(|this, index: &usize, _, cx| {
                            if let Some(mode) = TlsMode::ALL.get(*index) {
                                this.form.tls_mode = *mode;
                                cx.notify();
                            }
                        })),
                    cx,
                ),
            )
            .child(
                div()
                    .id("conn-tls-explanation")
                    .test_support()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(explanation)
                    .test_text(explanation),
            )
            .when(oracle, |this| {
                this.child(
                    div()
                        .id("conn-tls-oracle-files")
                        .test_support()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(ORACLE_TLS_FILES)
                        .test_text(ORACLE_TLS_FILES),
                )
            })
            .when(sql_server, |this| {
                this.child(
                    div()
                        .id("conn-tls-ca-one")
                        .test_support()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SQL_SERVER_CA_FILE)
                        .test_text(SQL_SERVER_CA_FILE),
                )
            })
            .child(self.file_field(
                "CA certificate",
                Field::CaFile,
                "conn-ca-file",
                &self.inputs.ca_file,
                cx,
            ))
            .child(self.file_field(
                "Client certificate",
                Field::CertFile,
                "conn-cert-file",
                &self.inputs.cert_file,
                cx,
            ))
            .child(self.file_field(
                "Client key",
                Field::KeyFile,
                "conn-key-file",
                &self.inputs.key_file,
                cx,
            ))
            .when(oracle, |this| {
                let target = self.inputs.wallet.clone();
                this.child(
                    self.field(
                        "Wallet folder",
                        None,
                        h_flex()
                            .gap_2()
                            .child(Input::new(&self.inputs.wallet).id("conn-wallet").flex_1())
                            .child(
                                Button::new("conn-wallet-browse")
                                    .outline()
                                    .label("Browse…")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.browse_folder(target.clone(), window, cx);
                                    })),
                            ),
                        cx,
                    ),
                )
                .child(
                    self.field(
                        "Wallet password",
                        None,
                        Input::new(&self.inputs.wallet_password)
                            .id("conn-wallet-password")
                            .mask_toggle(),
                        cx,
                    ),
                )
            })
    }

    /// Picks a folder for `input` (Oracle's wallet folder).
    fn browse_folder(
        &mut self,
        input: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picking = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Use this wallet".into()),
        });
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Ok(Some(paths))) = picking.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = input.update_in(cx, |input, window, cx| {
                    input.set_value(path.display().to_string(), window, cx);
                });
            }
        })
        .detach();
    }

    fn render_ssh(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let client = self.form.ssh_client;
        let openssh = client == SshClient::OpenSsh;
        let found = self.connections.read(cx).openssh().is_some();
        let choices = SshAuthKind::choices(client);
        let auth = choices.iter().position(|kind| *kind == self.form.ssh_auth);
        let enabled = self.form.ssh_enabled;
        let clients = [SshClient::OpenSsh, SshClient::Builtin];
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_3()
            .child(
                Switch::new("conn-ssh-enabled")
                    .label("Reach the database through an SSH server")
                    .checked(enabled)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.form.ssh_enabled = *checked;
                        cx.notify();
                    })),
            )
            .when(enabled, |this| {
                this.child(
                    self.field(
                        "Client",
                        None,
                        RadioGroup::horizontal("conn-ssh-client")
                            .children(["OpenSSH (your ~/.ssh/config)", "Built-in"])
                            .selected_index(clients.iter().position(|c| *c == client))
                            .on_click(cx.listener(move |this, index: &usize, window, cx| {
                                if let Some(client) = clients.get(*index) {
                                    this.set_ssh_client(*client, window, cx);
                                }
                            })),
                        cx,
                    ),
                )
                // Windows: which ssh.exe runs, never one from PATH (K69).
                .when_some(
                    self.connections
                        .read(cx)
                        .openssh()
                        .filter(|_| openssh && cfg!(windows))
                        .map(|env| format!("Runs {}", env.ssh.display())),
                    |this, runs| {
                        this.child(
                            div()
                                .id("conn-ssh-openssh-path")
                                .test_support()
                                .text_xs()
                                .text_color(muted)
                                .child(runs),
                        )
                    },
                )
                .when(openssh && !found, |this| {
                    this.child(
                        div()
                            .id("conn-ssh-openssh-missing")
                            .test_support()
                            .text_xs()
                            .text_color(cx.theme().warning)
                            .child(format!("{}.", kerno_core::openssh::NOT_FOUND)),
                    )
                })
                .child(
                    h_flex()
                        .gap_3()
                        .items_start()
                        .child(
                            div().flex_1().child(
                                self.field(
                                    if openssh {
                                        "SSH host or alias"
                                    } else {
                                        "SSH host"
                                    },
                                    Some(Field::SshHost),
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            Input::new(&self.inputs.ssh_host)
                                                .id("conn-ssh-host")
                                                .flex_1(),
                                        )
                                        .when(openssh && !self.ssh_aliases.is_empty(), |this| {
                                            this.child(self.alias_picker())
                                        }),
                                    cx,
                                ),
                            ),
                        )
                        .child(div().w(px(120.)).child(self.field(
                            "Port",
                            Some(Field::SshPort),
                            Input::new(&self.inputs.ssh_port).id("conn-ssh-port"),
                            cx,
                        ))),
                )
                .child(self.field(
                    "SSH user",
                    Some(Field::SshUser),
                    Input::new(&self.inputs.ssh_user).id("conn-ssh-user"),
                    cx,
                ))
                .when(openssh, |this| {
                    this.child(self.field(
                        "Jump host",
                        Some(Field::SshJump),
                        Input::new(&self.inputs.ssh_jump).id("conn-ssh-jump"),
                        cx,
                    ))
                })
                .child(
                    self.field(
                        "Authentication",
                        Some(Field::SshAuth),
                        RadioGroup::horizontal("conn-ssh-auth")
                            .children(choices.iter().map(|kind| kind.label_for(client)))
                            .selected_index(auth)
                            .on_click(cx.listener(move |this, index: &usize, _, cx| {
                                if let Some(kind) = choices.get(*index) {
                                    this.form.ssh_auth = *kind;
                                    cx.notify();
                                }
                            })),
                        cx,
                    ),
                )
                .map(|this| match self.form.ssh_auth {
                    SshAuthKind::Agent => this.child(self.field(
                        "Agent socket",
                        Some(Field::SshAgentSocket),
                        Input::new(&self.inputs.ssh_agent_socket).id("conn-ssh-agent-socket"),
                        cx,
                    )),
                    SshAuthKind::Password => this.child(
                        self.field(
                            "SSH password",
                            None,
                            Input::new(&self.inputs.ssh_password)
                                .id("conn-ssh-password")
                                .mask_toggle(),
                            cx,
                        ),
                    ),
                    SshAuthKind::KeyFile => this
                        .child(self.file_field(
                            "Private key",
                            Field::SshKeyFile,
                            "conn-ssh-key-file",
                            &self.inputs.ssh_key_file,
                            cx,
                        ))
                        .child(
                            self.field(
                                "Key passphrase",
                                None,
                                Input::new(&self.inputs.ssh_key_passphrase)
                                    .id("conn-ssh-key-passphrase")
                                    .mask_toggle(),
                                cx,
                            ),
                        ),
                })
                .child(div().w(px(200.)).child(self.field(
                    "Keep-alive (seconds, 0 for none)",
                    Some(Field::SshKeepalive),
                    Input::new(&self.inputs.ssh_keepalive).id("conn-ssh-keepalive"),
                    cx,
                )))
                .when(openssh, |this| {
                    this.child(div().text_xs().text_color(muted).child(
                        "Empty fields come from your SSH configuration. OpenSSH checks host keys \
                         against your known_hosts; a key you trust here is added there.",
                    ))
                })
            })
    }

    /// The aliases of the user's SSH configuration, to fill the host field
    /// (still free text).
    fn alias_picker(&self) -> AnyElement {
        let aliases = self.ssh_aliases.clone();
        let input = self.inputs.ssh_host.clone();
        Button::new("conn-ssh-host-list")
            .outline()
            .dropdown_caret(true)
            .tooltip("Pick a Host of your SSH configuration")
            .dropdown_menu(move |mut menu: PopupMenu, _, _| {
                for alias in &aliases {
                    let (input, value) = (input.clone(), alias.clone());
                    menu = menu.item(
                        PopupMenuItem::new(SharedString::from(alias.clone())).on_click(
                            move |_, window, cx| {
                                let value = value.clone();
                                input.update(cx, |input, cx| input.set_value(value, window, cx));
                            },
                        ),
                    );
                }
                menu
            })
            .into_any_element()
    }

    fn render_advanced(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let commit_mode = COMMIT_MODES
            .iter()
            .position(|(mode, _)| *mode == self.form.auto_commit);
        // Redis runs no SQL: no query tabs, bootstrap statements or client
        // tools (D-164); its options only.
        let sql = self.form.engine.is_sql();
        v_flex()
            .gap_3()
            .when(sql, |this| this.child(
                self.field(
                    "New query tabs start in",
                    None,
                    RadioGroup::horizontal("conn-commit-mode")
                        .children(COMMIT_MODES.map(|(_, label)| label))
                        .selected_index(commit_mode)
                        .on_click(cx.listener(|this, index: &usize, _, cx| {
                            if let Some((mode, _)) = COMMIT_MODES.get(*index) {
                                this.form.auto_commit = *mode;
                                cx.notify();
                            }
                        })),
                    cx,
                ),
            ))
            .when(self.form.engine == Engine::Postgres, |this| {
                this.child(self.field(
                    "Default schema (search_path of every session)",
                    None,
                    Input::new(&self.inputs.default_schema).id("conn-default-schema"),
                    cx,
                ))
            })
            // A database file: the commit mode only. No bootstrap, client
            // tools or driver options (D-102).
            .when(!self.form.engine.is_file() && sql, |this| this.child(self.field(
                "Bootstrap statements, run in every new session (separate them with ;)",
                Some(Field::InitSql),
                Textarea::new(&self.inputs.init_sql),
                cx,
            ))
            .child(
                Checkbox::new("conn-ignore-init-errors")
                    .label("Ignore errors in bootstrap statements (they are only logged)")
                    .checked(self.form.ignore_init_errors)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.form.ignore_init_errors = *checked;
                        cx.notify();
                    })),
            )
            .child(self.field(
                "Local client (backup, restore and scripts run its tools)",
                None,
                self.render_local_client(cx),
                cx,
            )))
            .when(!self.form.engine.is_file(), |this| this.child(self.field(
                "Driver options, one key=value per line",
                Some(Field::Options),
                Textarea::new(&self.inputs.options),
                cx,
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(match self.form.engine {
                        Engine::Postgres => "application_name and connect_timeout are understood by the driver; any other option is a server setting applied at session start (search_path, statement_timeout, …).",
                        Engine::MySql | Engine::MariaDb => "connect_timeout is understood by the driver; any other option is a session variable set at session start (sql_mode, time_zone, …).",
                        // Not drawn for a database file, which takes no option.
                        Engine::Sqlite => "",
                        Engine::SqlServer => "connect_timeout is the only free option of SQL Server connections: the instance and the way of logging in are set on the General tab.",
                        Engine::Oracle => "connect_timeout is the only free option of Oracle connections: the SID and the role are set on the General tab.",
                        Engine::Redis => "connect_timeout is the only option of Redis connections.",
                    }),
            ))
    }

    /// The connection's client folder, or the default; a folder chosen
    /// here must hold the engine's tools, and is added to Settings ▸ Local
    /// clients (a client is only run from a folder listed there).
    fn render_local_client(&self, cx: &mut Context<Self>) -> AnyElement {
        let chosen = self.form.client_dir.clone();
        h_flex()
            .gap_2()
            .child(
                div()
                    .id("conn-client-dir")
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(SharedString::from(chosen.as_ref().map_or_else(
                        || "Default (Settings ▸ Local clients)".to_string(),
                        |dir| dir.display().to_string(),
                    ))),
            )
            .child(
                Button::new("conn-client-choose")
                    .small()
                    .outline()
                    .label("Choose folder…")
                    .on_click(cx.listener(|this, _, window, cx| this.choose_client(window, cx))),
            )
            .child(
                Button::new("conn-client-default")
                    .small()
                    .ghost()
                    .label("Use the default")
                    .disabled(chosen.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.form.client_dir = None;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    fn choose_client(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picking = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Use this client".into()),
        });
        let Some(family) = kerno_core::tools::ClientFamily::of(self.form.engine) else {
            return;
        };
        self.choosing_client = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picking.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            let probing = this.update(cx, |_, cx| {
                let dir = dir.clone();
                crate::bridge::spawn_blocking(cx, move || {
                    kerno_core::tools::probe_client(&dir, family).is_some()
                })
            });
            let Ok(probing) = probing else {
                return;
            };
            let found = probing.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if found {
                    AppState::update_settings(cx, |settings| {
                        if !settings.client_folders.contains(&dir) {
                            settings.client_folders.push(dir.clone());
                        }
                    });
                    this.form.client_dir = Some(dir);
                } else {
                    window.push_notification(
                        gpui_kit::component::notification::Notification::warning(
                            SharedString::from(format!(
                                "{} holds no {} client tool: it was not chosen.",
                                dir.display(),
                                family.label()
                            )),
                        ),
                        cx,
                    );
                }
                cx.notify();
            });
        }));
    }

    fn render_test(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        match &self.test {
            TestState::NotRun => div().into_any_element(),
            TestState::Running => div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("Connecting…")
                .into_any_element(),
            TestState::Passed(report) => {
                let passed = SharedString::from(format!(
                    "Connected to {} · {} ms round trip",
                    short_version(&report.version),
                    report.latency.as_millis().max(1)
                ));
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .id("conn-test-passed")
                            .test_support()
                            .text_sm()
                            .text_color(theme.success)
                            .child(passed.clone())
                            .test_text(passed),
                    )
                    .children(report.password.clone().map(|origin| {
                        div()
                            .id("conn-test-password")
                            .test_support()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(SharedString::from(origin.clone()))
                            .test_text(origin)
                    }))
                    .into_any_element()
            }
            TestState::Failed(explained) => {
                render_failure("conn-test-failed", explained, cx).into_any_element()
            }
            TestState::UnknownHost {
                host,
                port,
                algorithm,
                fingerprint,
            } => {
                let trusted = fingerprint.clone();
                v_flex()
                    .id("conn-test-unknown-host")
                    .test_support()
                    .gap_2()
                    .text_sm()
                    .child(SharedString::from(format!(
                        "The SSH server {host}:{port} is not known yet. Its {algorithm} key fingerprint is:"
                    )))
                    .child(
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .child(SharedString::from(fingerprint.clone())),
                    )
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child("Compare it with the fingerprint your server's administrator gives you before trusting it."),
                    )
                    .child(
                        h_flex().child(
                            Button::new("conn-trust-host")
                                .outline()
                                .label("Trust this key and test again")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.trusted_fingerprint = Some(trusted.clone());
                                    this.run_test(cx);
                                })),
                        ),
                    )
                    .into_any_element()
            }
        }
    }
}

/// The section a field is shown in.
fn section_of(field: Field) -> Section {
    match field {
        Field::Url
        | Field::File
        | Field::Host
        | Field::Port
        | Field::Instance
        | Field::User
        | Field::Database
        | Field::PasswordSource
        | Field::PasswordProgram
        | Field::PasswordTimeout
        | Field::RdsRegion
        | Field::OpReference => Section::General,
        Field::CaFile | Field::CertFile | Field::KeyFile => Section::Tls,
        Field::SshHost
        | Field::SshPort
        | Field::SshUser
        | Field::SshJump
        | Field::SshAuth
        | Field::SshKeyFile
        | Field::SshAgentSocket
        | Field::SshKeepalive => Section::Ssh,
        Field::Options | Field::InitSql => Section::Advanced,
    }
}

fn ssh_port_placeholder(client: SshClient) -> &'static str {
    match client {
        SshClient::OpenSsh => "from SSH config",
        SshClient::Builtin => "22",
    }
}

fn ssh_user_placeholder(client: SshClient) -> &'static str {
    match client {
        SshClient::OpenSsh => "From your SSH configuration when empty",
        SshClient::Builtin => "User on the SSH server",
    }
}

/// What an engine's card says under its name: one Redis card serves
/// Valkey too (K90, D-164).
fn card_subtitle(engine: Engine) -> Option<&'static str> {
    (engine == Engine::Redis).then_some("Redis and Valkey")
}

/// The small "Preview" tag of an engine card: the engine works, and part of
/// what Kerno does for the others is still to come (D-158).
fn preview_tag(engine: Engine, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .id(SharedString::from(format!(
            "engine-preview-{}",
            engine_key(engine)
        )))
        .test_support()
        .flex_none()
        .px_1()
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.border)
        .text_xs()
        .text_color(theme.muted_foreground)
        .child("Preview")
}

fn engine_key(engine: Engine) -> &'static str {
    match engine {
        Engine::Postgres => "postgres",
        Engine::MySql => "mysql",
        Engine::MariaDb => "mariadb",
        Engine::Sqlite => "sqlite",
        Engine::SqlServer => "sqlserver",
        Engine::Oracle => "oracle",
        Engine::Redis => "redis",
    }
}

/// The product and version of a server banner, without its build details
/// (`PostgreSQL 17.4 (Debian …) on aarch64-…, compiled by gcc …`).
fn short_version(banner: &str) -> &str {
    let line = banner.lines().next().unwrap_or_default();
    line.split(" on ").next().unwrap_or(line).trim()
}

/// What the kit draws around the dialog's view (its title, paddings and
/// margins to the window's edges), with room to spare: a short window
/// shortens the view, whose fields scroll, and never cuts the buttons.
const DIALOG_CHROME: f32 = 110.;
/// A tab's body keeps this height when the window has room for it, so the
/// buttons do not move from tab to tab.
const BODY_HEIGHT: f32 = 392.;
/// The engines and the tab bar above the body, and the buttons below.
const AROUND_BODY: f32 = 200.;
/// The tallest a test's result gets: a longer one scrolls in its box, the
/// buttons below it.
const RESULT_HEIGHT: f32 = 120.;

impl Render for ConnectionDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let height = (window.viewport_size().height - px(DIALOG_CHROME)).max(px(240.));
        let body_height = (height - px(AROUND_BODY)).clamp(px(0.), px(BODY_HEIGHT));
        let sections = self.sections();
        let selected = sections
            .iter()
            .position(|(section, _)| *section == self.section)
            .unwrap_or(0);
        let testing = matches!(self.test, TestState::Running);
        let body = match self.section {
            Section::General => self.render_general(cx).into_any_element(),
            Section::Tls => self.render_tls(cx).into_any_element(),
            Section::Ssh => self.render_ssh(cx).into_any_element(),
            Section::Advanced => self.render_advanced(cx).into_any_element(),
        };
        // A dot on a tab tells where the errors are.
        let has_error = |section: Section| {
            self.errors
                .iter()
                .any(|error| section_of(error.field) == section)
        };
        let danger = cx.theme().danger;
        let test = self.render_test(cx);
        // The engines, the tabs and their fields scroll when the window is
        // too short for them; the test's result (in a box of its own) and
        // the buttons stay in view below.
        v_flex()
            .id("conn-dialog")
            .test_support()
            .max_h(height)
            .gap_4()
            .pt_2()
            .child(
                v_flex()
                    .gap_4()
                    // Room for the scrollbar beside the fields.
                    .pr_3()
                    .child(self.render_engines(cx))
                    .child(
                        TabBar::new("conn-sections")
                            .underline()
                            .selected_index(selected)
                            .on_click(cx.listener(|this, index: &usize, _, cx| {
                                if let Some((section, _)) = this.sections().get(*index) {
                                    this.section = *section;
                                    cx.notify();
                                }
                            }))
                            .children(sections.iter().map(|(section, label)| {
                                Tab::new().label(*label).when(has_error(*section), |tab| {
                                    tab.suffix(div().size(px(6.)).rounded_full().bg(danger))
                                })
                            })),
                    )
                    .child(div().min_h(body_height).child(body))
                    .overflow_y_scrollbar(),
            )
            .when(!matches!(self.test, TestState::NotRun), |this| {
                this.child(
                    // As tall as the result (the kit's scrollable would
                    // always take the whole maximum).
                    div()
                        .id("conn-test-result")
                        .flex_none()
                        .max_h(px(RESULT_HEIGHT))
                        .overflow_y_scroll()
                        .child(test),
                )
            })
            .child(
                h_flex()
                    .flex_none()
                    .justify_between()
                    .child(
                        Button::new("conn-test")
                            .outline()
                            .label("Test connection")
                            .loading(testing)
                            .disabled(testing)
                            .on_click(cx.listener(|this, _, _, cx| this.run_test(cx))),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("conn-cancel")
                                    .ghost()
                                    .label("Cancel")
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(Button::new("conn-save").outline().label("Save").on_click(
                                cx.listener(|this, _, window, cx| this.save(false, window, cx)),
                            ))
                            .child(
                                Button::new("conn-save-connect")
                                    .primary()
                                    .label("Save and connect")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save(true, window, cx)
                                    })),
                            ),
                    ),
            )
    }
}

/// A connection failure in plain words (CLAUDE.md §3, item 5): what
/// happened (strong) and what to do next, then the raw message of the
/// driver or server, muted and selectable. `id` names the block; the raw
/// text is `{id}-raw`.
pub(crate) fn render_failure(id: &str, explained: &Explained, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .id(SharedString::from(id.to_string()))
        .test_support()
        .gap_1()
        .text_sm()
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.danger)
                .child(SharedString::from(explained.headline.clone()))
                .test_text(explained.headline.clone()),
        )
        .when(!explained.next_step.is_empty(), |this| {
            this.child(
                div()
                    .child(SharedString::from(explained.next_step.clone()))
                    .test_text(explained.next_step.clone()),
            )
        })
        .child(raw_message(&format!("{id}-raw"), &explained.raw, cx))
}

/// A driver's or server's message, muted and selectable, shown as it came.
pub(crate) fn raw_message(id: &str, raw: &str, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(
            TextView::markdown(SharedString::from(id.to_string()), plain_markdown(raw))
                .selectable(true)
                .text_xs()
                .text_color(cx.theme().muted_foreground),
        )
}

/// `text` as Markdown that renders as itself: every ASCII punctuation mark
/// escaped, line breaks kept.
fn plain_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for c in text.chars() {
        match c {
            '\n' => out.push_str("  \n"),
            c if c.is_ascii_punctuation() => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review of K89 O4 (D-166): Oracle's CA file is added to the public
    /// authorities, not used alone, and the placeholder says so; the empty
    /// sidebar names no short list of engines. Mutations: one placeholder
    /// for every engine, the old three-engine hint.
    #[test]
    fn the_ca_placeholder_and_the_empty_hint_say_what_is_true() {
        assert!(ca_placeholder(Engine::Oracle).contains("added to them"));
        assert!(ca_placeholder(Engine::Postgres).contains("System trust store"));
        assert!(!crate::sidebar::EMPTY_HINT.contains("MariaDB"));
    }

    /// K21: the URL example follows the engine, scheme and standard port.
    #[test]
    fn the_url_placeholder_follows_the_engine() {
        // A database file has no URL field (K29).
        assert_eq!(url_placeholder(Engine::Sqlite), "");
        for engine in Engine::ALL.into_iter().filter(|engine| !engine.is_file()) {
            let placeholder = url_placeholder(engine);
            let parsed = kerno_core::config::parse_connection_url(placeholder).unwrap();
            assert_eq!(parsed.engine, engine, "{placeholder}");
            assert_eq!(parsed.port, Some(engine.default_port()), "{placeholder}");
        }
    }

    /// K21: a paste of a URL with a host fills; typing never does, nor a
    /// paste of a part; a scheme that cannot be read fills to say why.
    #[test]
    fn only_a_pasted_url_fills_by_itself() {
        let url = "mysql://root@db.example.com:3306/shop";
        assert!(fills_on_paste(url.len(), url));
        // Typed: one character per edit, even the last one.
        assert!(!fills_on_paste(1, url));
        // A paste that leaves no URL, or one without a host yet.
        assert!(!fills_on_paste(9, "localhost"));
        assert!(!fills_on_paste(11, "postgres://"));
        // An unknown scheme: Fill says why.
        assert!(fills_on_paste(17, "db2://db:50000/x"));
    }
}
