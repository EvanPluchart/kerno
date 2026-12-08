//! The main window: title bar, sidebar, tabs and status bar, and the
//! commands that act on them.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::base::TestTextExt as _;
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::list::ListItem;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::resizable::{h_resizable, resizable_panel, resize_handle};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, StyledExt as _, TitleBar,
    WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, AnyView, AnyWindowHandle, App, AppContext as _, BorrowAppContext as _,
    ClipboardItem, Context, Entity, EntityId, FocusHandle, Focusable, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, PathPromptOptions,
    Pixels, Render, ScrollHandle, SharedString, Styled as _, Subscription, Task,
    TestSupportExt as _, WeakEntity, Window, div, px,
};
use kerno_core::config::{ConnectionConfig, Secret};

use crate::actions::{
    self, About, AddRow, ApplyChanges, BackupDatabase, CancelQuery, CloseAllTabs, CloseOtherTabs,
    CloseTab, CloseTabsToTheRight, CollapseConnectionFolders, CollapseSchemaTree,
    CommitTransaction, CopyObjectName, CopyQualifiedName, CopyTabFilePath, DeleteRows,
    DiscardChanges, DisconnectTabConnection, DropObject, DuplicateRows, DuplicateTab,
    EditConnection, EditObject, EditTabConnection, ExplainAnalyze, ExplainStatement,
    ExportConnections, ExportData, FindInEditor, FormatSql, ImportConnections, ImportCsv,
    NewConnection, NewConnectionFolder, NewQueryOnObject, NewQueryTab, NextTab, OpenAdmin,
    OpenCommandPalette, OpenConnection, OpenSettings, OpenSqlFile, PreviousTab,
    ReconnectTabConnection, RefreshConnections, RefreshData, RefreshObject, RefreshSchemaTree,
    RenameObject, RenameTab, ReopenClosedTab, ReplaceInEditor, RestoreDatabase, RevealTabFile,
    RollbackTransaction, RunAll, RunStatement, SaveFile, SaveFileAs, SaveQuery, SetDefault,
    SetDefaultSchema, SetNull, ShowHistory, ShowSavedQueries, ToggleComment, ToggleCommitMode,
    ToggleSidebar, UseDarkTheme, UseLightTheme, UseSystemTheme,
};
use crate::actions::{
    CloseResultTab, CloseTabsToTheLeft, CountStatementRows, MaximizeResultsPanel, NextStatement,
    PreviousStatement, RunFromCursor, RunStatementInNewTab, SwitchResultsFocus, TogglePinnedResult,
    ToggleResultsPanel,
};
use crate::actions::{DisconnectAll, DisconnectOtherConnections, Quit, ToggleReadOnly};
use crate::admin::tab::AdminTab;
use crate::ai_view::ask::{self as ai_ask, Entry as AiEntry};
use crate::backup_dialog::{self, BackupDialog};
use crate::bridge;
use crate::compare_tab::{CompareTab, CompareTabEvent, Sides};
use crate::connections::dialog::ConnectionDialog;
use crate::connections::manager::{
    Connections, ConnectionsEvent, InputAnswer, InputRequest, LoginRights, Status,
};
use crate::data::tab::{DataTab, DataTabEvent};
use crate::data_compare_tab::{self, DataCompareTab, DataCompareTabEvent};
use crate::erd_tab::{DiagramTab, DiagramTabEvent};
use crate::extensions_tab::{ExtensionsTab, ExtensionsTabEvent};
use crate::import_dialog::{self, ImportDialog};
use crate::library::{self, Library, SavedQueries, Shelf};
use crate::navigator::actions::Action as TreeAction;
use crate::navigator::actions::ToolEntry;
use crate::navigator::actions::{FilterAction, Template};
use crate::navigator::view::{Navigator, NavigatorEvent};
use crate::query::grid::{Grid, GridAction, Panel, RowMove};
use crate::query::tab::{QueryTab, QueryTabEvent, Scope, TabStatus, duration_text};
use crate::redis::console::{ConsoleEvent, ConsoleTab};
use crate::redis::key_tab::KeyTab;
use crate::redis::keys_tab::KeysTab;
use crate::settings::TabLayout;
use crate::sidebar::{Script, Sidebar, SidebarAction, SidebarEvent, Subject};
use crate::state::{ACTIVE_TAB_KEY, AppState, TAB_LAYOUT_KEY, WINDOW_KEY};
use crate::structure::editor::{TableEditor, TableEditorEvent};
use crate::structure::tab::{PROPERTIES_SECTION, StructureTab, StructureTabEvent};
use crate::tabs::{
    self, Entry, Loss, StatusFacts, StatusItem, TabAction, TabKind, TabSnapshot, Target,
};
use crate::tasks_view::TasksView;
use crate::theme::{self, Appearance};
use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::WeakFocusHandle;
use gpui_kit::component::Disableable as _;
use kerno_core::ai::ask::Ask;
use kerno_core::browse::Filter;
use kerno_core::erd::Scope as DiagramScope;
use kerno_core::schema::{ObjectRef, RelationKind, TableRef};
use kerno_core::sql::{CellValue, RowSql};
use kerno_core::storage::{SavedQuery, WindowPlacement};
use kerno_core::{Engine, TxState};

/// How long after the last change the open tabs are written to storage.
const SAVE_TABS_DELAY: Duration = Duration::from_millis(400);

/// How long quitting waits for each session's ROLLBACK: a dead server does
/// not hold the quit.
const QUIT_ROLLBACK_LIMIT: Duration = Duration::from_secs(3);

/// How many closed query tabs can be reopened.
const CLOSED_TABS: usize = 10;

/// A `.sql` file larger than this is not put in the editor without asking: the editor holds
/// and lays out the whole text on the UI thread (C3, D-087).
const LARGE_SCRIPT: u64 = 20 * 1024 * 1024;

/// The height of a tab of the kit (its default size), a row of the tabs.
const TAB_HEIGHT: gpui_kit::Pixels = px(32.);
/// The rows of tabs shown before they scroll.
const TAB_ROWS: usize = 4;
/// The list of every open tab gets a filter past this many.
const FILTER_TABS_OVER: usize = 15;
/// What an end question ([`Workspace::ask_then`]) is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asking {
    /// The sessions of the tabs close or move: everything they hold is lost.
    Leaving,
    /// Kerno quits: as `Leaving`, with a limit on each ROLLBACK.
    Quitting,
    /// Only the transactions end (a switch to auto-commit): the sessions
    /// stay, so pending edits are neither asked about nor discarded.
    Transactions,
    /// A connection is deleted (C6): as `Leaving`, and its table forms
    /// close too, so they are asked about.
    Deleting,
}

/// How often the transactions' ages are drawn again (K4): they read in
/// minutes, so a quarter of one is close enough.
const TX_AGE_REFRESH: Duration = Duration::from_secs(15);

pub(crate) mod panes;
pub(crate) mod toolbar;
pub(crate) mod updates;

/// Where a menu of the central area opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuOf {
    /// The tab at this index.
    Tab(usize),
    /// The empty area of the tab bar.
    Bar,
    /// An item of the status bar.
    Status(StatusItem),
}

/// The smallest a group of tabs gets when a divider is dragged (K19).
const MIN_GROUP: gpui_kit::Pixels = px(160.);

/// A tab being dragged to another place of the tab area (K19).
#[derive(Clone)]
struct DraggedTab {
    id: EntityId,
    label: SharedString,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .text_sm()
            .child(self.label.clone())
    }
}

/// A divider between two groups being dragged: the split (child indices
/// from the root) and the child it follows.
#[derive(Clone)]
struct DraggedDivider {
    path: Vec<usize>,
    divider: usize,
}

impl Render for DraggedDivider {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Where a dragged tab is dropped in a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Landing {
    /// On its strip, before the tab at this place (past the end: last).
    Strip(usize),
    /// On its content: at an edge it splits there, in the middle it joins.
    Content(Option<panes::Edge>),
}

/// A tab of the central area.
#[derive(Clone)]
enum OpenTab {
    Query(Entity<QueryTab>),
    Data(Entity<DataTab>),
    Structure(Entity<StructureTab>),
    Admin(Entity<AdminTab>),
    /// Not restored after a restart: an unsaved draft is not worth keeping.
    TableEditor(Entity<TableEditor>),
    /// The saved tasks; not restored after a restart (reopened from Tools ▸
    /// Tasks or the palette).
    Tasks(Entity<TasksView>),
    /// An ER diagram (J18).
    Diagram(Entity<DiagramTab>),
    /// The extensions manager of a PostgreSQL database (K27); not restored
    /// after a restart.
    Extensions(Entity<ExtensionsTab>),
    /// A schema compare (K30); not restored after a restart.
    Compare(Entity<CompareTab>),
    /// A data compare (K60); not restored after a restart.
    DataCompare(Entity<DataCompareTab>),
    /// A Redis key (K90, D-164); not restored after a restart.
    RedisKey(Entity<KeyTab>),
    /// A Redis or Valkey command console (K90 R3, D-171); restored after a
    /// restart with its text.
    RedisConsole(Entity<ConsoleTab>),
    /// The Keys tab of a Redis database (K90 R7, D-192); restored after a
    /// restart, reading once shown.
    RedisKeys(Entity<KeysTab>),
}

impl OpenTab {
    fn query(&self) -> Option<&Entity<QueryTab>> {
        match self {
            OpenTab::Query(tab) => Some(tab),
            _ => None,
        }
    }

    fn data(&self) -> Option<&Entity<DataTab>> {
        match self {
            OpenTab::Data(tab) => Some(tab),
            _ => None,
        }
    }

    fn structure(&self) -> Option<&Entity<StructureTab>> {
        match self {
            OpenTab::Structure(tab) => Some(tab),
            _ => None,
        }
    }

    fn admin(&self) -> Option<&Entity<AdminTab>> {
        match self {
            OpenTab::Admin(tab) => Some(tab),
            _ => None,
        }
    }

    fn table_editor(&self) -> Option<&Entity<TableEditor>> {
        match self {
            OpenTab::TableEditor(tab) => Some(tab),
            _ => None,
        }
    }

    fn tasks(&self) -> Option<&Entity<TasksView>> {
        match self {
            OpenTab::Tasks(tab) => Some(tab),
            _ => None,
        }
    }

    fn diagram(&self) -> Option<&Entity<DiagramTab>> {
        match self {
            OpenTab::Diagram(tab) => Some(tab),
            _ => None,
        }
    }

    fn extensions(&self) -> Option<&Entity<ExtensionsTab>> {
        match self {
            OpenTab::Extensions(tab) => Some(tab),
            _ => None,
        }
    }

    fn compare(&self) -> Option<&Entity<CompareTab>> {
        match self {
            OpenTab::Compare(tab) => Some(tab),
            _ => None,
        }
    }

    fn data_compare(&self) -> Option<&Entity<DataCompareTab>> {
        match self {
            OpenTab::DataCompare(tab) => Some(tab),
            _ => None,
        }
    }

    fn redis_key(&self) -> Option<&Entity<KeyTab>> {
        match self {
            OpenTab::RedisKey(tab) => Some(tab),
            _ => None,
        }
    }

    fn redis_console(&self) -> Option<&Entity<ConsoleTab>> {
        match self {
            OpenTab::RedisConsole(tab) => Some(tab),
            _ => None,
        }
    }

    fn redis_keys(&self) -> Option<&Entity<KeysTab>> {
        match self {
            OpenTab::RedisKeys(tab) => Some(tab),
            _ => None,
        }
    }

    /// A restored tab reads nothing, and opens no session, until it is
    /// shown.
    fn defer_until_shown(&self, cx: &mut App) {
        match self {
            OpenTab::Data(tab) => tab.update(cx, |tab, cx| tab.defer_until_shown(cx)),
            OpenTab::Structure(tab) => tab.update(cx, |tab, cx| tab.defer_until_shown(cx)),
            OpenTab::Admin(tab) => tab.update(cx, |tab, cx| tab.defer_until_shown(cx)),
            OpenTab::Diagram(tab) => tab.update(cx, |tab, cx| tab.defer_until_shown(cx)),
            OpenTab::Extensions(tab) => tab.update(cx, |tab, cx| tab.defer_until_shown(cx)),
            OpenTab::Compare(tab) => tab.update(cx, |tab, cx| tab.defer_until_shown(cx)),
            OpenTab::DataCompare(tab) => tab.update(cx, |tab, cx| tab.defer_until_shown(cx)),
            OpenTab::RedisKey(tab) => tab.update(cx, |tab, cx| tab.defer_until_shown(cx)),
            OpenTab::RedisKeys(tab) => tab.update(cx, |tab, cx| tab.defer_until_shown(cx)),
            // A query tab opens its session on its first run, a console
            // its connection.
            OpenTab::Query(_)
            | OpenTab::TableEditor(_)
            | OpenTab::Tasks(_)
            | OpenTab::RedisConsole(_) => {}
        }
    }

    /// The tab is on screen: a deferred one reads what it shows.
    fn reveal(&self, window: &mut Window, cx: &mut App) {
        match self {
            OpenTab::Data(tab) => tab.update(cx, |tab, cx| tab.reveal(window, cx)),
            OpenTab::Structure(tab) => tab.update(cx, |tab, cx| tab.reveal(window, cx)),
            OpenTab::Admin(tab) => tab.update(cx, |tab, cx| tab.reveal(window, cx)),
            OpenTab::Diagram(tab) => tab.update(cx, |tab, cx| tab.reveal(window, cx)),
            OpenTab::Extensions(tab) => tab.update(cx, |tab, cx| tab.reveal(window, cx)),
            OpenTab::Compare(tab) => tab.update(cx, |tab, cx| tab.reveal(window, cx)),
            OpenTab::DataCompare(tab) => tab.update(cx, |tab, cx| tab.reveal(window, cx)),
            OpenTab::RedisKey(tab) => tab.update(cx, |tab, cx| tab.reveal(window, cx)),
            OpenTab::RedisKeys(tab) => tab.update(cx, |tab, cx| tab.reveal(window, cx)),
            // Called at every frame: the Tasks view reads its list when it
            // opens and when a task changes, never from here.
            OpenTab::Query(_)
            | OpenTab::TableEditor(_)
            | OpenTab::Tasks(_)
            | OpenTab::RedisConsole(_) => {}
        }
    }

    /// Another tab is on screen: auto-refresh stops.
    fn hide(&self, cx: &mut App) {
        match self {
            OpenTab::Data(tab) => tab.update(cx, |tab, cx| tab.hide(cx)),
            OpenTab::Query(tab) => tab.update(cx, |tab, cx| tab.hide(cx)),
            OpenTab::Structure(_)
            | OpenTab::Admin(_)
            | OpenTab::TableEditor(_)
            | OpenTab::Tasks(_)
            | OpenTab::Diagram(_)
            | OpenTab::Extensions(_)
            | OpenTab::Compare(_)
            | OpenTab::DataCompare(_)
            | OpenTab::RedisKey(_)
            | OpenTab::RedisConsole(_)
            | OpenTab::RedisKeys(_) => {}
        }
    }

    fn entity_id(&self) -> EntityId {
        match self {
            OpenTab::Query(tab) => tab.entity_id(),
            OpenTab::Data(tab) => tab.entity_id(),
            OpenTab::Structure(tab) => tab.entity_id(),
            OpenTab::Admin(tab) => tab.entity_id(),
            OpenTab::TableEditor(tab) => tab.entity_id(),
            OpenTab::Tasks(tab) => tab.entity_id(),
            OpenTab::Diagram(tab) => tab.entity_id(),
            OpenTab::Extensions(tab) => tab.entity_id(),
            OpenTab::Compare(tab) => tab.entity_id(),
            OpenTab::DataCompare(tab) => tab.entity_id(),
            OpenTab::RedisKey(tab) => tab.entity_id(),
            OpenTab::RedisConsole(tab) => tab.entity_id(),
            OpenTab::RedisKeys(tab) => tab.entity_id(),
        }
    }

    fn kind(&self, cx: &App) -> TabKind {
        match self {
            OpenTab::Query(tab) => TabKind::Query {
                file: tab.read(cx).file().is_some(),
            },
            _ => TabKind::Other,
        }
    }

    /// What closing the tab would lose.
    fn losses(&self, cx: &App) -> Vec<Loss> {
        match self {
            OpenTab::Query(tab) => {
                let tab = tab.read(cx);
                let mut losses = Vec::new();
                match tab.tx_state() {
                    TxState::Idle => {}
                    TxState::Open => losses.push(Loss::Transaction),
                    TxState::Failed => losses.push(Loss::FailedTransaction),
                }
                if tab.file().is_some() && tab.unsaved() {
                    losses.push(Loss::Unsaved);
                }
                match tab.pending_count(cx) {
                    0 => {}
                    count => losses.push(Loss::Pending(count)),
                }
                losses
            }
            OpenTab::Data(tab) => match tab.read(cx).pending_count(cx) {
                0 => Vec::new(),
                count => vec![Loss::Pending(count)],
            },
            OpenTab::Structure(_)
            | OpenTab::Admin(_)
            | OpenTab::Tasks(_)
            | OpenTab::Diagram(_)
            | OpenTab::Extensions(_)
            | OpenTab::Compare(_)
            | OpenTab::DataCompare(_)
            | OpenTab::RedisKey(_)
            | OpenTab::RedisKeys(_) => Vec::new(),
            // An open MULTI, kept in the tab and never sent (D-173).
            OpenTab::RedisConsole(tab) => tab
                .read(cx)
                .queued()
                .map(Loss::Queued)
                .into_iter()
                .collect(),
            OpenTab::TableEditor(tab) => {
                if tab.read(cx).dirty(cx) {
                    vec![Loss::Form]
                } else {
                    Vec::new()
                }
            }
        }
    }

    /// The saved connection the tab works on.
    fn connection(&self, cx: &App) -> Option<String> {
        match self {
            OpenTab::Query(tab) => tab.read(cx).connection_id().map(str::to_string),
            OpenTab::Data(tab) => Some(tab.read(cx).target().connection.clone()),
            OpenTab::Structure(tab) => Some(tab.read(cx).target().connection.clone()),
            OpenTab::Admin(tab) => Some(tab.read(cx).target().connection.clone()),
            OpenTab::TableEditor(tab) => Some(tab.read(cx).target().connection.clone()),
            OpenTab::Diagram(tab) => Some(tab.read(cx).target().connection.clone()),
            OpenTab::Extensions(tab) => Some(tab.read(cx).target().connection.clone()),
            OpenTab::Compare(tab) => Some(tab.read(cx).target().connection.clone()),
            OpenTab::DataCompare(tab) => Some(tab.read(cx).target().connection.clone()),
            OpenTab::RedisKey(tab) => Some(tab.read(cx).target().connection.clone()),
            OpenTab::RedisConsole(tab) => Some(tab.read(cx).target().connection.clone()),
            OpenTab::RedisKeys(tab) => Some(tab.read(cx).target().connection.clone()),
            OpenTab::Tasks(_) => None,
        }
    }

    /// Where the tab works: connection, database and schema.
    fn target(&self, cx: &App) -> Option<Target> {
        match self {
            OpenTab::Query(tab) => tab.read(cx).target().cloned(),
            OpenTab::Data(tab) => Some(tab.read(cx).target().clone()),
            OpenTab::Structure(tab) => Some(tab.read(cx).target().clone()),
            OpenTab::Admin(tab) => Some(tab.read(cx).target().clone()),
            OpenTab::TableEditor(tab) => Some(tab.read(cx).target().clone()),
            OpenTab::Diagram(tab) => Some(tab.read(cx).target().clone()),
            OpenTab::Extensions(tab) => Some(tab.read(cx).target().clone()),
            OpenTab::Compare(tab) => Some(tab.read(cx).target().clone()),
            OpenTab::DataCompare(tab) => Some(tab.read(cx).target().clone()),
            OpenTab::RedisKey(tab) => Some(tab.read(cx).target().clone()),
            OpenTab::RedisConsole(tab) => Some(tab.read(cx).target().clone()),
            OpenTab::RedisKeys(tab) => Some(tab.read(cx).target().clone()),
            OpenTab::Tasks(_) => None,
        }
    }

    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            OpenTab::Query(tab) => tab.focus_handle(cx),
            OpenTab::Data(tab) => tab.focus_handle(cx),
            OpenTab::Structure(tab) => tab.focus_handle(cx),
            OpenTab::Admin(tab) => tab.focus_handle(cx),
            OpenTab::TableEditor(tab) => tab.focus_handle(cx),
            OpenTab::Tasks(tab) => tab.focus_handle(cx),
            OpenTab::Diagram(tab) => tab.focus_handle(cx),
            OpenTab::Extensions(tab) => tab.focus_handle(cx),
            OpenTab::Compare(tab) => tab.focus_handle(cx),
            OpenTab::DataCompare(tab) => tab.focus_handle(cx),
            OpenTab::RedisKey(tab) => tab.focus_handle(cx),
            OpenTab::RedisConsole(tab) => tab.focus_handle(cx),
            OpenTab::RedisKeys(tab) => tab.focus_handle(cx),
        }
    }

    /// What is stored to open the tab again at the next launch, if anything.
    fn snapshot(&self, cx: &App) -> Option<TabSnapshot> {
        match self {
            OpenTab::Query(tab) => Some(tab.read(cx).snapshot(cx)),
            OpenTab::Data(tab) => Some(tab.read(cx).snapshot()),
            OpenTab::Structure(tab) => Some(tab.read(cx).snapshot()),
            OpenTab::Admin(tab) => Some(tab.read(cx).snapshot()),
            OpenTab::Diagram(tab) => Some(tab.read(cx).snapshot()),
            OpenTab::RedisConsole(tab) => {
                let tab = tab.read(cx);
                Some(TabSnapshot::RedisConsole {
                    target: tab.target().clone(),
                    text: tab.stored_text(cx),
                })
            }
            OpenTab::RedisKeys(tab) => Some(TabSnapshot::RedisKeys {
                target: tab.read(cx).target().clone(),
            }),
            OpenTab::TableEditor(_)
            | OpenTab::Tasks(_)
            | OpenTab::Extensions(_)
            | OpenTab::Compare(_)
            | OpenTab::DataCompare(_)
            | OpenTab::RedisKey(_) => None,
        }
    }

    fn title(&self, cx: &App) -> SharedString {
        match self {
            OpenTab::Query(tab) => tab.read(cx).title(),
            OpenTab::Data(tab) => tab.read(cx).title(),
            OpenTab::Structure(tab) => tab.read(cx).title(),
            OpenTab::Admin(tab) => tab.read(cx).title(cx),
            OpenTab::TableEditor(tab) => tab.read(cx).title(),
            OpenTab::Tasks(tab) => tab.read(cx).title(),
            OpenTab::Diagram(tab) => tab.read(cx).title(),
            OpenTab::Extensions(tab) => tab.read(cx).title(),
            OpenTab::Compare(tab) => tab.read(cx).title(),
            OpenTab::DataCompare(tab) => tab.read(cx).title(),
            OpenTab::RedisKey(tab) => tab.read(cx).title(),
            OpenTab::RedisConsole(tab) => tab.read(cx).title(cx),
            OpenTab::RedisKeys(tab) => tab.read(cx).title(),
        }
    }

    /// The tab's name, marked when it holds something not saved or not
    /// applied yet.
    fn label(&self, cx: &App) -> SharedString {
        let marked = match self {
            OpenTab::Query(tab) => {
                let tab = tab.read(cx);
                tab.file().is_some() && tab.unsaved() || tab.pending_count(cx) > 0
            }
            OpenTab::Data(tab) => tab.read(cx).pending_count(cx) > 0,
            OpenTab::Structure(_)
            | OpenTab::Admin(_)
            | OpenTab::Tasks(_)
            | OpenTab::Diagram(_)
            | OpenTab::Extensions(_)
            | OpenTab::Compare(_)
            | OpenTab::DataCompare(_)
            | OpenTab::RedisKey(_)
            | OpenTab::RedisConsole(_)
            | OpenTab::RedisKeys(_) => false,
            OpenTab::TableEditor(tab) => tab.read(cx).dirty(cx),
        };
        let title = self.title(cx);
        if marked {
            SharedString::from(format!("{title} •"))
        } else {
            title
        }
    }

    fn status(&self, cx: &App) -> TabStatus {
        match self {
            OpenTab::Query(tab) => tab.read(cx).status(cx),
            OpenTab::Data(tab) => tab.read(cx).status(cx),
            OpenTab::Structure(tab) => tab.read(cx).status(cx),
            OpenTab::Admin(tab) => tab.read(cx).status(cx),
            OpenTab::TableEditor(tab) => tab.read(cx).status(cx),
            OpenTab::Tasks(tab) => tab.read(cx).status(cx),
            OpenTab::Diagram(tab) => tab.read(cx).status(cx),
            OpenTab::Extensions(tab) => tab.read(cx).status(cx),
            OpenTab::Compare(tab) => tab.read(cx).status(cx),
            OpenTab::DataCompare(tab) => tab.read(cx).status(cx),
            OpenTab::RedisKey(tab) => tab.read(cx).status(cx),
            OpenTab::RedisConsole(tab) => tab.read(cx).status(cx),
            OpenTab::RedisKeys(tab) => tab.read(cx).status(cx),
        }
    }

    fn view(&self) -> AnyView {
        match self {
            OpenTab::Query(tab) => tab.clone().into(),
            OpenTab::Data(tab) => tab.clone().into(),
            OpenTab::Structure(tab) => tab.clone().into(),
            OpenTab::Admin(tab) => tab.clone().into(),
            OpenTab::TableEditor(tab) => tab.clone().into(),
            OpenTab::Tasks(tab) => tab.clone().into(),
            OpenTab::Diagram(tab) => tab.clone().into(),
            OpenTab::Extensions(tab) => tab.clone().into(),
            OpenTab::Compare(tab) => tab.clone().into(),
            OpenTab::DataCompare(tab) => tab.clone().into(),
            OpenTab::RedisKey(tab) => tab.clone().into(),
            OpenTab::RedisConsole(tab) => tab.clone().into(),
            OpenTab::RedisKeys(tab) => tab.clone().into(),
        }
    }
}

/// The root view of a Kerno window.
pub struct Workspace {
    focus_handle: FocusHandle,
    connections: Entity<Connections>,
    sidebar: Entity<Sidebar>,
    /// Every open tab of every group, in the layout's order (group after group, each in its
    /// strip's order): see `sync_tabs`.
    tabs: Vec<OpenTab>,
    /// The groups of tabs, which tab each shows, and the focused one (K19).
    panes: panes::Layout<EntityId>,
    /// The last query tabs closed, the latest last; in memory only.
    closed: Vec<TabSnapshot>,
    /// Number given to the next "Query N" tab.
    next_query_number: usize,
    /// The query tab the last AI question about a table opened ("Ask · customers"), which the next
    /// one on its connection and database takes while its editor is empty (K53).
    ask_tab: Option<WeakEntity<QueryTab>>,
    palette: Entity<CommandState>,
    pending_save: Option<Task<()>>,
    /// Where the window was last seen, and its write waiting for the window
    /// to stop moving (K28).
    window_placement: Option<WindowPlacement>,
    pending_window_save: Option<Task<()>>,
    /// A connection being opened for "New SQL editor" or one of its SQL
    /// scripts (K38): what opens once it is connected.
    pending_editor: Option<(String, WhenConnected)>,
    /// Where the active query tab runs, written on each frame for the
    /// schema tree's "Set as default for this tab".
    tab_target: Rc<RefCell<Option<Target>>>,
    /// The tab each group shows, written on each frame: an administration tab
    /// refreshes on its own only while it is shown.
    shown_tab: Rc<RefCell<Vec<EntityId>>>,
    /// The scroll of each group's tab strip.
    tab_scrolls: RefCell<std::collections::HashMap<panes::GroupId, ScrollHandle>>,
    /// Each group's strip, to settle on a tab's start once it stops moving.
    strip_settles: Rc<RefCell<std::collections::HashMap<panes::GroupId, StripSettle>>>,
    /// The focused group, its active tab, the tab count, the layout, the active
    /// tab's label and whether it shows a transaction badge, as the strip last
    /// scrolled for (a label that grows, an unsaved mark or a badge added, can
    /// push its close button out of the strip).
    revealed_tab: Option<(
        panes::GroupId,
        usize,
        usize,
        TabLayout,
        Option<SharedString>,
        bool,
    )>,
    /// The group whose list of its open tabs (J10) is open.
    all_tabs_open: Option<panes::GroupId>,
    /// Where a tab dragged now would land, over the content of a group:
    /// its indicator is drawn there (K19).
    drop_zone: Option<(panes::GroupId, Option<panes::Edge>)>,
    /// The filter of that list, shown when many tabs are open.
    all_tabs_filter: Entity<InputState>,
    /// The scroll of that list: it opens on the active tab.
    all_tabs_scroll: ScrollHandle,
    /// A dialog was open at the last frame: see `keep_focus`.
    dialog_open: bool,
    /// What had the keyboard in the window, while no dialog was open.
    last_focus: Option<WeakFocusHandle>,
    /// The tree had the keyboard after the tabs (K56): see `note_editor_place`.
    editor_on_tree: bool,
    /// The last run of a script on several connections (J14): kept so it
    /// goes on, and can be shown again, once its dialog is closed.
    multi_run: Option<Entity<crate::multi_run::MultiRun>>,
    /// Alive while the quit question is on screen (its dialog holds the
    /// other end): a second Quit does not ask again.
    quit_question: std::rc::Weak<()>,
    /// A new version found while another dialog was open: its dialog opens once none is (D-097).
    pending_update_offer: Option<kerno_core::update::Version>,
    /// Redraws the transactions' ages every [`TX_AGE_REFRESH`]; alive only
    /// while some query tab holds a transaction (K4), so an idle window
    /// wakes for nothing. It only redraws: it never touches a session.
    tx_ticker: Option<Task<()>>,
    /// [`LARGE_SCRIPT`], lowered by the tests (no file of 20 MB is written).
    #[cfg(test)]
    pub large_script: u64,
    /// The last wizard opened to run a tool; for tests.
    #[cfg(test)]
    pub opened_wizard: Option<WeakEntity<BackupDialog>>,
    /// Quitting was decided (`cx.quit()` does nothing on the test platform).
    #[cfg(test)]
    quit_requested: bool,
    /// One per tab, by its id: dropped with it.
    tab_subscriptions: std::collections::HashMap<EntityId, Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    /// Creates the workspace with the saved connections and the tabs that
    /// were open last time.
    pub fn new(
        connections: Entity<Connections>,
        tabs: Vec<TabSnapshot>,
        active_tab: usize,
        layout: Option<panes::SavedPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let palette = cx.new(|cx| CommandState::new(window, cx));
        let follow_system = cx.observe_window_appearance(window, |_, window, cx| {
            system_appearance_changed(window, cx)
        });
        // Text typed in the last moments before quitting is not lost.
        let flush_on_quit = cx.on_app_quit(|this, cx| {
            let (tabs, settings) = (this.save_tabs(cx), AppState::flush_settings(cx));
            let placement = this.save_window(cx);
            async move {
                tabs.await;
                settings.await;
                placement.await;
            }
        });
        // Where the window is, written a moment after it stops moving (K28).
        let window_moved = cx.observe_window_bounds(window, |this, window, cx| {
            this.window_placement = Some(crate::state::window_placement(window, cx));
            this.pending_window_save = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SAVE_TABS_DELAY).await;
                if let Ok(save) = this.update(cx, |this, cx| this.save_window(cx)) {
                    save.await;
                }
            }));
        });
        // The window's close button quits as Quit does: it asks first what
        // that would end (C15), so the window itself never closes here.
        let workspace = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let workspace = workspace.clone();
            window.defer(cx, move |window, cx| {
                let _ = workspace.update(cx, |this, cx| this.quit(window, cx));
            });
            false
        });
        let sidebar = cx.new(|cx| Sidebar::new(connections.clone(), window, cx));
        let navigator = sidebar.read(cx).navigator().clone();
        let tab_target = navigator.read(cx).tab_target();
        let navigator_events = cx.subscribe_in(&navigator, window, Self::on_navigator_event);
        let connection_events = cx.subscribe_in(&connections, window, Self::on_connections_event);
        let sidebar_events = cx.subscribe_in(&sidebar, window, Self::on_sidebar_event);
        let all_tabs_filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter tabs"));
        let all_tabs_filtered = cx.subscribe(&all_tabs_filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });

        SavedQueries::reload(cx);
        let mut workspace = Self {
            focus_handle: cx.focus_handle(),
            connections,
            sidebar,
            tabs: Vec::new(),
            panes: panes::Layout::default(),
            closed: Vec::new(),
            next_query_number: 1,
            ask_tab: None,
            palette,
            pending_save: None,
            window_placement: None,
            pending_window_save: None,
            pending_editor: None,
            tab_target,
            shown_tab: Rc::new(RefCell::new(Vec::new())),
            tab_scrolls: RefCell::default(),
            strip_settles: Rc::default(),
            revealed_tab: None,
            all_tabs_scroll: ScrollHandle::new(),
            all_tabs_open: None,
            drop_zone: None,
            all_tabs_filter,
            dialog_open: false,
            last_focus: None,
            editor_on_tree: false,
            multi_run: None,
            quit_question: std::rc::Weak::new(),
            pending_update_offer: None,
            tx_ticker: None,
            #[cfg(test)]
            quit_requested: false,
            #[cfg(test)]
            large_script: LARGE_SCRIPT,
            #[cfg(test)]
            opened_wizard: None,
            tab_subscriptions: std::collections::HashMap::new(),
            _subscriptions: vec![
                follow_system,
                flush_on_quit,
                window_moved,
                connection_events,
                navigator_events,
                sidebar_events,
                all_tabs_filtered,
            ],
        };
        // A connection gone since (deleted, or opened from a URL and never
        // saved) leaves its query tabs' text, not its other tabs.
        let mut opened = Vec::with_capacity(tabs.len());
        for snapshot in tabs {
            let known = |id: &str| workspace.connections.read(cx).get(id).is_some();
            let Some(snapshot) = snapshot.without_gone_connection(known) else {
                opened.push(None);
                continue;
            };
            workspace.push_snapshot(snapshot, window, cx);
            let tab = workspace.active_open().expect("the tab just opened");
            tab.defer_until_shown(cx);
            opened.push(Some(tab.entity_id()));
        }
        // The groups as they were (one before K19, or when the stored layout
        // no longer fits), and the tab that was active is active again.
        workspace.panes = panes::Layout::restore(layout.as_ref(), &opened, active_tab);
        workspace.sync_tabs();
        workspace
    }

    /// The index in `tabs` of the tab `id`.
    pub(crate) fn index_of(&self, id: EntityId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.entity_id() == id)
    }

    /// The index in `tabs` of the tab the focused group shows, `tabs.len()`
    /// when there is none (so `tabs.get` gives `None`).
    fn active_index(&self) -> usize {
        self.panes
            .active()
            .and_then(|id| self.index_of(id))
            .unwrap_or(self.tabs.len())
    }

    /// The tab the focused group shows.
    fn active_open(&self) -> Option<&OpenTab> {
        self.tabs.get(self.active_index())
    }

    /// Puts `tabs` back in the layout's order after the groups changed, so an
    /// index into it reads left to right, group after group.
    fn sync_tabs(&mut self) {
        let order = self.panes.order();
        self.tabs.sort_by_key(|tab| {
            order
                .iter()
                .position(|id| *id == tab.entity_id())
                .unwrap_or(usize::MAX)
        });
        // A group gone takes its strip's scroll with it.
        let groups: Vec<panes::GroupId> = self.panes.groups().iter().map(|g| g.id).collect();
        self.tab_scrolls
            .get_mut()
            .retain(|group, _| groups.contains(group));
        (self.strip_settles.borrow_mut()).retain(|group, _| groups.contains(group));
    }

    /// The tab just pushed at the end of `tabs` joins the focused group, at
    /// the end of its strip, and is shown there.
    fn adopt_last_tab(&mut self) {
        if let Some(tab) = self.tabs.last() {
            self.panes.add(tab.entity_id());
        }
        self.sync_tabs();
    }

    /// The indices in `tabs` of the tabs of `group`, in its strip's order.
    fn group_indices(&self, group: &panes::Group<EntityId>) -> Vec<usize> {
        group
            .tabs
            .iter()
            .filter_map(|id| self.index_of(*id))
            .collect()
    }

    /// The group of the tab at `index`, the tab's place in that group's strip
    /// and the number of tabs there.
    fn place_of(&self, index: usize) -> Option<(panes::GroupId, usize, usize)> {
        let id = self.tabs.get(index)?.entity_id();
        let group = self.panes.group(self.panes.group_of(id)?)?;
        let position = group.tabs.iter().position(|each| *each == id)?;
        Some((group.id, position, group.tabs.len()))
    }

    /// The tabs of the group of the tab at `index`, as `tabs` holds them.
    fn tabs_of_group_at(&self, index: usize) -> Vec<OpenTab> {
        let Some((group, ..)) = self.place_of(index) else {
            return Vec::new();
        };
        let group = self.panes.group(group).expect("found above");
        self.group_indices(group)
            .into_iter()
            .map(|index| self.tabs[index].clone())
            .collect()
    }

    /// The scroll of a group's tab strip.
    fn strip_scroll(&self, group: panes::GroupId) -> ScrollHandle {
        self.tab_scrolls
            .borrow_mut()
            .entry(group)
            .or_default()
            .clone()
    }

    /// The strip of `group` was scrolled to a tab: once it stops moving, it
    /// starts on a tab's start (K55).
    fn settle_strip(&self, group: panes::GroupId) {
        let mut settles = self.strip_settles.borrow_mut();
        // The next frame never counts as stopped: the kit's reveal of a
        // click starts its animation there without moving yet (no time has
        // passed for it), and moves from the frame after.
        *settles.entry(group).or_default() = StripSettle {
            pending: true,
            last: None,
        };
    }

    /// The menu of the tab at `index`: its place in its group's strip, and
    /// the groups' entries (K19).
    fn tab_menu(&self, tab: &OpenTab, index: usize, cx: &App) -> Vec<Entry> {
        let (group, position, count) = self.place_of(index).unwrap_or((self.panes.focused(), 0, 1));
        let mut entries = tabs::tab_menu(tab.kind(cx), position, count);
        if tab.data().is_some() {
            entries.extend([
                Entry::Separator,
                Entry::Item(TabAction::CompareData, None),
                Entry::Item(TabAction::GenerateTestData, None),
            ]);
        }
        let split = self.panes.can_split(tab.entity_id(), group).err();
        entries.extend(tabs::group_entries(
            self.panes.groups().len(),
            split.map(panes::Refusal::reason),
        ));
        entries
    }

    /// Where a tab dragged over the content of `group`, in `zone` of it,
    /// would land: `None` where it changes nothing (the middle of its own
    /// group, an edge of the group it is alone in). With four groups an
    /// edge only moves it into the group, as the middle does.
    fn drop_zone_for(
        &self,
        tab: EntityId,
        group: panes::GroupId,
        zone: Option<panes::Edge>,
    ) -> Option<Option<panes::Edge>> {
        let own = self.panes.group_of(tab) == Some(group);
        match zone.map(|edge| (edge, self.panes.can_split(tab, group))) {
            Some((edge, Ok(()))) => Some(Some(edge)),
            Some((_, Err(panes::Refusal::Alone))) => None,
            Some((_, Err(panes::Refusal::TooMany))) | None => (!own).then_some(None),
        }
    }

    /// Puts the dragged tab where it was dropped in `group`, then shows it
    /// there (K19).
    fn drop_tab(
        &mut self,
        tab: EntityId,
        group: panes::GroupId,
        landing: Landing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_zone = None;
        if self.index_of(tab).is_none() {
            return;
        }
        match landing {
            Landing::Strip(at) => {
                self.panes.move_tab(tab, group, at);
            }
            Landing::Content(None) => {
                self.panes.move_tab(tab, group, usize::MAX);
            }
            Landing::Content(Some(edge)) => {
                if let Err(refusal) = self.panes.split(tab, group, edge) {
                    let text = format!("The tab stays where it was: {}.", refusal.reason());
                    window.push_notification(Notification::warning(SharedString::from(text)), cx);
                    cx.notify();
                    return;
                }
            }
        }
        self.show_moved(tab, window, cx);
    }

    /// After the tab `tab` moved to another group or place: `tabs` in the
    /// new order, the tab shown and given the keyboard, the layout stored.
    fn show_moved(&mut self, tab: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_tabs();
        if let Some(index) = self.index_of(tab) {
            self.activate_tab(index, window, cx);
        }
        self.schedule_save(cx);
        cx.notify();
    }

    /// Split right or down, or move to another group, for the tab at
    /// `index` (K19); says why not when it cannot.
    fn regroup(
        &mut self,
        index: usize,
        action: &TabAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.tabs.get(index).map(OpenTab::entity_id) else {
            return;
        };
        let Some(from) = self.panes.group_of(id) else {
            return;
        };
        let edge = match action {
            TabAction::SplitDown => Some(panes::Edge::Bottom),
            TabAction::SplitRight => Some(panes::Edge::Right),
            // With one group, "Move to the other group" makes it.
            _ if self.panes.groups().len() == 1 => Some(panes::Edge::Right),
            _ => None,
        };
        match edge {
            Some(edge) => {
                if let Err(refusal) = self.panes.split(id, from, edge) {
                    let text = format!("{}: {}.", action.label(), refusal.reason());
                    window.push_notification(Notification::warning(SharedString::from(text)), cx);
                    return;
                }
            }
            None => {
                let forward = *action != TabAction::MoveToPreviousGroup;
                let to = self.panes.next_group(from, forward);
                self.panes.move_tab(id, to, usize::MAX);
            }
        }
        self.show_moved(id, window, cx);
    }

    /// Gives the keyboard to the next group (or the one before), around.
    fn focus_group(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.panes.next_group(self.panes.focused(), forward);
        self.panes.focus(next);
        self.focus_active(window, cx);
        cx.notify();
    }

    /// The indicator of where a dragged tab would land in `group`: half of
    /// the content at an edge, all of it in the middle, with what a drop
    /// does in words.
    fn drop_indicator(&self, group: panes::GroupId, cx: &App) -> Option<AnyElement> {
        let (_, zone) = self.drop_zone.filter(|(over, _)| *over == group)?;
        let theme = cx.theme();
        let half = gpui_kit::relative(0.5);
        let text = match zone {
            Some(panes::Edge::Left) => "Split to the left",
            Some(panes::Edge::Right) => "Split to the right",
            Some(panes::Edge::Top) => "Split up",
            Some(panes::Edge::Bottom) => "Split down",
            None => "Move to this group",
        };
        Some(
            div()
                .id(("tab-drop", group))
                .test_support()
                .absolute()
                .map(|area| match zone {
                    Some(panes::Edge::Left) => area.left_0().top_0().h_full().w(half),
                    Some(panes::Edge::Right) => area.right_0().top_0().h_full().w(half),
                    Some(panes::Edge::Top) => area.left_0().top_0().w_full().h(half),
                    Some(panes::Edge::Bottom) => area.left_0().bottom_0().w_full().h(half),
                    None => area.inset_0(),
                })
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .border_2()
                .border_color(theme.drag_border)
                .bg(theme.drop_target)
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(theme.popover)
                        .text_color(theme.popover_foreground)
                        .text_sm()
                        .child(text),
                )
                .test_text(text)
                .into_any_element(),
        )
    }

    /// Opens a tab again from what was stored of it.
    fn push_snapshot(
        &mut self,
        snapshot: TabSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match snapshot {
            TabSnapshot::Query {
                title,
                sql,
                target,
                file,
                unsaved,
                source,
            } => {
                let tab = self.push_query_tab(title, &sql, target, window, cx);
                tab.update(cx, |tab, cx| {
                    if let Some(file) = file {
                        tab.set_file(file, unsaved, cx);
                    }
                    tab.set_source(source, cx);
                });
            }
            TabSnapshot::Data {
                target,
                schema,
                table,
                view,
            } => {
                let kind = if view {
                    RelationKind::View
                } else {
                    RelationKind::Table
                };
                self.push_data_tab(
                    target,
                    TableRef::new(schema, table),
                    kind,
                    Filter::default(),
                    window,
                    cx,
                );
            }
            TabSnapshot::Structure {
                target,
                schema,
                table,
                view,
                materialized,
            } => {
                let kind = match (view, materialized) {
                    (_, true) => RelationKind::MaterializedView,
                    (true, false) => RelationKind::View,
                    (false, false) => RelationKind::Table,
                };
                self.push_structure_tab(target, TableRef::new(schema, table), kind, window, cx);
            }
            TabSnapshot::Admin { target } => {
                self.push_admin_tab(target, window, cx);
            }
            TabSnapshot::Diagram {
                target,
                schema,
                table,
            } => {
                let scope = match table {
                    Some(table) => DiagramScope::Around(TableRef::new(schema, table)),
                    None => DiagramScope::Schema(schema),
                };
                self.push_diagram_tab(target, scope, window, cx);
            }
            // A console of a connection that is no Redis one any more (its
            // engine changed) is not opened.
            TabSnapshot::RedisConsole { target, text } => {
                if !self.is_sql_connection(&target.connection, cx) {
                    self.push_redis_console(target, &text, window, cx);
                }
            }
            TabSnapshot::RedisKeys { target } => {
                if !self.is_sql_connection(&target.connection, cx) {
                    self.push_redis_keys(target, window, cx);
                }
            }
        }
    }

    /// Titles of the open tabs, in order.
    #[cfg(test)]
    pub fn tab_titles(&self, cx: &App) -> Vec<String> {
        self.tabs
            .iter()
            .map(|tab| tab.title(cx).to_string())
            .collect()
    }

    /// The groups of tabs as text, for tests (K19): `[A, B*]` a group, its
    /// shown tab starred, `>` before the focused one; ` | ` between groups side
    /// by side, ` / ` between groups one above the other, in parentheses.
    #[cfg(test)]
    pub fn layout_text(&self, cx: &App) -> String {
        fn text(this: &Workspace, pane: &panes::Pane<EntityId>, cx: &App) -> String {
            match pane {
                panes::Pane::Tabs(group) => {
                    let titles: Vec<String> = group
                        .tabs
                        .iter()
                        .enumerate()
                        .filter_map(|(position, id)| {
                            let title = this.tabs[this.index_of(*id)?].title(cx);
                            let star = if position == group.active { "*" } else { "" };
                            Some(format!("{title}{star}"))
                        })
                        .collect();
                    let focus = if group.id == this.panes.focused() {
                        ">"
                    } else {
                        ""
                    };
                    format!("{focus}[{}]", titles.join(", "))
                }
                panes::Pane::Split { axis, children, .. } => {
                    let between = match axis {
                        panes::Axis::Row => " | ",
                        panes::Axis::Column => " / ",
                    };
                    let inner: Vec<String> =
                        children.iter().map(|child| text(this, child, cx)).collect();
                    format!("({})", inner.join(between))
                }
            }
        }
        text(self, self.panes.root(), cx)
    }

    /// The ids of the groups, in order; for tests.
    #[cfg(test)]
    pub fn group_ids(&self) -> Vec<panes::GroupId> {
        self.panes.groups().iter().map(|group| group.id).collect()
    }

    /// The shares of the top split, `[1.0]` with one group; for tests.
    #[cfg(test)]
    pub fn root_shares(&self) -> Vec<f32> {
        match self.panes.root() {
            panes::Pane::Split { shares, .. } => shares.clone(),
            panes::Pane::Tabs(_) => vec![1.],
        }
    }

    /// What would be stored of the open tabs now; for tests.
    #[cfg(test)]
    pub fn tab_snapshots(&self, cx: &App) -> Vec<TabSnapshot> {
        self.tabs
            .iter()
            .filter_map(|tab| tab.snapshot(cx))
            .collect()
    }

    /// What the tab bar writes on each tab; for tests.
    #[cfg(test)]
    pub fn tab_labels(&self, cx: &App) -> Vec<String> {
        self.tabs
            .iter()
            .map(|tab| tab.label(cx).to_string())
            .collect()
    }

    /// The tab at `index`, when it shows a table's structure; for tests.
    #[cfg(test)]
    pub fn structure_tab_at(&self, index: usize) -> Option<Entity<StructureTab>> {
        self.tabs.get(index)?.structure().cloned()
    }

    /// The tab at `index`, when it shows a table's data; for tests.
    #[cfg(test)]
    pub fn data_tab_at(&self, index: usize) -> Option<Entity<DataTab>> {
        self.tabs.get(index)?.data().cloned()
    }

    /// The tab at `index`, when it administers a server; for tests.
    #[cfg(test)]
    pub fn admin_tab_at(&self, index: usize) -> Option<Entity<AdminTab>> {
        self.tabs.get(index)?.admin().cloned()
    }

    /// Whether the active tab is wholly inside the tab strip (the rows,
    /// the side list), and whether it overflows; for tests.
    #[cfg(test)]
    pub fn active_tab_in_view(&self) -> (bool, bool) {
        let strip = self.strip_scroll(self.panes.focused());
        let (viewport, offset) = (strip.bounds(), strip.offset());
        let position = self
            .panes
            .group(self.panes.focused())
            .map_or(0, |group| group.active);
        // Item bounds are laid out unscrolled: on screen at x + offset.
        let inside = strip.bounds_for_item(position).is_some_and(|tab| {
            tab.left() + offset.x >= viewport.left() - px(1.)
                && tab.right() + offset.x <= viewport.right() + px(1.)
                && tab.top() + offset.y >= viewport.top() - px(1.)
                && tab.bottom() + offset.y <= viewport.bottom() + px(1.)
        });
        let overflow = strip.max_offset();
        (inside, overflow.x > px(0.) || overflow.y > px(0.))
    }

    /// The tab cut at the start of the focused group's strip (the left of
    /// one row, the top of the rows and of the side list), if one is; for
    /// tests (K55).
    #[cfg(test)]
    pub fn tab_cut_at_start(&self, cx: &App) -> Option<usize> {
        self.strip_tabs(cx)
            .into_iter()
            .position(|(start, end, edge)| start < edge - px(1.) && end > edge + px(1.))
    }

    /// The first tab wholly in the focused group's strip; for tests (K55).
    #[cfg(test)]
    pub fn first_tab_in_view(&self, cx: &App) -> Option<usize> {
        self.strip_tabs(cx)
            .into_iter()
            .position(|(start, _, edge)| start >= edge - px(1.))
    }

    /// Each tab of the focused group's strip along its axis, as shown: its
    /// start and end, and where the strip starts.
    #[cfg(test)]
    fn strip_tabs(&self, cx: &App) -> Vec<(Pixels, Pixels, Pixels)> {
        let strip = self.strip_scroll(self.panes.focused());
        let (viewport, offset) = (strip.bounds(), strip.offset());
        let across = AppState::get(cx).settings.tab_layout == TabLayout::SingleRow;
        let count = (self.panes.group(self.panes.focused())).map_or(0, |group| group.tabs.len());
        (0..count)
            .map_while(|index| strip.bounds_for_item(index))
            .map(|tab| match across {
                true => (
                    tab.left() + offset.x,
                    tab.right() + offset.x,
                    viewport.left(),
                ),
                false => (
                    tab.top() + offset.y,
                    tab.bottom() + offset.y,
                    viewport.top(),
                ),
            })
            .collect()
    }

    /// Whether Kerno decided to quit; for tests.
    #[cfg(test)]
    pub fn quit_requested(&self) -> bool {
        self.quit_requested
    }

    /// Index of the active tab, when there is one.
    #[cfg(test)]
    pub fn active_tab_index(&self) -> Option<usize> {
        (!self.tabs.is_empty()).then_some(self.active_index())
    }

    /// The active tab, when it is a query tab.
    pub fn active_query_tab(&self) -> Option<&Entity<QueryTab>> {
        self.active_open()?.query()
    }

    /// The active tab, when it shows a table's data.
    pub fn active_data_tab(&self) -> Option<&Entity<DataTab>> {
        self.active_open()?.data()
    }

    /// The active tab, when it shows a table's structure.
    #[cfg(test)]
    pub fn active_structure_tab(&self) -> Option<&Entity<StructureTab>> {
        self.active_open()?.structure()
    }

    /// The active tab, when it administers a server.
    #[cfg(test)]
    pub fn active_admin_tab(&self) -> Option<&Entity<AdminTab>> {
        self.active_open()?.admin()
    }

    /// The active tab, when it is the Tasks view.
    #[cfg(test)]
    pub fn active_tasks_tab(&self) -> Option<&Entity<TasksView>> {
        self.active_open()?.tasks()
    }

    /// The active tab, when it is a table form.
    pub fn active_table_editor(&self) -> Option<&Entity<TableEditor>> {
        self.active_open()?.table_editor()
    }

    /// Opens the data of a table in a tab of its own.
    fn push_data_tab(
        &mut self,
        target: Target,
        table: TableRef,
        kind: RelationKind,
        filter: Filter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DataTab> {
        let connections = self.connections.clone();
        let tab = cx.new(|cx| DataTab::new(target, table, kind, filter, connections, window, cx));
        // The other end of a foreign key opens beside it.
        let subscription = cx.subscribe_in(
            &tab,
            window,
            |this, tab, event: &DataTabEvent, window, cx| {
                let target = tab.read(cx).target().clone();
                match event {
                    DataTabEvent::Open {
                        table,
                        kind,
                        filter,
                    } => {
                        this.open_data(target, table.clone(), *kind, filter.clone(), window, cx);
                    }
                    DataTabEvent::OpenStructure { table, kind } => {
                        this.open_structure(target, table.clone(), *kind, window, cx);
                    }
                    // In the table's schema; a MySQL table's is its database.
                    DataTabEvent::OpenQuery { title, sql } => {
                        let schema = tab.read(cx).table().schema.clone();
                        let has_schemas = this
                            .connections
                            .read(cx)
                            .meta_session(&target.connection)
                            .is_some_and(|meta| meta.dialect().has_schemas());
                        let target = if has_schemas {
                            Target {
                                schema: Some(schema),
                                ..target
                            }
                        } else {
                            Target {
                                database: Some(schema),
                                schema: None,
                                ..target
                            }
                        };
                        this.open_query(title.clone(), sql, Some(target), window, cx);
                    }
                    DataTabEvent::AskAi(ask) => this.ask_ai(target, ask.clone(), window, cx),
                    DataTabEvent::TableGone { table } => {
                        let navigator = this.sidebar.read(cx).navigator().clone();
                        navigator.update(cx, |navigator, cx| {
                            navigator.refresh_tables(
                                &target.connection,
                                target.database.as_deref(),
                                &table.schema,
                                cx,
                            )
                        });
                    }
                }
            },
        );
        self.tab_subscriptions.insert(tab.entity_id(), subscription);
        self.tabs.push(OpenTab::Data(tab.clone()));
        self.adopt_last_tab();
        tab
    }

    /// Shows the data of a table: in the tab that already shows it, when
    /// nothing asks for other rows, else in a new one.
    pub fn open_data(
        &mut self,
        target: Target,
        table: TableRef,
        kind: RelationKind,
        filter: Filter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DataTab> {
        let open = self.tabs.iter().position(|tab| {
            tab.data().is_some_and(|tab| {
                let tab = tab.read(cx);
                filter.is_empty() && tab.target() == &target && tab.table() == &table
            })
        });
        if let Some(index) = open {
            self.activate_tab(index, window, cx);
            return self.tabs[index].data().expect("a data tab").clone();
        }
        let tab = self.push_data_tab(target, table, kind, filter, window, cx);
        self.activate_tab(self.active_index(), window, cx);
        self.schedule_save(cx);
        tab
    }

    /// Opens the structure of a table in a tab of its own.
    fn push_structure_tab(
        &mut self,
        target: Target,
        table: TableRef,
        kind: RelationKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<StructureTab> {
        let connections = self.connections.clone();
        let tab = cx.new(|cx| StructureTab::new(target, table, kind, connections, window, cx));
        // One subscription per tab: `close_tab_at` drops it with the tab.
        let subscription = cx.subscribe_in(
            &tab,
            window,
            |this, tab, event: &StructureTabEvent, window, cx| {
                let target = tab.read(cx).target().clone();
                match event {
                    StructureTabEvent::OpenStructure { table, kind } => {
                        this.open_structure(target, table.clone(), *kind, window, cx);
                    }
                    StructureTabEvent::OpenData { table, kind } => {
                        this.open_data(target, table.clone(), *kind, Filter::default(), window, cx);
                    }
                    StructureTabEvent::EditTable { table } => {
                        let schema = table.schema.clone();
                        this.open_table_editor(target, schema, Some(table.clone()), window, cx);
                    }
                    StructureTabEvent::ViewDiagram { table } => {
                        let scope = DiagramScope::Around(table.clone());
                        this.open_diagram(target, scope, window, cx);
                    }
                    StructureTabEvent::AskAi(ask) => this.ask_ai(target, ask.clone(), window, cx),
                }
            },
        );
        self.tab_subscriptions.insert(tab.entity_id(), subscription);
        self.tabs.push(OpenTab::Structure(tab.clone()));
        self.adopt_last_tab();
        tab
    }

    /// Shows the structure of a table: in the tab that already shows it,
    /// else in a new one.
    pub fn open_structure(
        &mut self,
        target: Target,
        table: TableRef,
        kind: RelationKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<StructureTab> {
        let open = self.tabs.iter().position(|tab| {
            tab.structure().is_some_and(|tab| {
                let tab = tab.read(cx);
                tab.target() == &target && tab.table() == &table
            })
        });
        if let Some(index) = open {
            self.activate_tab(index, window, cx);
            return self.tabs[index]
                .structure()
                .expect("a structure tab")
                .clone();
        }
        let tab = self.push_structure_tab(target, table, kind, window, cx);
        self.activate_tab(self.active_index(), window, cx);
        self.schedule_save(cx);
        tab
    }

    /// Opens an ER diagram in a tab of its own.
    fn push_diagram_tab(
        &mut self,
        target: Target,
        scope: DiagramScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DiagramTab> {
        let connections = self.connections.clone();
        let tab = cx.new(|cx| DiagramTab::new(target, scope, connections, window, cx));
        // One subscription per tab: `close_tab_at` drops it with the tab.
        let subscription = cx.subscribe_in(
            &tab,
            window,
            |this, tab, event: &DiagramTabEvent, window, cx| {
                let target = tab.read(cx).target().clone();
                match event {
                    DiagramTabEvent::OpenData { table } => {
                        let kind = RelationKind::Table;
                        this.open_data(target, table.clone(), kind, Filter::default(), window, cx);
                    }
                    DiagramTabEvent::OpenStructure { table } => {
                        this.open_structure(target, table.clone(), RelationKind::Table, window, cx);
                    }
                    DiagramTabEvent::Document { tables } => {
                        let schema = tab.read(cx).scope().schema().to_string();
                        let target = Target {
                            schema: Some(schema),
                            ..target
                        };
                        this.export_schema(target, tables.clone(), window, cx);
                    }
                }
            },
        );
        self.tab_subscriptions.insert(tab.entity_id(), subscription);
        self.tabs.push(OpenTab::Diagram(tab.clone()));
        self.adopt_last_tab();
        tab
    }

    /// Shows the ER diagram of a schema, or of a table and its neighbours:
    /// in the tab that already shows it, else in a new one.
    pub fn open_diagram(
        &mut self,
        target: Target,
        scope: DiagramScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DiagramTab> {
        let open = self.tabs.iter().position(|tab| {
            tab.diagram().is_some_and(|tab| {
                let tab = tab.read(cx);
                tab.target() == &target && tab.scope() == &scope
            })
        });
        if let Some(index) = open {
            self.activate_tab(index, window, cx);
            return self.tabs[index].diagram().expect("a diagram tab").clone();
        }
        let tab = self.push_diagram_tab(target, scope, window, cx);
        self.activate_tab(self.active_index(), window, cx);
        self.schedule_save(cx);
        tab
    }

    /// Shows a Redis key: in the tab that already shows it, else in a new
    /// one (K90, D-164).
    pub fn open_redis_key(
        &mut self,
        target: Target,
        name: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<KeyTab> {
        let open = self.tabs.iter().position(|tab| {
            tab.redis_key().is_some_and(|tab| {
                let tab = tab.read(cx);
                tab.target() == &target && tab.name() == name.as_slice()
            })
        });
        match open {
            Some(index) => {
                self.activate_tab(index, window, cx);
                self.tabs[index].redis_key().expect("a key tab").clone()
            }
            None => {
                let (connections, navigator) = (
                    self.connections.clone(),
                    self.sidebar.read(cx).navigator().downgrade(),
                );
                let tab =
                    cx.new(|cx| KeyTab::new(target, name, connections, navigator, window, cx));
                self.tabs.push(OpenTab::RedisKey(tab.clone()));
                self.adopt_last_tab();
                self.activate_tab(self.active_index(), window, cx);
                tab
            }
        }
    }

    /// A new console tab on `target` (a Redis connection and its database
    /// number), holding `text` (K90 R3, D-171).
    pub fn open_redis_console(
        &mut self,
        target: Target,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ConsoleTab> {
        let tab = self.push_redis_console(target, text, window, cx);
        self.activate_tab(self.active_index(), window, cx);
        let editor = tab.read(cx).editor().clone();
        window.defer(cx, move |window, cx| {
            editor.read(cx).focus_handle(cx).focus(window, cx)
        });
        self.schedule_save(cx);
        tab
    }

    fn push_redis_console(
        &mut self,
        target: Target,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ConsoleTab> {
        let (connections, navigator) = (
            self.connections.clone(),
            self.sidebar.read(cx).navigator().downgrade(),
        );
        let tab = cx.new(|cx| ConsoleTab::new(target, text, connections, navigator, window, cx));
        let subscription = cx.subscribe(&tab, |this, _, event: &ConsoleEvent, cx| match event {
            ConsoleEvent::Changed => this.schedule_save(cx),
        });
        self.tab_subscriptions.insert(tab.entity_id(), subscription);
        self.tabs.push(OpenTab::RedisConsole(tab.clone()));
        self.adopt_last_tab();
        tab
    }

    /// The console tabs open, in order; for tests.
    #[cfg(test)]
    pub fn redis_console_tabs(&self) -> Vec<Entity<ConsoleTab>> {
        self.tabs
            .iter()
            .filter_map(OpenTab::redis_console)
            .cloned()
            .collect()
    }

    /// The active tab when it is a console.
    fn active_console(&self) -> Option<&Entity<ConsoleTab>> {
        self.active_open().and_then(OpenTab::redis_console)
    }

    /// Shows the Keys tab of a Redis database (`target`'s database is its
    /// number): the one open, else a new one, its search with the keyboard
    /// (K90 R7, D-192).
    pub fn open_redis_keys(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<KeysTab> {
        let open = (self.tabs.iter()).position(|tab| {
            tab.redis_keys()
                .is_some_and(|tab| tab.read(cx).target() == &target)
        });
        let (index, tab) = match open {
            Some(index) => (
                index,
                self.tabs[index].redis_keys().expect("a Keys tab").clone(),
            ),
            None => {
                let tab = self.push_redis_keys(target, window, cx);
                self.schedule_save(cx);
                (self.active_index(), tab)
            }
        };
        self.activate_tab(index, window, cx);
        let shown = tab.clone();
        window.defer(cx, move |window, cx| {
            shown.update(cx, |tab, cx| tab.focus_search(window, cx))
        });
        tab
    }

    fn push_redis_keys(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<KeysTab> {
        let (connections, navigator) = (
            self.connections.clone(),
            self.sidebar.read(cx).navigator().downgrade(),
        );
        let tab = cx.new(|cx| KeysTab::new(target, connections, navigator, window, cx));
        self.tabs.push(OpenTab::RedisKeys(tab.clone()));
        self.adopt_last_tab();
        tab
    }

    /// The Keys tabs open, in order.
    pub fn redis_keys_tabs(&self) -> Vec<Entity<KeysTab>> {
        (self.tabs.iter())
            .filter_map(OpenTab::redis_keys)
            .cloned()
            .collect()
    }

    /// "Browse keys" of a Redis connection (its menu, the palette): the Keys
    /// tab of its own database, connected first when it is not.
    fn browse_keys_on(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let target = redis_target(&self.connections, id, cx);
        self.when_connected(id, window, cx, move |this, window, cx| {
            this.open_redis_keys(target, window, cx);
        });
    }

    /// The palette's "Browse Keys": on the Redis connection being browsed
    /// or of the active tab.
    fn browse_keys(
        &mut self,
        _: &crate::actions::BrowseKeys,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = (self.sidebar.read(cx).navigator().read(cx).connection())
            .map(str::to_string)
            .or_else(|| self.command_connection(cx))
            .filter(|id| !self.is_sql_connection(id, cx));
        match current {
            Some(id) => self.browse_keys_on(&id, window, cx),
            None => window.push_notification(
                Notification::warning("Browse keys: choose a Redis connection first."),
                cx,
            ),
        }
    }

    /// ⌘F in a Keys tab, or the palette's "Search Keys": the active Keys
    /// tab's search.
    fn search_keys(
        &mut self,
        _: &crate::actions::SearchKeys,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.active_open().and_then(OpenTab::redis_keys).cloned() {
            Some(tab) => tab.update(cx, |tab, cx| tab.focus_search(window, cx)),
            None => window.push_notification(
                Notification::warning("Search keys: open a Keys tab first (Browse keys)."),
                cx,
            ),
        }
    }

    /// A Redis connection opened by hand with no tab of its own open: its
    /// own database's Keys tab opens (K90 R7).
    fn open_keys_once_connected(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let opened = self
            .connections
            .update(cx, |connections, _| connections.take_by_hand(id));
        if !opened || self.is_sql_connection(id, cx) {
            return;
        }
        let open = (self.tabs.iter()).any(|tab| tab.connection(cx).as_deref() == Some(id));
        if !open {
            let target = redis_target(&self.connections, id, cx);
            self.open_redis_keys(target, window, cx);
        }
    }

    /// The key tabs open, in order.
    pub fn redis_key_tabs(&self) -> Vec<Entity<KeyTab>> {
        self.tabs
            .iter()
            .filter_map(OpenTab::redis_key)
            .cloned()
            .collect()
    }

    /// Shows the extensions manager of a PostgreSQL database, on `extension`
    /// when given: in the tab that already shows that database, else in a
    /// new one (K27).
    pub fn open_extensions(
        &mut self,
        target: Target,
        extension: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ExtensionsTab> {
        let target = Target {
            schema: None,
            database: target.database.clone().or_else(|| {
                self.connections
                    .read(cx)
                    .meta_session(&target.connection)
                    .and_then(|meta| meta.database())
            }),
            ..target
        };
        let open = self.tabs.iter().position(|tab| {
            tab.extensions()
                .is_some_and(|tab| tab.read(cx).target() == &target)
        });
        let tab = match open {
            Some(index) => {
                self.activate_tab(index, window, cx);
                self.tabs[index]
                    .extensions()
                    .expect("an extensions tab")
                    .clone()
            }
            None => {
                let connections = self.connections.clone();
                let tab = cx.new(|cx| ExtensionsTab::new(target, connections, window, cx));
                // One subscription per tab: `close_tab_at` drops it with the tab.
                let subscription =
                    cx.subscribe(&tab, |this, tab, event: &ExtensionsTabEvent, cx| {
                        let ExtensionsTabEvent::Changed = event;
                        let target = tab.read(cx).target().clone();
                        let database = tab.read(cx).database().to_string();
                        let navigator = this.sidebar.read(cx).navigator().clone();
                        navigator.update(cx, |navigator, cx| {
                            navigator.refresh_extensions(&target.connection, &database, cx)
                        });
                    });
                self.tab_subscriptions.insert(tab.entity_id(), subscription);
                self.tabs.push(OpenTab::Extensions(tab.clone()));
                self.adopt_last_tab();
                self.activate_tab(self.active_index(), window, cx);
                tab
            }
        };
        if let Some(extension) = extension {
            tab.update(cx, |tab, cx| tab.select_when_read(extension, window, cx));
        }
        tab
    }

    /// Shows the compare of `sides`: in the tab that already shows it, else
    /// in a new one (K30).
    pub fn open_compare(
        &mut self,
        sides: Sides,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<CompareTab> {
        let open = self.tabs.iter().position(|tab| {
            tab.compare()
                .is_some_and(|tab| tab.read(cx).sides() == &sides)
        });
        if let Some(index) = open {
            self.activate_tab(index, window, cx);
            return self.tabs[index].compare().expect("a compare tab").clone();
        }
        let connections = self.connections.clone();
        let tab = cx.new(|cx| CompareTab::new(sides, connections, window, cx));
        // One subscription per tab: `close_tab_at` drops it with the tab.
        let subscription = cx.subscribe_in(
            &tab,
            window,
            |this, _, event: &CompareTabEvent, window, cx| match event {
                CompareTabEvent::OpenScript { target, title, sql } => {
                    this.open_query(title.clone(), sql, Some(target.clone()), window, cx);
                }
                CompareTabEvent::Open {
                    target,
                    object,
                    ddl,
                } => match object {
                    ObjectRef::Relation(table, kind) => {
                        this.open_structure(target.clone(), table.clone(), *kind, window, cx);
                    }
                    other => {
                        let title = other.name().to_string();
                        this.open_query(title, ddl, Some(target.clone()), window, cx);
                    }
                },
            },
        );
        self.tab_subscriptions.insert(tab.entity_id(), subscription);
        self.tabs.push(OpenTab::Compare(tab.clone()));
        self.adopt_last_tab();
        self.activate_tab(self.active_index(), window, cx);
        tab
    }

    /// Opens "Compare schemas…" with `source` as its source, when given.
    fn compare_schemas(
        &mut self,
        source: Option<Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = cx.entity().downgrade();
        crate::compare_dialog::open(self.connections.clone(), workspace, source, window, cx);
    }

    /// Shows the data compare of `spec`: in the tab that already shows it,
    /// else in a new one (K60).
    pub fn open_data_compare(
        &mut self,
        spec: data_compare_tab::Spec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DataCompareTab> {
        let open = self.tabs.iter().position(|tab| {
            tab.data_compare()
                .is_some_and(|tab| tab.read(cx).spec() == &spec)
        });
        if let Some(index) = open {
            self.activate_tab(index, window, cx);
            return self.tabs[index]
                .data_compare()
                .expect("a data compare tab")
                .clone();
        }
        let connections = self.connections.clone();
        let tab = cx.new(|cx| DataCompareTab::new(spec, connections, window, cx));
        // One subscription per tab: `close_tab_at` drops it with the tab.
        let subscription = cx.subscribe_in(
            &tab,
            window,
            |this, _, event: &DataCompareTabEvent, window, cx| match event {
                DataCompareTabEvent::OpenScript { target, title, sql } => {
                    this.open_query(title.clone(), sql, Some(target.clone()), window, cx);
                }
            },
        );
        self.tab_subscriptions.insert(tab.entity_id(), subscription);
        self.tabs.push(OpenTab::DataCompare(tab.clone()));
        self.adopt_last_tab();
        self.activate_tab(self.active_index(), window, cx);
        tab
    }

    /// Opens "Compare data…" with `source` (a place and a table) on both
    /// sides, when given; the palette's command takes the active data
    /// tab's table.
    fn compare_data(
        &mut self,
        source: Option<(Target, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = source.or_else(|| {
            let tab = self.active_open()?.data()?;
            self.data_tab_place(tab, cx)
        });
        let workspace = cx.entity().downgrade();
        crate::data_compare_dialog::open(self.connections.clone(), workspace, source, window, cx);
    }

    /// Opens "Generate test data…" on `source` (a place and a table), else on
    /// the active data tab's table (K72).
    fn generate_test_data(
        &mut self,
        source: Option<(Target, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = source.or_else(|| {
            let tab = self.active_open()?.data()?;
            self.data_tab_place(tab, cx)
        });
        let Some((target, name)) = source else {
            window.push_notification(
                Notification::warning(
                    "Generate test data: open a table, or right-click one in the tree.",
                ),
                cx,
            );
            return;
        };
        let Some(schema) = target.schema.clone().or_else(|| target.database.clone()) else {
            return;
        };
        let workspace = cx.entity().downgrade();
        crate::test_data_dialog::open(
            self.connections.clone(),
            workspace,
            target,
            TableRef::new(schema, name),
            window,
            cx,
        );
    }

    /// The place and the name of a data tab's table: its own schema, or
    /// its database on engines without schemas.
    fn data_tab_place(&self, tab: &Entity<DataTab>, cx: &App) -> Option<(Target, String)> {
        let tab = tab.read(cx);
        let (target, table) = (tab.target(), tab.table());
        let meta = self.connections.read(cx).meta_session(&target.connection)?;
        let place = if meta.dialect().has_schemas() {
            Target {
                schema: Some(table.schema.clone()),
                ..target.clone()
            }
        } else {
            Target {
                connection: target.connection.clone(),
                database: Some(table.schema.clone()),
                schema: None,
            }
        };
        Some((place, table.name.clone()))
    }

    /// The open data compare tabs, in tab order; for tests.
    #[cfg(test)]
    pub fn data_compare_tabs(&self) -> Vec<Entity<DataCompareTab>> {
        self.tabs
            .iter()
            .filter_map(|tab| tab.data_compare().cloned())
            .collect()
    }

    /// Opens "Export schema…" on the schema of `target`, `tables` ticked
    /// alone when given (K31).
    pub fn export_schema(
        &mut self,
        target: Target,
        tables: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::schema_export_dialog::SchemaExportDialog>> {
        crate::schema_export_dialog::open(self.connections.clone(), target, tables, window, cx)
    }

    /// The palette's and the Tools menu's "Export Schema…": of the active
    /// diagram's tables, else of the active tab's schema, else of the
    /// connection the tree browses.
    fn export_schema_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(diagram) = self.active_open().and_then(OpenTab::diagram).cloned() {
            diagram.update(cx, |tab, cx| tab.export_document(cx));
            return;
        }
        match self
            .active_open()
            .and_then(|tab| tab.target(cx))
            .or_else(|| self.default_target(cx))
        {
            Some(target) => {
                self.export_schema(target, Vec::new(), window, cx);
            }
            None => window.push_notification(
                Notification::warning(
                    "Export schema: connect first, or right-click a schema in the tree.",
                ),
                cx,
            ),
        }
    }

    /// The open compare tabs, in tab order; for tests.
    #[cfg(test)]
    pub fn compare_tabs(&self) -> Vec<Entity<CompareTab>> {
        self.tabs
            .iter()
            .filter_map(|tab| tab.compare().cloned())
            .collect()
    }

    /// The palette's "Manage Extensions…": of the database selected in the
    /// tree, else of the active tab's PostgreSQL database; says why when
    /// there is none.
    fn manage_extensions_command(
        &mut self,
        _: &crate::actions::ManageExtensions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let navigator = self.sidebar.read(cx).navigator().clone();
        if navigator.read(cx).has_selected_object(cx) {
            self.on_tree(TreeAction::ManageExtensions, window, cx);
            return;
        }
        let target = self
            .active_open()
            .and_then(|tab| tab.target(cx))
            .filter(|target| {
                self.connections
                    .read(cx)
                    .meta_session(&target.connection)
                    .is_some_and(|meta| meta.engine() == kerno_core::Engine::Postgres)
            });
        match target {
            Some(target) => {
                self.open_extensions(target, None, window, cx);
            }
            None => window.push_notification(
                Notification::warning(
                    "Manage Extensions: select a database of a PostgreSQL connection in the tree first.",
                ),
                cx,
            ),
        }
    }

    /// The palette's "View ER Diagram": of the table of the active
    /// structure tab, else of what is selected in the schema tree.
    fn view_diagram_command(
        &mut self,
        _: &crate::actions::ViewDiagram,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let structure = self.active_open().and_then(OpenTab::structure).map(|tab| {
            let tab = tab.read(cx);
            (tab.target().clone(), tab.table().clone())
        });
        match structure {
            Some((target, table)) => {
                self.open_diagram(target, DiagramScope::Around(table), window, cx);
            }
            None => self.on_tree(TreeAction::ViewDiagram, window, cx),
        }
    }

    /// The tab at `index`, when it shows a diagram; for tests.
    #[cfg(test)]
    pub fn diagram_tab_at(&self, index: usize) -> Option<Entity<DiagramTab>> {
        self.tabs.get(index)?.diagram().cloned()
    }

    /// The open extensions managers, in tab order; for tests.
    #[cfg(test)]
    pub fn extensions_tabs(&self) -> Vec<Entity<ExtensionsTab>> {
        self.tabs
            .iter()
            .filter_map(|tab| tab.extensions().cloned())
            .collect()
    }

    /// Opens the administration of a server in a tab of its own.
    fn push_admin_tab(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<AdminTab> {
        let (connections, shown) = (self.connections.clone(), self.shown_tab.clone());
        let tab = cx.new(|cx| AdminTab::new(target, connections, shown, window, cx));
        // One subscription per tab: `close_tab_at` drops it with the tab. The
        // tab's title follows the connection's name.
        self.tab_subscriptions
            .insert(tab.entity_id(), cx.observe(&tab, |_, _, cx| cx.notify()));
        self.tabs.push(OpenTab::Admin(tab.clone()));
        self.adopt_last_tab();
        tab
    }

    /// Shows the administration of a connection's server: in the tab that
    /// already shows it, else in a new one.
    pub fn open_admin(
        &mut self,
        connection: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<AdminTab> {
        let open = self.tabs.iter().position(|tab| {
            tab.admin()
                .is_some_and(|tab| tab.read(cx).target().connection == connection)
        });
        if let Some(index) = open {
            self.activate_tab(index, window, cx);
            return self.tabs[index].admin().expect("an admin tab").clone();
        }
        let tab = self.push_admin_tab(connection_target(connection), window, cx);
        self.activate_tab(self.active_index(), window, cx);
        self.schedule_save(cx);
        tab
    }

    /// Runs a Filter ▸ entry of the schema tree on its selected node.
    fn filter_in_tree(
        &mut self,
        action: FilterAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let navigator = self.sidebar.read(cx).navigator().clone();
        navigator.update(cx, |navigator, cx| {
            navigator.filter_selected(action, window, cx)
        });
    }

    /// The palette's "Server Administration": of the active tab's
    /// connection, else of the one selected in the sidebar.
    fn open_admin_command(&mut self, _: &OpenAdmin, window: &mut Window, cx: &mut Context<Self>) {
        self.open_admin_here(window, cx);
    }

    /// The administration of the active tab's connection, else of the one
    /// selected in the sidebar; says so when there is none.
    fn open_admin_here(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<AdminTab>> {
        let connection = self
            .active_open()
            .and_then(|tab| tab.connection(cx))
            .or_else(|| self.sidebar.read(cx).selected(cx));
        let file = connection.as_ref().is_some_and(|id| {
            self.connections
                .read(cx)
                .get(id)
                .is_some_and(|saved| saved.config.engine.is_file())
        });
        match connection {
            // SQLite: no sessions, users, grants or settings (D-102).
            Some(_) if file => {
                window.push_notification(
                    Notification::warning(
                        "Server Administration: a database file has no server, so no sessions, \
                         users or settings to show.",
                    ),
                    cx,
                );
                None
            }
            // A Redis server's has sub-tabs of its own (R5, D-175).
            Some(connection) => Some(self.open_admin(&connection, window, cx)),
            None => {
                window.push_notification(
                    Notification::warning("Server Administration: select a connection first."),
                    cx,
                );
                None
            }
        }
    }

    /// Opens the form of `table`, or of a new table in `schema` when `None`:
    /// in the tab that already shows it, else in a new one.
    pub fn open_table_editor(
        &mut self,
        target: Target,
        schema: String,
        table: Option<TableRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TableEditor> {
        let open = table.as_ref().and_then(|table| {
            self.tabs.iter().position(|tab| {
                tab.table_editor().is_some_and(|tab| {
                    let tab = tab.read(cx);
                    tab.target() == &target && tab.table() == Some(table)
                })
            })
        });
        if let Some(index) = open {
            self.activate_tab(index, window, cx);
            return self.tabs[index]
                .table_editor()
                .expect("a table editor")
                .clone();
        }
        let connections = self.connections.clone();
        let tab = cx.new(|cx| TableEditor::new(target, schema, table, connections, window, cx));
        // One subscription per tab: `close_tab_at` drops it with the tab.
        self.tab_subscriptions.insert(
            tab.entity_id(),
            cx.subscribe_in(&tab, window, Self::on_table_editor_event),
        );
        self.tabs.push(OpenTab::TableEditor(tab.clone()));
        self.adopt_last_tab();
        self.activate_tab(self.active_index(), window, cx);
        tab
    }

    /// Shows what a table form changed: the tree, the structure tab of the
    /// table, and the new table's structure in place of its form.
    fn on_table_editor_event(
        &mut self,
        editor: &Entity<TableEditor>,
        event: &TableEditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let TableEditorEvent::Applied { from, table } = event;
        let target = editor.read(cx).target().clone();
        let navigator = self.sidebar.read(cx).navigator().clone();
        navigator.update(cx, |navigator, cx| {
            navigator.refresh_tables(
                &target.connection,
                target.database.as_deref(),
                &table.schema,
                cx,
            )
        });
        let shown = from.as_ref().unwrap_or(table);
        for tab in self.tabs.iter().filter_map(OpenTab::structure) {
            let same = {
                let tab = tab.read(cx);
                tab.target() == &target && tab.table() == shown
            };
            if same {
                let table = table.clone();
                tab.update(cx, |tab, cx| tab.set_table(table, window, cx));
            }
        }
        if from.is_none() {
            // A new table: its structure takes the place of its form.
            let (editor, table) = (editor.clone(), table.clone());
            cx.defer_in(window, move |this, window, cx| {
                if let Some(index) = this
                    .tabs
                    .iter()
                    .position(|tab| tab.table_editor() == Some(&editor))
                {
                    this.close_tab_at(index, window, cx);
                }
                this.open_structure(target, table, RelationKind::Table, window, cx);
            });
        }
        cx.notify();
    }

    /// Whether the saved connection `id` speaks SQL (every engine but
    /// Redis); an unknown one is taken as SQL.
    pub(crate) fn is_sql_connection(&self, id: &str, cx: &App) -> bool {
        (self.connections.read(cx).get(id)).is_none_or(|saved| saved.config.engine.is_sql())
    }

    fn push_query_tab(
        &mut self,
        title: String,
        sql: &str,
        target: Option<Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QueryTab> {
        // A query tab never runs on a Redis connection, whatever opened it.
        let target = target.filter(|target| self.is_sql_connection(&target.connection, cx));
        // Keep "Query N" numbers unique across restored and new tabs.
        if let Some(number) = title
            .strip_prefix("Query ")
            .and_then(|n| n.parse::<usize>().ok())
        {
            self.next_query_number = self.next_query_number.max(number + 1);
        }
        let connections = self.connections.clone();
        let tab = cx.new(|cx| QueryTab::new(title, sql, target, connections, window, cx));
        let editor = tab.read(cx).editor().clone();
        // One subscription per tab: dropped with it.
        let subscription = Subscription::join(
            cx.observe(&editor, |this, _, cx| this.schedule_save(cx)),
            cx.subscribe_in(
                &tab,
                window,
                |this, tab, event: &QueryTabEvent, window, cx| match event {
                    QueryTabEvent::SwitchTarget(target) => {
                        this.switch_target(tab.clone(), target.clone(), window, cx)
                    }
                    QueryTabEvent::SwitchToAutoCommit => {
                        this.switch_to_auto_commit(tab.clone(), window, cx)
                    }
                    QueryTabEvent::Moved => this.schedule_save(cx),
                    QueryTabEvent::OpenQuery { title, sql } => {
                        let target = tab.read(cx).target().cloned();
                        this.open_query(title.clone(), sql, target, window, cx);
                    }
                    // K49: the other end of a foreign key of a result.
                    QueryTabEvent::OpenData { table, filter } => {
                        if let Some(target) = tab.read(cx).target().cloned() {
                            let (table, filter) = (table.clone(), filter.clone());
                            this.open_data(target, table, RelationKind::Table, filter, window, cx);
                        }
                    }
                    QueryTabEvent::SourceApplied => {
                        let tab = tab.read(cx);
                        if let (Some(target), Some(schema)) = (tab.target().cloned(), tab.source())
                        {
                            let schema = schema.to_string();
                            let navigator = this.sidebar.read(cx).navigator().clone();
                            navigator.update(cx, |navigator, cx| {
                                navigator.refresh_source(&target, &schema, cx)
                            });
                        }
                    }
                },
            ),
        );
        self.tab_subscriptions.insert(tab.entity_id(), subscription);
        self.tabs.push(OpenTab::Query(tab.clone()));
        self.adopt_last_tab();
        tab
    }

    /// Shows the tab at `index` in its group, and gives that group and the
    /// tab the keyboard.
    pub(crate) fn activate_tab(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.tabs.get(index) {
            self.panes.activate(tab.entity_id());
            tab.reveal(window, cx);
            tab.focus_handle(cx).focus(window, cx);
            self.schedule_save(cx);
            if AppState::get(cx).settings.link_with_editor {
                self.link_active_tab(cx);
            }
            cx.notify();
        }
    }

    /// Selects the table of the active tab (data, structure or form) in the
    /// schema tree, and its connection in the list (DBeaver's "Link with
    /// editor", `core.navigator.linkeditor`).
    fn link_active_tab(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.active_open() else {
            return;
        };
        let linked = if let Some(tab) = tab.data() {
            let tab = tab.read(cx);
            Some((tab.target().clone(), tab.table().clone(), tab.kind()))
        } else if let Some(tab) = tab.structure() {
            let tab = tab.read(cx);
            Some((tab.target().clone(), tab.table().clone(), tab.kind()))
        } else if let Some(tab) = tab.table_editor() {
            let tab = tab.read(cx);
            tab.table()
                .map(|table| (tab.target().clone(), table.clone(), RelationKind::Table))
        } else {
            None
        };
        let Some((target, table, kind)) = linked else {
            return;
        };
        let navigator = self.sidebar.read(cx).navigator().clone();
        navigator.update(cx, |navigator, cx| {
            navigator.reveal(&target, &table, kind, cx)
        });
    }

    /// Removes the tab at `index` without asking: see `close_tabs`.
    fn close_tab_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(index);
        let tab_id = tab.entity_id();
        // Its server session is closed now, not whenever the tab is dropped
        // (its results may be held a while longer).
        match &tab {
            OpenTab::Query(tab) => tab.update(cx, |tab, cx| tab.close_session(cx)),
            OpenTab::Data(tab) => tab.update(cx, |tab, cx| tab.close_session(cx)),
            OpenTab::Admin(tab) => tab.update(cx, |tab, cx| tab.close_session(cx)),
            // Its apply runs on a session of its own: stopped, not left to
            // run with nobody to see it end (C3).
            OpenTab::TableEditor(tab) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            // Their reads, which a lock can hold, are stopped too.
            OpenTab::Structure(tab) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            OpenTab::Diagram(tab) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            OpenTab::Extensions(tab) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            OpenTab::Compare(tab) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            OpenTab::DataCompare(tab) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            OpenTab::RedisKey(tab) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            // Its own connection is closed with it (D-171).
            OpenTab::RedisConsole(tab) => tab.update(cx, |tab, cx| tab.close(cx)),
            OpenTab::RedisKeys(tab) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            OpenTab::Tasks(_) => {}
        }
        // A closed query tab can be opened again, with its text.
        if let OpenTab::Query(tab) = tab {
            self.closed.push(tab.read(cx).snapshot(cx));
            if self.closed.len() > CLOSED_TABS {
                self.closed.remove(0);
            }
        }
        drop(self.tab_subscriptions.remove(&tab_id));
        // The tab after it in its group is shown (else the one before); a
        // group left empty closes and its space goes to its neighbour.
        self.panes.remove(tab_id);
        self.sync_tabs();
        self.focus_active(window, cx);
        self.schedule_save(cx);
        cx.notify();
    }

    fn position(&self, tab: &OpenTab) -> Option<usize> {
        let id = tab.entity_id();
        self.tabs.iter().position(|open| open.entity_id() == id)
    }

    /// Closes `tabs`, after one question when any of them would lose
    /// something; nothing is closed when the question is cancelled.
    fn close_tabs(&mut self, tabs: Vec<OpenTab>, window: &mut Window, cx: &mut Context<Self>) {
        let losses: Vec<(String, Loss)> = tabs
            .iter()
            .flat_map(|tab| {
                let title = tab.title(cx).to_string();
                tab.losses(cx)
                    .into_iter()
                    .map(move |loss| (title.clone(), loss))
            })
            .collect();
        let confirm = AppState::get(cx).settings.confirm_close_tab;
        let Some((title, text, ok)) = tabs::close_question(&losses, confirm) else {
            self.close_now(&tabs, window, cx);
            return;
        };
        let workspace = cx.entity().downgrade();
        let (title, text) = (SharedString::from(title), SharedString::from(text));
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (workspace, tabs) = (workspace.clone(), tabs.clone());
            alert
                .title(title.clone())
                .description(text.clone())
                .confirm()
                .ok_text(ok)
                .ok_variant(ButtonVariant::Danger)
                .on_ok({
                    let workspace = workspace.clone();
                    move |_, window, cx| {
                        // Once the dialog has closed, so the focus goes to
                        // the tab that is left.
                        let (workspace, tabs) = (workspace.clone(), tabs.clone());
                        window.defer(cx, move |window, cx| {
                            let _ =
                                workspace.update(cx, |this, cx| this.close_now(&tabs, window, cx));
                        });
                        true
                    }
                })
                // Cancelled too, the keyboard goes back to the active tab.
                .on_close(move |_, window, cx| {
                    let workspace = workspace.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = workspace.update(cx, |this, cx| this.focus_active(window, cx));
                    });
                })
        });
    }

    /// Gives the keyboard to the active tab.
    fn focus_active(&self, window: &mut Window, cx: &mut App) {
        match self.active_open() {
            Some(tab) => tab.focus_handle(cx).focus(window, cx),
            None => self.focus_handle.focus(window, cx),
        }
    }

    /// Closes those of `tabs` still open; the active tab stays active when
    /// it is not one of them.
    fn close_now(&mut self, tabs: &[OpenTab], window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active_open().cloned();
        for tab in tabs {
            let Some(index) = self.position(tab) else {
                continue;
            };
            if let OpenTab::Query(query) = tab {
                // Rolled back now, not whenever its session is dropped.
                query.update(cx, |query, cx| query.end_transaction(false, window, cx));
            }
            self.close_tab_at(index, window, cx);
        }
        if let Some(index) = active.and_then(|tab| self.position(&tab)) {
            self.activate_tab(index, window, cx);
        }
    }

    /// The entries of a menu, as they stand now.
    fn menu_entries(&self, of: MenuOf, cx: &App) -> Vec<Entry> {
        match of {
            MenuOf::Tab(index) => match self.tabs.get(index) {
                Some(tab) => self.tab_menu(tab, index, cx),
                None => Vec::new(),
            },
            MenuOf::Bar => tabs::bar_menu(self.tabs.len(), self.closed.len()),
            MenuOf::Status(item) => {
                let text = self
                    .status_items(cx)
                    .into_iter()
                    .find(|(kind, ..)| *kind == item)
                    .map(|(_, text, _)| text)
                    .unwrap_or_default();
                tabs::status_menu(item, &text, &self.status_facts(cx))
            }
        }
    }

    /// A menu, built when it opens.
    fn menu(
        &self,
        of: MenuOf,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let workspace = cx.entity();
        move |menu, window, cx| {
            let entries = workspace.read(cx).menu_entries(of, cx);
            let workspace = workspace.clone();
            let index = match of {
                MenuOf::Tab(index) => Some(index),
                _ => None,
            };
            let menu = tabs::fill_menu(
                menu,
                entries,
                Rc::new(move |action, window, cx| {
                    let workspace = workspace.clone();
                    // Once the menu has closed. A status bar item keeps the
                    // focus it took (and may go away): the keyboard goes back
                    // to the tab before the entry runs, so a dialog it opens
                    // gives the focus back there.
                    window.defer(cx, move |window, cx| {
                        workspace.update(cx, |this, cx| {
                            if matches!(of, MenuOf::Status(_)) || window.focused(cx).is_none() {
                                this.focus_active(window, cx);
                            }
                            this.perform(index, action, window, cx);
                        })
                    });
                }),
                window,
                cx,
            );
            tabs::fit_window(menu, window)
        }
    }

    /// [`Self::status_facts`]; for tests.
    #[cfg(test)]
    pub fn status_facts_for_tests(&self, cx: &App) -> StatusFacts {
        self.status_facts(cx)
    }

    /// What the status bar menus depend on.
    fn status_facts(&self, cx: &App) -> StatusFacts {
        let tab = self.active_open();
        let status = tab.map(|tab| tab.status(cx));
        let query = tab.and_then(OpenTab::query).map(|tab| tab.read(cx));
        let connection = tab.and_then(|tab| tab.connection(cx));
        StatusFacts {
            query: query.is_some(),
            connected: connection.as_ref().is_some_and(|id| {
                matches!(
                    self.connections.read(cx).status(id),
                    Status::Connected { .. }
                )
            }),
            databases: query.map(|tab| tab.databases(cx)).unwrap_or_default(),
            database: status.as_ref().and_then(|status| status.database.clone()),
            transaction: status
                .as_ref()
                .map_or(TxState::Idle, |status| status.transaction),
            manual_commit: query.is_some_and(|tab| tab.manual_commit()),
            running: status.is_some_and(|status| status.running),
            open_connections: self.connections.read(cx).connected_count(),
        }
    }

    /// Does what a menu entry (or its command) says, on the tab at `index`
    /// or the active one.
    pub fn perform(
        &mut self,
        index: Option<usize>,
        action: TabAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = index.unwrap_or(self.active_index());
        let tab = self.tabs.get(index).cloned();
        let query = tab.as_ref().and_then(OpenTab::query).cloned();
        let file = query
            .as_ref()
            .and_then(|tab| tab.read(cx).file().map(Path::to_path_buf));
        // A command run from the palette where its menu entry would be
        // disabled says why, and does nothing.
        let offered = match (&tab, &action) {
            (
                Some(tab),
                TabAction::Rename | TabAction::Duplicate | TabAction::CopyPath | TabAction::Reveal,
            ) => Some(self.tab_menu(tab, index, cx)),
            (_, TabAction::Disconnect | TabAction::Reconnect) => Some(tabs::status_menu(
                StatusItem::Connection,
                "",
                &self.status_facts(cx),
            )),
            _ => None,
        };
        if let Some(entries) = offered {
            let reason = entries
                .into_iter()
                .find_map(|entry| match entry {
                    Entry::Item(offered, reason) if offered == action => Some(reason),
                    _ => None,
                })
                .unwrap_or(Some("the tab has no file"));
            if let Some(reason) = reason {
                window.push_notification(
                    Notification::warning(SharedString::from(format!(
                        "{}: {reason}.",
                        action.label().trim_end_matches('…')
                    ))),
                    cx,
                );
                return;
            }
        }
        let connection = tab.as_ref().and_then(|tab| tab.connection(cx));
        match action {
            TabAction::Close => self.close_tabs(tab.into_iter().collect(), window, cx),
            // Within the tab's group (K19): the other groups keep theirs.
            TabAction::CloseOthers => {
                let others = self
                    .tabs_of_group_at(index)
                    .into_iter()
                    .filter(|other| Some(other.entity_id()) != tab.as_ref().map(OpenTab::entity_id))
                    .collect();
                self.close_tabs(others, window, cx)
            }
            TabAction::CloseToRight => {
                let position = self.place_of(index).map_or(0, |(_, position, _)| position);
                let right = self.tabs_of_group_at(index).into_iter().skip(position + 1).collect();
                self.close_tabs(right, window, cx)
            }
            TabAction::CloseAll => {
                let all = self.tabs_of_group_at(index);
                self.close_tabs(all, window, cx)
            }
            TabAction::Rename => {
                if let Some(query) = query {
                    self.rename_tab(query, window, cx)
                }
            }
            TabAction::SplitRight
            | TabAction::SplitDown
            | TabAction::MoveToOtherGroup
            | TabAction::MoveToNextGroup
            | TabAction::MoveToPreviousGroup => self.regroup(index, &action, window, cx),
            TabAction::Duplicate => {
                if let Some(query) = query {
                    let (sql, target) = {
                        let query = query.read(cx);
                        (query.sql(cx), query.target().cloned())
                    };
                    let title = format!("Query {}", self.next_query_number);
                    self.open_query(title, &sql, target, window, cx);
                }
            }
            TabAction::CopyPath => {
                if let Some(file) = file {
                    cx.write_to_clipboard(ClipboardItem::new_string(file.display().to_string()))
                }
            }
            TabAction::Reveal => {
                if let Some(file) = file {
                    cx.reveal_path(&file)
                }
            }
            TabAction::NewQuery => self.new_query_tab(&NewQueryTab, window, cx),
            TabAction::ReopenClosed => {
                if let Some(snapshot) = self.closed.pop() {
                    self.push_snapshot(snapshot, window, cx);
                    self.activate_tab(self.active_index(), window, cx);
                }
            }
            TabAction::Disconnect => {
                if let Some(id) = connection {
                    let action = format!("Disconnect “{}”", self.connection_name(&id, cx));
                    self.disconnect(vec![id], action, window, cx);
                }
            }
            TabAction::Reconnect => {
                if let Some(id) = connection {
                    self.reconnect(id, window, cx);
                }
            }
            TabAction::Administration => {
                if let Some(id) = connection {
                    self.open_admin(&id, window, cx);
                }
            }
            TabAction::EditConnection => {
                if let Some(id) = connection {
                    Sidebar::edit(self.connections.clone(), id, window, cx)
                }
            }
            TabAction::UseDatabase(database) => {
                if let Some(query) = query {
                    let target = query.read(cx).target().cloned().map(|target| Target {
                        database: Some(database),
                        schema: None,
                        ..target
                    });
                    self.switch_target(query, target, window, cx);
                }
            }
            TabAction::Commit | TabAction::Rollback => {
                if let Some(query) = query {
                    let commit = action == TabAction::Commit;
                    query.update(cx, |query, cx| query.end_transaction(commit, window, cx));
                }
            }
            TabAction::TransactionLog => match query {
                Some(query) => query.update(cx, |query, cx| query.show_transaction_log(window, cx)),
                None => window.push_notification(
                    Notification::warning(
                        "Transaction log: open a query tab; its transaction's statements are \
                         listed.",
                    ),
                    cx,
                ),
            },
            TabAction::ManualCommit(manual) => {
                if let Some(query) = query {
                    query.update(cx, |query, cx| query.request_manual_commit(manual, cx));
                }
            }
            TabAction::Cancel => self.cancel_query(&CancelQuery, window, cx),
            TabAction::ReviewChanges => self.apply_changes(&ApplyChanges, window, cx),
            TabAction::DiscardChanges => self.discard_changes(&DiscardChanges, window, cx),
            TabAction::CopyText(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            TabAction::AboutReadOnly => window.open_alert_dialog(cx, |alert, _, _| {
                alert.title("A read-only connection").description(
                    "Kerno refuses statements that write before they are sent, and the server session is opened read-only. Edit the connection and clear “Read-only” to change data from Kerno.",
                )
            }),
            TabAction::AboutMemoryOnly => window.open_alert_dialog(cx, |alert, _, _| {
                alert.title("Passwords kept in memory only").description(
                    "Kerno writes no password to disk in this run: each password is asked for when you connect and forgotten when Kerno quits. Either KERNO_SECRET_STORE=memory is set, or Settings ▸ Passwords keeps them in the system keychain and none can be used (no Secret Service running on Linux). Choose “Kerno's file” there to save them, or start a Secret Service (GNOME Keyring, KWallet) and restart Kerno.",
                )
            }),
            TabAction::ShowMessages => {
                if let Some(query) = query {
                    query.update(cx, |query, cx| query.show_messages(cx));
                }
            }
            TabAction::NewConnection => self.new_connection(&NewConnection, window, cx),
            TabAction::DisconnectAll => self.disconnect_all(&DisconnectAll, window, cx),
            TabAction::Update
            | TabAction::OpenReleasePage
            | TabAction::SkipVersion
            | TabAction::TurnOffUpdateChecks => self.update_action(action, window, cx),
            TabAction::CompareData => {
                let data = tab.as_ref().and_then(OpenTab::data);
                let source = data.and_then(|data| self.data_tab_place(data, cx));
                self.compare_data(source, window, cx);
            }
            TabAction::GenerateTestData => {
                let data = tab.as_ref().and_then(OpenTab::data);
                let source = data.and_then(|data| self.data_tab_place(data, cx));
                self.generate_test_data(source, window, cx);
            }
            // The editor runs its entries itself.
            other => tracing::warn!(?other, "not an action of the window"),
        }
    }

    /// Asks for a new title for a query tab.
    fn rename_tab(&mut self, tab: Entity<QueryTab>, window: &mut Window, cx: &mut Context<Self>) {
        let current = tab.read(cx).title();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(current));
        let workspace = cx.entity().downgrade();
        let submit = {
            let input = input.clone();
            Rc::new(move |cx: &mut App| {
                let name = input.read(cx).value().trim().to_string();
                if name.is_empty() {
                    return false;
                }
                tab.update(cx, |tab, cx| tab.set_title(name, cx));
                let _ = workspace.update(cx, |this, cx| {
                    this.schedule_save(cx);
                    cx.notify();
                });
                true
            })
        };
        let focus = input.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let (input, on_enter, on_click) = (input.clone(), submit.clone(), submit.clone());
            dialog
                .title("Rename tab")
                .w(px(380.))
                .on_ok(move |_, _, cx| on_enter(cx))
                .content(move |content, _, _| {
                    let on_click = on_click.clone();
                    content.child(
                        v_flex()
                            .gap_3()
                            .child(Input::new(&input).id("tab-name"))
                            .child(
                                h_flex()
                                    .justify_end()
                                    .gap_2()
                                    .child(
                                        Button::new("tab-name-cancel")
                                            .ghost()
                                            .label("Cancel")
                                            .on_click(|_, window, cx| window.close_dialog(cx)),
                                    )
                                    .child(
                                        Button::new("tab-name-ok")
                                            .primary()
                                            .label("Rename")
                                            .on_click(move |_, window, cx| {
                                                if on_click(cx) {
                                                    window.close_dialog(cx);
                                                }
                                            }),
                                    ),
                            ),
                    )
                })
        });
        window.defer(cx, move |window, cx| {
            focus.read(cx).focus_handle(cx).focus(window, cx)
        });
    }

    /// Writes the open tabs to storage shortly after the last change.
    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.pending_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_TABS_DELAY).await;
            if let Ok(save) = this.update(cx, |this, cx| this.save_tabs(cx)) {
                save.await;
            }
        }));
    }

    /// Writes where the window was last seen, if it was.
    fn save_window(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let Some(placement) = self.window_placement.clone() else {
            return Task::ready(());
        };
        let storage = AppState::get(cx).storage.clone();
        bridge::spawn_blocking(cx, move || {
            if let Err(error) = storage.set_setting(WINDOW_KEY, &placement) {
                tracing::error!(%error, "could not store where the window is");
            }
        })
    }

    /// Writes the open tabs to storage now.
    fn save_tabs(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let snapshots: Vec<TabSnapshot> = self
            .tabs
            .iter()
            .filter_map(|tab| tab.snapshot(cx))
            .collect();
        // The groups, each tab as its index among the stored ones (K19).
        let stored: Vec<EntityId> = self
            .tabs
            .iter()
            .filter(|tab| tab.snapshot(cx).is_some())
            .map(OpenTab::entity_id)
            .collect();
        let layout = self
            .panes
            .save(|id| stored.iter().position(|each| *each == id));
        // Counted among the tabs that are stored.
        let active_tab = self.tabs[..self.active_index()]
            .iter()
            .filter(|tab| tab.snapshot(cx).is_some())
            .count()
            .min(snapshots.len().saturating_sub(1));
        let storage = AppState::get(cx).storage.clone();
        bridge::spawn_blocking(cx, move || {
            let saved = storage
                .save_tabs(&snapshots)
                .and_then(|()| storage.set_setting(ACTIVE_TAB_KEY, &active_tab))
                .and_then(|()| storage.set_setting(TAB_LAYOUT_KEY, &layout));
            if let Err(error) = saved {
                tracing::error!(%error, "could not store the open tabs");
            }
        })
    }

    // Commands ----------------------------------------------------------------

    /// "New SQL editor": on the connection being browsed, connected first
    /// when it is not (K28); unbound when there is none.
    fn new_query_tab(&mut self, _: &NewQueryTab, window: &mut Window, cx: &mut Context<Self>) {
        let current = (self.sidebar.read(cx).navigator().read(cx).connection())
            .filter(|id| self.connections.read(cx).get(id).is_some());
        match current.map(str::to_string) {
            Some(id) => self.new_editor_on(&id, window, cx),
            None => self.new_query_on(None, window, cx),
        }
    }

    /// A new query tab on the connection `id`; a Redis connection has none
    /// and says so (D-164).
    fn new_editor_on(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_sql_connection(id, cx) {
            self.new_console_on(id, window, cx);
            return;
        }
        let target = connection_target(id);
        self.when_connected(id, window, cx, move |this, window, cx| {
            this.new_query_on(Some(target), window, cx)
        });
    }

    /// A console on the Redis connection `id`, in its own database, connected
    /// first when it is not (D-171): what Cmd+T, the toolbar and the palette
    /// open on a Redis connection.
    fn new_console_on(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let target = redis_target(&self.connections, id, cx);
        self.when_connected(id, window, cx, move |this, window, cx| {
            this.open_redis_console(target, "", window, cx);
        });
    }

    /// "New console" (the toolbar, the palette): on the Redis connection
    /// being browsed or of the active tab.
    fn new_console(
        &mut self,
        _: &crate::actions::NewConsole,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = (self.sidebar.read(cx).navigator().read(cx).connection())
            .map(str::to_string)
            .or_else(|| self.command_connection(cx))
            .filter(|id| !self.is_sql_connection(id, cx));
        match current {
            Some(id) => self.new_console_on(&id, window, cx),
            None => window.push_notification(
                Notification::warning("New console: choose a Redis connection first."),
                cx,
            ),
        }
    }

    /// Does `then` on the connection `id`: at once when it is connected,
    /// else once it is (with its prompts), and never when it is not (its
    /// failure is said in plain words, as any connect's).
    fn when_connected(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if matches!(
            self.connections.read(cx).status(id),
            Status::Connected { .. }
        ) {
            then(self, window, cx);
        } else {
            self.pending_editor = Some((id.to_string(), Box::new(then)));
            self.connections
                .update(cx, |connections, cx| connections.connect(id, cx));
        }
    }

    /// Opens one of the SQL scripts of the connection `id` on it (K38).
    pub(crate) fn open_script(
        &mut self,
        id: &str,
        script: Script,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match script {
            Script::Saved { id: query, .. } => self.open_saved_query_on(id, query, window, cx),
            Script::File { path, .. } => {
                self.open_sql_file_on(path, Some(id.to_string()), window, cx)
            }
        }
    }

    /// Opens the saved query `query` on the connection `id` (K38): the tab
    /// that holds it already (not a file's, on that connection, with its
    /// name or its text: a tab saved as a query keeps its own title) is
    /// shown instead.
    fn open_saved_query_on(
        &mut self,
        id: &str,
        query: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let found = (SavedQueries::get(cx).iter())
            .find(|saved| saved.id == query)
            .cloned();
        let Some(query) = found else {
            window.push_notification(Notification::warning("This saved query was deleted."), cx);
            return;
        };
        let open = self.tabs.iter().position(|tab| {
            tab.query().is_some_and(|tab| {
                let tab = tab.read(cx);
                tab.file().is_none()
                    && tab.connection_id() == Some(id)
                    && (tab.title() == query.name || tab.sql(cx) == query.sql)
            })
        });
        if let Some(index) = open {
            self.activate_tab(index, window, cx);
            return;
        }
        let target = connection_target(id);
        self.when_connected(id, window, cx, move |this, window, cx| {
            this.open_query(query.name, &query.sql, Some(target), window, cx);
        });
    }

    /// Asks for a `.sql` file and opens it on the connection `id` (K38).
    fn open_sql_file_here(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let picking = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picking.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.open_sql_file_on(path, Some(id), window, cx)
                });
            }
        })
        .detach();
    }

    /// Opens an empty "Query N" tab running on `target`.
    fn new_query_on(
        &mut self,
        target: Option<Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = format!("Query {}", self.next_query_number);
        self.open_query(title, "", target, window, cx);
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.perform(None, TabAction::Close, window, cx);
    }

    /// The next tab of the focused group, around.
    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        self.step_tab(1, window, cx);
    }

    fn previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        self.step_tab(-1, window, cx);
    }

    /// Shows the tab `by` places from the one shown, in the focused group.
    fn step_tab(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.panes.group(self.panes.focused()) else {
            return;
        };
        let indices = self.group_indices(group);
        if indices.is_empty() {
            return;
        }
        let count = indices.len() as isize;
        let next = (group.active as isize + by).rem_euclid(count) as usize;
        self.activate_tab(indices[next], window, cx);
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        AppState::update_settings(cx, |settings| {
            settings.sidebar_visible = !settings.sidebar_visible
        });
        cx.notify();
    }

    pub(crate) fn set_appearance(appearance: Appearance, window: &mut Window, cx: &mut App) {
        // An explicit choice ends a theme pinned for this run.
        cx.update_global::<AppState, _>(|state, _| state.appearance_override = None);
        AppState::update_settings(cx, |settings| settings.appearance = appearance);
        theme::apply(appearance, Some(window), cx);
    }

    fn use_system_theme(
        &mut self,
        _: &UseSystemTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        Self::set_appearance(Appearance::System, window, cx);
    }

    fn use_light_theme(&mut self, _: &UseLightTheme, window: &mut Window, cx: &mut Context<Self>) {
        Self::set_appearance(Appearance::Light, window, cx);
    }

    fn use_dark_theme(&mut self, _: &UseDarkTheme, window: &mut Window, cx: &mut Context<Self>) {
        Self::set_appearance(Appearance::Dark, window, cx);
    }

    /// Switches to the opposite of the theme on screen and keeps that as the
    /// choice: from "Follow system" showing dark, Light; "Follow system"
    /// comes back from Settings or its command (K20).
    pub(crate) fn toggle_theme(window: &mut Window, cx: &mut App) {
        let opposite = if cx.theme().is_dark() {
            Appearance::Light
        } else {
            Appearance::Dark
        };
        Self::set_appearance(opposite, window, cx);
    }

    fn toggle_theme_command(
        &mut self,
        _: &actions::ToggleTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        Self::toggle_theme(window, cx);
    }

    /// Settings ▸ Shortcuts (K20).
    fn open_keyboard_shortcuts(
        &mut self,
        _: &actions::OpenKeyboardShortcuts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::settings_view::SettingsView::open(
            self.connections.clone(),
            crate::settings_view::Section::Shortcuts,
            window,
            cx,
        );
    }

    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        crate::settings_view::SettingsView::open(
            self.connections.clone(),
            crate::settings_view::Section::Appearance,
            window,
            cx,
        );
    }

    fn about(&mut self, _: &About, window: &mut Window, cx: &mut Context<Self>) {
        cx.set_global(updates::AboutCheck::Idle);
        let workspace = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let (beside, under) = updates::about_check(workspace.clone(), cx);
            alert
                .width(px(440.))
                .child(crate::brand::about(beside, under, cx))
        });
    }

    fn open_command_palette(
        &mut self,
        _: &OpenCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.palette
            .update(cx, |palette, cx| palette.set_query("", window, cx));
        let palette = self.palette.clone();
        // Commands are handled by the workspace, which the dialog is not a
        // child of: on confirm the action is dispatched from what had the
        // keyboard before (the editor, the tree), which keeps it.
        let target = self
            .last_focus()
            .filter(|last| self.focus_handle.contains(last, window))
            .unwrap_or_else(|| self.focus_handle.clone());
        let focused = std::rc::Rc::new(std::cell::Cell::new(false));
        // The commands act on a Redis connection: its SQL ones are not shown.
        let redis = self.toolbar_facts(cx).redis;
        window.open_dialog(cx, move |dialog, _, _| {
            let palette = palette.clone();
            let target = target.clone();
            let focused = focused.clone();
            dialog
                .close_button(false)
                .p_0()
                .content(move |content, window, cx| {
                    if !focused.replace(true) {
                        let palette = palette.clone();
                        window.defer(cx, move |window, cx| {
                            palette.read(cx).focus_handle(cx).focus(window, cx)
                        });
                    }
                    let target = target.clone();
                    // Ranked for what is typed: the list follows the query.
                    let query = palette.read(cx).query(cx);
                    let recent = AppState::get(cx).settings.recent_commands.clone();
                    let confirmed = palette.clone();
                    // Filtered here (`palette_groups`), not again by the kit,
                    // whose filter wants the words typed in a row (K55).
                    let mut command = Command::new(&palette)
                        .bordered(false)
                        .rounded(cx.theme().radius_lg)
                        .filterable(false)
                        .placeholder("Type a command")
                        .max_h(px(420.))
                        .on_confirm(move |index, window, cx| {
                            window.close_dialog(cx);
                            let query = confirmed.read(cx).query(cx);
                            let recent = AppState::get(cx).settings.recent_commands.clone();
                            if let Some(command) =
                                palette_command(&query, &recent, redis, index.section, index.row)
                            {
                                AppState::update_settings(cx, |settings| {
                                    settings.remember_command(command.id)
                                });
                                let action = (command.action)();
                                let target = target.clone();
                                window.defer(cx, move |window, cx| {
                                    target.focus(window, cx);
                                    target.dispatch_action(action.as_ref(), window, cx);
                                });
                            }
                        });
                    for (group, commands) in palette_groups_for(&query, &recent, redis) {
                        command = command.group(CommandGroup::new().label(group).items(
                            commands.into_iter().map(|command| {
                                CommandItem::new()
                                    .label(command.label)
                                    .keywords(command.keywords.iter().copied())
                            }),
                        ));
                    }
                    // Escape closes the palette at once, with text typed or
                    // not; the kit's would clear the text first (K55).
                    content.child(
                        v_flex()
                            .capture_action(|_: &gpui_kit::base::actions::Cancel, window, cx| {
                                cx.stop_propagation();
                                window.close_dialog(cx);
                            })
                            .child(command),
                    )
                })
        });
    }

    fn on_navigator_event(
        &mut self,
        _: &Entity<Navigator>,
        event: &NavigatorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            NavigatorEvent::OpenQuery { title, sql, target } => {
                self.push_query_tab(title.clone(), sql, target.clone(), window, cx);
                self.activate_tab(self.active_index(), window, cx);
                self.schedule_save(cx);
            }
            NavigatorEvent::RunQuery { title, sql, target } => {
                let tab = self.open_query(title.clone(), sql, target.clone(), window, cx);
                tab.update(cx, |tab, cx| tab.run(Scope::All, window, cx));
            }
            NavigatorEvent::EditTable {
                target,
                table,
                column,
            } => {
                let editor = self.open_table_editor(
                    target.clone(),
                    table.schema.clone(),
                    Some(table.clone()),
                    window,
                    cx,
                );
                editor.update(cx, |editor, cx| {
                    editor.focus_column(column.clone(), window, cx)
                });
            }
            NavigatorEvent::OpenData {
                target,
                table,
                kind,
            } => {
                self.open_data(
                    target.clone(),
                    table.clone(),
                    *kind,
                    Filter::default(),
                    window,
                    cx,
                );
            }
            NavigatorEvent::ShowStructure {
                target,
                table,
                kind,
            } => {
                self.open_structure(target.clone(), table.clone(), *kind, window, cx);
            }
            NavigatorEvent::ShowProperties {
                target,
                table,
                kind,
            } => {
                let tab = self.open_structure(target.clone(), table.clone(), *kind, window, cx);
                tab.update(cx, |tab, cx| tab.select(PROPERTIES_SECTION, cx));
            }
            NavigatorEvent::ViewDiagram { target, scope } => {
                self.open_diagram(target.clone(), scope.clone(), window, cx);
            }
            NavigatorEvent::ExportSchema { target, tables } => {
                self.export_schema(target.clone(), tables.clone(), window, cx);
            }
            NavigatorEvent::CompareData { target, table } => {
                self.compare_data(Some((target.clone(), table.clone())), window, cx);
            }
            NavigatorEvent::GenerateTestData { target, table } => {
                self.generate_test_data(Some((target.clone(), table.clone())), window, cx);
            }
            NavigatorEvent::ManageExtensions { target, extension } => {
                self.open_extensions(target.clone(), extension.clone(), window, cx);
            }
            NavigatorEvent::AskAi { target, ask } => {
                self.ask_ai(target.clone(), ask.clone(), window, cx)
            }
            NavigatorEvent::Warn(text) => window
                .push_notification(Notification::warning(SharedString::from(text.clone())), cx),
            NavigatorEvent::CreateTable { target, schema } => {
                self.open_table_editor(target.clone(), schema.clone(), None, window, cx);
            }
            NavigatorEvent::OpenSource {
                title,
                sql,
                target,
                schema,
            } => {
                let tab = self.open_query(title.clone(), sql, target.clone(), window, cx);
                tab.update(cx, |tab, cx| tab.set_source(Some(schema.clone()), cx));
            }
            NavigatorEvent::ImportCsv {
                target,
                schema,
                table,
            } => {
                self.import_csv_into(target.clone(), schema.clone(), table.clone(), window, cx);
            }
            NavigatorEvent::Tool {
                target,
                entry,
                tables,
            } => self.run_tool(target.clone(), entry.clone(), tables.clone(), window, cx),
            NavigatorEvent::OpenKey { target, name, .. } => {
                self.open_redis_key(target.clone(), name.clone(), window, cx);
            }
            NavigatorEvent::NewConsole { target } => {
                self.open_redis_console(target.clone(), "", window, cx);
            }
            // The key tabs of the database an edit wrote to read again
            // (D-173): a renamed or deleted key says it is gone. Its Keys
            // tabs follow the change without a scan (K90 R7).
            NavigatorEvent::RedisChanged { target, change } => {
                for tab in self.redis_key_tabs() {
                    if tab.read(cx).target() == target {
                        tab.update(cx, |tab, cx| tab.refresh(window, cx));
                    }
                }
                if let Some(change) = change {
                    for tab in self.redis_keys_tabs() {
                        if tab.read(cx).target() == target {
                            tab.update(cx, |tab, cx| tab.apply(change, window, cx));
                        }
                    }
                }
            }
            NavigatorEvent::OpenKeys { target } => {
                self.open_redis_keys(target.clone(), window, cx);
            }
            NavigatorEvent::SetDefault { target } => {
                let tab = self.active_query_tab().filter(|tab| {
                    tab.read(cx)
                        .target()
                        .is_some_and(|tab| tab.connection == target.connection)
                });
                match tab.cloned() {
                    // The toolbar picker's path: with a transaction open,
                    // the window asks how to end it first (C15).
                    Some(tab) => {
                        tab.update(cx, |tab, cx| tab.request_target(Some(target.clone()), cx));
                        self.schedule_save(cx);
                    }
                    None => window.push_notification(
                        Notification::warning("Open a query tab on this connection first."),
                        cx,
                    ),
                }
            }
        }
    }

    /// K53: opens a query tab on the table `ask` is about (in its schema; a
    /// MySQL database's) and the AI panel on it with `ask` ready: nothing is
    /// sent before the user sends it. Off, it says so and opens nothing.
    fn ask_ai(&mut self, target: Target, ask: Ask, window: &mut Window, cx: &mut Context<Self>) {
        if !AppState::get(cx).settings.ai.enabled {
            let text = crate::ai_view::OFF_NOTICE;
            window.push_notification(Notification::warning(text), cx);
            return;
        }
        let table = ask.tables().into_iter().next();
        let connections = self.connections.read(cx);
        let has_schemas = (connections.meta_session(&target.connection))
            .is_some_and(|meta| meta.dialect().has_schemas());
        let caution = ai_ask::caution(connections, &target.connection, cx);
        let target = match &table {
            Some(table) if has_schemas => Target {
                schema: Some(table.schema.clone()),
                ..target
            },
            Some(table) => Target {
                database: Some(table.schema.clone()),
                schema: None,
                ..target
            },
            None => target,
        };
        let title = ask_title(table.as_ref().map(|table| table.name.as_str()));
        // The tab of the last question, on the same connection and database, while its editor is
        // still empty: its conversation goes on with this subject. A tab typed in is the user's.
        let reused = (self.ask_tab.as_ref().and_then(WeakEntity::upgrade)).filter(|tab| {
            let open = self.index_of(tab.entity_id()).is_some();
            let same = (tab.read(cx).target()).is_some_and(|its| {
                its.connection == target.connection && its.database == target.database
            });
            open && same && tab.read(cx).sql(cx).trim().is_empty()
        });
        let tab = match reused {
            Some(tab) => {
                tab.update(cx, |tab, cx| tab.set_title(title, cx));
                self.show_query_tab(&tab, window, cx);
                self.schedule_save(cx);
                tab
            }
            None => self.open_query(title, "", Some(target), window, cx),
        };
        self.ask_tab = Some(tab.downgrade());
        ai_ask::open(&tab, ask, caution, window, cx);
    }

    /// The tab the last AI question about a table went to; for tests.
    #[cfg(test)]
    pub fn ask_tab(&self) -> Option<Entity<QueryTab>> {
        self.ask_tab.as_ref().and_then(WeakEntity::upgrade)
    }

    /// K53: an entry of the AI ▸ menus from the palette: on the active data
    /// or structure tab's table (or the data tab's rows), else the active
    /// query tab's result, else the node selected in the tree.
    fn ask_command(&mut self, entry: AiEntry, window: &mut Window, cx: &mut Context<Self>) {
        if !AppState::get(cx).settings.ai.enabled {
            let text = crate::ai_view::OFF_NOTICE;
            window.push_notification(Notification::warning(text), cx);
            return;
        }
        let of_table = AiEntry::TABLE.contains(&entry);
        let grid = if let Some(tab) = self.active_data_tab().cloned() {
            if of_table {
                return tab.update(cx, |tab, cx| tab.ask_ai(entry, 0, cx));
            }
            tab.read(cx).grid()
        } else if let Some(tab) = self.active_open().and_then(OpenTab::structure).cloned() {
            if of_table || entry == AiEntry::ExplainColumns {
                return tab.update(cx, |tab, cx| tab.ask_ai(entry, cx));
            }
            None
        } else {
            (self.active_query_tab()).and_then(|tab| tab.read(cx).active_grid())
        };
        if let Some(grid) = grid.filter(|_| !of_table) {
            return Grid::perform(&grid, GridAction::Ai(entry), window, cx);
        }
        let navigator = self.navigator(cx);
        if !navigator.update(cx, |tree, cx| tree.ask_ai_on_selected(entry, window, cx)) {
            let text = match of_table {
                true => "Open a table's data or structure, or select a table in the tree, first.",
                false => "No result on screen: run a statement first.",
            };
            window.push_notification(Notification::warning(text), cx);
        }
    }

    /// Runs a key of the schema tree (or its palette command) on the
    /// selected row: on a folder or a connection, the sidebar's entry that
    /// does the same (F2 renames, Delete deletes, F5 refreshes…).
    fn on_tree(&mut self, action: TreeAction, window: &mut Window, cx: &mut Context<Self>) {
        let navigator = self.sidebar.read(cx).navigator().clone();
        if let Some(subject) = navigator.read(cx).selected_subject(cx) {
            let mapped = match (&subject, action) {
                (_, TreeAction::Rename) => Some(SidebarAction::Rename),
                (_, TreeAction::Drop) => Some(SidebarAction::Delete),
                (_, TreeAction::Refresh) => Some(SidebarAction::Refresh),
                (Subject::Connection(_), TreeAction::CopyName) => Some(SidebarAction::CopyName),
                (Subject::Connection(_), TreeAction::NewQueryHere) => {
                    Some(SidebarAction::NewSqlEditor)
                }
                _ => None,
            };
            if let Some(mapped) = mapped {
                self.sidebar.update(cx, |sidebar, cx| {
                    sidebar.perform(&subject, mapped, window, cx)
                });
            }
            return;
        }
        navigator.update(cx, |navigator, cx| {
            navigator.perform_on_selected(action, window, cx)
        });
    }

    /// Runs a sidebar menu entry on the folder or connection selected in
    /// the tree, as its menu does (the sidebar refuses an entry that is not
    /// that subject's).
    fn on_subject(&mut self, action: SidebarAction, window: &mut Window, cx: &mut Context<Self>) {
        let navigator = self.sidebar.read(cx).navigator().clone();
        match navigator.read(cx).selected_subject(cx) {
            Some(subject) => self.sidebar.update(cx, |sidebar, cx| {
                sidebar.perform(&subject, action, window, cx)
            }),
            None => window.push_notification(
                Notification::warning("Select a connection in the sidebar first."),
                cx,
            ),
        }
    }

    /// Runs an entry of the menu of the sidebar's empty area.
    fn on_subject_of_list(
        &mut self,
        action: SidebarAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.perform(&Subject::List, action, window, cx)
        });
    }

    /// The sidebar; for tests.
    #[cfg(test)]
    pub fn sidebar(&self) -> Entity<Sidebar> {
        self.sidebar.clone()
    }

    /// The schema tree of the sidebar.
    pub fn navigator(&self, cx: &App) -> Entity<Navigator> {
        self.sidebar.read(cx).navigator().clone()
    }

    // Files and the library -----------------------------------------------------

    /// The connection new tabs run on: the one being browsed, when open.
    fn default_target(&self, cx: &App) -> Option<Target> {
        self.sidebar
            .read(cx)
            .navigator()
            .read(cx)
            .connection()
            .filter(|id| {
                matches!(
                    self.connections.read(cx).status(id),
                    Status::Connected { .. }
                )
            })
            .map(connection_target)
    }

    /// Where a `.sql` file opened now runs (C6): on the connection it last
    /// ran on, else the one being browsed, but only where that binds
    /// silently (no rule of its environment asks first, not read-only).
    /// Otherwise the tab opens unbound and proposes it: `(target, proposed)`.
    /// Never another connection in its place.
    fn script_target(&self, path: &Path, cx: &App) -> (Option<Target>, Option<String>) {
        let state = AppState::get(cx);
        let connections = self.connections.read(cx);
        let candidate = (state.settings.script_connections.get(path))
            .filter(|id| connections.get(id).is_some())
            .cloned()
            .or_else(|| self.default_target(cx).map(|target| target.connection));
        let Some(id) = candidate else {
            return (None, None);
        };
        let silent = connections.get(&id).is_some_and(|saved| {
            saved
                .config
                .binds_scripts_silently(&state.settings.environments)
        });
        if silent {
            (Some(connection_target(&id)), None)
        } else {
            (None, Some(id))
        }
    }

    /// Opens a tab holding `sql` and gives it the keyboard.
    pub fn open_query(
        &mut self,
        title: String,
        sql: &str,
        target: Option<Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QueryTab> {
        let tab = self.push_query_tab(title, sql, target, window, cx);
        self.activate_tab(self.active_index(), window, cx);
        self.schedule_save(cx);
        tab
    }

    fn open_sql_file(&mut self, _: &OpenSqlFile, window: &mut Window, cx: &mut Context<Self>) {
        let picking = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picking.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.open_sql_file_from(path, window, cx)
                });
            }
        })
        .detach();
    }

    /// Opens the file at `path` in a tab of its own.
    pub fn open_sql_file_from(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_sql_file_on(path, None, window, cx)
    }

    /// Opens the file at `path` in a tab of its own: on the connection `on`
    /// when given (picked in its SQL scripts ▸, K38), connected first, else
    /// where C6 binds it.
    pub fn open_sql_file_on(
        &mut self,
        path: PathBuf,
        on: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A file that is already open is shown, not opened twice.
        if let Some(index) = self.tabs.iter().position(|tab| {
            tab.query()
                .is_some_and(|tab| tab.read(cx).file() == Some(path.as_path()))
        }) {
            self.activate_tab(index, window, cx);
            return;
        }
        let source = path.clone();
        #[cfg(test)]
        let large = self.large_script;
        #[cfg(not(test))]
        let large = LARGE_SCRIPT;
        // A large file is not read at all before the user says what to do.
        let reading = bridge::spawn_blocking(cx, move || match std::fs::metadata(&source) {
            Ok(meta) if meta.len() > large => Ok(Err(meta.len())),
            _ => std::fs::read_to_string(&source).map(Ok),
        });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = reading.await;
            let _ = this.update_in(cx, |this, window, cx| match outcome {
                Ok(Err(size)) => this.ask_large_script(path, size, on, window, cx),
                Ok(Ok(sql)) => this.open_script_text(path, &sql, on, window, cx),
                Err(error) => {
                    // A recent script that went away leaves the lists.
                    AppState::update_settings(cx, |settings| settings.forget_script(&path));
                    window.push_notification(
                        Notification::error(SharedString::from(format!(
                            "{} could not be opened: {error}",
                            path.display()
                        ))),
                        cx,
                    )
                }
            });
        })
        .detach();
    }

    /// Opens `sql`, read from `path`, in a tab bound to the file: on `on`
    /// once it is connected, else by K6's rules for its connection. A
    /// connection the user picked binds even where C6 would only propose
    /// it, as New SQL editor does (K38, D-111).
    fn open_script_text(
        &mut self,
        path: PathBuf,
        sql: &str,
        on: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = on else {
            let (target, proposed) = self.script_target(&path, cx);
            self.open_script_tab(path, sql, target, proposed, window, cx);
            return;
        };
        let (sql, target) = (sql.to_string(), connection_target(&id));
        self.when_connected(&id, window, cx, move |this, window, cx| {
            this.open_script_tab(path, &sql, Some(target), None, window, cx)
        });
    }

    /// Opens `sql`, read from `path`, in a tab bound to the file, running on
    /// `target` or proposing `proposed`.
    fn open_script_tab(
        &mut self,
        path: PathBuf,
        sql: &str,
        target: Option<Target>,
        proposed: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let connection = target.as_ref().map(|target| target.connection.clone());
        let tab = self.open_query(String::new(), sql, target, window, cx);
        AppState::update_settings(cx, |settings| {
            settings.remember_script(path.clone(), connection)
        });
        tab.update(cx, |tab, cx| {
            tab.set_file(path, false, cx);
            tab.propose(proposed, cx);
        });
        self.schedule_save(cx);
    }

    /// A `.sql` file over [`LARGE_SCRIPT`]: asks whether to open it in the editor anyway or to
    /// run it with Execute script (the engine's own client reads it, the editor never holds
    /// it); Cancel opens nothing (C3). Enter answers nothing.
    fn ask_large_script(
        &mut self,
        path: PathBuf,
        size: u64,
        on: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let title = SharedString::from(format!("“{name}” is {} MB", size.div_ceil(1024 * 1024)));
        let text = SharedString::from(
            "The editor keeps the whole text in memory and lays it out as you scroll: a file \
             this large makes Kerno slow. Execute script runs it with the engine's own client \
             (psql, mysql) without opening it, and shows its progress.",
        );
        let workspace = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let (workspace, path, text, on) =
                (workspace.clone(), path.clone(), text.clone(), on.clone());
            dialog
                .title(title.clone())
                .w(px(500.))
                .on_ok(|_, _, _| false)
                .content(move |content, _, _| {
                    let answer = |id: &'static str, label: &'static str, open: Option<bool>| {
                        let (workspace, path, on) = (workspace.clone(), path.clone(), on.clone());
                        Button::new(id).label(label).on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            let (path, on) = (path.clone(), on.clone());
                            let _ = workspace.update(cx, |this, cx| match open {
                                Some(true) => this.open_large_script(path, on, window, cx),
                                Some(false) => this.run_large_script(path, window, cx),
                                None => {}
                            });
                        })
                    };
                    content.child(
                        v_flex()
                            .gap_3()
                            .child(
                                div()
                                    .id("large-script")
                                    .test_support()
                                    .aria_label(text.clone())
                                    .text_sm()
                                    .child(text.clone()),
                            )
                            .child(
                                h_flex()
                                    .justify_end()
                                    .gap_2()
                                    .child(answer("large-script-cancel", "Cancel", None).ghost())
                                    .child(
                                        answer(
                                            "large-script-open",
                                            "Open in the editor",
                                            Some(true),
                                        )
                                        .outline(),
                                    )
                                    .child(
                                        answer(
                                            "large-script-run",
                                            "Run with Execute script…",
                                            Some(false),
                                        )
                                        .primary(),
                                    ),
                            ),
                    )
                })
        });
    }

    /// "Open in the editor" for a large file: read and opened as any other.
    fn open_large_script(
        &mut self,
        path: PathBuf,
        on: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = path.clone();
        let reading = bridge::spawn_blocking(cx, move || std::fs::read_to_string(&source));
        cx.spawn_in(window, async move |this, cx| {
            let outcome = reading.await;
            let _ = this.update_in(cx, |this, window, cx| match outcome {
                Ok(sql) => this.open_script_text(path, &sql, on, window, cx),
                Err(error) => window.push_notification(
                    Notification::error(SharedString::from(format!(
                        "{} could not be opened: {error}",
                        path.display()
                    ))),
                    cx,
                ),
            });
        })
        .detach();
    }

    /// "Run with Execute script…": the Tools wizard on the active tab's database (else the
    /// default connection's), the file chosen; it asks before running, as it does from Tools.
    fn run_large_script(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let target = self
            .active_open()
            .and_then(|tab| tab.target(cx))
            .or_else(|| self.default_target(cx));
        let Some(target) = target else {
            window.push_notification(
                Notification::warning(
                    "Execute script: connect first, or right-click a database in the tree ▸ Tools.",
                ),
                cx,
            );
            return;
        };
        if let Some(dialog) =
            self.open_tool_wizard(target, backup_dialog::Mode::ExecuteScript, window, cx)
        {
            dialog.update(cx, |dialog, cx| dialog.load_input(path, window, cx));
        }
    }

    fn save_file(&mut self, _: &SaveFile, window: &mut Window, cx: &mut Context<Self>) {
        // A table's data saves its pending changes, as DBeaver's Ctrl+S
        // does, through the review: nothing is written unseen.
        if let Some(tab) = self.active_data_tab().cloned() {
            tab.update(cx, |tab, cx| tab.review(window, cx));
            return;
        }
        // The same for the changes of a result, while the results have the
        // keyboard; the editor's text is saved otherwise.
        if let Some(tab) = self.active_query_tab().cloned()
            && tab.read(cx).results_focused(window, cx)
            && tab.read(cx).pending_count(cx) > 0
        {
            tab.update(cx, |tab, cx| tab.review(window, cx));
            return;
        }
        let file = self
            .active_query_tab()
            .and_then(|tab| tab.read(cx).file().map(Path::to_path_buf));
        match file {
            Some(path) => self.save_active_tab_to(path, window, cx),
            None => self.save_file_as(&SaveFileAs, window, cx),
        }
    }

    fn save_file_as(&mut self, _: &SaveFileAs, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_query_tab() else {
            return;
        };
        let tab = tab.read(cx);
        let (directory, name) = match tab.file() {
            Some(file) => (
                file.parent().map(Path::to_path_buf),
                file.file_name()
                    .map(|name| name.to_string_lossy().into_owned()),
            ),
            None => (
                None,
                Some(format!(
                    "{}.sql",
                    tab.title().to_lowercase().replace(' ', "-")
                )),
            ),
        };
        let picking =
            crate::save_panel::ask(crate::save_panel::SaveKind::SqlFile, directory, name, cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Some(path) = picking.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.save_active_tab_to(path, window, cx)
                });
            }
        })
        .detach();
    }

    /// Writes the text of the active tab to `path`, which becomes its file.
    pub fn save_active_tab_to(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_query_tab().cloned() else {
            return;
        };
        // Format on save (J7): the editor's text first, so the file and the
        // editor stay the same.
        if AppState::get(cx).settings.format_on_save
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sql"))
        {
            tab.update(cx, |tab, cx| tab.format_for_save(window, cx));
        }
        let sql = tab.read(cx).sql(cx);
        let target = path.clone();
        let writing = bridge::spawn_blocking(cx, move || std::fs::write(&target, sql));
        cx.spawn_in(window, async move |this, cx| {
            let outcome = writing.await;
            let _ = this.update_in(cx, |this, window, cx| match outcome {
                Ok(()) => {
                    let connection = tab.read(cx).connection_id().map(str::to_string);
                    AppState::update_settings(cx, |settings| {
                        settings.remember_script(path.clone(), connection)
                    });
                    tab.update(cx, |tab, cx| tab.set_file(path, false, cx));
                    this.schedule_save(cx);
                    cx.notify();
                }
                Err(error) => window.push_notification(
                    Notification::error(SharedString::from(format!(
                        "{} could not be written: {error}",
                        path.display()
                    ))),
                    cx,
                ),
            });
        })
        .detach();
    }

    fn show_library(&mut self, shelf: Shelf, window: &mut Window, cx: &mut Context<Self>) {
        let connection = (self.active_query_tab())
            .and_then(|tab| tab.read(cx).connection_id().map(str::to_string))
            .or_else(|| {
                (self.active_console()).map(|tab| tab.read(cx).target().connection.clone())
            });
        let workspace = cx.entity();
        Library::open(
            shelf,
            connection,
            self.connections.clone(),
            window,
            cx,
            move |title, sql, target, window, cx| {
                workspace.update(cx, |this, cx| {
                    this.open_from_library(title, sql, target, window, cx);
                });
            },
        );
    }

    /// Opens a line of the history: a Redis connection's in its console
    /// (the active one on that connection, else a new one), never in a
    /// query tab (D-171); a SQL one in a query tab.
    fn open_from_library(
        &mut self,
        title: String,
        sql: String,
        target: Option<Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let redis = target
            .as_ref()
            .filter(|target| !self.is_sql_connection(&target.connection, cx));
        let Some(target) = redis.cloned() else {
            self.open_query(title, &sql, target, window, cx);
            return;
        };
        let console = self.active_console().cloned().filter(|tab| {
            let tab = tab.read(cx).target();
            tab.connection == target.connection && tab.database == target.database
        });
        match console {
            Some(tab) => tab.update(cx, |tab, cx| tab.append_line(&sql, window, cx)),
            None => {
                self.open_redis_console(target, &sql, window, cx);
            }
        }
    }

    fn show_history(&mut self, _: &ShowHistory, window: &mut Window, cx: &mut Context<Self>) {
        self.show_library(Shelf::History, window, cx);
    }

    fn show_saved_queries(
        &mut self,
        _: &ShowSavedQueries,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_library(Shelf::Saved, window, cx);
    }

    fn save_query(&mut self, _: &SaveQuery, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_query_tab() else {
            return;
        };
        let tab = tab.read(cx);
        let (sql, connection_id) = (tab.sql(cx), tab.connection_id().map(str::to_string));
        if sql.trim().is_empty() {
            return;
        }
        let workspace = cx.entity();
        library::ask_name(
            tab.title().to_string(),
            window,
            cx,
            move |name, folder, window, cx| {
                let query = SavedQuery {
                    id: 0,
                    connection_id: connection_id.clone(),
                    folder,
                    name: name.clone(),
                    sql: sql.clone(),
                };
                workspace.update(cx, |this, cx| this.store_query(query, window, cx));
            },
        );
    }

    /// Writes a saved query to the store and says so.
    pub fn store_query(&mut self, query: SavedQuery, window: &mut Window, cx: &mut Context<Self>) {
        let storage = AppState::get(cx).storage.clone();
        let name = query.name.clone();
        let saving = bridge::spawn_blocking(cx, move || storage.save_query(&query));
        cx.spawn_in(window, async move |_, cx| {
            let outcome = saving.await;
            let _ = cx.update(|window, cx| match outcome {
                Ok(_) => {
                    SavedQueries::reload(cx);
                    window.push_notification(
                        Notification::success(SharedString::from(format!(
                            "Saved “{name}”. Find it under Saved Queries."
                        ))),
                        cx,
                    )
                }
                Err(error) => window.push_notification(
                    Notification::error(SharedString::from(format!(
                        "“{name}” was not saved: {error}"
                    ))),
                    cx,
                ),
            });
        })
        .detach();
    }

    // Running ------------------------------------------------------------------

    fn run_statement(&mut self, _: &RunStatement, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_console().cloned() {
            tab.update(cx, |tab, cx| tab.run_line(window, cx));
        }
        if let Some(tab) = self.active_query_tab() {
            tab.update(cx, |tab, cx| tab.run(Scope::AtCursor, window, cx));
        }
    }

    /// Runs a command on the active query tab, when there is one.
    fn on_query(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        command: impl FnOnce(&mut QueryTab, &mut Window, &mut Context<QueryTab>),
    ) {
        if let Some(tab) = self.active_query_tab() {
            tab.update(cx, |tab, cx| command(tab, window, cx));
        }
    }

    fn run_all(&mut self, _: &RunAll, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_console().cloned() {
            tab.update(cx, |tab, cx| tab.run_all(window, cx));
        }
        if let Some(tab) = self.active_query_tab() {
            tab.update(cx, |tab, cx| tab.run(Scope::All, window, cx));
        }
    }

    /// Asks which connections to run the active tab's script on (J14). A
    /// run still going on is shown instead of a new one.
    fn run_script_on_connections(
        &mut self,
        _: &crate::actions::RunScriptOnConnections,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(run) = self
            .multi_run
            .clone()
            .filter(|run| run.read(cx).in_progress())
        {
            crate::multi_run::show(&run, window, cx);
            return;
        }
        let Some(tab) = self.active_query_tab().cloned() else {
            window.push_notification(
                Notification::warning("Open the query tab holding the script first."),
                cx,
            );
            return;
        };
        let workspace = cx.entity();
        self.multi_run = Some(crate::multi_run::open(
            &workspace,
            &tab,
            self.connections.clone(),
            window,
            cx,
        ));
    }

    /// Shows the last run on several connections again.
    fn show_multi_run(
        &mut self,
        _: &crate::actions::ShowMultiRun,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.multi_run {
            Some(run) => crate::multi_run::show(run, window, cx),
            None => window.push_notification(
                Notification::warning("No script was run on several connections yet."),
                cx,
            ),
        }
    }

    /// The last run on several connections; for tests.
    #[cfg(test)]
    pub fn multi_run(&self) -> Option<&Entity<crate::multi_run::MultiRun>> {
        self.multi_run.as_ref()
    }

    /// Opens a query tab holding `sql` right after the tab `after` (at the
    /// end without it), leaving the active tab as it is.
    pub(crate) fn open_query_after(
        &mut self,
        after: Option<&Entity<QueryTab>>,
        title: String,
        sql: &str,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QueryTab> {
        let active = self.panes.active();
        let tab = self.push_query_tab(title, sql, Some(target), window, cx);
        // Right after `after`, in its group; the tab shown stays shown.
        let after = after
            .map(|after| after.entity_id())
            .filter(|id| self.index_of(*id).is_some());
        if let Some(after) = after {
            self.panes.place_after(tab.entity_id(), after);
        }
        if let Some(active) = active {
            self.panes.activate(active);
        }
        self.sync_tabs();
        self.schedule_save(cx);
        cx.notify();
        tab
    }

    /// Activates the open query tab `tab`.
    pub(crate) fn show_query_tab(
        &mut self,
        tab: &Entity<QueryTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.tabs.iter().position(|open| open.query() == Some(tab)) {
            self.activate_tab(index, window, cx);
        }
    }

    fn explain_statement(
        &mut self,
        _: &ExplainStatement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.active_query_tab() {
            tab.update(cx, |tab, cx| tab.explain(false, window, cx));
        }
    }

    fn explain_analyze(&mut self, _: &ExplainAnalyze, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_query_tab() {
            tab.update(cx, |tab, cx| tab.explain(true, window, cx));
        }
    }

    fn toggle_comment(&mut self, _: &ToggleComment, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_query_tab() {
            tab.update(cx, |tab, cx| tab.toggle_comment(window, cx));
        }
    }

    fn format_sql(&mut self, _: &FormatSql, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_query_tab() {
            tab.update(cx, |tab, cx| tab.format(window, cx));
        }
    }

    /// Runs `act` on the active tab when it shows a table's data.
    fn on_data_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut DataTab, &mut Window, &mut Context<DataTab>),
    ) {
        if let Some(tab) = self.active_data_tab().cloned() {
            tab.update(cx, |tab, cx| act(tab, window, cx));
        }
    }

    // Export and import ------------------------------------------------------

    /// Exports what is on screen: the rows of a table, or a query result.
    fn export_data(&mut self, _: &ExportData, window: &mut Window, cx: &mut Context<Self>) {
        // The tabs say themselves why they cannot export (not connected).
        let opened = if let Some(tab) = self.active_data_tab().cloned() {
            tab.update(cx, |tab, cx| tab.export(window, cx));
            true
        } else if let Some(tab) = self.active_query_tab().cloned() {
            tab.update(cx, |tab, cx| tab.export_result(window, cx))
                .is_some()
        } else {
            false
        };
        if !opened {
            window.push_notification(
                Notification::warning(
                    "Open the rows of a table, or run a statement that returns rows: \
                     that is what is exported.",
                ),
                cx,
            );
        }
    }

    /// Imports a CSV file into the table on screen, or into a new table of
    /// the connection being browsed.
    fn import_csv(&mut self, _: &ImportCsv, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_data_tab()
            && tab.read(cx).kind().is_table()
        {
            let tab = tab.read(cx);
            let (target, table) = (tab.target().clone(), tab.table().clone());
            self.import_csv_into(target, table.schema.clone(), Some(table), window, cx);
            return;
        }
        let meta = self.default_target(cx).and_then(|target| {
            let meta = self.connections.read(cx).meta_session(&target.connection)?;
            Some((target, meta))
        });
        let Some((target, meta)) = meta else {
            window.push_notification(
                Notification::warning(
                    "Connect first: the file is imported into a new table of the connection \
                     shown in the sidebar.",
                ),
                cx,
            );
            return;
        };
        let schema = if meta.dialect().has_schemas() {
            Some("public".to_string())
        } else {
            meta.database()
        };
        let Some(schema) = schema else {
            window.push_notification(
                Notification::warning(
                    "Choose a database first: right-click it in the tree and choose \
                     “Import CSV…”.",
                ),
                cx,
            );
            return;
        };
        self.import_csv_into(target, schema, None, window, cx);
    }

    /// Opens the import of a CSV file into `table`, or into a new table of
    /// `schema`.
    pub fn import_csv_into(
        &mut self,
        target: Target,
        schema: String,
        table: Option<TableRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ImportDialog>> {
        let workspace = cx.entity().downgrade();
        let imported = target.clone();
        import_dialog::open(
            self.connections.clone(),
            target,
            schema,
            table,
            window,
            cx,
            move |table, window, cx| {
                let _ =
                    workspace.update(cx, |this, cx| this.imported(&imported, table, window, cx));
            },
        )
    }

    /// Shows what an import added: the tables of its schema in the tree,
    /// and the rows of an open data tab of the table.
    pub(crate) fn imported(
        &mut self,
        target: &Target,
        table: &TableRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let navigator = self.sidebar.read(cx).navigator().clone();
        navigator.update(cx, |navigator, cx| {
            navigator.refresh_tables(
                &target.connection,
                target.database.as_deref(),
                &table.schema,
                cx,
            )
        });
        for tab in self.tabs.iter().filter_map(OpenTab::data) {
            let same = {
                let tab = tab.read(cx);
                let shown = tab.target();
                shown.connection == target.connection
                    && tab.table() == table
                    && (shown.database.is_none()
                        || target.database.is_none()
                        || shown.database == target.database)
            };
            if same {
                tab.update(cx, |tab, cx| tab.refresh(window, cx));
            }
        }
    }

    // Backup and restore ---------------------------------------------------

    /// The palette's "Back Up Database…" / "Restore Database…": the database
    /// of the active tab, else the default one of the connection the tree
    /// shows.
    fn backup_restore_command(
        &mut self,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .active_open()
            .and_then(|tab| tab.target(cx))
            .or_else(|| self.default_target(cx));
        match target {
            Some(target) => {
                self.backup_restore(target, restore, window, cx);
            }
            None => window.push_notification(
                Notification::warning(
                    "Connect first: right-click a database in the tree and choose “Back up…” \
                     or “Restore…”.",
                ),
                cx,
            ),
        }
    }

    /// A Tools ▸ entry from the palette or the menu bar: on the database of
    /// the active tab, else on the default one of the connection the tree
    /// shows.
    fn tool_command(&mut self, entry: ToolEntry, window: &mut Window, cx: &mut Context<Self>) {
        // The tab's database, not its schema: a backup from here is of the
        // whole database (only a schema of the tree backs that schema up).
        let target = self
            .active_open()
            .and_then(|tab| tab.target(cx))
            .map(|target| Target {
                schema: None,
                ..target
            })
            .or_else(|| self.default_target(cx));
        match target {
            Some(target) => self.run_tool(target, entry, Vec::new(), window, cx),
            None => window.push_notification(
                Notification::warning(SharedString::from(format!(
                    "{}: connect first, or right-click a database in the tree ▸ Tools.",
                    entry.label().trim_end_matches('…')
                ))),
                cx,
            ),
        }
    }

    /// Opens the backup of the database of `target`, or the restore of a
    /// file into it. A restore refreshes that database in the tree.
    pub fn backup_restore(
        &mut self,
        target: Target,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<BackupDialog>> {
        let mode = if restore {
            backup_dialog::Mode::Restore
        } else {
            backup_dialog::Mode::Backup
        };
        let dialog = self.open_wizard(target, mode, window, cx)?;
        let workspace = cx.entity().downgrade();
        dialog.update(cx, |dialog, cx| {
            dialog.set_purpose(
                backup_dialog::Purpose::Run,
                move |cx| reload_tasks(&workspace, cx),
                cx,
            )
        });
        Some(dialog)
    }

    /// Opens the wizard of `mode` on the database of `target`. A restore
    /// or a script refreshes that database in the tree.
    fn open_wizard(
        &mut self,
        target: Target,
        mode: backup_dialog::Mode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<BackupDialog>> {
        let navigator = self.sidebar.read(cx).navigator().clone();
        open_wizard_with(
            self.connections.clone(),
            navigator,
            target,
            mode,
            window,
            cx,
        )
    }

    /// Does what a Tools ▸ entry says on `target` (maintenance tools open in
    /// the tree): a wizard, with only `tables` or the schema of `target`
    /// ticked for a backup; the administration on its sub-tab; the foreign
    /// data wrappers; a new task; the Tasks view.
    pub fn run_tool(
        &mut self,
        target: Target,
        entry: ToolEntry,
        tables: Vec<TableRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use backup_dialog::Mode;
        let mode = match &entry {
            ToolEntry::Backup => Some(Mode::Backup),
            ToolEntry::GlobalBackup => Some(Mode::GlobalBackup),
            ToolEntry::Restore => Some(Mode::Restore),
            ToolEntry::ExecuteScript => Some(Mode::ExecuteScript),
            _ => None,
        };
        if let Some(mode) = mode {
            let schema = target.schema.clone();
            if let Some(dialog) = self.open_tool_wizard(target, mode, window, cx) {
                dialog.update(cx, |dialog, cx| {
                    if mode == Mode::Backup {
                        if !tables.is_empty() {
                            dialog.only_tables(tables, cx);
                        } else if let Some(schema) = schema {
                            dialog.only_schemas(vec![schema], cx);
                        }
                    }
                });
            }
            return;
        }
        match entry {
            ToolEntry::Dashboard => {
                self.open_admin(&target.connection, window, cx);
            }
            ToolEntry::SessionManager | ToolEntry::LockManager => {
                let section = if entry == ToolEntry::LockManager {
                    crate::admin::tab::LOCKS
                } else {
                    crate::admin::tab::SESSIONS
                };
                let tab = self.open_admin(&target.connection, window, cx);
                tab.update(cx, |tab, cx| tab.select(section, window, cx));
            }
            ToolEntry::ForeignDataWrappers => {
                crate::fdw_dialog::open(self.connections.clone(), target, window, cx);
            }
            ToolEntry::NewTask => self.new_task(target, tables, window, cx),
            ToolEntry::CopyTables => {
                crate::transfer_dialog::open(self.connections.clone(), target, tables, window, cx);
            }
            ToolEntry::Tasks => {
                self.open_tasks(window, cx);
            }
            ToolEntry::Extensions => {
                self.open_extensions(target, None, window, cx);
            }
            ToolEntry::CompareSchemas => self.compare_schemas(Some(target), window, cx),
            ToolEntry::ServerBackup | ToolEntry::ServerRestore => {
                let mode = if entry == ToolEntry::ServerBackup {
                    crate::server_backup_dialog::ServerMode::Backup
                } else {
                    crate::server_backup_dialog::ServerMode::Restore
                };
                crate::server_backup_dialog::open(
                    self.connections.clone(),
                    target,
                    mode,
                    window,
                    cx,
                );
            }
            ToolEntry::DataPumpExport | ToolEntry::DataPumpImport => {
                let mode = if entry == ToolEntry::DataPumpExport {
                    crate::data_pump_dialog::PumpMode::Export
                } else {
                    crate::data_pump_dialog::PumpMode::Import
                };
                crate::data_pump_dialog::open(
                    self.connections.clone(),
                    target,
                    mode,
                    tables,
                    window,
                    cx,
                );
            }
            ToolEntry::Backup
            | ToolEntry::GlobalBackup
            | ToolEntry::Restore
            | ToolEntry::ExecuteScript
            | ToolEntry::Maintain(_) => {}
        }
    }

    /// The wizard of `mode` on `target`, to run now (not to save as a task).
    fn open_tool_wizard(
        &mut self,
        target: Target,
        mode: backup_dialog::Mode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<BackupDialog>> {
        let workspace = cx.entity().downgrade();
        let dialog = self.open_wizard(target, mode, window, cx)?;
        dialog.update(cx, |dialog, cx| {
            dialog.set_purpose(
                backup_dialog::Purpose::Run,
                move |cx| reload_tasks(&workspace, cx),
                cx,
            )
        });
        #[cfg(test)]
        {
            self.opened_wizard = Some(dialog.downgrade());
        }
        Some(dialog)
    }

    /// Tools ▸ Create new task…: the tool to make a task of, then its
    /// wizard, whose main button saves the task.
    fn new_task(
        &mut self,
        target: Target,
        tables: Vec<TableRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self
            .connections
            .read(cx)
            .get(&target.connection)
            .map(|saved| saved.config.engine)
        else {
            return;
        };
        let workspace = cx.entity().downgrade();
        crate::tasks_view::pick_tool(engine, window, cx, move |mode, window, cx| {
            let (target, tables, workspace) = (target.clone(), tables.clone(), workspace.clone());
            let _ = workspace.clone().update(cx, |this, cx| {
                let schema = target.schema.clone();
                if let Some(dialog) = this.open_wizard(target, mode, window, cx) {
                    dialog.update(cx, |dialog, cx| {
                        dialog.set_purpose(
                            backup_dialog::Purpose::NewTask,
                            move |cx| reload_tasks(&workspace, cx),
                            cx,
                        );
                        if mode == backup_dialog::Mode::Backup {
                            if !tables.is_empty() {
                                dialog.only_tables(tables, cx);
                            } else if let Some(schema) = schema {
                                dialog.only_schemas(vec![schema], cx);
                            }
                        }
                    });
                }
            });
        });
    }

    /// Shows the Tasks view: the tab that shows it, else a new one.
    pub fn open_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<TasksView> {
        if let Some(index) = self.tabs.iter().position(|tab| tab.tasks().is_some()) {
            self.activate_tab(index, window, cx);
            let tab = self.tabs[index].tasks().expect("the tasks tab").clone();
            tab.update(cx, |tab, cx| tab.reload(cx));
            return tab;
        }
        let (connections, navigator) = (
            self.connections.clone(),
            self.sidebar.read(cx).navigator().clone(),
        );
        let open: Rc<crate::tasks_view::OpenWizard> = Rc::new(move |target, mode, window, cx| {
            open_wizard_with(
                connections.clone(),
                navigator.clone(),
                target,
                mode,
                window,
                cx,
            )
        });
        let connections = self.connections.clone();
        let tab = cx.new(|cx| TasksView::new(connections, open, cx));
        self.tab_subscriptions
            .insert(tab.entity_id(), cx.observe(&tab, |_, _, cx| cx.notify()));
        self.tabs.push(OpenTab::Tasks(tab.clone()));
        self.adopt_last_tab();
        self.activate_tab(self.active_index(), window, cx);
        tab
    }

    /// Reads the tasks again in the Tasks view, if it is open.
    fn reload_tasks(&mut self, cx: &mut Context<Self>) {
        for tab in self.tabs.iter().filter_map(OpenTab::tasks) {
            tab.update(cx, |tab, cx| tab.reload(cx));
        }
    }

    fn refresh_data(&mut self, _: &RefreshData, window: &mut Window, cx: &mut Context<Self>) {
        self.on_data_tab(window, cx, |tab, window, cx| tab.refresh(window, cx));
    }

    /// Runs a command on the rows on screen: a table's data, or the result
    /// of the active query tab (which says why when its rows take no
    /// change).
    fn on_rows(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        data: impl FnOnce(&mut DataTab, &mut Window, &mut Context<DataTab>),
        query: impl FnOnce(&mut QueryTab, &mut Window, &mut Context<QueryTab>),
    ) {
        if let Some(tab) = self.active_data_tab().cloned() {
            tab.update(cx, |tab, cx| data(tab, window, cx));
        } else if let Some(tab) = self.active_query_tab().cloned() {
            tab.update(cx, |tab, cx| query(tab, window, cx));
        }
    }

    fn add_row(&mut self, _: &AddRow, window: &mut Window, cx: &mut Context<Self>) {
        self.on_rows(
            window,
            cx,
            |tab, window, cx| tab.add_row(window, cx),
            |tab, window, cx| tab.add_row(window, cx),
        );
    }

    fn duplicate_rows(&mut self, _: &DuplicateRows, window: &mut Window, cx: &mut Context<Self>) {
        self.on_rows(
            window,
            cx,
            |tab, window, cx| tab.duplicate_rows(None, window, cx),
            |tab, window, cx| tab.duplicate_rows(None, window, cx),
        );
    }

    fn delete_rows(&mut self, _: &DeleteRows, window: &mut Window, cx: &mut Context<Self>) {
        self.on_rows(
            window,
            cx,
            |tab, window, cx| tab.delete_rows(None, window, cx),
            |tab, window, cx| tab.delete_rows(None, window, cx),
        );
    }

    fn set_null(&mut self, _: &SetNull, window: &mut Window, cx: &mut Context<Self>) {
        self.on_rows(
            window,
            cx,
            |tab, window, cx| tab.set_selected(CellValue::Null, window, cx),
            |tab, window, cx| tab.set_selected(CellValue::Null, window, cx),
        );
    }

    fn set_default(&mut self, _: &SetDefault, window: &mut Window, cx: &mut Context<Self>) {
        self.on_rows(
            window,
            cx,
            |tab, window, cx| tab.set_selected(CellValue::Expression("DEFAULT".into()), window, cx),
            |tab, window, cx| tab.set_selected(CellValue::Expression("DEFAULT".into()), window, cx),
        );
    }

    fn apply_changes(&mut self, _: &ApplyChanges, window: &mut Window, cx: &mut Context<Self>) {
        self.on_rows(
            window,
            cx,
            |tab, window, cx| tab.review(window, cx),
            |tab, window, cx| tab.review(window, cx),
        );
    }

    fn discard_changes(&mut self, _: &DiscardChanges, window: &mut Window, cx: &mut Context<Self>) {
        self.on_rows(
            window,
            cx,
            |tab, _, cx| tab.discard(cx),
            |tab, _, cx| tab.discard(cx),
        );
    }

    fn copy_from_row_above(
        &mut self,
        _: &actions::CopyFromRowAbove,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_rows(
            window,
            cx,
            |tab, window, cx| tab.copy_from_row(true, window, cx),
            |tab, window, cx| tab.copy_from_row(true, window, cx),
        );
    }

    fn copy_from_row_below(
        &mut self,
        _: &actions::CopyFromRowBelow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_rows(
            window,
            cx,
            |tab, window, cx| tab.copy_from_row(false, window, cx),
            |tab, window, cx| tab.copy_from_row(false, window, cx),
        );
    }

    /// Esc: with nothing to revert, the key goes on (the grid then clears
    /// its selection).
    fn revert_cells(&mut self, _: &actions::RevertCells, _: &mut Window, cx: &mut Context<Self>) {
        let reverted = if let Some(tab) = self.active_data_tab().cloned() {
            tab.update(cx, |tab, cx| tab.revert_cells(cx))
        } else {
            self.active_query_tab()
                .cloned()
                .is_some_and(|tab| tab.update(cx, |tab, cx| tab.revert_cells(cx)))
        };
        if !reverted {
            cx.propagate();
        }
    }

    fn undo_change(
        &mut self,
        _: &actions::UndoChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_rows(
            window,
            cx,
            |tab, _, cx| {
                tab.undo(cx);
            },
            |tab, _, cx| {
                tab.undo(cx);
            },
        );
    }

    /// Cmd+Shift+C, in a table's data and in a query result.
    fn copy_with_column_names(
        &mut self,
        _: &actions::CopyWithColumnNames,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let format = crate::query::grid::CopyFormat::TsvWithHeader;
        if let Some(tab) = self.active_data_tab().cloned() {
            tab.update(cx, |tab, cx| tab.copy_selection(format, cx));
        } else if let Some(tab) = self.active_query_tab().cloned() {
            tab.update(cx, |tab, cx| tab.copy_selection(Some(format), cx));
        }
    }

    fn find_in_editor(&mut self, _: &FindInEditor, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_query_tab() {
            tab.update(cx, |tab, cx| tab.find(false, window, cx));
        }
    }

    fn replace_in_editor(
        &mut self,
        _: &ReplaceInEditor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.active_query_tab() {
            tab.update(cx, |tab, cx| tab.find(true, window, cx));
        }
    }

    fn cancel_query(&mut self, _: &CancelQuery, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_query_tab() {
            tab.update(cx, |tab, cx| tab.cancel(cx));
        }
        if let Some(tab) = self.active_data_tab() {
            tab.update(cx, |tab, cx| tab.cancel(cx));
        }
        if let Some(tab) = self.active_table_editor() {
            tab.update(cx, |tab, cx| tab.cancel(cx));
        }
        // Their reads too, which a lock can hold (C3).
        match self.active_open() {
            Some(OpenTab::Structure(tab)) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            Some(OpenTab::Diagram(tab)) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            Some(OpenTab::Extensions(tab)) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            Some(OpenTab::Compare(tab)) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            Some(OpenTab::DataCompare(tab)) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            Some(OpenTab::RedisKey(tab)) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            Some(OpenTab::RedisConsole(tab)) => tab.update(cx, |tab, cx| tab.stop(cx)),
            Some(OpenTab::RedisKeys(tab)) => tab.update(cx, |tab, cx| tab.cancel(cx)),
            _ => {}
        }
    }

    // Connections --------------------------------------------------------------

    fn new_connection(&mut self, _: &NewConnection, window: &mut Window, cx: &mut Context<Self>) {
        ConnectionDialog::open(self.connections.clone(), None, window, cx);
    }

    fn on_list(&mut self, action: SidebarAction, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.perform(&Subject::List, action, window, cx)
        });
    }

    fn new_connection_folder(
        &mut self,
        _: &NewConnectionFolder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_list(SidebarAction::NewFolder, window, cx);
    }

    fn refresh_connections(
        &mut self,
        _: &RefreshConnections,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_list(SidebarAction::Refresh, window, cx);
    }

    fn collapse_connection_folders(
        &mut self,
        _: &CollapseConnectionFolders,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_list(SidebarAction::CollapseAll, window, cx);
    }

    fn refresh_schema_tree(
        &mut self,
        _: &RefreshSchemaTree,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let navigator = self.sidebar.read(cx).navigator().clone();
        navigator.update(cx, |navigator, cx| {
            if let Some(connection) = navigator.connection().map(str::to_string) {
                navigator.reload(&connection, cx)
            }
        });
    }

    fn collapse_schema_tree(
        &mut self,
        _: &CollapseSchemaTree,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The whole tree, as VS Code's ⌘← on its explorer: the objects,
        // then the connections and the folders (the owner's word of
        // 2026-11-23: closing the objects alone was "not enough").
        let navigator = self.sidebar.read(cx).navigator().clone();
        navigator.update(cx, |navigator, cx| navigator.collapse_all(cx));
        self.on_list(SidebarAction::CollapseAll, window, cx);
    }

    fn on_sidebar_event(
        &mut self,
        _: &Entity<Sidebar>,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::ImportConnections => {
                self.import_connections(&ImportConnections, window, cx)
            }
            SidebarEvent::ImportFromDbeaver => {
                self.import_from_dbeaver(&crate::actions::ImportFromDbeaver, window, cx)
            }
            SidebarEvent::Tool(id, entry) => {
                self.run_tool(connection_target(id), entry.clone(), Vec::new(), window, cx)
            }
            SidebarEvent::Disconnect { ids, action } => {
                self.disconnect(ids.clone(), action.clone(), window, cx)
            }
            SidebarEvent::Reconnect(id) => self.reconnect(id.clone(), window, cx),
            SidebarEvent::SetReadOnly(id, read_only) => {
                self.set_read_only(id.clone(), *read_only, window, cx)
            }
            SidebarEvent::NewEditor(id) => self.new_editor_on(id, window, cx),
            SidebarEvent::BrowseKeys(id) => self.browse_keys_on(id, window, cx),
            SidebarEvent::OpenScript(id, script) => {
                self.open_script(id, script.clone(), window, cx)
            }
            SidebarEvent::AllScripts(id) => {
                crate::quick_open::open_scripts(cx.entity(), id.clone(), window, cx)
            }
            SidebarEvent::OpenSqlFile(id) => self.open_sql_file_here(id.clone(), window, cx),
            SidebarEvent::SavedQueries(id) => {
                let workspace = cx.entity();
                Library::open(
                    Shelf::Saved,
                    Some(id.clone()),
                    self.connections.clone(),
                    window,
                    cx,
                    move |title, sql, target, window, cx| {
                        workspace.update(cx, |this, cx| {
                            this.open_query(title, &sql, target, window, cx);
                        });
                    },
                );
            }
        }
    }

    fn on_connections_event(
        &mut self,
        _: &Entity<Connections>,
        event: &ConnectionsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ConnectionsEvent::ListChanged => self.drop_gone_connections(window, cx),
            ConnectionsEvent::StatusChanged { id } => {
                if (self.pending_editor.as_ref()).is_some_and(|(pending, _)| pending == id) {
                    match self.connections.read(cx).status(id) {
                        Status::Connected { .. } => {
                            if let Some((_, then)) = self.pending_editor.take() {
                                then(self, window, cx);
                            }
                        }
                        Status::Disconnected | Status::Failed { .. } => self.pending_editor = None,
                        Status::Connecting | Status::WaitingForInput => {}
                    }
                }
                // K90 R7: a Redis connection opened by hand shows its keys.
                match self.connections.read(cx).status(id) {
                    Status::Connected { .. } => self.open_keys_once_connected(id, window, cx),
                    Status::Disconnected | Status::Failed { .. } => {
                        self.connections
                            .update(cx, |connections, _| connections.take_by_hand(id));
                    }
                    Status::Connecting | Status::WaitingForInput => {}
                }
                let connections = self.connections.read(cx);
                if let (Status::Failed { message }, Some(saved)) =
                    (connections.status(id), connections.get(id))
                {
                    // In plain words first, the raw message below.
                    let explained = kerno_core::error::explain(&message, &saved.config);
                    let title = format!("{}: {}", saved.config.name, explained.headline);
                    let raw = explained.raw.clone();
                    window.push_notification(
                        Notification::error(SharedString::from(explained.next_step))
                            .title(SharedString::from(title))
                            .content(move |_, _, cx| {
                                crate::connections::dialog::raw_message(
                                    "connection-failed-raw",
                                    &raw,
                                    cx,
                                )
                                .into_any_element()
                            }),
                        cx,
                    );
                }
            }
            ConnectionsEvent::Failed { message } => {
                window.push_notification(
                    Notification::error(SharedString::from(message.clone())),
                    cx,
                );
            }
            ConnectionsEvent::NeedsInput { id, request } => {
                self.ask(id.clone(), request.clone(), window, cx)
            }
            ConnectionsEvent::DeleteRequested { id } => {
                self.delete_connection(id.clone(), window, cx)
            }
            ConnectionsEvent::ReconnectRequested { id } => self.reconnect(id.clone(), window, cx),
            ConnectionsEvent::Warned { message } => {
                window.push_notification(
                    Notification::warning(SharedString::from(message.clone())),
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// Asks the user for what a connection attempt needs.
    fn ask(
        &mut self,
        id: String,
        request: InputRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self
            .connections
            .read(cx)
            .get(&id)
            .map(|saved| saved.config.name.clone())
            .unwrap_or_default();
        match request {
            InputRequest::DatabasePassword => self.ask_secret(
                id,
                format!("Password for “{name}”"),
                "The database password is not saved for this connection.".into(),
                InputAnswer::DatabasePassword,
                window,
                cx,
            ),
            // Oracle's expired password (ORA-28001, D-178).
            InputRequest::NewPassword { user } => self.ask_secret(
                id,
                format!("New password for “{name}”"),
                format!(
                    "The password of user “{user}” has expired. Type a new one: Kerno sends it \
                     with the old one as it logs in, Oracle changes it, and the connection keeps \
                     the new one where it kept the old."
                ),
                InputAnswer::NewPassword,
                window,
                cx,
            ),
            InputRequest::SshPassword => self.ask_secret(
                id,
                format!("SSH password for “{name}”"),
                "The password of the SSH user on the tunnel server.".into(),
                InputAnswer::SshPassword,
                window,
                cx,
            ),
            InputRequest::SshKeyPassphrase { path, retry } => self.ask_secret(
                id,
                format!("Passphrase for “{name}”"),
                if retry {
                    format!("That passphrase did not open {path}. Try again.")
                } else {
                    format!("The private key {path} is encrypted.")
                },
                InputAnswer::SshKeyPassphrase,
                window,
                cx,
            ),
            InputRequest::TrustHostKey {
                host,
                port,
                algorithm,
                fingerprint,
            } => {
                let shown = fingerprint.clone();
                let connections = self.connections.clone();
                // Answers once: trust, or give the attempt up.
                let answered = Rc::new(Cell::new(false));
                let finish = Rc::new(move |trust: bool, cx: &mut App| {
                    if answered.replace(true) {
                        return;
                    }
                    connections.update(cx, |connections, cx| match trust {
                        true => connections.answer(
                            &id,
                            InputAnswer::TrustHostKey(fingerprint.clone()),
                            cx,
                        ),
                        false => connections.cancel_input(&id, cx),
                    });
                });
                let text = SharedString::from(format!(
                    "“{name}” goes through an SSH server Kerno has not seen before.\n\n\
                     {algorithm} key fingerprint:\n{shown}\n\n\
                     Compare it with the fingerprint your server's administrator gives you. \
                     If you trust it, the key is remembered and checked on every connection."
                ));
                let title = SharedString::from(format!("Trust the SSH server {host}:{port}?"));
                window.open_alert_dialog(cx, move |alert, _, _| {
                    let (on_ok, on_close) = (finish.clone(), finish.clone());
                    alert
                        .title(title.clone())
                        .description(text.clone())
                        .confirm()
                        .ok_text("Trust and connect")
                        .on_ok(move |_, _, cx| {
                            on_ok(true, cx);
                            true
                        })
                        .on_close(move |_, _, cx| on_close(false, cx))
                });
            }
        }
    }

    fn ask_secret(
        &mut self,
        id: String,
        title: String,
        explanation: String,
        answer: fn(Secret) -> InputAnswer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).masked(true));
        let connections = self.connections.clone();
        // Answers once: with what was typed, or by giving the attempt up.
        let answered = Rc::new(Cell::new(false));
        let finish = {
            let input = input.clone();
            Rc::new(move |submit: bool, cx: &mut App| {
                if answered.replace(true) {
                    return;
                }
                let secret = Secret::new(input.read(cx).value().to_string());
                connections.update(cx, |connections, cx| match submit {
                    true => connections.answer(&id, answer(secret), cx),
                    false => connections.cancel_input(&id, cx),
                });
            })
        };
        let focused = Rc::new(Cell::new(false));
        window.open_dialog(cx, move |dialog, _, _| {
            let (input, focused) = (input.clone(), focused.clone());
            let (on_enter, on_close, on_click) = (finish.clone(), finish.clone(), finish.clone());
            let explanation = SharedString::from(explanation.clone());
            dialog
                .title(SharedString::from(title.clone()))
                .w(px(420.))
                // Enter in the field confirms the dialog.
                .on_ok(move |_, _, cx| {
                    on_enter(true, cx);
                    true
                })
                // Escape, the close button and a click outside give up.
                .on_close(move |_, _, cx| on_close(false, cx))
                .content(move |content, window, cx| {
                    if !focused.replace(true) {
                        let input = input.clone();
                        window.defer(cx, move |window, cx| {
                            input.read(cx).focus_handle(cx).focus(window, cx)
                        });
                    }
                    let (submit, cancel) = (on_click.clone(), on_click.clone());
                    content.child(
                        v_flex()
                            .gap_3()
                            .child(
                                div()
                                    .text_sm()
                                    .child(explanation.clone())
                                    .test_text(explanation.clone()),
                            )
                            .child(Input::new(&input).id("secret-input").mask_toggle())
                            .child(
                                h_flex()
                                    .justify_end()
                                    .gap_2()
                                    .child(
                                        Button::new("secret-cancel")
                                            .ghost()
                                            .label("Cancel")
                                            .on_click(move |_, window, cx| {
                                                cancel(false, cx);
                                                window.close_dialog(cx);
                                            }),
                                    )
                                    .child(
                                        Button::new("secret-ok")
                                            .primary()
                                            .label("Connect")
                                            .on_click(move |_, window, cx| {
                                                submit(true, cx);
                                                window.close_dialog(cx);
                                            }),
                                    ),
                            ),
                    )
                })
        });
    }

    fn export_connections(
        &mut self,
        _: &ExportConnections,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::portability::open_export(self.connections.clone(), window, cx);
    }

    /// Writes the saved connections, folder looks, environments and tasks,
    /// without any secret, to `path` (J15), as the dialog's file choice does.
    #[cfg(test)]
    pub fn export_connections_to(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = crate::portability::open_export(self.connections.clone(), window, cx);
        dialog.update(cx, |dialog, cx| dialog.export_to(path, window, cx));
    }

    fn import_connections(
        &mut self,
        _: &ImportConnections,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picking = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picking.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.import_connections_from(path, window, cx)
                });
            }
        })
        .detach();
    }

    /// Opens the preview of what the file at `path` imports (J15).
    pub fn import_connections_from(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tasks_views = self
            .tabs
            .iter()
            .filter_map(|tab| tab.tasks().cloned())
            .collect();
        crate::portability::open_import(path, self.connections.clone(), tasks_views, window, cx)
            .detach();
    }

    /// Asks for a DBeaver project export (`.dbp`) or `data-sources.json`,
    /// then previews what it imports (K41).
    fn import_from_dbeaver(
        &mut self,
        _: &crate::actions::ImportFromDbeaver,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picking = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import".into()),
        });
        let connections = self.connections.clone();
        cx.spawn_in(window, async move |_, cx| {
            if let Ok(Ok(Some(paths))) = picking.await
                && let Some(path) = paths.into_iter().next()
            {
                let opening = cx.update(|window, cx| {
                    crate::dbeaver_import::open(path, connections, window, cx)
                });
                if let Ok(opening) = opening {
                    opening.await;
                }
            }
        })
        .detach();
    }

    // Rendering ---------------------------------------------------------------

    fn render_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        if self.tabs.is_empty() {
            // The tab bar's menu, so a closed tab can come back.
            return v_flex()
                .id("tabs-empty")
                .test_support()
                .context_menu(self.menu(MenuOf::Bar, cx))
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                // The mark, with its clear space (drawn about 52 px tall).
                .child(crate::brand::mark(px(80.), cx))
                .child(
                    v_flex()
                        .items_center()
                        .gap_1()
                        .child(div().text_lg().font_semibold().child("No tab open"))
                        .child(div().text_color(theme.muted_foreground).child(
                            "Open a query tab to write SQL. Its text is kept between runs.",
                        )),
                )
                .child(
                    Button::new("empty-new-query")
                        .primary()
                        .label("New Query Tab")
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(NewQueryTab), cx)
                        }),
                )
                .into_any_element();
        }

        self.render_pane(self.panes.root(), Vec::new(), cx)
    }

    /// A node of the tab area: a group, or a split of its children with a
    /// divider between each two (K19).
    fn render_pane(
        &self,
        pane: &panes::Pane<EntityId>,
        path: Vec<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (axis, children, shares) = match pane {
            panes::Pane::Tabs(group) => return self.render_group(group, cx),
            panes::Pane::Split {
                axis,
                children,
                shares,
            } => (*axis, children, shares),
        };
        let row = axis == panes::Axis::Row;
        // An id per split, from its place in the tree.
        let key = path.iter().fold(1usize, |key, step| key * 8 + step + 1);
        let moved = path.clone();
        let split = if row { h_flex() } else { v_flex() };
        split
            .id(("tab-split", key))
            .size_full()
            .min_w_0()
            .min_h_0()
            // A divider follows the pointer, within its split; neither group
            // gets smaller than `MIN_GROUP`.
            .on_drag_move(cx.listener(
                move |this, event: &gpui_kit::DragMoveEvent<DraggedDivider>, _, cx| {
                    let drag = event.drag(cx).clone();
                    if drag.path != moved {
                        return;
                    }
                    let (bounds, at) = (event.bounds, event.event.position);
                    let (offset, length) = if row {
                        (at.x - bounds.left(), bounds.size.width)
                    } else {
                        (at.y - bounds.top(), bounds.size.height)
                    };
                    if length <= px(0.) {
                        return;
                    }
                    let min = MIN_GROUP / length;
                    if this
                        .panes
                        .resize(&drag.path, drag.divider, offset / length, min)
                    {
                        this.schedule_save(cx);
                        cx.notify();
                    }
                },
            ))
            .test_support()
            .children(
                children
                    .iter()
                    .zip(shares)
                    .enumerate()
                    .map(|(index, (child, share))| {
                        let mut inner = path.clone();
                        inner.push(index);
                        let panel = div()
                            .relative()
                            .flex_basis(gpui_kit::relative(*share))
                            .flex_shrink(1.)
                            .min_w_0()
                            .min_h_0()
                            .when(row, |panel| panel.h_full())
                            .when(!row, |panel| panel.w_full())
                            .child(self.render_pane(child, inner, cx));
                        // The kit's divider, on the edge with the child before.
                        if index == 0 {
                            return panel;
                        }
                        let drag = DraggedDivider {
                            path: path.clone(),
                            divider: index - 1,
                        };
                        panel.child(
                            resize_handle::<DraggedDivider, DraggedDivider>(
                                ("tab-divider", key * 8 + index),
                                if row {
                                    gpui_kit::Axis::Horizontal
                                } else {
                                    gpui_kit::Axis::Vertical
                                },
                            )
                            .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone())),
                        )
                    }),
            )
            .into_any_element()
    }

    /// A group of tabs: its strip, in the tabs' layout (J10), and the tab it
    /// shows.
    fn render_group(&self, group: &panes::Group<EntityId>, cx: &mut Context<Self>) -> AnyElement {
        let gid = group.id;
        let indices = self.group_indices(group);
        let active = indices.get(group.active).copied();
        let scroll = self.strip_scroll(gid);
        let theme = cx.theme();
        let (tab_bar_bg, border, muted) = (theme.tab_bar, theme.border, theme.muted_foreground);
        let side_bg = theme.sidebar;
        let layout = AppState::get(cx).settings.tab_layout;
        // The list of every tab, then a new one: at the end of the strip or
        // of the rows, at the top of the side list.
        let tools = h_flex()
            .flex_none()
            .items_center()
            .child(self.render_all_tabs(group, cx))
            .child(
                Button::new("new-tab")
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .icon(IconName::Plus)
                    .tooltip("New query tab")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(NewQueryTab), cx)),
            );
        // The empty area after the tabs answers a right-click with the
        // bar's menu, in every layout.
        let empty = div()
            .id("tab-bar-empty")
            // A tab dropped after the tabs goes to the end of this strip.
            .drag_over::<DraggedTab>(|style, _, _, cx| style.bg(cx.theme().drop_target))
            .on_drop(cx.listener(move |this, drag: &DraggedTab, window, cx| {
                this.drop_tab(drag.id, gid, Landing::Strip(usize::MAX), window, cx)
            }))
            .test_support()
            .flex_1()
            .min_w(px(24.))
            .context_menu(self.menu(MenuOf::Bar, cx));
        // A middle click closes the tab, as in a browser.
        let view = cx.entity().downgrade();
        let middle_close = |index: usize, _: &mut Context<Self>| {
            let view = view.clone();
            move |_: &gpui_kit::MouseDownEvent, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                let _ = view.update(cx, |this, cx| {
                    this.perform(Some(index), TabAction::Close, window, cx)
                });
            }
        };
        let activate = |index: usize, _: &mut Context<Self>| {
            let view = view.clone();
            move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                let _ = view.update(cx, |this, cx| this.activate_tab(index, window, cx));
            }
        };
        let bar = match layout {
            TabLayout::SingleRow => TabBar::new("tabs")
                .track_scroll(&scroll)
                .selected_index(group.active)
                .on_click(cx.listener({
                    let indices = indices.clone();
                    move |this, position: &usize, window, cx| {
                        // The kit's reveal of a click leaves part of the
                        // tab before it showing: settled once it stops.
                        this.settle_strip(gid);
                        if let Some(index) = indices.get(*position) {
                            this.activate_tab(*index, window, cx)
                        }
                    }
                }))
                .children(indices.iter().map(|&index| {
                    let (prefix, title, close) = self.tab_parts(index, true, cx);
                    Tab::new()
                        .when_some(prefix, |tab, prefix| tab.prefix(prefix))
                        .on_mouse_down(MouseButton::Middle, middle_close(index, cx))
                        .child(title)
                        .suffix(close)
                }))
                // Room after the last tab for the strip to scroll the tab
                // before it out of view (K55).
                .last_empty_space(empty.h_full().min_w(strip_room(&scroll, indices.len())))
                .suffix(tools)
                .into_any_element(),
            // The rows wrap; past four they scroll, with a scrollbar that
            // says more are below (DBeaver #7114).
            TabLayout::Rows => h_flex()
                .id("tab-rows-bar")
                .w_full()
                .items_start()
                .bg(tab_bar_bg)
                .border_b_1()
                .border_color(border)
                .child(
                    div()
                        .id("tab-rows")
                        .test_support()
                        .relative()
                        .flex()
                        .flex_wrap()
                        .flex_1()
                        .min_w_0()
                        // Each row starts inside the bar, not on its edge.
                        .pl_2()
                        .max_h(TAB_HEIGHT * TAB_ROWS as f32)
                        .overflow_y_scroll()
                        .track_scroll(&scroll)
                        .children(indices.iter().map(|&index| {
                            let (prefix, title, close) = self.tab_parts(index, true, cx);
                            // The kit's tab takes its index as its id: its
                            // own wrapper keeps the ids apart.
                            div().id(("tab-cell", index)).flex_none().child(
                                Tab::new()
                                    .selected(Some(index) == active)
                                    .when_some(prefix, |tab, prefix| tab.prefix(prefix))
                                    .on_click(activate(index, cx))
                                    .on_mouse_down(MouseButton::Middle, middle_close(index, cx))
                                    .child(title)
                                    .suffix(close),
                            )
                        }))
                        .child(empty.h(TAB_HEIGHT))
                        // Last, so the tabs keep their indices in the scroll.
                        .vertical_scrollbar(&scroll),
                )
                .child(tools.h(TAB_HEIGHT))
                .into_any_element(),
            // A list at the side (DBeaver #23248): the active row by its
            // background, never a bar at its edge. On the sidebar's surface,
            // so the selected row reads as the schema tree's does.
            TabLayout::Vertical => v_flex()
                .id("tab-list-panel")
                .size_full()
                .bg(side_bg)
                .border_r_1()
                .border_color(border)
                .child(
                    h_flex()
                        .flex_none()
                        .h(TAB_HEIGHT)
                        .pl_3()
                        .pr_1()
                        .justify_between()
                        .border_b_1()
                        .border_color(border)
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(SharedString::from(format!("{} tabs", indices.len()))),
                        )
                        .child(tools),
                )
                .child(
                    v_flex()
                        .id("tab-list")
                        .test_support()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&scroll)
                        .children(indices.iter().map(|&index| {
                            let (prefix, title, close) = self.tab_parts(index, false, cx);
                            ListItem::new(("tab-row", index))
                                .selected(Some(index) == active)
                                .px_2()
                                .py_0p5()
                                .on_click(activate(index, cx))
                                .on_mouse_down(MouseButton::Middle, middle_close(index, cx))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .min_w_0()
                                        .gap_1()
                                        .children(prefix)
                                        // A long title ends in an ellipsis;
                                        // the tooltip has it whole.
                                        .child({
                                            let full = self.tabs[index].label(cx);
                                            div()
                                                .id(("tab-row-title", index))
                                                .test_support()
                                                .flex_1()
                                                .min_w_0()
                                                .when(Some(index) == active, |title| {
                                                    title.font_weight(FontWeight::MEDIUM)
                                                })
                                                .aria_description(full.clone())
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(full.clone()).build(window, cx)
                                                })
                                                .child(title)
                                        })
                                        .child(close),
                                )
                        }))
                        .child(empty.min_h(TAB_HEIGHT)),
                )
                .into_any_element(),
        };
        let content = active.map(|index| {
            let tab = &self.tabs[index];
            div()
                .id(("tab-content", gid))
                .flex_1()
                .min_h_0()
                .size_full()
                .relative()
                // Whatever a tab draws wider than its group is cut at the
                // group's edge, never drawn over the group beside it.
                .overflow_hidden()
                .child(tab.view())
                // ⌘-wheel over an editor or a grid zooms them (J7).
                .when(
                    matches!(tab, OpenTab::Query(_) | OpenTab::Data(_)),
                    |area| area.child(crate::settings_view::zoom_wheel()),
                )
                // A tab dragged over the content: an edge splits there, the
                // middle moves it into this group (K19).
                .on_drag_move(cx.listener(
                    move |this, event: &gpui_kit::DragMoveEvent<DraggedTab>, _, cx| {
                        let (bounds, at) = (event.bounds, event.event.position);
                        let zone = bounds.contains(&at).then(|| {
                            let x = (at.x - bounds.left()) / bounds.size.width;
                            let y = (at.y - bounds.top()) / bounds.size.height;
                            this.drop_zone_for(event.drag(cx).id, gid, panes::zone_at(x, y))
                        });
                        let next = match zone.flatten() {
                            Some(zone) => Some((gid, zone)),
                            // Off this group: its indicator goes, another's stays.
                            None if this.drop_zone.is_some_and(|(group, _)| group == gid) => None,
                            None => this.drop_zone,
                        };
                        if next != this.drop_zone {
                            this.drop_zone = next;
                            cx.notify();
                        }
                    },
                ))
                .on_drop(cx.listener(move |this, drag: &DraggedTab, window, cx| {
                    if let Some((group, zone)) = this.drop_zone
                        && group == gid
                    {
                        this.drop_tab(drag.id, gid, Landing::Content(zone), window, cx)
                    }
                }))
                .test_support()
                .children(self.drop_indicator(gid, cx))
        });
        let area = match layout {
            TabLayout::Vertical => h_resizable("tab-list-split")
                .child(
                    resizable_panel()
                        .size(px(220.))
                        .size_range(px(140.)..px(420.))
                        .child(bar),
                )
                .child(resizable_panel().children(content))
                .into_any_element(),
            TabLayout::SingleRow | TabLayout::Rows => v_flex()
                .size_full()
                .child(bar)
                .children(content)
                .into_any_element(),
        };
        // A click anywhere in the group (its strip, its editor, its grid, a
        // scrollbar) focuses it, and gives its tab the keyboard, before the
        // click does anything else: what is clicked may take the keyboard
        // itself, but a part that does not (a scrollbar, a greyed button)
        // must not leave it in another group, whose tab the next key would
        // act on.
        div()
            .id(("tab-group", gid))
            .test_support()
            .size_full()
            .min_w_0()
            .min_h_0()
            .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                if this.panes.focused() != gid {
                    this.panes.focus(gid);
                    this.focus_active(window, cx);
                    cx.notify();
                }
            }))
            .child(area)
            // After the strip, so that its scroll of this frame is the one read.
            .child({
                let settles = self.strip_settles.clone();
                let workspace = cx.entity_id();
                let (active, count) = (group.active, indices.len());
                let across = layout == TabLayout::SingleRow;
                gpui_kit::canvas(
                    move |_, window, _| {
                        settle(
                            &scroll,
                            &settles,
                            gid,
                            (active, count),
                            across,
                            workspace,
                            window,
                        )
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0()
            })
            .into_any_element()
    }

    /// The transaction tab `index` holds, and how long it has been open: a
    /// query tab's own, read from its session; `None` without one. Other tabs
    /// hold none between two actions (a table's Apply ends its own).
    fn tx_badge(&self, index: usize, cx: &App) -> Option<(TxState, Option<Duration>)> {
        let OpenTab::Query(tab) = self.tabs.get(index)? else {
            return None;
        };
        let tab = tab.read(cx);
        let state = tab.tx_state();
        (state != TxState::Idle).then(|| (state, tab.transaction_age(cx)))
    }

    /// Starts the redraw of the ages when the first transaction opens, drops
    /// it when the last one ends (K4). Called on each frame: a transaction
    /// opened, ended or lost, a tab closed, all redraw the window.
    fn watch_transactions(&mut self, cx: &mut Context<Self>) {
        let open = (0..self.tabs.len()).any(|index| self.tx_badge(index, cx).is_some());
        if open == self.tx_ticker.is_some() {
            return;
        }
        self.tx_ticker = open.then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(TX_AGE_REFRESH).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })
        });
    }

    /// Whether the ages of open transactions are being redrawn; for tests.
    #[cfg(test)]
    pub fn ages_refreshing(&self) -> bool {
        self.tx_ticker.is_some()
    }

    /// The badge of tab `index` when it holds a transaction: see [`tx_dot`].
    fn render_tx_badge(
        &self,
        id: (&'static str, usize),
        index: usize,
        cx: &App,
    ) -> Option<AnyElement> {
        let (state, age) = self.tx_badge(index, cx)?;
        Some(tx_dot(id, state, age, cx))
    }

    /// What every layout draws of tab `index`: the connection's dot and
    /// engine logo, the title (in its environment's colour, with the tab's
    /// menu; underlined when active, in the strip and the rows) and its
    /// close button.
    fn tab_parts(
        &self,
        index: usize,
        underline: bool,
        cx: &mut Context<Self>,
    ) -> (Option<AnyElement>, AnyElement, AnyElement) {
        let tab = &self.tabs[index];
        let config = self.connection_config(tab.connection(cx).as_deref(), cx);
        let dot = config
            .as_ref()
            .and_then(|config| theme::connection_color(config, cx));
        let chrome = config
            .as_ref()
            .and_then(|config| theme::environment_chrome(config, cx));
        let prefix = config.as_ref().map(|config| {
            h_flex()
                .flex_none()
                .ml_1()
                .gap_1()
                .children(dot.map(|color| {
                    div()
                        .id(("tab-dot", index))
                        .test_support()
                        .flex_none()
                        .size(px(6.))
                        .rounded_full()
                        .bg(color)
                }))
                .child(
                    div()
                        .id(("tab-logo", index))
                        .test_support()
                        .flex_none()
                        .child(crate::engine_logo::engine_logo(config.engine, px(12.), cx)),
                )
                // AS SYSDBA or SYSOPER (D-168).
                .children(crate::engine_logo::role_badge(
                    config,
                    ("tab-role", index),
                    None,
                    cx,
                ))
                .into_any_element()
        });
        // The active tab's accent marker under its title: olive on light,
        // Lime on dark (the theme's primary). With several groups, only the
        // focused group's is in the accent; another group's shown tab is
        // marked in the muted text colour (K19).
        let place = self.place_of(index);
        let shown = place.is_some_and(|(group, position, _)| {
            self.panes
                .group(group)
                .is_some_and(|group| group.active == position)
        });
        let focused = place.is_some_and(|(group, ..)| group == self.panes.focused());
        let marker = match (shown, focused) {
            (true, true) => cx.theme().primary,
            (true, false) => cx.theme().muted_foreground,
            (false, _) => cx.theme().transparent,
        };
        let drag = DraggedTab {
            id: tab.entity_id(),
            label: tab.label(cx),
        };
        // In the side list (`underline` false) the title may be cut: it ends
        // in an ellipsis, on the element that holds the text.
        let text = div()
            .when(!underline, |text| text.min_w_0().truncate())
            .child(tab.label(cx));
        let title = div()
            .id(("tab-title", index))
            .h_full()
            .flex()
            .items_center()
            // The active tab's mark is the same in every layout: a line
            // under its title (never a bar at the row's edge).
            .border_b_2()
            .border_color(marker)
            .when(!underline, |title| title.min_w_0())
            // Dragged to an edge of a group, it splits there; onto a strip,
            // it goes there, before the tab it is dropped on (K19).
            .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
            .drag_over::<DraggedTab>(|style, _, _, cx| style.bg(cx.theme().drop_target))
            .when_some(place, |title, (group, position, _)| {
                title.on_drop(cx.listener(move |this, drag: &DraggedTab, window, cx| {
                    this.drop_tab(drag.id, group, Landing::Strip(position), window, cx)
                }))
            })
            .test_support()
            .context_menu(self.menu(MenuOf::Tab(index), cx))
            .map(|title| match chrome {
                // The kit's tab paints its own background, so the tint goes
                // on the title.
                Some(chrome) => title.child(
                    div()
                        .id(("tab-env", index))
                        .test_support()
                        .min_w_0()
                        .px_1()
                        .rounded_sm()
                        .bg(chrome.bar)
                        .text_color(chrome.bar_text)
                        .child(text),
                ),
                None => title.child(text),
            })
            // After the title, outside the environment's tint; it keeps its
            // size where the title is cut (the side list).
            .children(
                self.render_tx_badge(("tab-tx", index), index, cx)
                    .map(|badge| div().flex_none().ml_1().child(badge)),
            )
            .into_any_element();
        let close = Button::new(("close-tab", index))
            .ghost()
            .xsmall()
            .flex_none()
            // Its hover a small square centred on the cross, inside the tab
            // with room on every side (K40).
            .size(px(16.))
            .mx_1()
            .rounded_sm()
            .icon(IconName::Close)
            .tooltip("Close tab")
            .on_click(cx.listener(move |this, _, window, cx| {
                // The click must not also reach the tab, which would
                // activate the tab being closed.
                cx.stop_propagation();
                this.perform(Some(index), TabAction::Close, window, cx)
            }))
            .into_any_element();
        (prefix, title, close)
    }

    /// The button that lists every open tab (J10, DBeaver #7114): engine
    /// logo, title with its unsaved mark, environment dot, the active one
    /// checked; a filter above them when more than [`FILTER_TABS_OVER`]
    /// are open. A click shows the tab and scrolls the bar to it. Each
    /// group's strip has it, and it lists the tabs of every group, group after
    /// group (K19).
    fn render_all_tabs(
        &self,
        group: &panes::Group<EntityId>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let gid = group.id;
        // The transaction a tab holds, for the same badge as on the tab.
        let transactions: Vec<Option<(TxState, Option<Duration>)>> = (0..self.tabs.len())
            .map(|index| self.tx_badge(index, cx))
            .collect();
        let entries: Vec<(usize, SharedString, Option<Engine>, Option<Hsla>)> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let config = self.connection_config(tab.connection(cx).as_deref(), cx);
                let env = config
                    .as_ref()
                    .and_then(|config| theme::environment_chrome(config, cx))
                    .map(|chrome| chrome.frame);
                (
                    index,
                    tab.label(cx),
                    config.map(|config| config.engine),
                    env,
                )
            })
            .collect();
        let filtering = entries.len() > FILTER_TABS_OVER;
        let filter = self.all_tabs_filter.clone();
        let active = self.active_index();
        let view = cx.entity().downgrade();
        let opened = view.clone();
        // The filter takes the keyboard when the list opens.
        let filter_focus = self.all_tabs_filter.read(cx).focus_handle(cx);
        let scroll = self.all_tabs_scroll.clone();
        Popover::new("all-tabs")
            .anchor(Anchor::TopRight)
            // An edge that shows over a grid or an editor in both themes (the
            // kit's hairline ring alone fades into a dark page).
            .border_1()
            .border_color(cx.theme().input)
            .when(filtering, |popover| popover.track_focus(&filter_focus))
            .open(self.all_tabs_open == Some(gid))
            .on_open_change(move |open, window, cx| {
                let _ = opened.update(cx, |this, cx| {
                    this.show_all_tabs(open.then_some(gid), window, cx)
                });
            })
            .trigger(
                Button::new("tabs-overflow")
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .icon(IconName::ChevronDown)
                    .tooltip("All open tabs"),
            )
            .content(move |_, _, cx| {
                let theme = cx.theme();
                let typed = filter.read(cx).value().to_lowercase();
                let rows = entries.iter().filter(|(_, label, _, _)| {
                    !filtering || typed.is_empty() || label.to_lowercase().contains(&typed)
                });
                v_flex()
                    .id("all-tabs-list")
                    .test_support()
                    .w(px(300.))
                    .max_h(px(420.))
                    .gap_1()
                    .when(filtering, |list| {
                        list.child(
                            div()
                                .id("all-tabs-filter")
                                .test_support()
                                .child(Input::new(&filter).small().cleanable(true)),
                        )
                    })
                    .child(
                        v_flex()
                            .id("all-tabs-rows")
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .children(rows.map(|(index, label, engine, env)| {
                                let (index, view) = (*index, view.clone());
                                ListItem::new(("all-tabs-item", index))
                                    .selected(index == active)
                                    .px_2()
                                    .py_0p5()
                                    .on_click(move |_, window, cx| {
                                        let _ = view.update(cx, |this, cx| {
                                            this.show_all_tabs(None, window, cx);
                                            this.activate_tab(index, window, cx);
                                        });
                                    })
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .gap_1p5()
                                            .text_sm()
                                            .child(div().w(px(14.)).flex_none().when(
                                                index == active,
                                                |mark| {
                                                    mark.child(
                                                        div()
                                                            .id(("all-tabs-check", index))
                                                            .test_support()
                                                            .child(
                                                                Icon::new(IconName::Check).xsmall(),
                                                            ),
                                                    )
                                                },
                                            ))
                                            .children(env.map(|color| {
                                                div()
                                                    .flex_none()
                                                    .size(px(6.))
                                                    .rounded_full()
                                                    .bg(color)
                                            }))
                                            .children(engine.map(|engine| {
                                                div().flex_none().child(
                                                    crate::engine_logo::engine_logo(
                                                        engine,
                                                        px(12.),
                                                        cx,
                                                    ),
                                                )
                                            }))
                                            // With its unsaved mark, as
                                            // on the tab.
                                            .child(
                                                div()
                                                    .id(("all-tabs-label", index))
                                                    .test_support()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .child(label.clone())
                                                    .test_text(label.to_string()),
                                            )
                                            .children(transactions[index].map(|(state, age)| {
                                                tx_dot(("all-tabs-tx", index), state, age, cx)
                                            })),
                                    )
                            }))
                            .when(filtering && !typed.is_empty(), |list| {
                                list.when(
                                    !entries.iter().any(|(_, label, _, _)| {
                                        label.to_lowercase().contains(&typed)
                                    }),
                                    |list| {
                                        list.child(
                                            div()
                                                .p_2()
                                                .text_sm()
                                                .text_color(theme.muted_foreground)
                                                .child("No open tab matches."),
                                        )
                                    },
                                )
                            }),
                    )
            })
    }

    /// Opens the list of every open tab from the strip of the group `open`,
    /// or closes it (`None`); it opens with an empty filter.
    fn show_all_tabs(
        &mut self,
        open: Option<panes::GroupId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if open == self.all_tabs_open {
            return;
        }
        self.all_tabs_open = open;
        if open.is_some() {
            self.all_tabs_filter
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.all_tabs_scroll.scroll_to_item(self.active_index());
        } else {
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    /// Lays the tabs out on one row, several, or at the side (J10).
    pub fn set_tab_layout(&mut self, layout: TabLayout, cx: &mut Context<Self>) {
        AppState::update_settings(cx, |settings| settings.tab_layout = layout);
        cx.notify();
    }

    /// What the status bar says, left to right: the active tab's
    /// connection, database, transaction, rows and timing; without a tab,
    /// how many connections are open.
    fn status_items(&self, cx: &App) -> Vec<(StatusItem, String, Option<Hsla>)> {
        let theme = cx.theme();
        let status = self.active_open().map(|tab| tab.status(cx));
        let Some(TabStatus {
            connection: Some(connection),
            read_only,
            database,
            transaction,
            running,
            rows,
            elapsed,
            notices,
            pending,
        }) = status
        else {
            return vec![(
                StatusItem::Summary,
                match self.connections.read(cx).connected_count() {
                    0 => "Not connected".to_string(),
                    1 => "1 connection open".to_string(),
                    count => format!("{count} connections open"),
                },
                None,
            )];
        };
        // SQL Server has no read-only session: what its login may do in the
        // active tab's database stays said here after its notice is gone
        // (D-158, D-160).
        // Oracle logs in users, SQL Server logins (D-163).
        let (rights, who) = (self.active_open())
            .and_then(|tab| tab.connection(cx))
            .map(|id| {
                let connections = self.connections.read(cx);
                let who = match connections.get(&id).map(|saved| saved.config.engine) {
                    Some(Engine::Oracle) => "user",
                    _ => "login",
                };
                (
                    connections.login_rights(&id, database.as_deref()).cloned(),
                    who,
                )
            })
            .unwrap_or((None, "login"));
        let mut items = vec![(StatusItem::Connection, connection, None)];
        items.extend(database.map(|database| (StatusItem::Database, database, None)));
        // A Redis tab names its server, from HELLO (`Valkey 9.2.1`) (D-164).
        let redis = (self.active_open())
            .and_then(|tab| tab.connection(cx))
            .filter(|id| !self.is_sql_connection(id, cx));
        if let Some(id) = &redis {
            let server = (self.connections.read(cx).meta_session(id))
                .map(|meta| meta.server().version.clone());
            items.extend(server.map(|server| (StatusItem::Server, server, None)));
        }
        if read_only {
            items.push((
                StatusItem::ReadOnly,
                match rights {
                    Some(LoginRights::Writes(_)) => format!("read-only, but the {who} can write"),
                    Some(LoginRights::Unknown) => {
                        format!("read-only, the {who}'s rights not checked here")
                    }
                    None => "read-only".into(),
                },
                Some(theme.warning),
            ));
        }
        // With its age (K4): redrawn by the transactions' ticker.
        let age = self
            .active_query_tab()
            .and_then(|tab| tab.read(cx).transaction_age(cx));
        if let Some(text) = crate::tabs::transaction_status(transaction, age) {
            let color = match transaction {
                TxState::Failed => theme.danger,
                _ => theme.warning,
            };
            items.push((StatusItem::Transaction, text, Some(color)));
        }
        if running {
            // A query tab says which statement of its run, and for how long
            // (K37); its ticker draws the window again while it runs.
            let text = self
                .active_query_tab()
                .and_then(|tab| tab.read(cx).running_text())
                .unwrap_or_else(|| "running…".into());
            items.push((StatusItem::Running, text, None));
        } else if let Some(text) = self
            .active_query_tab()
            .and_then(|tab| tab.read(cx).trace_text(cx))
        {
            // The marks of the last run in words (K37).
            items.push((StatusItem::RunTrace, text, None));
        }
        if pending > 0 {
            items.push((
                StatusItem::Pending,
                format!(
                    "{pending} pending change{}",
                    if pending == 1 { "" } else { "s" }
                ),
                Some(theme.warning),
            ));
        }
        // While the grid's find shows matching rows only: of how many.
        let shown = self
            .active_grid(cx)
            .and_then(|grid| crate::query::find::rows_shown(grid.read(cx).delegate()));
        items.extend(rows.map(|rows| {
            (
                StatusItem::Rows,
                shown.unwrap_or_else(|| {
                    format!(
                        "{} row{}",
                        crate::query::plan_view::number(rows as f64),
                        if rows == 1 { "" } else { "s" }
                    )
                }),
                None,
            )
        }));
        items.extend(elapsed.map(|elapsed| (StatusItem::Timing, duration_text(elapsed), None)));
        if notices > 0 {
            items.push((
                StatusItem::Messages,
                format!("{notices} message{}", if notices == 1 { "" } else { "s" }),
                None,
            ));
        }
        items
    }

    /// The text of the status bar; for tests.
    #[cfg(test)]
    pub fn status_text(&self, cx: &App) -> Vec<String> {
        self.status_items(cx)
            .into_iter()
            .map(|(_, text, _)| text)
            .collect()
    }

    /// An item of the status bar: a click or a right-click opens its
    /// actions, when it has any.
    fn render_status_item(
        &self,
        item: StatusItem,
        text: impl Into<SharedString>,
        (color, bold): (Hsla, bool),
        cx: &Context<Self>,
    ) -> AnyElement {
        // The connection carries its tag colour, as its tabs do, and its
        // engine's logo, as the tab toolbar's connection selector does.
        let saved = (item == StatusItem::Connection)
            .then(|| {
                let tab = self.active_open()?;
                self.connections
                    .read(cx)
                    .get(&tab.connection(cx)?)
                    .map(|saved| saved.config.clone())
            })
            .flatten();
        let dot = saved
            .as_ref()
            .and_then(|config| theme::connection_color(config, cx));
        let logo = saved.as_ref().map(|config| {
            div()
                .id("status-connection-logo")
                .test_support()
                .flex_none()
                .child(crate::engine_logo::engine_logo(config.engine, px(12.), cx))
        });
        // AS SYSDBA or SYSOPER (D-168), in the bar's text colour where the
        // environment tints the bar.
        let on = self.active_chrome(cx).map(|chrome| chrome.bar_text);
        let role = saved.as_ref().and_then(|config| {
            crate::engine_logo::role_badge(config, "status-connection-role", on, cx)
        });
        let text = h_flex()
            .gap_1p5()
            .children(dot.map(|dot| {
                div()
                    .id("status-connection-dot")
                    .test_support()
                    .flex_none()
                    .size(px(6.))
                    .rounded_full()
                    .bg(dot)
            }))
            .children(logo)
            .child(
                div()
                    .text_color(color)
                    .when(bold, |this| this.font_weight(FontWeight::SEMIBOLD))
                    .child(text.into()),
            )
            .children(role);
        if self.menu_entries(MenuOf::Status(item), cx).is_empty() {
            return text.into_any_element();
        }
        div()
            .id(item.id())
            .test_support()
            .context_menu(self.menu(MenuOf::Status(item), cx))
            .child(
                Button::new(SharedString::from(format!("{}-button", item.id())))
                    .ghost()
                    .xsmall()
                    .child(text)
                    // The bar is at the bottom: the menu opens above it.
                    .dropdown_menu_with_anchor(
                        Anchor::BottomLeft,
                        self.menu(MenuOf::Status(item), cx),
                    ),
            )
            .into_any_element()
    }

    /// What the environment of the active tab's connection paints on the
    /// chrome; `None` when it tints nothing.
    pub fn active_chrome(&self, cx: &App) -> Option<theme::EnvironmentChrome> {
        let connection = self.active_open()?.connection(cx)?;
        theme::environment_chrome(&self.connection_config(Some(connection.as_str()), cx)?, cx)
    }

    /// The colour of a status-bar item whose own colour is `own` (a
    /// warning, an error), and whether it is drawn bold. On a tinted bar
    /// every item takes the bar's text colour, the one that reads on it, and
    /// an item that had its own colour keeps the weight as its mark.
    fn status_look(&self, own: Option<Hsla>, cx: &App) -> (Hsla, bool) {
        match self.active_chrome(cx) {
            Some(chrome) => (chrome.bar_text, own.is_some()),
            None => (own.unwrap_or(cx.theme().muted_foreground), false),
        }
    }

    /// Every item of the status bar, left then right (the update item
    /// aside), with its text colour, the bar's colour and whether it is
    /// bold, as drawn; for tests.
    #[cfg(test)]
    pub fn status_looks(&self, cx: &App) -> Vec<(String, Hsla, Hsla, bool)> {
        let bar = self
            .active_chrome(cx)
            .map_or(cx.theme().status_bar, |chrome| chrome.bar);
        let mut items: Vec<(String, Option<Hsla>)> = self
            .status_items(cx)
            .into_iter()
            .map(|(_, text, own)| (text, own))
            .collect();
        if !AppState::get(cx).secrets.is_persistent() {
            items.push((MEMORY_ONLY.to_string(), Some(cx.theme().warning)));
        }
        items
            .into_iter()
            .map(|(text, own)| {
                let (color, bold) = self.status_look(own, cx);
                (text, color, bar, bold)
            })
            .collect()
    }

    fn render_status_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let warning = theme.warning;
        let memory_only = !AppState::get(cx).secrets.is_persistent();
        let chrome = self.active_chrome(cx);
        // The vim mode of the active query tab, while vim mode is on (J19).
        let vim_mode = self
            .active_query_tab()
            .and_then(|tab| tab.read(cx).vim_mode());
        h_flex()
            .id("status-bar")
            .test_support()
            .h(px(24.))
            .px_3()
            .gap_3()
            .justify_between()
            .border_t_1()
            .border_color(theme.status_bar_border)
            // The environment of the active tab's connection tints the bar;
            // its text then takes the one colour that reads on it (each item
            // says what it is in words).
            .bg(chrome.map_or(theme.status_bar, |chrome| chrome.bar))
            .text_xs()
            .text_color(chrome.map_or(theme.muted_foreground, |chrome| chrome.bar_text))
            .child(
                h_flex()
                    .gap_3()
                    .children(self.status_items(cx).into_iter().map(|(item, text, own)| {
                        self.render_status_item(item, text, self.status_look(own, cx), cx)
                    })),
            )
            .child(
                h_flex()
                    .gap_3()
                    .children(vim_mode.map(|mode| {
                        div()
                            .id("status-vim-mode")
                            .test_support()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(mode.label())
                    }))
                    .children(crate::ai_view::status_item(cx))
                    .children(self.update_item(cx))
                    .when(memory_only, |this| {
                        this.child(self.render_status_item(
                            StatusItem::MemoryOnly,
                            MEMORY_ONLY,
                            self.status_look(Some(warning), cx),
                            cx,
                        ))
                    }),
            )
    }
}

/// The badge of a tab holding a transaction (K4, C15): a dot in the warning
/// colour (danger once the transaction failed), its tooltip saying for how
/// long and how to end it. Not the unsaved mark (a "•" in the title's own
/// colour) and never a bar at the tab's edge.
fn tx_dot(
    id: (&'static str, usize),
    state: TxState,
    age: Option<Duration>,
    cx: &App,
) -> AnyElement {
    let color = match state {
        TxState::Failed => cx.theme().danger,
        _ => cx.theme().warning,
    };
    let tip = SharedString::from(crate::tabs::transaction_tip(
        state,
        age,
        shortcut(&actions::CommitTransaction, cx).as_deref(),
        shortcut(&actions::RollbackTransaction, cx).as_deref(),
    ));
    div()
        .id(id)
        .test_support()
        .flex_none()
        .size(px(7.))
        .rounded_full()
        .bg(color)
        .aria_description(tip.clone())
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .into_any_element()
}

/// The shortcut of `action` in the keymap (the user's file applied), as the
/// kit's tooltips write it; `None` when it has none. For a command bound
/// outside any key context (Commit, Roll back): the last binding wins.
fn shortcut(action: &dyn gpui_kit::Action, cx: &App) -> Option<String> {
    use gpui_kit::AsKeystroke as _;
    let keymap = cx.key_bindings();
    let keymap = keymap.borrow();
    let binding = keymap.bindings_for_action(action).next_back()?;
    let strokes: Vec<String> = binding
        .keystrokes()
        .iter()
        .map(|stroke| gpui_kit::component::kbd::Kbd::format(stroke.as_keystroke()))
        .collect();
    (!strokes.is_empty()).then(|| strokes.join(" "))
}

/// The status bar's warning when no system secret store is in use.
const MEMORY_ONLY: &str = "Passwords are kept in memory only (no secret store in use)";

// Ending what sessions hold before they close; the keyboard after a dialog --

/// What runs once the sessions' transactions are ended.
type Then = Box<dyn FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

impl Workspace {
    /// The settings of a saved connection, when there is one.
    fn connection_config(&self, id: Option<&str>, cx: &App) -> Option<ConnectionConfig> {
        Some(self.connections.read(cx).get(id?)?.config.clone())
    }

    fn connection_name(&self, id: &str, cx: &App) -> String {
        self.connections
            .read(cx)
            .get(id)
            .map(|saved| saved.config.name.clone())
            .unwrap_or_default()
    }

    /// The connection a connection command acts on: the active tab's, else
    /// the one selected in the sidebar.
    fn command_connection(&self, cx: &App) -> Option<String> {
        self.active_open()
            .and_then(|tab| tab.connection(cx))
            .or_else(|| self.sidebar.read(cx).selected(cx))
    }

    /// Closes the connections `ids` once what their tabs hold is ended.
    fn disconnect(
        &mut self,
        ids: Vec<String>,
        action: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ids.is_empty() {
            window.push_notification(
                Notification::warning(SharedString::from(format!("{action}: none is open."))),
                cx,
            );
            return;
        }
        let tabs = self.tabs_on(&ids, cx);
        let then: Then = Box::new(move |this, _, cx| {
            this.connections.update(cx, |connections, cx| {
                for id in &ids {
                    connections.disconnect(id, cx);
                }
            })
        });
        self.end_then(action, tabs, then, window, cx);
    }

    /// Closes the connection `id` and opens it again, the same way.
    fn reconnect(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let action = format!("Reconnect “{}”", self.connection_name(&id, cx));
        let tabs = self.tabs_on(std::slice::from_ref(&id), cx);
        let then: Then = Box::new(move |this, _, cx| {
            this.connections.update(cx, |connections, cx| {
                connections.disconnect(&id, cx);
                connections.connect(&id, cx);
            })
        });
        self.end_then(action, tabs, then, window, cx);
    }

    /// Deletes the connection `id` once what its tabs hold is ended, after
    /// the alert that confirmed the deletion has closed. Its query tabs are
    /// unbound first, so a statement they run is stopped as deleted, not
    /// reported lost by the disconnect; its other tabs follow once it is
    /// gone from the list ([`Self::drop_gone_connections`]).
    // ponytail: a deletion the storage refuses leaves its query tabs
    // unbound (the connection stays, the user picks it again).
    fn delete_connection(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let action = format!("Delete “{}”", self.connection_name(&id, cx));
        let tabs = self.tabs_on(std::slice::from_ref(&id), cx);
        let then: Then = Box::new(move |this, _, cx| {
            let queries = this.tabs_on(std::slice::from_ref(&id), cx);
            for tab in queries.iter().filter_map(OpenTab::query) {
                tab.update(cx, |tab, cx| tab.unbind_deleted(cx));
            }
            this.connections
                .update(cx, |connections, cx| connections.delete(&id, cx))
        });
        let workspace = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |this, cx| {
                this.ask_then(action, tabs, then, Asking::Deleting, window, cx)
            });
        });
    }

    /// The tabs of a connection no longer in the list (C6): its query tabs
    /// stay, unbound, with their text, file and unsaved mark, and say why;
    /// the others close, since they cannot exist without it (closing stops
    /// what they run, K2). Nothing is bound to another connection. The
    /// closed tabs that can be reopened, and the stored tabs, follow.
    fn drop_gone_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let connections = self.connections.read(cx);
        let known = |id: &str| connections.get(id).is_some();
        let gone: Vec<OpenTab> = (self.tabs.iter())
            .filter(|tab| tab.connection(cx).is_some_and(|id| !known(&id)))
            .cloned()
            .collect();
        let closed: Vec<TabSnapshot> = (self.closed.iter().cloned())
            .filter_map(|snapshot| snapshot.without_gone_connection(known))
            .collect();
        let changed = closed != self.closed;
        self.closed = closed;
        if gone.is_empty() && !changed {
            return;
        }
        let (queries, others): (Vec<OpenTab>, Vec<OpenTab>) =
            gone.into_iter().partition(|tab| tab.query().is_some());
        for tab in queries.iter().filter_map(OpenTab::query) {
            tab.update(cx, |tab, cx| tab.unbind_deleted(cx));
        }
        self.close_now(&others, window, cx);
        self.schedule_save(cx);
        cx.notify();
    }

    /// Saves the read-only flag of a connection; an open one reconnects, so
    /// what its tabs hold is ended first, the same way (CON-12).
    fn set_read_only(
        &mut self,
        id: String,
        read_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self.connection_name(&id, cx);
        let action = if read_only {
            format!("Reconnect “{name}” read-only")
        } else {
            format!("Reconnect “{name}” with changes allowed")
        };
        let open = !matches!(
            self.connections.read(cx).status(&id),
            Status::Disconnected | Status::Failed { .. }
        );
        let tabs = if open {
            self.tabs_on(std::slice::from_ref(&id), cx)
        } else {
            Vec::new()
        };
        let then: Then = Box::new(move |this, _, cx| {
            this.connections.update(cx, |connections, cx| {
                connections.set_read_only(&id, read_only, cx)
            })
        });
        self.end_then(action, tabs, then, window, cx);
    }

    /// Moves a query tab to `target`, once its transaction is ended.
    fn switch_target(
        &mut self,
        tab: Entity<QueryTab>,
        target: Option<Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (title, from) = {
            let tab = tab.read(cx);
            (tab.title(), tab.target().cloned())
        };
        let to = match (&from, &target) {
            (Some(from), Some(to)) if from.connection == to.connection => {
                match (&to.database, &to.schema) {
                    (_, Some(schema)) if from.database == to.database => {
                        format!("the schema “{schema}”")
                    }
                    (Some(database), _) => format!("the database “{database}”"),
                    _ => "its connection's own database".to_string(),
                }
            }
            (_, Some(to)) => format!("“{}”", self.connection_name(&to.connection, cx)),
            (_, None) => "no connection".to_string(),
        };
        let action = format!("Switch “{title}” to {to}");
        let switched = tab.clone();
        let then: Then = Box::new(move |this, _, cx| {
            switched.update(cx, |tab, cx| tab.set_target(target, cx));
            this.schedule_save(cx);
            cx.notify();
        });
        self.end_then(action, vec![OpenTab::Query(tab)], then, window, cx);
    }

    /// Puts a query tab in auto-commit once its open transaction is ended
    /// (C15): Cancel keeps the mode and the transaction.
    fn switch_to_auto_commit(
        &mut self,
        tab: Entity<QueryTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = format!("Switch “{}” to auto-commit", tab.read(cx).title());
        let switched = tab.clone();
        let then: Then = Box::new(move |_, _, cx| {
            switched.update(cx, |tab, cx| tab.set_manual_commit(false, cx))
        });
        let tabs = vec![OpenTab::Query(tab)];
        self.ask_then(action, tabs, then, Asking::Transactions, window, cx);
    }

    /// The tabs working on the connections `ids`.
    fn tabs_on(&self, ids: &[String], cx: &App) -> Vec<OpenTab> {
        self.tabs
            .iter()
            .filter(|tab| tab.connection(cx).is_some_and(|id| ids.contains(&id)))
            .cloned()
            .collect()
    }

    /// Quits Kerno (Cmd+Q, the menu, the window's close button) once what
    /// every tab holds is ended, as closing all of them asks (C15).
    pub fn quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quit_question.strong_count() > 0 {
            return;
        }
        // A Data Pump job runs on the server without Kerno: asked first
        // (D-187), then what the tabs hold.
        let jobs = crate::data_pump_dialog::running(cx);
        if !jobs.is_empty() {
            let on_screen = Rc::new(());
            self.quit_question = Rc::downgrade(&on_screen);
            let workspace = cx.entity().downgrade();
            let quit = Rc::new(move |window: &mut Window, cx: &mut App| {
                let _ = workspace.update(cx, |this, cx| this.quit_tabs(window, cx));
            });
            crate::data_pump_dialog::ask_before_quit(jobs, on_screen, quit, window, cx);
            return;
        }
        self.quit_tabs(window, cx);
    }

    /// [`Self::quit`] once no Data Pump job holds it.
    fn quit_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let then: Then = Box::new(|this, _, cx| this.quit_now(cx));
        self.ask_then(
            "Quit Kerno".into(),
            self.tabs.clone(),
            then,
            Asking::Quitting,
            window,
            cx,
        );
    }

    fn quit_now(&mut self, cx: &mut App) {
        #[cfg(test)]
        {
            self.quit_requested = true;
        }
        cx.quit();
    }

    /// The one check before sessions close (disconnect, reconnect, read-only,
    /// a tab moved): when `tabs` hold an open transaction or pending changes,
    /// one dialog lists them and asks how to end them; Cancel changes
    /// nothing. Without any, `then` runs now.
    fn end_then(
        &mut self,
        action: String,
        tabs: Vec<OpenTab>,
        then: Then,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ask_then(action, tabs, then, Asking::Leaving, window, cx);
    }

    /// [`Self::end_then`]; when quitting, each ROLLBACK waits at most
    /// [`QUIT_ROLLBACK_LIMIT`] and one that fails or gets no answer does not
    /// hold the quit (the server rolls back when the session closes). A
    /// failed COMMIT still stops it.
    fn ask_then(
        &mut self,
        action: String,
        tabs: Vec<OpenTab>,
        then: Then,
        asking: Asking,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let quitting = asking == Asking::Quitting;
        let losses: Vec<(String, Loss)> = tabs
            .iter()
            .flat_map(|tab| {
                let title = tab.title(cx).to_string();
                tab.losses(cx)
                    .into_iter()
                    .filter(|loss| {
                        asking != Asking::Transactions
                            || matches!(loss, Loss::Transaction | Loss::FailedTransaction)
                    })
                    .map(move |loss| (title.clone(), loss))
            })
            .collect();
        let question = match asking {
            Asking::Quitting => tabs::quit_question(&losses),
            Asking::Deleting => tabs::delete_question(&action, &losses),
            Asking::Leaving | Asking::Transactions => tabs::end_question(&action, &losses),
        };
        let Some((title, text, ending)) = question else {
            then(self, window, cx);
            return;
        };
        let workspace = cx.entity().downgrade();
        let then = Rc::new(RefCell::new(Some(then)));
        // `Some(commit)` ends the transactions, `None` only discards.
        let choose = Rc::new(
            move |end: Option<bool>, window: &mut Window, cx: &mut App| {
                window.close_dialog(cx);
                if let Some(then) = then.borrow_mut().take() {
                    let tabs = tabs.clone();
                    let _ = workspace.update(cx, |this, cx| {
                        this.finish_then(end, tabs, then, asking, window, cx)
                    });
                }
            },
        );
        let (title, text) = (SharedString::from(title), SharedString::from(text));
        // Dropped with the dialog, however it closes.
        let on_screen = Rc::new(());
        if quitting {
            self.quit_question = Rc::downgrade(&on_screen);
        }
        window.open_dialog(cx, move |dialog, _, _| {
            let _on_screen = &on_screen;
            let (choose, text, ending) = (choose.clone(), text.clone(), ending.clone());
            let label = title.clone();
            dialog
                .title(title.clone())
                .w(px(500.))
                // Enter never ends a transaction.
                .on_ok(|_, _, _| false)
                .content(move |content, _, _| {
                    let button = |id: &'static str, label: String, end: Option<bool>| {
                        let choose = choose.clone();
                        Button::new(id)
                            .label(SharedString::from(label))
                            .on_click(move |_, window, cx| choose(end, window, cx))
                    };
                    let choices: Vec<Button> = match &ending {
                        tabs::Ending::Transactions { commit } => vec![
                            button("end-rollback", "Roll back and continue".into(), Some(false))
                                .outline(),
                            button(
                                "end-commit",
                                match commit {
                                    Some(why) => format!("Commit and continue ({why})"),
                                    None => "Commit and continue".into(),
                                },
                                Some(true),
                            )
                            // Neither answer is the safe one: no primary.
                            .outline()
                            .disabled(commit.is_some()),
                        ],
                        tabs::Ending::Discard => vec![
                            button("end-discard", "Discard and continue".into(), None).danger(),
                        ],
                    };
                    content.child(
                        v_flex()
                            .gap_3()
                            .child(
                                v_flex()
                                    .id("end-question")
                                    .test_support()
                                    .aria_label(label.clone())
                                    .gap_1()
                                    .text_sm()
                                    .children(text.split('\n').enumerate().map(|(index, line)| {
                                        let line = SharedString::from(line.to_string());
                                        div()
                                            .id(("end-line", index))
                                            .test_support()
                                            .aria_label(line.clone())
                                            .child(line)
                                    })),
                            )
                            .child(
                                h_flex()
                                    .justify_end()
                                    .gap_2()
                                    .child(
                                        Button::new("end-cancel")
                                            .ghost()
                                            .label("Cancel")
                                            .on_click(|_, window, cx| window.close_dialog(cx)),
                                    )
                                    .children(choices),
                            ),
                    )
                })
        });
    }

    /// Ends the transactions of `tabs` (commits them with `Some(true)`),
    /// waits for the server, discards the pending changes, then runs
    /// `then`. When a COMMIT or ROLLBACK fails, nothing else is done, but
    /// for a ROLLBACK when quitting (see [`Self::ask_then`]). Pending changes
    /// are kept when only the transactions end ([`Asking::Transactions`]).
    fn finish_then(
        &mut self,
        end: Option<bool>,
        tabs: Vec<OpenTab>,
        then: Then,
        asking: Asking,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rolling_back_to_quit = asking == Asking::Quitting && end == Some(false);
        let limit = rolling_back_to_quit.then_some(QUIT_ROLLBACK_LIMIT);
        let endings: Vec<Task<Result<(), String>>> = match end {
            Some(commit) => tabs
                .iter()
                .filter_map(OpenTab::query)
                .map(|tab| tab.update(cx, |tab, cx| tab.finish_transaction(commit, limit, cx)))
                .collect(),
            None => Vec::new(),
        };
        // Pending changes go with the sessions, not with a transaction alone.
        let kept = asking == Asking::Transactions;
        let discarded: Vec<Entity<DataTab>> = (tabs.iter().filter(|_| !kept))
            .filter_map(OpenTab::data)
            .cloned()
            .collect();
        let queries: Vec<Entity<QueryTab>> = (tabs.iter().filter(|_| !kept))
            .filter_map(OpenTab::query)
            .cloned()
            .collect();
        cx.spawn_in(window, async move |this, cx| {
            let mut failures = Vec::new();
            for ending in endings {
                if let Err(failure) = ending.await {
                    failures.push(failure);
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if rolling_back_to_quit && !failures.is_empty() {
                    // The outcome and the server's message, as before C14:
                    // never its detail, which can quote row values.
                    let logged: Vec<String> = (failures.iter())
                        .map(|failure| failure.lines().take(2).collect::<Vec<_>>().join(" "))
                        .collect();
                    tracing::warn!(?logged, "quitting without the server's answer");
                } else if !failures.is_empty() {
                    let text = format!("{}\nNothing else was done.", failures.join("\n"));
                    window.push_notification(crate::error_notification(text), cx);
                    return;
                }
                for tab in &discarded {
                    tab.update(cx, |tab, cx| tab.discard(cx));
                }
                for tab in &queries {
                    tab.update(cx, |tab, cx| tab.discard_results(cx));
                }
                then(this, window, cx);
            });
        })
        .detach();
    }

    /// Gives the keyboard back once a dialog, an alert or the palette has
    /// closed. The kit gives it back to what had it when the dialog opened,
    /// when that still exists; a menu entry, a status bar button or the
    /// palette do not, and the window then had no focus (no global key
    /// worked). Called on each frame: remembers what had the keyboard in
    /// the window while no dialog was open, and gives it back to that (or
    /// to the active tab) when a dialog closed and the focus is nowhere in
    /// the window, or whenever nothing at all has the focus.
    fn keep_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_open = std::mem::replace(&mut self.dialog_open, window.has_active_dialog(cx));
        if self.dialog_open {
            return;
        }
        if let Some(version) = self.pending_update_offer.take() {
            let workspace = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                let _ = workspace.update(cx, |this, cx| this.offer_update(version, window, cx));
            });
        }
        if self.focus_handle.contains_focused(window, cx) {
            self.last_focus = window.focused(cx).map(|focus| focus.downgrade());
            self.note_editor_place(window, cx);
        } else if was_open || window.focused(cx).is_none() {
            // The focus nowhere at all (nothing focused yet, or what had it
            // was dropped) also leaves every key and menu-bar command
            // without a path to the workspace: Cmd+, did nothing.
            let workspace = cx.entity().downgrade();
            // Once what closing the dialog ran is done (it may have closed
            // the tab that had the keyboard, or given it elsewhere).
            window.defer(cx, move |window, cx| {
                let _ = workspace.update(cx, |this, cx| {
                    if this.focus_handle.contains_focused(window, cx) {
                        return;
                    }
                    match this
                        .last_focus()
                        .filter(|last| this.focus_handle.contains(last, window))
                    {
                        Some(last) => last.focus(window, cx),
                        None => this.focus_active(window, cx),
                    }
                });
            });
        }
    }

    /// What had the keyboard in the window before the palette opened.
    fn last_focus(&self) -> Option<FocusHandle> {
        self.last_focus.as_ref().and_then(WeakFocusHandle::upgrade)
    }

    fn disconnect_all(&mut self, _: &DisconnectAll, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.sidebar.read(cx).closing(&Subject::List, cx);
        self.disconnect(ids, "Disconnect all connections".into(), window, cx);
    }

    fn disconnect_others(
        &mut self,
        _: &DisconnectOtherConnections,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.command_connection(cx) else {
            window.push_notification(
                Notification::warning("Disconnect other connections: open a tab on a connection, or select one in the sidebar."),
                cx,
            );
            return;
        };
        let ids = self
            .sidebar
            .read(cx)
            .closing(&Subject::Connection(id.clone()), cx);
        let action = format!(
            "Disconnect the connections other than “{}”",
            self.connection_name(&id, cx)
        );
        self.disconnect(ids, action, window, cx);
    }

    fn toggle_read_only(
        &mut self,
        _: &ToggleReadOnly,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.command_connection(cx) else {
            window.push_notification(
                Notification::warning(
                    "Read-only: open a tab on a connection, or select one in the sidebar.",
                ),
                cx,
            );
            return;
        };
        let read_only = self
            .connections
            .read(cx)
            .get(&id)
            .is_some_and(|saved| saved.config.read_only);
        self.set_read_only(id, !read_only, window, cx);
    }
}

// Keyboard coverage: commands that reach the tree, the sidebar, the grids
// and the editor from the palette, the menu bar and their keys -------------

impl Workspace {
    /// Registers the handlers of these commands on the window's root.
    fn more_actions(
        &self,
        root: gpui_kit::Stateful<gpui_kit::Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        use crate::query::grid::CopyFormat;
        root.on_action(
            // The settings, opened with the keyboard in their search; open
            // already, their own handler takes the action.
            cx.listener(|this, _: &actions::SearchSettings, window, cx| {
                this.open_settings(&OpenSettings, window, cx)
            }),
        )
        .on_action(cx.listener(|_, command: &actions::RunCommand, window, cx| {
            if let Some(found) = actions::COMMANDS
                .iter()
                .find(|found| found.id == command.id)
            {
                window.dispatch_action((found.action)(), cx);
            }
        }))
        .on_action(cx.listener(Self::quick_open))
        .on_action(
            cx.listener(|this, _: &actions::FocusNavigatorFilter, window, cx| {
                if !AppState::get(cx).settings.sidebar_visible {
                    AppState::update_settings(cx, |settings| settings.sidebar_visible = true);
                }
                let navigator = this.sidebar.read(cx).navigator().clone();
                navigator.update(cx, |navigator, cx| navigator.focus_filter(window, cx));
                cx.notify();
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::DuplicateConnection, window, cx| {
                this.on_selected_connection(SidebarAction::Duplicate, window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::ConnectionScripts, window, cx| {
                this.on_selected_connection(SidebarAction::AllScripts, window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::OpenSqlFileOnConnection, window, cx| {
                this.on_selected_connection(SidebarAction::OpenSqlFileHere, window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::DeleteConnection, window, cx| {
                this.on_selected_connection(SidebarAction::Delete, window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &actions::NextResultTab, window, cx| {
            this.on_query(window, cx, |tab, _, cx| tab.cycle_result(true, cx))
        }))
        .on_action(
            cx.listener(|this, _: &actions::PreviousResultTab, window, cx| {
                this.on_query(window, cx, |tab, _, cx| tab.cycle_result(false, cx))
            }),
        )
        // A query result's next rows, or a table's (K36).
        .on_action(cx.listener(|this, _: &actions::FetchMoreRows, window, cx| {
            this.on_rows(
                window,
                cx,
                |tab, window, cx| tab.fetch_more(false, window, cx),
                |tab, _, cx| tab.fetch(false, cx),
            )
        }))
        .on_action(cx.listener(|this, _: &actions::FetchAllRows, window, cx| {
            this.on_rows(
                window,
                cx,
                |tab, window, cx| tab.fetch_more(true, window, cx),
                |tab, _, cx| tab.fetch(true, cx),
            )
        }))
        .on_action(
            cx.listener(|this, _: &actions::CopyAsCsv, _, cx| this.copy_as(CopyFormat::Csv, cx)),
        )
        .on_action(
            cx.listener(|this, _: &actions::CopyAsJson, _, cx| this.copy_as(CopyFormat::Json, cx)),
        )
        .on_action(cx.listener(|this, _: &actions::CopyAsMarkdown, _, cx| {
            this.copy_as(CopyFormat::Markdown, cx)
        }))
        .on_action(cx.listener(|this, _: &actions::CopyAsSqlInsert, _, cx| {
            this.copy_as(CopyFormat::SqlInsert, cx)
        }))
        .on_action(cx.listener(|this, _: &actions::ViewCellValue, window, cx| {
            if let Some(grid) = this.active_grid(cx) {
                crate::query::grid::Grid::view_selected_value(&grid, window, cx);
            }
        }))
        .on_action(cx.listener(|_, _: &actions::ToggleSoftWrap, _, cx| {
            AppState::update_settings(cx, |settings| settings.soft_wrap = !settings.soft_wrap);
        }))
        .on_action(cx.listener(|_, _: &actions::ToggleVimMode, window, cx| {
            AppState::update_settings(cx, |settings| settings.vim_mode = !settings.vim_mode);
            window.refresh();
        }))
        .on_action(cx.listener(|_, _: &actions::ZoomIn, window, cx| {
            crate::settings_view::zoom_grid(Some(1.0), window, cx)
        }))
        .on_action(cx.listener(|_, _: &actions::ZoomOut, window, cx| {
            crate::settings_view::zoom_grid(Some(-1.0), window, cx)
        }))
        .on_action(cx.listener(|_, _: &actions::ZoomReset, window, cx| {
            crate::settings_view::zoom_grid(None, window, cx)
        }))
        // J10, J11: the tabs' layout, the list of every tab, stacked results.
        .on_action(cx.listener(|this, _: &actions::TabsOnOneRow, _, cx| {
            this.set_tab_layout(TabLayout::SingleRow, cx)
        }))
        .on_action(cx.listener(|this, _: &actions::TabsOnSeveralRows, _, cx| {
            this.set_tab_layout(TabLayout::Rows, cx)
        }))
        .on_action(cx.listener(|this, _: &actions::TabsAtTheSide, _, cx| {
            this.set_tab_layout(TabLayout::Vertical, cx)
        }))
        .on_action(cx.listener(|this, _: &actions::ShowAllTabs, window, cx| {
            if !this.tabs.is_empty() {
                let focused = this.panes.focused();
                this.show_all_tabs(Some(focused), window, cx)
            }
        }))
        .on_action(
            cx.listener(|_, _: &actions::ToggleStackedResults, window, cx| {
                QueryTab::set_stacked(!AppState::get(cx).settings.stack_results, window, cx)
            }),
        )
        // K51: the AI panel at the right of the window, from anywhere.
        .on_action(cx.listener(|this, _: &actions::ToggleAiPanel, window, cx| {
            crate::ai_view::toggle(this.active_query_tab().cloned(), window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &actions::AiNewConversation, window, cx| {
                crate::ai_view::new_conversation(this.active_query_tab().cloned(), window, cx)
            }),
        )
        // K53: the entries of the AI ▸ menus, from the palette.
        .on_action(
            cx.listener(|this, _: &actions::AiAskAboutTable, window, cx| {
                this.ask_command(AiEntry::AskTable, window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::AiExplainTable, window, cx| {
                this.ask_command(AiEntry::ExplainTable, window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::AiWriteQueryOnTable, window, cx| {
                this.ask_command(AiEntry::WriteQuery, window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::AiGenerateTestData, window, cx| {
                this.ask_command(AiEntry::TestData, window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::AiExplainColumns, window, cx| {
                this.ask_command(AiEntry::ExplainColumns, window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::AiExplainResult, window, cx| {
                this.ask_command(AiEntry::ExplainResult, window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::AiAskAboutSelection, window, cx| {
                this.ask_command(AiEntry::AskSelection, window, cx)
            }),
        )
        // J17: an "AI: …" command run outside a query tab (a query tab
        // that has the keyboard takes it first).
        .on_action(cx.listener(|this, _: &actions::AiWriteSql, window, cx| {
            let tab = this.active_query_tab().cloned();
            crate::ai_view::command(crate::ai_view::Kind::WriteSql, tab, window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &actions::AiExplainQuery, window, cx| {
                let tab = this.active_query_tab().cloned();
                crate::ai_view::command(crate::ai_view::Kind::ExplainQuery, tab, window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &actions::AiExplainPlan, window, cx| {
            let tab = this.active_query_tab().cloned();
            crate::ai_view::command(crate::ai_view::Kind::ExplainPlan, tab, window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &actions::AiExplainError, window, cx| {
                let tab = this.active_query_tab().cloned();
                crate::ai_view::command(crate::ai_view::Kind::ExplainError, tab, window, cx)
            }),
        )
        // K52: in the editor of the active query tab, else said.
        .on_action(cx.listener(|this, _: &actions::AiAskHere, window, cx| {
            match this.active_query_tab().cloned() {
                Some(tab) => tab.update(cx, |tab, cx| tab.ask_here(window, cx)),
                None => crate::query::ai_inline::without_tab(window, cx),
            }
        }))
        .on_action(cx.listener(|this, _: &actions::AiFixError, window, cx| {
            match this.active_query_tab().cloned() {
                Some(tab) => tab.update(cx, |tab, cx| tab.fix_with_ai(None, window, cx)),
                None => crate::query::ai_inline::without_tab(window, cx),
            }
        }))
        .on_action(
            cx.listener(|this, _: &actions::SelectAllOccurrences, window, cx| {
                if let Some(tab) = this.active_query_tab().cloned() {
                    tab.update(cx, |tab, cx| tab.select_all_occurrences(window, cx));
                }
            }),
        )
        .on_action(cx.listener(|this, _: &actions::UnfoldAll, _, cx| {
            if let Some(tab) = this.active_query_tab().cloned() {
                tab.update(cx, |tab, cx| tab.unfold_all(cx));
            }
        }))
        .on_action(
            cx.listener(|this, _: &actions::ToggleRecordView, window, cx| {
                if let Some(grid) = this.active_grid(cx) {
                    Grid::toggle_record(&grid, window, cx);
                }
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::FirstRow, _, cx| this.move_row(RowMove::First, cx)),
        )
        .on_action(
            cx.listener(|this, _: &actions::PreviousRow, _, cx| {
                this.move_row(RowMove::Previous, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::NextRow, _, cx| this.move_row(RowMove::Next, cx)),
        )
        .on_action(
            cx.listener(|this, _: &actions::LastRow, _, cx| this.move_row(RowMove::Last, cx)),
        )
        // K49: the selected cell's foreign key, as its arrow.
        .on_action(
            cx.listener(|this, _: &actions::FollowForeignKey, window, cx| {
                let Some(grid) = this.active_grid(cx) else {
                    return;
                };
                let (row, column) = crate::query::grid::current(grid.read(cx).selection());
                if !Grid::follow(&grid, row, column, window, cx) {
                    window.push_notification(
                        Notification::info("The selected cell holds no foreign key value."),
                        cx,
                    );
                }
            }),
        )
        .on_action(cx.listener(|this, _: &actions::GoToRow, window, cx| {
            if let Some(grid) = this.active_grid(cx) {
                crate::query::grid_view::go_to_row(&grid, window, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &actions::GoToColumn, window, cx| {
            if let Some(grid) = this.active_grid(cx) {
                crate::query::grid_view::go_to_column(&grid, window, cx);
            }
        }))
        // J6: find in the grid on screen, and its layout.
        .on_action(cx.listener(|this, _: &actions::FindInResults, window, cx| {
            if let Some(grid) = this.active_grid(cx) {
                crate::query::find::open(&grid, window, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &actions::FindNextInResults, _, cx| {
            if let Some(grid) = this.active_grid(cx) {
                crate::query::find::next(&grid, true, cx);
            }
        }))
        .on_action(
            cx.listener(|this, _: &actions::FindPreviousInResults, _, cx| {
                if let Some(grid) = this.active_grid(cx) {
                    crate::query::find::next(&grid, false, cx);
                }
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::ResetTableLayout, window, cx| {
                this.on_grid(GridAction::ResetLayout, window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::CopyRowNumbers, window, cx| {
                this.on_grid(GridAction::CopyRowNumbers, window, cx)
            }),
        )
        .on_action(cx.listener(|_, _: &actions::ToggleSelectionStats, _, cx| {
            AppState::update_settings(cx, |settings| {
                settings.selection_stats = !settings.selection_stats
            });
        }))
        .on_action(cx.listener(|_, _: &actions::ToggleValuePanel, window, cx| {
            crate::query::value_panel::toggle(window, cx)
        }))
        .on_action(cx.listener(|_, _: &actions::ToggleLocalTimes, window, cx| {
            crate::query::viewer::toggle_local_times(window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &actions::ShowAggregatePanel, window, cx| {
                this.on_grid(GridAction::Panel(Panel::Aggregate), window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::ShowColumnsPanel, window, cx| {
                this.on_grid(GridAction::Panel(Panel::Columns), window, cx)
            }),
        )
        // Filters, counts and auto-refresh of a table's rows or a result.
        .on_action(
            cx.listener(|this, _: &actions::FilterDistinctValues, window, cx| {
                this.on_grid(GridAction::DistinctValues, window, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &actions::ClearFilters, window, cx| {
            this.on_grid(GridAction::ClearFilters, window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &actions::CalculateRowCount, window, cx| {
                if let Some(tab) = this.active_data_tab().cloned() {
                    tab.update(cx, |tab, cx| tab.count_exactly(window, cx));
                } else if let Some(tab) = this.active_query_tab().cloned() {
                    tab.update(cx, |tab, cx| tab.count_result(window, cx));
                }
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::ToggleAutoRefresh, window, cx| {
                let every = |on: Option<std::time::Duration>| {
                    on.is_none()
                        .then_some(crate::data::tab::AUTO_REFRESH_DEFAULT)
                };
                if let Some(tab) = this.active_data_tab().cloned() {
                    tab.update(cx, |tab, cx| {
                        tab.set_auto_refresh(every(tab.auto_refresh()), window, cx)
                    });
                } else if let Some(tab) = this.active_query_tab().cloned() {
                    tab.update(cx, |tab, cx| {
                        tab.set_auto_refresh(every(tab.auto_refresh()), window, cx)
                    });
                }
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::OpenTableAtCursor, window, cx| {
                this.open_at_cursor(false, window, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::OpenStructureAtCursor, window, cx| {
                this.open_at_cursor(true, window, cx)
            }),
        )
        .on_action(cx.listener(|_, _: &actions::OpenKeymapFile, window, cx| {
            crate::settings_view::open_keymap_file(window, cx)
        }))
        .on_action(
            cx.listener(|this, _: &actions::ToggleBlockComment, window, cx| {
                this.on_query(window, cx, QueryTab::toggle_block_comment)
            }),
        )
        .on_action(cx.listener(|this, _: &actions::UpperCase, window, cx| {
            this.on_query(window, cx, |tab, window, cx| {
                tab.change_case(true, window, cx)
            })
        }))
        .on_action(cx.listener(|this, _: &actions::LowerCase, window, cx| {
            this.on_query(window, cx, |tab, window, cx| {
                tab.change_case(false, window, cx)
            })
        }))
        .on_action(
            cx.listener(|this, _: &actions::CopySelectedQuery, window, cx| {
                this.on_query(window, cx, |tab, _, cx| {
                    tab.copy_statement(cx);
                })
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::RefreshCompletionMetadata, window, cx| {
                this.on_query(window, cx, |tab, _, cx| tab.refresh_completion(cx))
            }),
        )
        .on_action(
            cx.listener(|this, _: &actions::ExportFromQuery, window, cx| {
                this.on_query(window, cx, QueryTab::export_from_query)
            }),
        )
        .on_action(cx.listener(|this, _: &actions::RevertFile, window, cx| {
            this.on_query(window, cx, QueryTab::revert_file)
        }))
        .on_action(
            cx.listener(|this, _: &actions::LinkWithEditor, window, cx| {
                let on = !AppState::get(cx).settings.link_with_editor;
                AppState::update_settings(cx, |settings| settings.link_with_editor = on);
                if on {
                    this.link_active_tab(cx);
                }
                let text = if on {
                    "Link with editor: on. The schema tree follows the active tab."
                } else {
                    "Link with editor: off."
                };
                window.push_notification(text, cx);
            }),
        )
    }

    /// Open Table (Cmd+P) on the active tab's connection, or the one
    /// selected in the sidebar.
    fn quick_open(&mut self, _: &actions::QuickOpen, window: &mut Window, cx: &mut Context<Self>) {
        // Redis has no tables: its keys are in the tree (D-164).
        if let Some(id) = self.command_connection(cx)
            && !self.is_sql_connection(&id, cx)
        {
            window.push_notification(
                Notification::warning(
                    "Open table: a Redis connection has no tables. Its keys are in the tree: \
                     filter a database's keys from its menu.",
                ),
                cx,
            );
            return;
        }
        let Some(id) = self.command_connection(cx) else {
            window.push_notification(
                Notification::warning(
                    "Open table: open a tab on a connection, or select one in the sidebar.",
                ),
                cx,
            );
            return;
        };
        let Some(session) = self.connections.read(cx).meta_session(&id) else {
            let text = format!(
                "Open table: connect “{}” first.",
                self.connection_name(&id, cx)
            );
            window.push_notification(Notification::warning(SharedString::from(text)), cx);
            return;
        };
        crate::quick_open::open(cx.entity(), id, session, window, cx);
    }

    /// Runs a sidebar action on the connection selected in the sidebar.
    fn on_selected_connection(
        &mut self,
        action: SidebarAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.sidebar.read(cx).selected(cx) else {
            window.push_notification(
                Notification::warning("Select a connection in the sidebar first."),
                cx,
            );
            return;
        };
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.perform(&Subject::Connection(id), action, window, cx)
        });
    }

    /// Copies the selection of the grid on screen in `format`.
    fn copy_as(&mut self, format: crate::query::grid::CopyFormat, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_data_tab().cloned() {
            tab.update(cx, |tab, cx| tab.copy_selection(format, cx));
        } else if let Some(tab) = self.active_query_tab().cloned() {
            tab.update(cx, |tab, cx| tab.copy_selection(Some(format), cx));
        }
    }

    /// The grid on screen: the active table's rows, or the active result.
    fn active_grid(
        &self,
        cx: &App,
    ) -> Option<Entity<gpui_kit::component::table::TableState<crate::query::grid::Grid>>> {
        self.active_data_tab()
            .and_then(|tab| tab.read(cx).grid())
            .or_else(|| {
                self.active_query_tab()
                    .and_then(|tab| tab.read(cx).active_grid())
            })
    }

    /// Moves the selection of the grid on screen to another row.
    fn move_row(&mut self, to: RowMove, cx: &mut Context<Self>) {
        if let Some(grid) = self.active_grid(cx) {
            Grid::move_row(&grid, to, cx);
        }
    }

    /// Runs an entry of the grid menus on the selection of the grid on
    /// screen.
    fn on_grid(&mut self, action: GridAction, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(grid) = self.active_grid(cx) {
            Grid::perform(&grid, action, window, cx);
        }
    }

    /// Opens the rows (or the structure) of the table named at the active
    /// editor's cursor.
    fn open_at_cursor(&mut self, structure: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_query_tab().cloned() else {
            return;
        };
        let (found, target) = {
            let tab = tab.read(cx);
            (tab.relation_at_cursor(cx), tab.target().cloned())
        };
        let (Some((table, kind)), Some(target)) = (found, target) else {
            window.push_notification(
                Notification::warning(
                    "No table or view of this tab's connection is named at the cursor.",
                ),
                cx,
            );
            return;
        };
        let target = Target {
            schema: None,
            ..target
        };
        if structure {
            self.open_structure(target, table, kind, window, cx);
        } else {
            self.open_data(target, table, kind, Filter::default(), window, cx);
        }
    }
}

/// Where a tab runs on a connection: its own database and schema.
/// Opens the wizard of `mode` on `target`; a restore or a script that
/// succeeded refreshes its database in `navigator`.
fn open_wizard_with(
    connections: Entity<Connections>,
    navigator: Entity<Navigator>,
    target: Target,
    mode: backup_dialog::Mode,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<BackupDialog>> {
    backup_dialog::open(
        connections,
        target,
        mode,
        window,
        cx,
        move |connection, database, _, cx| {
            navigator.update(cx, |navigator, cx| {
                navigator.refresh_database(connection, database, cx)
            })
        },
    )
}

/// The system's light or dark appearance changed: the theme follows it in
/// "Follow system" only; a Light or Dark choice stays.
pub(crate) fn system_appearance_changed(window: &mut Window, cx: &mut App) {
    if AppState::get(cx).appearance() == Appearance::System {
        theme::apply(Appearance::System, Some(window), cx);
    }
}

/// Quit asks first what it would end (C15). The workspace answers it when it
/// is on the keyboard's path; this, when it is not (a dialog or the palette
/// has the keyboard, the menu bar with nothing focused): it hands Quit to the
/// workspace of `window`, once the dispatch is over (the window is in use
/// during one), and quits at once only when that window is gone.
pub fn handle_quit(window: AnyWindowHandle, workspace: WeakEntity<Workspace>, cx: &mut App) {
    cx.on_action(move |_: &Quit, cx: &mut App| {
        let workspace = workspace.clone();
        cx.defer(move |cx| {
            let asked = window.update(cx, |_, window, cx| {
                workspace.update(cx, |this, cx| this.quit(window, cx))
            });
            if !matches!(asked, Ok(Ok(()))) {
                cx.quit();
            }
        });
    });
}

/// Reads the tasks again in the Tasks view of `workspace`, if it is open.
fn reload_tasks(workspace: &WeakEntity<Workspace>, cx: &mut App) {
    let _ = workspace.update(cx, |workspace, cx| workspace.reload_tasks(cx));
}

/// What opens on a connection once it is connected (K28, K38).
type WhenConnected = Box<dyn FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

fn connection_target(id: &str) -> Target {
    Target {
        connection: id.to_string(),
        database: None,
        schema: None,
    }
}

/// A strip of tabs to settle on a tab's start once it stops moving (K55).
#[derive(Debug, Default, Clone, Copy)]
struct StripSettle {
    /// Scrolled to a tab (a reveal, a click), not settled yet. A scroll by
    /// hand is left where the user puts it.
    pending: bool,
    /// Its scroll at the last frame.
    last: Option<gpui_kit::Point<Pixels>>,
}

/// The strip of `group` (across: one row; else rows or a list, down), its
/// tab at `active` of `count`, once it stops moving after a reveal or a
/// click: the active tab whole, the strip starting on a tab's start
/// (`tabs::settled_offset`). Read after the strip's layout of the frame.
fn settle(
    scroll: &ScrollHandle,
    settles: &RefCell<std::collections::HashMap<panes::GroupId, StripSettle>>,
    group: panes::GroupId,
    (active, count): (usize, usize),
    across: bool,
    workspace: EntityId,
    window: &mut Window,
) {
    let offset = scroll.offset();
    let mut settles = settles.borrow_mut();
    let state = settles.entry(group).or_default();
    let moved = state.last != Some(offset);
    state.last = Some(offset);
    if !state.pending {
        return;
    }
    if moved {
        // A scroll or the kit's animation under way: again on the next frame.
        window.on_next_frame(move |_, cx| cx.notify(workspace));
        return;
    }
    state.pending = false;
    let along = |bounds: gpui_kit::Bounds<Pixels>| match across {
        true => (bounds.left(), bounds.right()),
        false => (bounds.top(), bounds.bottom()),
    };
    let tabs: Vec<(Pixels, Pixels)> = (0..count)
        .map_while(|index| scroll.bounds_for_item(index))
        .map(along)
        .collect();
    if tabs.len() < count {
        return;
    }
    let (viewport, max) = (scroll.bounds(), scroll.max_offset());
    let (view, at, max) = match across {
        true => ((viewport.left(), viewport.right()), offset.x, max.x),
        false => ((viewport.top(), viewport.bottom()), offset.y, max.y),
    };
    let settled = tabs::settled_offset(&tabs, view, at, max, active);
    let to = match across {
        true => settled.map(|x| gpui_kit::point(x, offset.y)),
        // The rows and the list scroll down only: a scroll across left by
        // one row is undone.
        false => (settled.is_some() || offset.x != px(0.))
            .then(|| gpui_kit::point(px(0.), settled.unwrap_or(at))),
    };
    if let Some(to) = to {
        scroll.set_offset(to);
        state.last = Some(to);
        window.on_next_frame(move |_, cx| cx.notify(workspace));
    }
}

/// The room left after the last tab of one row: as wide as its widest
/// tab, so that the strip can scroll any tab before the active one out of
/// view (K55); 24 px at least, as before.
fn strip_room(scroll: &ScrollHandle, count: usize) -> Pixels {
    (0..count)
        .filter_map(|index| scroll.bounds_for_item(index))
        .map(|tab| tab.size.width)
        .fold(px(24.), Pixels::max)
}

/// `text` as the palette compares it: lower case, accents aside, words
/// separated by one space.
fn palette_folded(text: &str) -> String {
    // ponytail: the accented Latin letters only; another script is kept as
    // typed, and a decomposed accent (a letter then U+0301) is not folded.
    let mut folded = String::with_capacity(text.len());
    for c in text.to_lowercase().chars() {
        let plain = match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => "a",
            'æ' => "ae",
            'ç' => "c",
            'è' | 'é' | 'ê' | 'ë' | 'ē' => "e",
            'ì' | 'í' | 'î' | 'ï' => "i",
            'ñ' => "n",
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => "o",
            'œ' => "oe",
            'ß' => "ss",
            'ù' | 'ú' | 'û' | 'ü' => "u",
            'ý' | 'ÿ' => "y",
            _ => {
                folded.push(c);
                continue;
            }
        };
        folded.push_str(plain);
    }
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How well `command` matches the words typed (`query`, folded), the
/// lowest best: its title itself, a title that starts with what is typed,
/// the words in the order typed in its title (or what is typed in a
/// keyword), then every word somewhere in its title, section or keywords
/// (K55); among those last, more words in the title, then a shorter title.
fn palette_rank(command: &actions::Command, query: &str) -> Option<(u8, usize, usize)> {
    let title = palette_folded(command.label.trim_end_matches('…'));
    let keywords: Vec<String> = command.keywords.iter().map(|k| palette_folded(k)).collect();
    if title == query {
        return Some((0, 0, 0));
    }
    if title.starts_with(query) {
        return Some((1, 0, 0));
    }
    let words: Vec<&str> = query.split(' ').collect();
    let mut rest = title.as_str();
    let in_order = words.iter().all(|word| match rest.find(word) {
        Some(at) => {
            rest = &rest[at + word.len()..];
            true
        }
        None => false,
    });
    if in_order || keywords.iter().any(|keyword| keyword.contains(query)) {
        return Some((2, 0, 0));
    }
    let group = palette_folded(command.group);
    let found = |word: &&str| {
        title.contains(word) || group.contains(word) || keywords.iter().any(|k| k.contains(word))
    };
    let missing = words.iter().filter(|word| !title.contains(**word)).count();
    words.iter().all(found).then_some((3, missing, title.len()))
}

/// The commands shown in the palette for `query`: grouped, in display
/// order, when nothing is typed; otherwise one list of the matches, best
/// first (`palette_rank`), in display order within a rank.
#[cfg(test)]
pub(crate) fn palette_groups(
    query: &str,
    recent: &[String],
) -> Vec<(&'static str, Vec<&'static actions::Command>)> {
    palette_groups_for(query, recent, false)
}

/// Whether the palette leaves `command` out while the commands act on a
/// Redis connection (D-164): what reads or runs SQL on it (the editor,
/// table search, the server tools, the tree's SQL entries, the AI's table
/// entries). The tree's Refresh and Copy name stay: they work on keys.
/// The target of a Redis connection's own database (its settings' number,
/// else 0): what its console and its Keys tab open on.
fn redis_target(connections: &Entity<Connections>, id: &str, cx: &App) -> Target {
    let database = (connections.read(cx).get(id))
        .and_then(|saved| saved.config.database.as_deref()?.parse::<u32>().ok())
        .unwrap_or(0);
    Target {
        connection: id.to_string(),
        database: Some(database.to_string()),
        schema: None,
    }
}

pub(crate) fn hidden_for_redis(command: &actions::Command) -> bool {
    match command.group {
        "Navigator" => !matches!(
            command.id,
            "refresh_object" | "copy_object_name" | "collapse_schema_tree"
        ),
        // A Redis server's administration is its own (D-175).
        "Server" => !matches!(command.id, "show_tasks" | "open_admin"),
        _ => matches!(
            command.id,
            "quick_open"
                | "copy_connection_mcp_config"
                | "new_query_tab"
                | "open_sql_file_on_connection"
                | "connection_scripts"
                | "ai_ask_about_table"
                | "ai_explain_table"
                | "ai_write_query_on_table"
                | "ai_generate_test_data"
                | "ai_explain_columns"
        ),
    }
}

/// [`palette_groups`], without what a Redis connection has none of when
/// `redis`: the commands act on one.
pub(crate) fn palette_groups_for(
    query: &str,
    recent: &[String],
    redis: bool,
) -> Vec<(&'static str, Vec<&'static actions::Command>)> {
    // A console is a Redis connection's only (D-171).
    let shown = |command: &&'static actions::Command| match redis {
        true => !hidden_for_redis(command),
        false => !matches!(
            command.id,
            "new_redis_console" | "browse_redis_keys" | "search_redis_keys"
        ),
    };
    let mut groups: Vec<(&'static str, Vec<&'static actions::Command>)> = Vec::new();
    // With nothing typed, the commands run last from the palette come first
    // (K45); an id no command has any more is dropped. Typing ranks every
    // command as before, with no boost for a recent one.
    let recent: Vec<&'static actions::Command> = recent
        .iter()
        .filter_map(|id| actions::COMMANDS.iter().find(|command| command.id == id))
        .filter(shown)
        .collect();
    let query = palette_folded(query);
    if query.is_empty() && !recent.is_empty() {
        groups.push(("Recently used", recent));
    }
    for command in actions::COMMANDS.iter().filter(shown) {
        match groups.iter_mut().find(|(group, _)| *group == command.group) {
            Some((_, commands)) => commands.push(command),
            None => groups.push((command.group, vec![command])),
        }
    }
    if query.is_empty() {
        return groups;
    }
    let mut ranked: Vec<((u8, usize, usize), &'static actions::Command)> = groups
        .into_iter()
        .flat_map(|(_, commands)| commands)
        .filter_map(|command| Some((palette_rank(command, &query)?, command)))
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    let matches = ranked.into_iter().map(|(_, command)| command).collect();
    vec![("Matches", matches)]
}

/// The command at a palette position, for `query`.
fn palette_command(
    query: &str,
    recent: &[String],
    redis: bool,
    section: usize,
    row: usize,
) -> Option<&'static actions::Command> {
    palette_groups_for(query, recent, redis)
        .get(section)?
        .1
        .get(row)
        .copied()
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The group the keyboard is in is the focused one (K19): the commands
        // act where the user types, whatever moved the keyboard there.
        let typing_in = self
            .panes
            .groups()
            .into_iter()
            .find(|group| {
                group
                    .active_tab()
                    .and_then(|id| self.index_of(id))
                    .is_some_and(|index| {
                        self.tabs[index]
                            .focus_handle(cx)
                            .contains_focused(window, cx)
                    })
            })
            .map(|group| group.id);
        if let Some(group) = typing_in {
            self.panes.focus(group);
        }
        if self.drop_zone.is_some() && !cx.has_active_drag() {
            self.drop_zone = None;
        }
        // Every group's tab is on screen: a deferred one reads what it shows.
        let shown: Vec<EntityId> = self
            .panes
            .groups()
            .into_iter()
            .filter_map(|group| group.active_tab())
            .collect();
        for id in &shown {
            if let Some(index) = self.index_of(*id) {
                self.tabs[index].reveal(window, cx);
            }
        }
        self.keep_focus(window, cx);
        self.watch_transactions(cx);
        // The focused group's active tab is scrolled into view whenever it or
        // the tabs change (a tab opened, restored, closed or activated by
        // key); a scroll of the strip by hand is left alone until then.
        let focused = self.panes.focused();
        let revealed = (
            focused,
            self.active_index(),
            self.tabs.len(),
            AppState::get(cx).settings.tab_layout,
            self.active_open().map(|tab| tab.label(cx)),
            self.tx_badge(self.active_index(), cx).is_some(),
        );
        if !self.tabs.is_empty() && self.revealed_tab.as_ref() != Some(&revealed) {
            let scroll = self.strip_scroll(focused);
            scroll.scroll_to_item(self.panes.group(focused).map_or(0, |group| group.active));
            self.settle_strip(focused);
            // Before the strip's first layout there is no width to scroll
            // in: again on the next frame.
            if scroll.bounds().size.width > px(0.) {
                self.revealed_tab = Some(revealed);
            } else {
                window.request_animation_frame();
            }
        }
        *self.tab_target.borrow_mut() = self
            .active_query_tab()
            .and_then(|tab| tab.read(cx).target().cloned());
        // The tabs no longer shown stop refreshing on their own.
        if *self.shown_tab.borrow() != shown {
            for tab in &self.tabs {
                if !shown.contains(&tab.entity_id()) {
                    tab.hide(cx);
                }
            }
        }
        *self.shown_tab.borrow_mut() = shown;
        let sidebar_visible = AppState::get(cx).settings.sidebar_visible;
        let background = cx.theme().background;
        let foreground = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;

        // The AI assistant's panel at the right of the tabs (K51).
        let tabs = self.render_tabs(cx).into_any_element();
        let main = resizable_panel().child(crate::ai_view::beside(
            tabs,
            self.active_query_tab(),
            window,
            cx,
        ));
        let body = if sidebar_visible {
            h_resizable("workspace")
                .child(
                    resizable_panel()
                        .size(px(260.))
                        .size_range(px(200.)..px(480.))
                        .child(self.sidebar.clone()),
                )
                .child(main)
        } else {
            h_resizable("workspace").child(main)
        };

        v_flex()
            .id("workspace")
            .key_context("Workspace")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::new_query_tab))
            .on_action(cx.listener(Self::new_console))
            .on_action(cx.listener(Self::browse_keys))
            .on_action(cx.listener(Self::search_keys))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(|this, _: &CloseOtherTabs, window, cx| {
                this.perform(None, TabAction::CloseOthers, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CloseTabsToTheRight, window, cx| {
                this.perform(None, TabAction::CloseToRight, window, cx)
            }))
            .on_action(cx.listener(|this, _: &Quit, window, cx| this.quit(window, cx)))
            .on_action(cx.listener(|this, _: &CloseAllTabs, window, cx| {
                this.perform(None, TabAction::CloseAll, window, cx)
            }))
            // K19: the groups of tabs.
            .on_action(cx.listener(|this, _: &actions::SplitRight, window, cx| {
                this.perform(None, TabAction::SplitRight, window, cx)
            }))
            .on_action(cx.listener(|this, _: &actions::SplitDown, window, cx| {
                this.perform(None, TabAction::SplitDown, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &actions::MoveTabToNextGroup, window, cx| {
                    this.perform(None, TabAction::MoveToNextGroup, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::MoveTabToPreviousGroup, window, cx| {
                    this.perform(None, TabAction::MoveToPreviousGroup, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::FocusNextGroup, window, cx| {
                    this.focus_group(true, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &actions::FocusPreviousGroup, window, cx| {
                    this.focus_group(false, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &RenameTab, window, cx| {
                this.perform(None, TabAction::Rename, window, cx)
            }))
            .on_action(cx.listener(|this, _: &DuplicateTab, window, cx| {
                this.perform(None, TabAction::Duplicate, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ReopenClosedTab, window, cx| {
                this.perform(None, TabAction::ReopenClosed, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyTabFilePath, window, cx| {
                this.perform(None, TabAction::CopyPath, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RevealTabFile, window, cx| {
                this.perform(None, TabAction::Reveal, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CommitTransaction, window, cx| {
                this.perform(None, TabAction::Commit, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RollbackTransaction, window, cx| {
                this.perform(None, TabAction::Rollback, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleCommitMode, window, cx| {
                let manual = this
                    .active_query_tab()
                    .is_some_and(|tab| tab.read(cx).manual_commit());
                this.perform(None, TabAction::ManualCommit(!manual), window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &DisconnectTabConnection, window, cx| {
                    this.perform(None, TabAction::Disconnect, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ReconnectTabConnection, window, cx| {
                this.perform(None, TabAction::Reconnect, window, cx)
            }))
            .on_action(cx.listener(Self::disconnect_all))
            .on_action(cx.listener(Self::disconnect_others))
            .on_action(cx.listener(Self::toggle_read_only))
            .on_action(cx.listener(|this, _: &EditTabConnection, window, cx| {
                this.perform(None, TabAction::EditConnection, window, cx)
            }))
            .on_action(cx.listener(Self::open_admin_command))
            .on_action(cx.listener(Self::view_diagram_command))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::use_system_theme))
            .on_action(cx.listener(Self::use_light_theme))
            .on_action(cx.listener(Self::use_dark_theme))
            .on_action(cx.listener(Self::toggle_theme_command))
            .on_action(cx.listener(Self::open_keyboard_shortcuts))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::about))
            .on_action(cx.listener(Self::check_for_updates))
            .on_action(cx.listener(Self::open_command_palette))
            .on_action(cx.listener(Self::new_connection))
            .on_action(cx.listener(Self::open_sql_file))
            .on_action(cx.listener(Self::save_file))
            .on_action(cx.listener(Self::save_file_as))
            .on_action(cx.listener(Self::show_history))
            .on_action(cx.listener(Self::show_saved_queries))
            .on_action(cx.listener(Self::save_query))
            .on_action(cx.listener(Self::run_statement))
            .on_action(cx.listener(|this, _: &RunStatementInNewTab, window, cx| {
                this.on_query(window, cx, QueryTab::run_in_new_tab)
            }))
            .on_action(cx.listener(|this, _: &RunFromCursor, window, cx| {
                this.on_query(window, cx, |tab, window, cx| {
                    tab.run(Scope::FromCursor, window, cx)
                })
            }))
            .on_action(cx.listener(|this, _: &NextStatement, window, cx| {
                this.on_query(window, cx, |tab, window, cx| {
                    tab.go_to_statement(true, window, cx)
                })
            }))
            .on_action(cx.listener(|this, _: &PreviousStatement, window, cx| {
                this.on_query(window, cx, |tab, window, cx| {
                    tab.go_to_statement(false, window, cx)
                })
            }))
            .on_action(cx.listener(|this, _: &CountStatementRows, window, cx| {
                this.on_query(window, cx, QueryTab::count_rows)
            }))
            .on_action(cx.listener(|this, _: &TogglePinnedResult, window, cx| {
                this.on_query(window, cx, |tab, window, cx| {
                    tab.perform_on_active_result(TabAction::Pin, window, cx)
                })
            }))
            .on_action(cx.listener(|this, _: &CloseResultTab, window, cx| {
                this.on_query(window, cx, |tab, window, cx| {
                    tab.perform_on_active_result(TabAction::Close, window, cx)
                })
            }))
            .on_action(cx.listener(|this, _: &ToggleResultsPanel, window, cx| {
                this.on_query(window, cx, QueryTab::toggle_results)
            }))
            .on_action(cx.listener(|this, _: &MaximizeResultsPanel, window, cx| {
                this.on_query(window, cx, QueryTab::maximize_results)
            }))
            .on_action(cx.listener(|this, _: &SwitchResultsFocus, window, cx| {
                this.on_query(window, cx, QueryTab::switch_focus)
            }))
            .on_action(cx.listener(|this, _: &CloseTabsToTheLeft, window, cx| {
                // In the focused group (K19).
                let active = this.active_index();
                let position = this.place_of(active).map_or(0, |(_, position, _)| position);
                let left = this
                    .tabs_of_group_at(active)
                    .into_iter()
                    .take(position)
                    .collect();
                this.close_tabs(left, window, cx)
            }))
            .on_action(cx.listener(Self::run_all))
            .on_action(cx.listener(Self::run_script_on_connections))
            .on_action(cx.listener(Self::show_multi_run))
            .on_action(cx.listener(Self::cancel_query))
            .on_action(cx.listener(Self::toggle_comment))
            .on_action(cx.listener(Self::format_sql))
            .on_action(cx.listener(Self::find_in_editor))
            .on_action(cx.listener(Self::refresh_data))
            .on_action(cx.listener(Self::export_data))
            .on_action(cx.listener(Self::import_csv))
            .on_action(cx.listener(|this, _: &BackupDatabase, window, cx| {
                this.backup_restore_command(false, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RestoreDatabase, window, cx| {
                this.backup_restore_command(true, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &crate::actions::GlobalBackup, window, cx| {
                    this.tool_command(ToolEntry::GlobalBackup, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::ExecuteScript, window, cx| {
                    this.tool_command(ToolEntry::ExecuteScript, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CopyTables, window, cx| {
                    this.tool_command(ToolEntry::CopyTables, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::ExportSchema, window, cx| {
                    this.export_schema_command(window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CompareSchemas, window, cx| {
                    // The active tab's place is the source to start from.
                    let source = this.active_open().and_then(|tab| tab.target(cx));
                    this.compare_schemas(source, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CompareData, window, cx| {
                    this.compare_data(None, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::GenerateTestData, window, cx| {
                    this.generate_test_data(None, window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &crate::actions::ForeignDataWrappers, window, cx| {
                    this.tool_command(ToolEntry::ForeignDataWrappers, window, cx)
                },
            ))
            .on_action(
                cx.listener(|this, _: &crate::actions::CreateTask, window, cx| {
                    this.tool_command(ToolEntry::NewTask, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::ShowTasks, window, cx| {
                    this.open_tasks(window, cx);
                }),
            )
            .on_action(cx.listener(Self::add_row))
            .on_action(cx.listener(Self::duplicate_rows))
            .on_action(cx.listener(Self::delete_rows))
            .on_action(cx.listener(Self::set_null))
            .on_action(cx.listener(Self::set_default))
            .on_action(cx.listener(Self::apply_changes))
            .on_action(cx.listener(Self::discard_changes))
            .on_action(cx.listener(Self::copy_from_row_above))
            .on_action(cx.listener(Self::copy_from_row_below))
            .on_action(cx.listener(Self::revert_cells))
            .on_action(cx.listener(Self::undo_change))
            .on_action(cx.listener(Self::copy_with_column_names))
            .on_action(cx.listener(Self::replace_in_editor))
            .on_action(cx.listener(Self::explain_statement))
            .on_action(cx.listener(Self::explain_analyze))
            .on_action(cx.listener(Self::import_connections))
            .on_action(cx.listener(Self::import_from_dbeaver))
            .on_action(cx.listener(Self::export_connections))
            .on_action(cx.listener(Self::new_connection_folder))
            .on_action(cx.listener(Self::refresh_connections))
            .on_action(cx.listener(Self::collapse_connection_folders))
            .on_action(cx.listener(Self::refresh_schema_tree))
            .on_action(cx.listener(Self::collapse_schema_tree))
            .on_action(cx.listener(|this, _: &EditObject, window, cx| {
                let navigator = this.sidebar.read(cx).navigator().clone();
                // F4 on a connection edits it; on a folder, opens Edit folder….
                let edit = match navigator.read(cx).selected_subject(cx) {
                    Some(subject @ Subject::Connection(_)) => Some((subject, SidebarAction::Edit)),
                    Some(subject) => Some((subject, SidebarAction::EditFolder)),
                    None => None,
                };
                match edit {
                    Some((subject, action)) => this.sidebar.update(cx, |sidebar, cx| {
                        sidebar.perform(&subject, action, window, cx)
                    }),
                    None => {
                        navigator.update(cx, |navigator, cx| navigator.edit_selected(window, cx))
                    }
                }
            }))
            .on_action(
                cx.listener(|this, _: &crate::actions::MaintenanceTools, window, cx| {
                    let navigator = this.sidebar.read(cx).navigator().clone();
                    navigator.update(cx, |navigator, cx| navigator.tools_on_selected(window, cx));
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::ShowTransactionLog, window, cx| {
                    this.perform(None, TabAction::TransactionLog, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::HideObjectInTree, window, cx| {
                    this.filter_in_tree(FilterAction::Hide, window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &crate::actions::ShowOnlyObjectInTree, window, cx| {
                    this.filter_in_tree(FilterAction::ShowOnly, window, cx)
                },
            ))
            .on_action(cx.listener(
                |this, _: &crate::actions::ConfigureObjectFilter, window, cx| {
                    this.filter_in_tree(FilterAction::Configure, window, cx)
                },
            ))
            .on_action(
                cx.listener(|this, _: &crate::actions::ToggleObjectFilter, window, cx| {
                    this.filter_in_tree(FilterAction::Toggle, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::ClearObjectFilter, window, cx| {
                    this.filter_in_tree(FilterAction::Clear, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::OpenObjectData, window, cx| {
                    this.on_tree(TreeAction::OpenData, window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &crate::actions::OpenObjectStructure, window, cx| {
                    this.on_tree(TreeAction::OpenStructure, window, cx)
                },
            ))
            .on_action(
                cx.listener(|this, _: &crate::actions::ShowObjectDdl, window, cx| {
                    this.on_tree(TreeAction::ShowDdl, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::EditObjectSource, window, cx| {
                    this.on_tree(TreeAction::EditSource, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::GenerateSelect, window, cx| {
                    this.on_tree(TreeAction::Generate(Template::Select), window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::GenerateInsert, window, cx| {
                    this.on_tree(TreeAction::Generate(Template::Insert), window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::GenerateUpdate, window, cx| {
                    this.on_tree(TreeAction::Generate(Template::Update), window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::GenerateDelete, window, cx| {
                    this.on_tree(TreeAction::Generate(Template::Delete), window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::DropObjectCascade, window, cx| {
                    this.on_tree(TreeAction::DropCascade, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CreateTable, window, cx| {
                    this.on_tree(TreeAction::CreateTable, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CreateView, window, cx| {
                    this.on_tree(TreeAction::CreateView, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CreateSchema, window, cx| {
                    this.on_tree(TreeAction::CreateSchema, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CreateDatabase, window, cx| {
                    this.on_tree(TreeAction::CreateDatabase, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CreateFunction, window, cx| {
                    this.on_tree(TreeAction::CreateFunction, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CreateProcedure, window, cx| {
                    this.on_tree(TreeAction::CreateProcedure, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CreateSequence, window, cx| {
                    this.on_tree(TreeAction::CreateSequence, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CreateTrigger, window, cx| {
                    this.on_tree(TreeAction::CreateTrigger, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CreateEvent, window, cx| {
                    this.on_tree(TreeAction::CreateEvent, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CreateEnum, window, cx| {
                    this.on_tree(TreeAction::CreateEnum, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::AddEnumValue, window, cx| {
                    this.on_tree(TreeAction::AddEnumValue, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::RenameEnumValue, window, cx| {
                    this.on_tree(TreeAction::RenameEnumValue, window, cx)
                }),
            )
            .on_action(cx.listener(Self::manage_extensions_command))
            .on_action(
                cx.listener(|this, _: &crate::actions::ExportObject, window, cx| {
                    this.on_tree(TreeAction::Export, window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &crate::actions::ImportCsvIntoObject, window, cx| {
                    this.on_tree(TreeAction::ImportCsv, window, cx)
                },
            ))
            .on_action(
                cx.listener(|this, _: &crate::actions::RenameColumn, window, cx| {
                    this.on_tree(TreeAction::RenameColumn, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::DropColumn, window, cx| {
                    this.on_tree(TreeAction::DropColumn, window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &crate::actions::RevealReferencedTable, window, cx| {
                    this.on_tree(TreeAction::RevealTable, window, cx)
                },
            ))
            .on_action(cx.listener(
                |this, _: &crate::actions::CloseOtherResultTabs, window, cx| {
                    this.on_query(window, cx, |tab, window, cx| {
                        tab.perform_on_active_result(TabAction::CloseOthers, window, cx)
                    })
                },
            ))
            .on_action(cx.listener(
                |this, _: &crate::actions::CloseResultTabsToTheLeft, window, cx| {
                    this.on_query(window, cx, |tab, window, cx| {
                        tab.perform_on_active_result(TabAction::CloseToLeft, window, cx)
                    })
                },
            ))
            .on_action(cx.listener(
                |this, _: &crate::actions::CloseResultTabsToTheRight, window, cx| {
                    this.on_query(window, cx, |tab, window, cx| {
                        tab.perform_on_active_result(TabAction::CloseToRight, window, cx)
                    })
                },
            ))
            .on_action(
                cx.listener(|this, _: &crate::actions::CloseAllResultTabs, window, cx| {
                    this.on_query(window, cx, |tab, window, cx| {
                        tab.perform_on_active_result(TabAction::CloseAll, window, cx)
                    })
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::UnpinAllResultTabs, window, cx| {
                    this.on_query(window, cx, |tab, window, cx| {
                        tab.perform_on_active_result(TabAction::UnpinAll, window, cx)
                    })
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::RenameResultTab, window, cx| {
                    this.on_query(window, cx, |tab, window, cx| {
                        tab.perform_on_active_result(TabAction::Rename, window, cx)
                    })
                }),
            )
            .on_action(cx.listener(
                |this, _: &crate::actions::CopyResultStatement, window, cx| {
                    this.on_query(window, cx, |tab, window, cx| {
                        tab.perform_on_active_result(TabAction::CopyStatement, window, cx)
                    })
                },
            ))
            .on_action(
                cx.listener(|this, _: &crate::actions::ApplySource, window, cx| {
                    this.on_query(window, cx, QueryTab::apply_source)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::ShowMessages, window, cx| {
                    this.perform(None, TabAction::ShowMessages, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::PasteConnection, window, cx| {
                    this.on_subject_of_list(SidebarAction::Paste, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CopyConnectionUrl, window, cx| {
                    this.on_subject(SidebarAction::CopyUrl, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::CopyConnectionHost, window, cx| {
                    this.on_subject(SidebarAction::CopyHost, window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &crate::actions::CopyConnectionMcpConfig, window, cx| {
                    this.on_subject(SidebarAction::CopyMcpConfig, window, cx)
                },
            ))
            .on_action(
                cx.listener(|this, _: &crate::actions::CopyColumnName, window, cx| {
                    this.on_grid(GridAction::CopyColumnName, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::RevertSelectedRows, window, cx| {
                    this.on_grid(GridAction::RevertRow, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::ShowAllColumns, window, cx| {
                    this.on_grid(GridAction::ShowAll(0), window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::FitAllColumnWidths, window, cx| {
                    this.on_grid(GridAction::FitAllWidths, window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &crate::actions::GenerateSelectByKey, window, cx| {
                    this.on_grid(GridAction::Generate(RowSql::SelectByKey), window, cx)
                },
            ))
            .on_action(
                cx.listener(|this, _: &crate::actions::GenerateSelectIn, window, cx| {
                    this.on_grid(GridAction::Generate(RowSql::SelectIn), window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::GenerateRowInsert, window, cx| {
                    this.on_grid(GridAction::Generate(RowSql::Insert), window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::GenerateRowUpdate, window, cx| {
                    this.on_grid(GridAction::Generate(RowSql::Update), window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::GenerateRowDelete, window, cx| {
                    this.on_grid(GridAction::Generate(RowSql::Delete), window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &crate::actions::NewConnectionInFolder, window, cx| {
                    this.on_subject(SidebarAction::NewConnectionHere, window, cx)
                },
            ))
            .on_action(
                cx.listener(|this, _: &crate::actions::NewSubfolder, window, cx| {
                    this.on_subject(SidebarAction::NewSubfolder, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::DisconnectFolder, window, cx| {
                    this.on_subject(SidebarAction::Disconnect, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &RenameObject, window, cx| {
                this.on_tree(TreeAction::Rename, window, cx)
            }))
            .on_action(cx.listener(|this, _: &DropObject, window, cx| {
                this.on_tree(TreeAction::Drop, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RefreshObject, window, cx| {
                this.on_tree(TreeAction::Refresh, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyObjectName, window, cx| {
                this.on_tree(TreeAction::CopyName, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyQualifiedName, window, cx| {
                this.on_tree(TreeAction::CopyQualifiedName, window, cx)
            }))
            .on_action(cx.listener(|this, _: &NewQueryOnObject, window, cx| {
                this.on_tree(TreeAction::NewQueryHere, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SetDefaultSchema, window, cx| {
                this.on_tree(TreeAction::SetDefault, window, cx)
            }))
            .on_action(cx.listener(
                |this, _: &crate::actions::ReadObjectInConsole, window, cx| {
                    this.on_tree(TreeAction::ReadInConsole, window, cx)
                },
            ))
            .on_action(cx.listener(
                |this, _: &crate::actions::GenerateRoutineCall, window, cx| {
                    this.on_tree(TreeAction::GenerateCall, window, cx)
                },
            ))
            .on_action(
                cx.listener(|this, _: &crate::actions::ExecuteRoutine, window, cx| {
                    this.on_tree(TreeAction::ExecuteRoutine, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::AddColumnToObject, window, cx| {
                    this.on_tree(TreeAction::AddColumn, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::BackupObject, window, cx| {
                    this.on_tree(TreeAction::Backup, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::OpenLockManager, window, cx| {
                    if let Some(tab) = this.open_admin_here(window, cx) {
                        tab.update(cx, |tab, cx| {
                            tab.select(crate::admin::tab::LOCKS, window, cx)
                        });
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &EditConnection, window, cx| {
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.edit_selected(window, cx))
            }))
            .on_action(cx.listener(|this, _: &OpenConnection, _, cx| {
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.open_selected(cx))
            }))
            .map(|root| self.more_actions(root, cx))
            .map(|root| self.toolbar_actions(root, cx))
            .size_full()
            .bg(background)
            .text_color(foreground)
            .child(
                TitleBar::new().child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(muted)
                        .child("Kerno"),
                ),
            )
            .when(AppState::get(cx).settings.toolbar_visible, |this| {
                this.child(self.render_toolbar(window, cx))
            })
            .child(div().flex_1().min_h_0().child(body))
            .child(self.render_status_bar(cx))
    }
}

/// The title of a query tab opened by an AI question about `table` (K53): told apart from the
/// table's own data or structure tab ("customers"), short.
fn ask_title(table: Option<&str>) -> String {
    match table {
        Some(table) => format!("Ask · {table}"),
        None => "Ask".to_string(),
    }
}
