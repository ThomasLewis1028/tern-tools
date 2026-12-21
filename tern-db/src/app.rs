//! The tern-db window: every configured connection in a sidebar, consoles bound to them, a SQL editor and its
//! results, a history view, drawn through the Tern Surface Protocol.
//!
//! This file holds the state and what changes it (worker events, messages, keys, the run loop); the page
//! itself is built in [`view`]. The database work lives in [`crate::worker`], [`crate::meta`] and
//! [`crate::export`], each on its own connection and thread. One [`link::Link`] holds everything of one connection
//! (DEC-027); the one of the active console is `App::link`.

mod card;
mod choose;
mod consoles;
mod link;
use consoles::Consoles;
use link::Link;
mod rows;
mod sidebar_ui;
mod view;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use tern_sdk::ui::{self, Column, Node, TableRow, TextAlign};
use tern_sdk::wire::feature;
use tern_sdk::{Font, Input, Key, Options, Surface, SurfaceOptions, Waker, spans};

use crate::catalog::{Catalog, DatabaseName, Scope};
use crate::completion::{self, Candidate};
use crate::config::{self, Connection};
use crate::connui;
use crate::driver::{Canceller, ColumnKind, DbError, ErrorKind, Message, Progress, Remote, Shape};
use crate::edit::TableInfo;
use crate::export::{self, ExportEvent};
use crate::history::{self, History};
use crate::layout;
use crate::meta::{self, MetaCommand};
use crate::prefs;
use crate::registry::ConnId;
use crate::rowedit::{self, EditCommand};
use crate::secrets::Source;
use crate::sidebar::{self, Target};
use crate::sqlsplit;
use crate::tabs::Tabs;
use crate::textbuf::{Motion, TextBuf};
use crate::tunnel::Watch;
use crate::value::{Style, Value};
use crate::window;
use crate::worker::{self, Command, Event, TunnelState};
use crate::writeguard;

/// A field that can hold the keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
	/// The SQL editor.
	Editor,
	/// The export file path.
	ExportPath,
	/// The new name of a console being renamed.
	ConsoleName,
	/// Field `n` of the row card.
	Col(usize),
}

/// What the UI handlers report.
#[derive(Clone, Debug)]
pub enum Msg {
	/// Run the statement at the caret.
	Run,
	/// Run every statement in order, stopping at the first error.
	RunAll,
	/// Cancel the running statement.
	Cancel,
	/// Fetch the next page.
	More,
	/// A click asked for the keys.
	Focus(Field),
	/// Native editing in a field.
	Edit(Field, usize, usize, String, usize, usize),
	/// Undo in a field.
	Undo(Field),
	/// A click on the password prompt of a connection (its id): it takes the keys.
	PwFocus(String),
	/// Native editing in a connection's password prompt.
	PwEdit(String, usize, usize, String, usize, usize),
	/// Undo in a connection's password prompt.
	PwUndo(String),
	/// Submit the password of a connection.
	Connect(String),
	/// The "remember in keyring" switch of a connection's prompt.
	Remember(String, bool),
	/// Try again after a failed connection.
	Retry(String),
	/// Close the error card.
	Dismiss,
	/// Switch between Query and History.
	Screen(String),
	/// A click on a connection's row in the sidebar: select it, and open its section (a second click closes it).
	ConnToggle(String),
	/// The chevron of a connection's row: open or close its section.
	ConnFold(String),
	/// Close a connection (its id): worker, tunnel and threads stop; its consoles stay.
	ConnDisconnect(String),
	/// Close a connection and open it again.
	ConnReconnect(String),
	/// The sidebar's + button: the add-connection form.
	ConnAdd,
	/// The sidebar's manage button: the connections list.
	ConnManage,
	/// A message of the add and manage screens.
	Conn(connui::Msg),
	/// A message of the databases and schemas checklist.
	Chooser(choose::ChooserMsg),
	/// "Choose databases…" in a connection's menu (its id).
	ChooseDatabases(String),
	/// "Choose schemas…" in a database's menu (connection, database).
	ChooseSchemas(String, String),
	/// "Hide this database" (connection, database).
	HideDatabase(String, String),
	/// "Show this database": it is listed only because a console works in it (connection, database).
	ShowDatabase(String, String),
	/// "Hide this schema" (connection, database, schema).
	HideSchema(String, String, String),
	/// "Edit connection…" in a connection's menu (its id).
	ConnEdit(String),
	/// The divider between the sidebar and the work area moved: each pane's share.
	SideSplit(Vec<f64>),
	/// A click on a sidebar row of a connection (its id, then the list item).
	SideSelect(String, String),
	/// A double click on a sidebar row of a connection.
	SideActivate(String, String),
	/// Put the selected table's SELECT in the editor at the caret.
	SideInsert,
	/// Read a connection's catalog again.
	SideRefresh(String),
	/// Show or hide a connection's system schemas.
	SideSystem(String),
	/// A click on a completion.
	Complete(String),
	/// A click on a history row.
	HistSelect(String),
	/// A double click on a history row.
	HistActivate(String),
	/// Put the selected history statement in the editor.
	HistInsert,
	/// Run the selected history statement.
	HistRun,
	/// Open the export prompt.
	Export,
	/// Start the export.
	ExportGo,
	/// Close the export prompt or stop the running export.
	ExportCancel,
	/// Close the export result.
	ExportDismiss,
	/// A click on a grid row (`r12`).
	RowSelect(String),
	/// Enter or a double click on a grid row.
	RowActivate(String),
	/// A bool or select value picked in field `n` of the card.
	CardSet(usize, String),
	/// The NULL toggle of field `n`.
	CardNull(usize, bool),
	/// Save the row.
	CardSave,
	/// Put the row back as it was read.
	CardRevert,
	/// Close the card.
	CardClose,
	/// Open a card for a new row.
	CardNew,
	/// Ask to delete the row.
	CardDelete,
	/// Cancel the question on the strip.
	CardNo,
	/// Confirm the question on the strip.
	CardYes,
	/// Reload the row, keeping what was typed.
	CardReload,
	/// Take the database's row instead of what was typed.
	CardDiscard,
	/// Ask to allow writes for this session.
	CardUnlock,
	/// Allow writes for this session (the button of a refused statement's card).
	AllowWrites,
	/// A click on a result tab (`t12`).
	TabSelect(String),
	/// Pin or unpin the active result tab.
	TabPin,
	/// Close the active result tab.
	TabClose,
	/// The divider between the editor and the results moved: each pane's share.
	Split(Vec<f64>),
	/// Switch the SQL editor between the terminal's mouse editing and the program's own selection.
	NativeMouse,
	/// A press in the SQL editor (its click action).
	Pointer,
	/// Run the statements the write strip asked about.
	WriteYes,
	/// Do not run them.
	WriteNo,
	/// A click on a console tab (`h7_3`).
	ConsoleSelect(String),
	/// A new console.
	ConsoleNew,
	/// Start renaming the console.
	ConsoleRename,
	/// Apply the new name.
	ConsoleRenameGo,
	/// Close the console (its file stays).
	ConsoleClose,
	/// Ask to delete the console and its file.
	ConsoleDeleteAsk,
	/// Delete it.
	ConsoleDeleteYes,
	/// Close the prompt under the strip.
	ConsoleCancel,
	/// Show the consoles on disk that are not open.
	ConsoleOpen,
	/// Open the console picked in the list.
	ConsolePick(String),
	/// Load the file's new text over the editor.
	ConsoleReload,
	/// Keep the editor's text and overwrite the file.
	ConsoleKeep,
}

impl Field {
	fn id(self) -> String {
		match self {
			Self::Editor => view::EDITOR_ID.to_owned(),
			Self::ConsoleName => view::CONSOLE_NAME_ID.to_owned(),
			Self::ExportPath => view::EXPORT_PATH_ID.to_owned(),
			Self::Col(i) => format!("{}.f{i}.line.c.in", card::CARD_ID),
		}
	}
}

/// Where the keys go in the query screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Zone {
	Editor,
	Sidebar,
	/// The results table: arrows choose a row.
	Table,
	/// The row card beside it.
	Card,
}

/// Which page is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
	Query,
	History,
}

/// Where the connection stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
	/// Not started: no worker, no tunnel, nothing open. Expanding the connection or opening a console starts it.
	Disconnected,
	/// Waiting for the tunnel or the server.
	Connecting,
	/// The server wants a password.
	NeedPassword { rejected: bool, source: Option<Source> },
	/// Connected.
	Ready,
	/// Could not connect; Retry tries again.
	Failed(DbError),
}

/// Tunnel presentation state.
struct TunnelUi {
	state: TunnelState,
	watch: Option<Watch>,
	/// ssh stopped after being up.
	died: bool,
}

/// The rows of the current result and what is known about them.
#[derive(Default)]
struct Results {
	shape: Shape,
	rows: Vec<Vec<Value>>,
	/// The command tag, provisional while the cursor is open.
	command: String,
	/// Whether any statement has reported yet.
	have: bool,
	/// Server time spent fetching, summed over pages.
	elapsed: Duration,
	/// The cursor is open: "Load more" continues it.
	open: bool,
	/// The display cap was reached: the cursor was closed with rows unread.
	capped: bool,
	/// Rows affected by a statement without a result set.
	affected: u64,
	/// The statement's cursor was closed (another run started): "Load more" is gone.
	detached: bool,
	/// A Messages tab's lines.
	lines: Vec<MsgLine>,
}

/// One line of a Messages tab: what the server said while a batch ran (`PRINT`, a low-severity `RAISERROR`, a row count).
struct MsgLine {
	/// When it arrived (Unix ms).
	at: u64,
	text: String,
	/// A row count, not something a person wrote.
	count: bool,
}

impl MsgLine {
	fn new(m: Message) -> Self {
		let (text, count) = match m {
			Message::Info(t) => (t, false),
			Message::Rows(n) => (format!("({n} row{} affected)", if n == 1 { "" } else { "s" }), true),
		};
		Self { at: history::now_ms(), text, count }
	}
}

/// The most lines a Messages tab keeps: a loop that prints forever must not eat the memory.
const MAX_MESSAGES: usize = 5_000;

/// The statement in flight, for the history.
struct Cur {
	sql: String,
	/// When it started (Unix ms).
	at: u64,
}

/// An editor span that just ran, drawn briefly.
struct Flash {
	/// UTF-16 offsets.
	from: usize,
	to: usize,
	/// The editor text it is valid for.
	text: String,
	until: Instant,
}

/// A run: the statements still to go (with where each starts in the editor, when it came from there), how many there
/// were, and how many have started.
struct Run {
	queue: VecDeque<(String, Option<usize>)>,
	total: usize,
	started: usize,
	/// A new statement's tab takes the view; the person choosing a tab stops that.
	follow: bool,
	/// A table opened from the schema: its tab is named for the table.
	label: Option<String>,
	/// Result sets the current statement has begun (a batch may return several).
	sets: usize,
	/// The current statement's Messages tab, once it has one.
	msg_tab: Option<u64>,
	/// What the server said before there was a tab for it: counts alone do not make one.
	held: Vec<MsgLine>,
}

impl Run {
	fn new(queue: VecDeque<(String, Option<usize>)>, total: usize, label: Option<String>) -> Self {
		Self { queue, total, started: 0, follow: true, label, sets: 0, msg_tab: None, held: Vec::new() }
	}
}

/// A run held back by the write guard until the person says yes.
struct PendingWrite {
	stmts: Vec<(String, Option<usize>)>,
	/// How many of them may write.
	writes: usize,
	/// The word that makes the first of them a write, and its first line.
	verb: String,
	first_line: String,
	/// The distinct words of every write in the run, in order.
	verbs: Vec<String>,
}

/// What one result tab holds: the live tab's data is in [`App`]'s own fields, a parked tab's is here.
#[derive(Default)]
struct TabData {
	results: Results,
	table: Option<Node<Msg>>,
	error: Option<DbError>,
	error_sql: String,
	error_at: Option<(usize, String)>,
	rows_sql: Option<String>,
	rows: rows::RowEdit,
	export: Option<ExportState>,
}

/// The export card.
enum ExportState {
	Prompt,
	Running { path: PathBuf, since: Instant, progress: Progress, cancel: Arc<AtomicBool> },
	Done { path: PathBuf, bytes: u64, rows: u64, took: Duration, cancelled: bool },
	Failed(String),
}

/// What to do with the keys after the next render.
#[derive(Clone)]
enum FocusReq {
	Field(Field),
	/// The password prompt of a connection.
	Password(ConnId),
	Blur,
}

/// Where the window keeps what it writes: tests point these at a directory of their own.
struct Roots {
	/// The connections' console directories.
	consoles: PathBuf,
	/// The window state file.
	window: PathBuf,
	/// The per-connection workspaces of before the window state, read once to seed a connection.
	legacy: PathBuf,
}

impl Roots {
	fn user() -> Self {
		Self {
			consoles: crate::consoles::root(),
			window: window::path(),
			legacy: crate::paths::state_dir().join("workspace"),
		}
	}
}

struct App {
	/// The connection of the active console, with its worker, login state, statement in flight, history and
	/// schema (see [`link::Link`]). The other connections' links are in `others`; `use_link` swaps them.
	link: Link,
	others: Vec<Link>,
	/// The connections file, read again after the add and manage screens.
	config: PathBuf,
	roots: Roots,
	/// Request ids for the editing connection.
	req: u64,
	/// Row editing of the current result.
	rows: rows::RowEdit,
	waker: Option<Waker>,
	notice: Option<String>,
	editor: TextBuf,
	export_path: TextBuf,
	results: Results,
	/// The error of the last statement.
	error: Option<DbError>,
	/// The SQL the error belongs to.
	error_sql: String,
	/// Where that SQL started in the editor (characters), and the editor's text then.
	error_at: Option<(usize, String)>,
	/// SQL of the statement whose rows are on screen: what an export re-runs.
	rows_sql: Option<String>,
	/// The run in progress.
	run: Option<Run>,
	/// The result tabs. The active one's data lives in the fields above, not in its slot here.
	tabs: Tabs<TabData>,
	/// The tab the statement on the connection belongs to.
	run_tab: Option<u64>,
	/// The tab whose cursor is still open on the connection.
	cursor_tab: Option<u64>,
	/// The consoles: the active one's editor, tabs and run state are in the fields here, the others' are parked.
	consoles: Consoles,
	/// The connection selected in the sidebar (a click or the arrows there): "New console" goes to it. Cleared when
	/// a console takes the keys.
	side_conn: Option<ConnId>,
	/// The connection whose password prompt has the keys.
	pw_focus: Option<ConnId>,
	/// The sidebar's share of the window's width.
	side_share: f64,
	/// The add, edit and manage screens, while one is showing over the window (DEC-029, DEC-046).
	conn_ui: Option<connui::Ui>,
	/// The databases or schemas checklist, while one is open (DEC-044).
	chooser: Option<choose::Chooser>,
	/// What the connections file looked like when this window last read or wrote it (modified time and length): a change
	/// by anyone else is read again (DEC-047).
	config_sig: Option<(std::time::SystemTime, u64)>,
	/// When the file was last looked at.
	config_polled: Instant,
	/// Tern's own editing in the SQL editor (the default): the mouse places the caret and selects, but the program
	/// hears of the caret only through `edit` events and never of a selection. Off: the program owns the selection.
	native: bool,
	/// Ask before a statement that may write runs on a writable session (`prefs.json`, default on).
	confirm_writes: bool,
	/// The run waiting for the person's yes on the write-confirm strip.
	pending_write: Option<PendingWrite>,
	/// The directory a test app keeps its consoles in, removed with it.
	#[cfg(test)]
	scratch: Option<tests::Scratch>,
	/// Native editing: the program's caret is where the person sees it. Lost by a click that was not a plain
	/// caret placement (a drag, a double click, a click that did not move the caret), found again by any `edit`.
	caret_sure: bool,
	/// The event before this one was an `edit` event (the click that moved the caret sends one, then its click action).
	after_edit: bool,
	/// Text to put on the clipboard (OSC 52) after this frame.
	pending_clip: Option<String>,
	flash: Option<Flash>,
	/// The table as last built; cloned (O(1)) into every view.
	table: Option<Node<Msg>>,
	screen: Screen,
	zone: Zone,
	// Completion.
	comp_sel: usize,
	comp_dismissed: Option<(String, usize)>,
	comp_sig: (String, usize),
	// History.
	hist_sel: usize,
	// Export.
	export: Option<ExportState>,
	/// Moves the keys after the next render.
	focus: Option<FocusReq>,
	quit: bool,
}

/// A file's modified time and length: what a poll compares to notice that someone else changed it (DEC-047).
fn file_sig(path: &std::path::Path) -> Option<(std::time::SystemTime, u64)> {
	let m = std::fs::metadata(path).ok()?;
	Some((m.modified().ok()?, m.len()))
}

/// The statement tag's first word says whether the schema may have changed.
fn changes_schema(tag: &str) -> bool {
	matches!(tag.split_whitespace().next(), Some("CREATE" | "ALTER" | "DROP" | "COMMENT" | "RENAME"))
}

impl App {
	/// A window of `conns`, from the saved window state: the connections that were expanded come back as disconnected
	/// rows (with what was open in them) and connect when asked, unless `reconnect_on_launch` is set (DEC-040). `focus`
	/// (a connection's name) is expanded, started and has its last console active; nothing else connects.
	fn new(conns: Vec<Connection>, config: PathBuf, focus: Option<&str>, waker: Option<Waker>, roots: Roots) -> Self {
		Self::new_with(conns, config, focus, waker, roots, prefs::load())
	}

	/// [`Self::new`] with the preferences given (the tests do not read the person's).
	fn new_with(
		conns: Vec<Connection>,
		config: PathBuf,
		focus: Option<&str>,
		waker: Option<Waker>,
		roots: Roots,
		saved_prefs: prefs::Prefs,
	) -> Self {
		assert!(!conns.is_empty(), "a window needs a connection to hold a console");
		let state = window::State::load_from(&roots.window);
		let mut links: Vec<Link> = conns.into_iter().enumerate().map(|(i, c)| Link::idle(c, i)).collect();
		let focus_id = focus.and_then(|n| links.iter().find(|l| l.conn.name == n)).map(|l| l.id.clone());
		let known: Vec<(String, ConnId)> = links.iter().map(|l| (l.conn.name.clone(), l.id.clone())).collect();
		let (consoles, editor) = Consoles::restore(
			roots.consoles.clone(),
			&consoles::Known { conns: &known, legacy: &roots.legacy },
			&state,
			focus_id.as_ref(),
		);
		for l in &mut links {
			let was_open = state.expanded.contains(&l.conn.name);
			l.expanded = state.tree.get(&l.conn.name).map(|ids| ids.iter().cloned().collect()).unwrap_or_default();
			if focus_id.as_ref() == Some(&l.id) || (was_open && saved_prefs.reconnect_on_launch) {
				l.open = true;
				l.start(waker.clone());
			} else {
				// Restored, not connected: nothing talks to a server until the person asks (DEC-040).
				l.was_open = was_open;
			}
		}
		let config_sig = file_sig(&config);
		let active = consoles.list[consoles.active].conn.clone();
		let at = links.iter().position(|l| l.id == active).expect("a console belongs to a configured connection");
		let link = links.remove(at);
		Self {
			link,
			others: links,
			config,
			roots,
			waker,
			notice: None,
			editor,
			consoles,
			side_conn: focus_id,
			pw_focus: None,
			side_share: state.sidebar.unwrap_or(window::DEFAULT_SIDEBAR),
			conn_ui: None,
			chooser: None,
			config_sig,
			config_polled: Instant::now(),
			export_path: TextBuf::single_line(),
			results: Results::default(),
			error: None,
			error_sql: String::new(),
			error_at: None,
			rows_sql: None,
			run: None,
			tabs: Tabs::default(),
			run_tab: None,
			cursor_tab: None,
			native: saved_prefs.native_editing,
			confirm_writes: saved_prefs.confirm_writes,
			pending_write: None,
			#[cfg(test)]
			scratch: None,
			caret_sure: true,
			after_edit: false,
			pending_clip: None,
			flash: None,
			table: None,
			screen: Screen::Query,
			zone: Zone::Editor,
			comp_sel: 0,
			comp_dismissed: None,
			comp_sig: (String::new(), 0),
			hist_sel: 0,
			export: None,
			focus: None,
			quit: false,
			req: 0,
			rows: rows::RowEdit::default(),
		}
	}

	fn busy(&self) -> bool {
		self.link.busy_since.is_some()
	}

	fn send(&self, command: Command) {
		self.link.send(command);
	}

	// ---- the links ----------------------------------------------------------------------------------------

	/// Makes the link of connection `id` the current one, the one `self.link` is. False when there is none.
	fn use_link(&mut self, id: &ConnId) -> bool {
		if self.link.id == *id {
			return true;
		}
		let Some(k) = self.others.iter().position(|l| l.id == *id) else { return false };
		std::mem::swap(&mut self.link, &mut self.others[k]);
		true
	}

	/// Runs `f` with the link of connection `id` current (the console fields stay the active console's), then makes
	/// the one that was current current again. The active console must not be read as that connection's in `f`.
	fn with_link<R>(&mut self, id: &ConnId, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
		let before = self.link.id.clone();
		if !self.use_link(id) {
			return None;
		}
		let r = f(self);
		self.use_link(&before);
		Some(r)
	}

	/// Every link, the current one included, in configuration order.
	fn links(&self) -> Vec<&Link> {
		let mut all: Vec<&Link> = std::iter::once(&self.link).chain(self.others.iter()).collect();
		all.sort_by_key(|l| l.order);
		all
	}

	/// The link of connection `id`, whether current or not.
	fn link_of(&self, id: &ConnId) -> Option<&Link> {
		if self.link.id == *id { Some(&self.link) } else { self.others.iter().find(|l| l.id == *id) }
	}

	fn link_of_mut(&mut self, id: &ConnId) -> Option<&mut Link> {
		if self.link.id == *id { Some(&mut self.link) } else { self.others.iter_mut().find(|l| l.id == *id) }
	}

	/// The id of the connection with this id text (what messages carry).
	fn conn_by_key(&self, key: &str) -> Option<ConnId> {
		self.links().into_iter().find(|l| l.id.as_str() == key).map(|l| l.id.clone())
	}

	/// A connection's name, for labels.
	fn conn_name(&self, id: &ConnId) -> &str {
		self.link_of(id).map_or("?", |l| l.conn.name.as_str())
	}

	/// Whether the console that has the keys belongs to the current link.
	fn link_is_active(&self) -> bool {
		self.consoles.list[self.consoles.active].conn == self.link.id
	}

	/// Starts the current link's worker: it connects, and the password prompt, if one is needed, appears in the
	/// sidebar under it.
	fn start_link_here(&mut self) {
		let waker = self.waker.clone();
		self.link.start(waker);
	}

	/// Starts connection `id` (lazily: nothing runs for a connection until this).
	fn start_link(&mut self, id: &ConnId) {
		let waker = self.waker.clone();
		if let Some(l) = self.link_of_mut(id) {
			l.start(waker);
		}
	}

	// ---- worker events ------------------------------------------------------------------------------------

	/// Acts on what the threads of every connection have reported, each in the link it came from.
	fn drain_events(&mut self) {
		if self.conn_ui.is_some() {
			self.after_conn_ui();
		}
		loop {
			let mut any = false;
			let ids: Vec<ConnId> = self.links().into_iter().map(|l| l.id.clone()).collect();
			for id in ids {
				let mut batch = Vec::new();
				if let Some(l) = self.link_of(&id) {
					while let Ok(e) = l.events.try_recv() {
						batch.push(e);
					}
				}
				any |= !batch.is_empty();
				for e in batch {
					self.on_event(&id, e);
				}
			}
			if !any {
				break;
			}
		}
	}

	/// An event of connection `id`'s threads. The console fields are still the active console's: what touches them
	/// goes through [`Self::route_run_event`] and `with_console`.
	fn on_event(&mut self, id: &ConnId, event: Event) {
		self.with_link(id, |a| a.on_link_event(event));
	}

	fn on_link_event(&mut self, event: Event) {
		match event {
			Event::TunnelWatch(w) => {
				if let Some(t) = &mut self.link.tunnel {
					t.watch = Some(w);
					t.died = false;
				}
			}
			Event::Tunnel(state) => {
				if let Some(t) = &mut self.link.tunnel {
					t.state = state.clone();
					t.died = false;
				}
				match state {
					TunnelState::Failed(why) => {
						self.link.phase =
							Phase::Failed(DbError::connection(format!("The ssh tunnel did not come up. {why}")));
						self.link.open = true;
					}
					TunnelState::Starting | TunnelState::Up => {
						if matches!(self.link.phase, Phase::Failed(_)) {
							self.link.phase = Phase::Connecting;
						}
					}
				}
			}
			Event::NeedPassword { rejected, source } => {
				self.link.phase = Phase::NeedPassword { rejected, source };
				self.link.password.clear();
				// The prompt is in the sidebar, under the connection: show it, and give it the keys, unless the person
				// is typing in an editor (a connection that comes back at start-up must not take them).
				self.link.open = true;
				if self.zone != Zone::Editor {
					self.pw_focus = Some(self.link.id.clone());
					self.focus = Some(FocusReq::Password(self.link.id.clone()));
				}
			}
			Event::Notice(text) => self.notice = Some(text),
			Event::KeyringFailed(why) => self.link.keyring_failed = Some(why),
			Event::Connected { version, identity, canceller, remote } => {
				if self.link.version.is_some() {
					self.notice = Some("reconnected".to_owned());
				}
				self.link.phase = Phase::Ready;
				self.link.version = Some(version);
				self.link.identity = identity;
				self.link.canceller = Some(canceller);
				self.link.password.clear();
				if self.pw_focus.as_ref() == Some(&self.link.id) {
					self.pw_focus = None;
				}
				if self.pw_focus.is_none() && self.link_is_active() && self.zone == Zone::Editor {
					self.focus = Some(FocusReq::Field(Field::Editor));
				}
				// The catalog is read on a connection of its own, so it works while a cursor is paused.
				self.link.meta = Some(meta::spawn(remote.clone(), self.link.events_tx.clone(), self.waker.clone()));
				self.link.edit_tx =
					Some(rowedit::spawn(remote.clone(), self.link.events_tx.clone(), self.waker.clone()));
				self.link.remote = Some(remote);
				self.link.catalog_loading = true;
				if let Some((console, stmts)) = self.link.run_on_connect.take() {
					self.with_console(console, |a| a.start_run(stmts));
				}
			}
			Event::ConnectFailed(e) => {
				self.link.phase = Phase::Failed(e);
				self.link.open = true;
				if self.link.run_on_connect.take().is_some() {
					self.notice = Some("Not connected: nothing was run".to_owned());
				}
			}
			Event::Started => {
				self.link.busy_since.get_or_insert_with(Instant::now);
			}
			Event::Shape(_)
			| Event::NextResult(_)
			| Event::Message(_)
			| Event::Page { .. }
			| Event::Finished(_)
			| Event::Failed { .. } => self.route_run_event(event),
			Event::Databases(result) => match result {
				Ok(list) => {
					self.link.server_dbs = list.databases;
					self.link.catalog_err = None;
					// What stopped being shown (the "System" toggle, a database dropped on the server) is let go.
					let shown = self.link.shown_databases();
					self.link.catalogs.retain(|db, _| shown.contains(db));
					self.link.scopes.retain(|db, _| shown.contains(db));
					if self.link.default_database.is_none() && !list.current.is_empty() {
						// The connection's own database: where a console without one works, open the first time.
						if self.link.shows_database(&list.current) {
							self.link.expanded.insert(sidebar::database_id(&list.current));
						}
						self.link.default_database = Some(list.current);
					}
					self.load_shown();
					self.chooser_databases_in();
					self.rebuild_side();
				}
				Err(e) => {
					self.link.catalog_loading = false;
					self.link.catalog_err = Some(e.message.clone());
					if let Some(ch) = self.chooser.as_mut().filter(|c| c.conn == self.link.id) {
						ch.loading = false;
						ch.error = Some(e.message.clone());
					}
				}
			},
			Event::Schemas(database, result) => self.chooser_schemas_in(&database, result),
			Event::Catalog(asked, result) => match result {
				Ok(c) => {
					let key = c.database.clone().or(asked).unwrap_or_default();
					self.link.db_loading.remove(&key);
					self.link.catalog_loading = !self.link.db_loading.is_empty();
					// A database hidden while its catalog was on the way is not kept.
					if self.link.server_dbs.is_empty() || self.link.shows_database(&key) {
						self.link.catalogs.insert(key, c);
					}
					self.link.catalog_err = None;
					self.rebuild_side();
				}
				Err(e) => {
					if let Some(d) = &asked {
						self.link.db_loading.remove(d);
					}
					self.link.catalog_loading = !self.link.db_loading.is_empty();
					self.link.catalog_err = Some(e.message.clone());
					self.rebuild_side();
				}
			},
			Event::Export(tag, e) => {
				// The tag names the console and the tab that asked.
				let (console, tab) = (tag >> 32, tag & 0xffff_ffff);
				self.with_console(console, |a| {
					a.with_tab(tab, |a| a.on_export(e));
				});
			}
			Event::Edit(done) => self.on_edit_done(done),
		}
	}

	/// Reads the catalogs of what the sidebar shows and has not read yet: the connection's own database, and every shown
	/// database that is open (restored from the window state, or open before a reconnect). A database that is not shown
	/// is never read; one that is shown and closed waits until it is opened.
	fn load_shown(&mut self) {
		for db in self.link.shown_databases() {
			let wanted = self.link.default_database.as_deref() == Some(db.as_str())
				|| self.link.expanded.contains(&sidebar::database_id(&db));
			if wanted && !self.link.catalogs.contains_key(&db) && !self.link.db_loading.contains(&db) {
				self.request_catalog(&db);
			}
		}
	}

	/// Asks the catalog thread for `database`'s catalog, covering what is chosen for it.
	fn request_catalog(&mut self, database: &str) {
		let scope = self.link.scope_of(database);
		let Some(m) = &self.link.meta else { return };
		let _ = m.send(MetaCommand::Refresh { scope: scope.clone(), database: Some(database.to_owned()) });
		self.link.scopes.insert(database.to_owned(), scope);
		self.link.db_loading.insert(database.to_owned());
		self.link.catalog_loading = true;
	}

	/// A statement's events belong to the console that ran it, whichever one is showing now.
	fn route_run_event(&mut self, event: Event) {
		let owner = self.link.run_console;
		let kept = match &event {
			Event::Finished(done) => Some((None, done.rows)),
			Event::Failed { error, took } => Some((Some((error.clone(), *took)), 0)),
			_ => None,
		};
		let here = match owner {
			Some(id) => id == self.console_id(),
			None => self.link_is_active(),
		};
		if !here && owner.is_none() {
			// Nothing owns this statement any more (its console went): the connection is free again.
			self.link.busy_since = None;
			self.link.cancelling = false;
			return;
		}
		if here {
			self.on_run_event(event);
		} else if let Some(id) = owner
			&& !self.with_console(id, |a| a.on_run_event(event))
		{
			// The console was deleted while its statement ran: nothing to show, but the connection is free.
			self.link.busy_since = None;
			self.link.cancelling = false;
			match kept {
				Some((Some((error, took)), _)) => {
					let ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
					self.record_history_for(ms, 0, Some(error.message.clone()));
				}
				Some((None, rows)) => self.record_history_for(0, rows, None),
				None => {}
			}
		}
	}

	fn on_run_event(&mut self, event: Event) {
		match event {
			Event::Shape(shape) => self.begin_result(shape),
			Event::NextResult(shape) => self.next_result(shape),
			Event::Message(m) => self.on_message(m),
			Event::Page { page, took, capped } => {
				// A finished result set is not the end of a batch: more sets and messages may follow, so the
				// connection stays busy until `Finished` (an open cursor is paused, and idle).
				if !page.done {
					self.link.busy_since = None;
					self.link.cancelling = false;
				}
				let mut open = false;
				self.in_run_tab(|a| {
					a.results.elapsed += took;
					a.results.rows.extend(page.rows);
					a.results.command = page.command;
					a.results.open = !page.done && !capped;
					a.results.capped = capped;
					open = a.results.open;
					a.rebuild_table();
				});
				self.cursor_tab = if open { self.run_tab } else { None };
				if open {
					self.link.cursor_console = self.link.run_console;
				} else if self.link.cursor_console == self.link.run_console {
					self.link.cursor_console = None;
				}
				// A statement with more after it in its run is read to the display cap at once (DEC-015): only the
				// last statement of a run keeps a live cursor for "Load more".
				if open && self.run.as_ref().is_some_and(|r| !r.queue.is_empty()) {
					self.link.busy_since = Some(Instant::now());
					self.send(Command::More);
				}
			}
			Event::Finished(done) => {
				self.link.busy_since = None;
				self.link.cancelling = false;
				self.flush_held_messages(2);
				let schema_changed = changes_schema(&done.command);
				let ran = self.in_run_tab(|a| {
					a.results.have = true;
					a.results.open = false;
					a.results.command = done.command.clone();
					a.results.affected = done.rows;
					if a.results.shape.columns.is_empty() {
						a.table = None;
					}
					let rows = if a.results.shape.columns.is_empty() { done.rows } else { a.results.rows.len() as u64 };
					a.record_history(rows, None);
				});
				if !ran {
					self.record_history_for(0, done.rows, None);
				}
				if self.cursor_tab == self.run_tab {
					self.cursor_tab = None;
					if self.link.cursor_console == self.link.run_console {
						self.link.cursor_console = None;
					}
				}
				if schema_changed {
					self.link.table_cache.clear();
					self.refresh_catalog();
				}
				self.advance_run();
			}
			Event::Failed { error, took } => {
				self.link.busy_since = None;
				self.link.cancelling = false;
				if error.kind == ErrorKind::Connection {
					self.notice = Some("connection lost; reconnecting".to_owned());
				}
				self.flush_held_messages(1);
				let message =
					if error.kind == ErrorKind::Cancelled { "cancelled".to_owned() } else { error.message.clone() };
				let ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
				let shown = error.clone();
				let ran = self.in_run_tab(|a| {
					a.results.elapsed += took;
					a.results.open = false;
					a.error = Some(shown);
					a.record_history(0, Some(message.clone()));
				});
				if !ran {
					self.record_history_for(ms, 0, Some(message));
				}
				if let Some(r) = self.run.take()
					&& r.total > 1
				{
					self.notice = Some(format!("Run stopped at statement {} of {}", r.started, r.total));
				}
				self.cursor_tab = None;
				if self.link.cursor_console == self.link.run_console {
					self.link.cursor_console = None;
				}
				// The error is in its own tab, marked, and that tab is the one to show.
				if let Some(i) = self.run_tab.and_then(|id| self.tabs.index_of(id)) {
					self.tabs.items[i].meta.failed = true;
					self.activate(i);
				}
			}
			_ => {}
		}
	}

	/// The first result set of a statement: its tab (made when the statement started) takes the shape.
	fn begin_result(&mut self, shape: Shape) {
		let sql = self.link.cur.as_ref().map(|c| c.sql.clone());
		self.in_run_tab(|a| {
			a.rows_sql = if shape.columns.is_empty() { None } else { sql.clone() };
			a.results = Results { shape, have: true, ..Results::default() };
			a.table = None;
			let oid = a.results.shape.source.as_ref().map(|s| s.oid);
			a.reset_rows(if a.results.shape.columns.is_empty() { None } else { sql.as_deref() }, oid);
		});
	}

	/// A batch's next result set: a tab of its own, right after the one before it (and before the Messages tab).
	fn next_result(&mut self, shape: Shape) {
		let Some(prev_id) = self.run_tab else { return };
		let Some(prev) = self.tabs.index_of(prev_id) else { return };
		let Some(run) = &mut self.run else { return };
		run.sets += 1;
		let (n, set) = (run.started, run.sets);
		let sql = self.link.cur.as_ref().map(|c| c.sql.clone()).unwrap_or_default();
		let dialect = self.link.conn.kind.dialect();
		// What the failed statement's marking needs, from the tab that holds it now.
		let mut origin = (String::new(), None);
		self.with_tab(prev_id, |a| origin = (a.error_sql.clone(), a.error_at.clone()));
		self.park();
		if set == 2 {
			self.tabs.number_set(prev, n, 1);
		}
		let i = self.tabs.insert_set_after(prev, dialect, n, set, &sql, TabData::default());
		self.unpark();
		self.run_tab = Some(self.tabs.items[i].meta.id);
		self.in_run_tab(|a| {
			(a.error_sql, a.error_at) = origin;
		});
		self.begin_result(shape);
	}

	/// What the server said while the batch ran: a Messages tab, once there is something to read in it.
	fn on_message(&mut self, m: Message) {
		let line = MsgLine::new(m);
		let readable = !line.count;
		let Some(run) = &mut self.run else { return };
		match run.msg_tab {
			Some(id) => {
				self.with_tab(id, |a| {
					if a.results.lines.len() < MAX_MESSAGES {
						a.results.lines.push(line);
					}
				});
			}
			None => {
				run.held.push(line);
				if readable {
					self.open_messages_tab();
				}
			}
		}
	}

	/// At the end of a statement: counts alone make a Messages tab only when there are `at_least` of them.
	fn flush_held_messages(&mut self, at_least: usize) {
		if self.run.as_ref().is_some_and(|r| r.msg_tab.is_none() && r.held.len() >= at_least) {
			self.open_messages_tab();
		}
	}

	fn open_messages_tab(&mut self) {
		let Some(run) = &mut self.run else { return };
		let (n, held) = (run.started, std::mem::take(&mut run.held));
		let Some(prev) = self.run_tab.and_then(|id| self.tabs.index_of(id)) else { return };
		let sql = self.link.cur.as_ref().map(|c| c.sql.clone()).unwrap_or_default();
		self.park();
		let i = self.tabs.insert_messages_after(prev, n, &sql, TabData::default());
		self.unpark();
		let id = self.tabs.items[i].meta.id;
		if let Some(run) = &mut self.run {
			run.msg_tab = Some(id);
		}
		self.with_tab(id, |a| {
			a.results.have = true;
			a.results.lines = held;
		});
	}

	fn on_export(&mut self, e: ExportEvent) {
		match e {
			ExportEvent::Progress(p) => {
				if let Some(ExportState::Running { progress, .. }) = &mut self.export {
					*progress = p;
				}
			}
			ExportEvent::Done { path, bytes, rows, took, cancelled } => {
				self.export = Some(ExportState::Done { path, bytes, rows, took, cancelled });
			}
			ExportEvent::Failed(message) => self.export = Some(ExportState::Failed(message)),
		}
	}

	/// Records the statement in flight in the history, taking its time from the live tab.
	fn record_history(&mut self, rows: u64, error: Option<String>) {
		let ms = u64::try_from(self.results.elapsed.as_millis()).unwrap_or(u64::MAX);
		self.record_history_for(ms, rows, error);
	}

	/// Records the statement in flight in the history.
	fn record_history_for(&mut self, ms: u64, rows: u64, error: Option<String>) {
		let Some(cur) = self.link.cur.take() else { return };
		let dialect = self.link.conn.kind.dialect();
		let _ = self.link.history.record(history::Entry::new(dialect, &cur.sql, cur.at, ms, rows, error));
		self.hist_sel = 0;
	}

	/// Builds the results table from every row loaded so far.
	fn rebuild_table(&mut self) {
		let shape = &self.results.shape;
		if shape.columns.is_empty() {
			self.table = None;
			return;
		}
		let grow_at = shape.columns.iter().position(|c| c.kind == ColumnKind::Text);
		let mut table = ui::table()
			.key("table")
			.empty("No rows")
			.selectable(true)
			.on_select(|i| Msg::RowSelect(i.to_owned()))
			.on_activate(|i| Msg::RowActivate(i.to_owned()));
		if let Some(i) = self.rows.sel {
			table = table.selected(format!("r{i}"));
		}
		table = table.col(Column::new("n", spans![ui::span("#").style("muted")]).align(TextAlign::End).mono(true));
		for (i, c) in shape.columns.iter().enumerate() {
			let head = spans![c.name.clone(), " ", ui::span(c.type_name.clone()).style("muted")];
			let mut col = Column::new(format!("c{i}"), head);
			match c.kind {
				ColumnKind::Number => col = col.align(TextAlign::End).mono(true),
				ColumnKind::Temporal | ColumnKind::Ident | ColumnKind::Binary | ColumnKind::Json => {
					col = col.mono(true)
				}
				ColumnKind::Text => {}
			}
			if Some(i) == grow_at {
				col = col.grow(1.0);
			}
			table = table.col(col);
		}
		for (n, row) in self.results.rows.iter().enumerate() {
			let mut r = TableRow::new(format!("r{n}")).cell("n", spans![ui::span((n + 1).to_string()).style("muted")]);
			for (i, v) in row.iter().enumerate() {
				let cell = v.cell();
				let text = match cell.style {
					Style::Null => spans![ui::span(cell.text).style("muted")],
					Style::Plain | Style::Number | Style::Mono => spans![cell.text],
				};
				r = r.cell(format!("c{i}"), text);
			}
			table = table.row(r);
		}
		self.table = Some(table.into());
	}

	fn rebuild_side(&mut self) {
		// The databases to list, in the server's order: the ones shown, and a hidden one a console works in.
		let shown = self.link.shown_databases();
		let mut in_use: Vec<String> = Vec::new();
		for c in self.consoles.list.iter().filter(|c| c.conn == self.link.id) {
			if let Some(db) = self.link.database_of(c.database.as_deref())
				&& !shown.contains(&db)
				&& !in_use.contains(&db)
			{
				in_use.push(db);
			}
		}
		let listed: Vec<sidebar::Listed> = self
			.link
			.server_dbs
			.iter()
			.filter_map(|d| {
				if shown.contains(&d.name) {
					Some(sidebar::Listed::shown(d.name.clone()))
				} else {
					in_use.contains(&d.name).then(|| sidebar::Listed::hidden(d.name.clone()))
				}
			})
			.collect();
		let tree = sidebar::Tree { databases: &listed, catalogs: &self.link.catalogs, loading: &self.link.db_loading };
		self.link.side_rows = sidebar::rows(&tree, &self.link.expanded);
		if self.link.side_sel.as_ref().is_some_and(|id| !self.link.side_rows.iter().any(|r| &r.id == id)) {
			self.link.side_sel = None;
		}
	}

	/// Reads the databases and every catalog this connection has shown again.
	fn refresh_catalog(&mut self) {
		let Some(m) = &self.link.meta else { return };
		self.link.catalog_loading = true;
		let _ = m.send(MetaCommand::Databases);
		let shown = self.link.shown_databases();
		let loaded: Vec<String> = self.link.catalogs.keys().filter(|db| shown.contains(db)).cloned().collect();
		for db in loaded {
			if !self.link.db_loading.contains(&db) {
				self.request_catalog(&db);
			}
		}
	}

	// ---- UI messages --------------------------------------------------------------------------------------

	fn update(&mut self, msg: Msg) {
		let was_edit = std::mem::take(&mut self.after_edit);
		match msg {
			Msg::Run => self.run(),
			Msg::RunAll => self.run_all(),
			Msg::Cancel => self.cancel(),
			Msg::More => {
				if self.results.open
					&& !self.busy()
					&& self.cursor_tab.is_some()
					&& self.cursor_tab == self.live_tab_id()
					&& self.link.cursor_console == Some(self.console_id())
				{
					self.link.busy_since = Some(Instant::now());
					self.run_tab = self.cursor_tab;
					self.link.run_console = self.link.cursor_console;
					self.send(Command::More);
				}
			}
			Msg::TabSelect(id) => {
				let i = id.strip_prefix('t').and_then(|n| n.parse::<u64>().ok()).and_then(|n| self.tabs.index_of(n));
				if let Some(i) = i {
					self.choose_tab(i);
				}
			}
			Msg::TabPin => self.tabs.toggle_pin(self.tabs.active),
			Msg::TabClose => self.close_tab(self.tabs.active),
			Msg::Split(v) => {
				if let Some(first) = v.first() {
					self.link.split = layout::clamp(*first);
					layout::save(&self.link.conn.name, self.link.split);
				}
			}
			Msg::SideSplit(v) => {
				if let Some(first) = v.first() {
					self.side_share = window::clamp_sidebar(*first);
					self.save_window();
				}
			}
			Msg::NativeMouse => self.toggle_native(),
			Msg::WriteYes => {
				if let Some(p) = self.pending_write.take() {
					self.begin_run(p.stmts);
				}
			}
			Msg::WriteNo => {
				if self.pending_write.take().is_some() {
					self.notice = Some("Not run".to_owned());
				}
			}
			Msg::ConsoleSelect(id) => {
				let i = consoles::console_of_tab(&id).and_then(|n| self.consoles.index_of(n));
				if let Some(i) = i {
					self.switch_console(i);
				}
			}
			Msg::ConsoleNew => self.console_new(),
			Msg::ConsoleRename => self.console_rename_start(),
			Msg::ConsoleRenameGo => self.console_rename_go(),
			Msg::ConsoleClose => self.console_close(),
			Msg::ConsoleDeleteAsk => self.console_delete_ask(),
			Msg::ConsoleDeleteYes => self.console_delete_yes(),
			Msg::ConsoleCancel => self.console_panel_cancel(),
			Msg::ConsoleOpen => self.console_open_picker(),
			Msg::ConsolePick(item) => {
				if let Some(i) = item_index(&item)
					&& let consoles::Panel::Open { names, .. } = &self.consoles.panel
					&& let Some(name) = names.get(i).cloned()
				{
					self.console_open_named(&name);
				}
			}
			Msg::ConsoleReload => self.console_reload(),
			Msg::ConsoleKeep => self.console_keep(),
			Msg::Pointer => {
				// A press in the editor. A click that moved the caret came with an `edit` just before; any other
				// (a drag, a double click, a click where the caret already was) may have left a selection the program
				// is never told about.
				if self.native && !was_edit {
					self.caret_sure = false;
				}
			}
			Msg::Focus(Field::Col(i)) => self.card_focus(i),
			Msg::Focus(f) => {
				if f == Field::Editor {
					self.zone = Zone::Editor;
					self.pw_focus = None;
				}
				self.focus = Some(FocusReq::Field(f));
			}
			Msg::Edit(Field::Col(i), from, to, text, cursor, len) => self.card_edit(i, from, to, &text, cursor, len),
			Msg::Edit(f, from, to, text, cursor, len) => {
				let applied = self.buf(f).apply_edit(from, to, &text, cursor, len);
				if f == Field::Editor {
					// An edit says where the caret is; one dropped (keys in flight) says nothing.
					self.caret_sure = applied;
					self.after_edit = applied;
				}
			}
			Msg::Undo(Field::Col(i)) => self.card_undo(i),
			Msg::Undo(f) => {
				self.buf(f).undo();
				if f == Field::Editor {
					self.caret_sure = true;
				}
			}
			Msg::PwFocus(key) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.pw_focus = Some(id.clone());
					self.focus = Some(FocusReq::Password(id));
				}
			}
			Msg::PwEdit(key, from, to, text, cursor, len) => {
				if let Some(id) = self.conn_by_key(&key)
					&& let Some(l) = self.link_of_mut(&id)
				{
					l.password.apply_edit(from, to, &text, cursor, len);
				}
			}
			Msg::PwUndo(key) => {
				if let Some(id) = self.conn_by_key(&key)
					&& let Some(l) = self.link_of_mut(&id)
				{
					l.password.undo();
				}
			}
			Msg::Connect(key) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.with_link(&id, Self::connect);
				}
			}
			Msg::Remember(key, on) => {
				if let Some(id) = self.conn_by_key(&key)
					&& let Some(l) = self.link_of_mut(&id)
				{
					l.remember = on;
				}
			}
			Msg::Retry(key) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.with_link(&id, |a| {
						a.link.phase = Phase::Connecting;
						a.send(Command::Retry);
					});
				}
			}
			Msg::Dismiss => self.error = None,
			Msg::Screen(id) => self.set_screen(if id == "history" { Screen::History } else { Screen::Query }),
			Msg::ConnToggle(key) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.conn_click(&id);
				}
			}
			Msg::ConnFold(key) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.conn_fold(&id);
				}
			}
			Msg::ConnDisconnect(key) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.disconnect(&id);
				}
			}
			Msg::ConnReconnect(key) => {
				if let Some(id) = self.conn_by_key(&key) {
					if self.link_of(&id).is_some_and(Link::started) {
						self.disconnect(&id);
					}
					self.start_link(&id);
					self.set_open(&id, true);
				}
			}
			Msg::ConnAdd => self.open_conn_ui(connui::Start::Add),
			Msg::ConnManage => self.open_conn_ui(connui::Start::Manage),
			Msg::Conn(m) => self.conn_ui_update(m),
			Msg::Chooser(m) => self.chooser_update(m),
			Msg::ChooseDatabases(key) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.open_database_chooser(&id);
				}
			}
			Msg::ChooseSchemas(key, db) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.open_schema_chooser(&id, &db);
				}
			}
			Msg::HideDatabase(key, db) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.hide_database(&id, &db);
				}
			}
			Msg::ShowDatabase(key, db) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.show_database(&id, &db);
				}
			}
			Msg::HideSchema(key, db, schema) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.hide_schema(&id, &db, &schema);
				}
			}
			Msg::ConnEdit(key) => {
				if let Some(id) = self.conn_by_key(&key) {
					let name = self.conn_name(&id).to_owned();
					self.open_conn_ui(connui::Start::Edit(name));
				}
			}
			Msg::SideSelect(key, item) => {
				if let (Some(id), Some(i)) = (self.conn_by_key(&key), item_index(&item)) {
					self.side_click(&id, i);
				}
			}
			Msg::SideActivate(key, item) => {
				if let (Some(id), Some(i)) = (self.conn_by_key(&key), item_index(&item)) {
					self.side_activate(&id, i);
				}
			}
			Msg::SideInsert => self.side_insert(),
			Msg::SideRefresh(key) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.with_link(&id, Self::refresh_catalog);
				}
			}
			Msg::SideSystem(key) => {
				if let Some(id) = self.conn_by_key(&key) {
					self.with_link(&id, |a| {
						a.link.show_system = !a.link.show_system;
						a.refresh_catalog();
					});
				}
			}
			Msg::Complete(item) => {
				if let Some(i) = item_index(&item) {
					self.comp_sel = i;
					self.accept_completion();
				}
			}
			Msg::HistSelect(item) => {
				if let Some(i) = row_index(&item) {
					self.hist_sel = i;
				}
			}
			Msg::HistActivate(item) => {
				if let Some(i) = row_index(&item) {
					self.hist_sel = i;
					self.hist_run();
				}
			}
			Msg::HistInsert => self.hist_insert(),
			Msg::HistRun => self.hist_run(),
			Msg::Export => self.export_open(),
			Msg::ExportGo => self.export_go(),
			Msg::ExportCancel => self.export_cancel(),
			Msg::RowSelect(id) | Msg::RowActivate(id) => self.on_row_message(&id),
			Msg::CardSet(i, text) => self.card_set(i, &text),
			Msg::CardNull(i, on) => self.card_null(i, on),
			Msg::CardSave => self.card_save(),
			Msg::CardRevert => self.card_revert(),
			Msg::CardClose => self.card_close(),
			Msg::CardNew => self.card_new(),
			Msg::CardDelete => self.card_delete_ask(),
			Msg::CardNo => self.card_confirm_cancel(),
			Msg::CardYes => match self.confirming() {
				Some(rows::Phase::ConfirmDelete) => self.card_delete_go(),
				Some(rows::Phase::ConfirmUnlock) => self.card_unlock_go(),
				_ => {}
			},
			Msg::CardReload => self.card_reread(true),
			Msg::CardDiscard => self.card_reread(false),
			Msg::CardUnlock => self.card_unlock_ask(),
			Msg::AllowWrites => {
				self.card_unlock_go();
				self.error = None;
				self.notice = Some("writes allowed for this session: run the statement again".to_owned());
			}
			Msg::ExportDismiss => {
				if !matches!(self.export, Some(ExportState::Running { .. })) {
					self.export = None;
				}
			}
		}
		self.sync_completion();
	}

	fn buf(&mut self, f: Field) -> &mut TextBuf {
		match f {
			Field::Editor => &mut self.editor,
			Field::ExportPath => &mut self.export_path,
			Field::ConsoleName => &mut self.consoles.name,
			Field::Col(_) => unreachable!("fields of the row card are edited through card_edit"),
		}
	}

	fn set_screen(&mut self, s: Screen) {
		self.screen = s;
		if s == Screen::Query {
			self.focus = Some(if self.zone == Zone::Editor { FocusReq::Field(Field::Editor) } else { FocusReq::Blur });
		} else {
			self.focus = Some(FocusReq::Blur);
		}
	}

	// ---- running statements -------------------------------------------------------------------------------

	/// Takes the live tab's data out of the fields into its slot, so another tab can be live.
	fn park(&mut self) {
		if let Some(t) = self.tabs.items.get_mut(self.tabs.active) {
			t.data = TabData {
				results: std::mem::take(&mut self.results),
				table: self.table.take(),
				error: self.error.take(),
				error_sql: std::mem::take(&mut self.error_sql),
				error_at: self.error_at.take(),
				rows_sql: self.rows_sql.take(),
				rows: std::mem::take(&mut self.rows),
				export: self.export.take(),
			};
		}
	}

	/// Loads the active tab's slot into the fields (or empties them when there is no tab).
	fn unpark(&mut self) {
		let d = self.tabs.items.get_mut(self.tabs.active).map(|t| std::mem::take(&mut t.data)).unwrap_or_default();
		self.results = d.results;
		self.table = d.table;
		self.error = d.error;
		self.error_sql = d.error_sql;
		self.error_at = d.error_at;
		self.rows_sql = d.rows_sql;
		self.rows = d.rows;
		self.export = d.export;
	}

	/// Makes tab `i` the live one.
	fn activate(&mut self, i: usize) {
		if i >= self.tabs.items.len() || i == self.tabs.active {
			return;
		}
		self.park();
		self.tabs.active = i;
		self.unpark();
		self.comp_dismissed = None;
	}

	/// Runs `f` with tab `id` live, then puts the previous live tab back. False when there is no such tab.
	fn with_tab(&mut self, id: u64, f: impl FnOnce(&mut Self)) -> bool {
		let Some(i) = self.tabs.index_of(id) else { return false };
		let before = self.tabs.active;
		if i != before {
			self.park();
			self.tabs.active = i;
			self.unpark();
		}
		f(self);
		if i != before {
			self.park();
			self.tabs.active = before;
			self.unpark();
		}
		true
	}

	/// Runs `f` on the tab the statement on the connection belongs to.
	fn in_run_tab(&mut self, f: impl FnOnce(&mut Self)) -> bool {
		match self.run_tab {
			Some(id) => self.with_tab(id, f),
			None => false,
		}
	}

	/// The id of the live tab.
	fn live_tab_id(&self) -> Option<u64> {
		self.tabs.items.get(self.tabs.active).map(|t| t.meta.id)
	}

	/// A statement's cursor stays open on the connection only until the next run: its tab keeps the rows it has.
	fn detach_cursor(&mut self) {
		let Some(console) = self.link.cursor_console.take() else { return };
		if console == self.console_id() {
			self.detach_cursor_here();
		} else {
			self.with_console(console, Self::detach_cursor_here);
		}
	}

	/// [`Self::detach_cursor`] for the cursor of the active console.
	fn detach_cursor_here(&mut self) {
		let Some(id) = self.cursor_tab.take() else { return };
		let ran = self.with_tab(id, |a| {
			a.record_history(a.results.rows.len() as u64, None);
			a.results.open = false;
			a.results.detached = true;
		});
		if !ran {
			self.record_history_for(0, 0, None);
		}
	}

	/// Starts a run: the previous run's tabs go (pinned ones stay), and each statement gets a tab as it starts.
	/// A statement that came from the editor carries its start there, for marking an error in the text.
	fn start_run(&mut self, stmts: Vec<(String, Option<usize>)>) {
		if !self.ready_to_run() {
			return;
		}
		if self.link.phase == Phase::Disconnected && !stmts.is_empty() {
			// The console of a connection that is not connected: connect it (the keyring, or the prompt in the sidebar),
			// and run when the login is done.
			let name = self.link.conn.name.clone();
			self.start_link_here();
			self.link.open = true;
			self.link.run_on_connect = Some((self.console_id(), stmts));
			self.notice = Some(format!("Connecting to {name}, then running"));
			return;
		}
		if stmts.is_empty() {
			self.notice = Some("Nothing to run: no statement".to_owned());
			return;
		}
		if self.write_ok() && self.confirm_writes {
			let dialect = self.link.conn.kind.dialect();
			let classes: Vec<_> = stmts.iter().map(|(sql, _)| (sql, writeguard::classify(dialect, sql))).collect();
			let writes: Vec<_> = classes.iter().filter(|(_, c)| !c.read_only).collect();
			if let Some((sql, first)) = writes.first() {
				let mut verbs: Vec<String> = Vec::new();
				for (_, c) in &writes {
					if !verbs.contains(&c.verb) {
						verbs.push(c.verb.clone());
					}
				}
				self.pending_write = Some(PendingWrite {
					writes: writes.len(),
					verb: first.verb.clone(),
					first_line: writeguard::first_line(sql),
					verbs,
					stmts,
				});
				return;
			}
		}
		self.begin_run(stmts);
	}

	/// [`Self::start_run`] once any question was answered.
	fn begin_run(&mut self, stmts: Vec<(String, Option<usize>)>) {
		self.notice = None;
		self.detach_cursor();
		self.park();
		for gone in self.tabs.begin_run() {
			if let Some(ExportState::Running { cancel, .. }) = &gone.data.export {
				cancel.store(true, Ordering::Relaxed);
			}
		}
		self.unpark();
		let total = stmts.len();
		if total > 1 {
			self.notice = Some(format!("Running {total} statements"));
		}
		self.run = Some(Run::new(stmts.into(), total, None));
		self.start_next();
	}

	/// Sends the next statement of the run to the worker, in a tab of its own.
	fn start_next(&mut self) {
		let Some(run) = &mut self.run else { return };
		let Some((sql, at)) = run.queue.pop_front() else { return };
		run.started += 1;
		run.sets = 1;
		run.msg_tab = None;
		run.held.clear();
		let (n, follow, label) = (run.started, run.follow, run.label.clone());
		self.park();
		let dialect = self.link.conn.kind.dialect();
		let i = match label {
			Some(l) => self.tabs.push_labeled(&l, &sql, TabData::default()),
			None => self.tabs.push(dialect, n, &sql, TabData::default()),
		};
		if follow || self.tabs.items.len() == 1 {
			self.tabs.active = i;
		}
		self.unpark();
		self.run_tab = Some(self.tabs.items[i].meta.id);
		self.link.run_console = Some(self.console_id());
		let text = self.editor.text();
		let (sql_for_tab, now) = (sql.clone(), history::now_ms());
		self.in_run_tab(|a| {
			a.error_sql = sql_for_tab;
			a.error_at = at.map(|o| (o, text));
		});
		self.link.cur = Some(Cur { sql: sql.clone(), at: now });
		self.link.busy_since = Some(Instant::now());
		let database = self.link.database_of(self.consoles.list[self.consoles.active].database.as_deref());
		self.send(Command::Run { sql, database });
	}

	/// A statement of the run ended: start the next, or say the run is done.
	fn advance_run(&mut self) {
		let Some(r) = &self.run else { return };
		if r.queue.is_empty() {
			if r.total > 1 {
				self.notice = Some(format!("Ran {} statements", r.total));
			}
			self.run = None;
		} else {
			self.start_next();
		}
	}

	/// Ctrl+Enter: exactly the selection (split into its statements), else the statement at the caret.
	fn run(&mut self) {
		if !self.ready_to_run() {
			return;
		}
		self.run_native();
	}

	/// Whether a statement may start on the current connection. When it may not, say why, and bring the connection up
	/// if nothing has yet: a console is the intent to use it.
	fn ready_to_run(&mut self) -> bool {
		let name = self.link.conn.name.clone();
		match &self.link.phase {
			Phase::Ready => !self.busy(),
			// `start_run` connects first and then runs.
			Phase::Disconnected => true,
			Phase::Connecting => {
				self.notice = Some(format!("{name} is still connecting"));
				false
			}
			Phase::NeedPassword { .. } => {
				self.notice = Some(format!("{name} needs its password: the prompt is in the sidebar"));
				false
			}
			Phase::Failed(_) => {
				self.notice = Some(format!("{name} is not connected: Retry is in the sidebar"));
				false
			}
		}
	}

	/// [`Self::run`] after the checks that need a live connection.
	fn run_native(&mut self) {
		if self.native && !self.caret_sure {
			self.notice = Some(
				"Nothing run: after a mouse selection the caret position is unknown. Click in the statement or press an arrow key."
					.to_owned(),
			);
			return;
		}
		let chars = self.editor.chars().to_vec();
		let dialect = self.link.conn.kind.dialect();
		let u16 = |n: usize| chars[..n].iter().map(|c| c.len_utf16()).sum::<usize>();
		let (stmts, span) = if let Some((a, b)) = self.editor.selection() {
			// A selection is what the person chose to run: for SQL Server one batch (per `GO`), for PostgreSQL one
			// statement after another.
			let batches = sqlsplit::batches_in(dialect, &chars, a, b);
			if batches.is_empty() {
				self.notice = Some("The selection holds no statement".to_owned());
				return;
			}
			(batches, (a, b))
		} else {
			let all = sqlsplit::statements(dialect, &chars);
			let Some(s) = sqlsplit::at_caret(&all, self.editor.cursor()) else {
				self.notice = Some("Nothing to run: the editor has no statement".to_owned());
				return;
			};
			(vec![sqlsplit::Batch { span: s, repeat: 1 }], (s.start, s.end))
		};
		self.flash = Some(Flash {
			from: u16(span.0),
			to: u16(span.1),
			text: self.editor.text(),
			until: Instant::now() + Duration::from_millis(1200),
		});
		self.start_run(batch_texts(&chars, &stmts));
	}

	/// Run all: every batch of the editor in order (SQL Server: split at `GO`; PostgreSQL: at `;`).
	fn run_all(&mut self) {
		let chars = self.editor.chars().to_vec();
		let batches = sqlsplit::batches(self.link.conn.kind.dialect(), &chars);
		self.start_run(batch_texts(&chars, &batches));
	}

	fn cancel(&mut self) {
		if !self.busy() || self.link.cancelling {
			return;
		}
		if let Some(c) = &self.link.canceller {
			self.link.cancelling = true;
			// A cancelled statement stops Run all too.
			if let Some(r) = &mut self.run {
				r.queue.clear();
			}
			let c = Arc::clone(c);
			// One round trip to the server; never on the UI thread.
			std::thread::spawn(move || {
				let _ = c.cancel();
			});
		}
	}

	/// The person picks tab `i`: it takes the view, and the run in progress stops following its own tabs.
	fn choose_tab(&mut self, i: usize) {
		if let Some(r) = &mut self.run {
			r.follow = false;
		}
		self.activate(i);
		if matches!(self.zone, Zone::Table | Zone::Card) {
			self.zone = Zone::Editor;
			self.focus = Some(FocusReq::Field(Field::Editor));
		}
	}

	/// Closes tab `i`. A running export in it is stopped.
	fn close_tab(&mut self, i: usize) {
		if i >= self.tabs.items.len() {
			return;
		}
		let id = self.tabs.items[i].meta.id;
		// The statement on the connection keeps running into a tab that is gone; its rows are dropped.
		if self.cursor_tab == Some(id) {
			self.detach_cursor();
		}
		self.park();
		if let Some(t) = self.tabs.close(i)
			&& let Some(ExportState::Running { cancel, .. }) = &t.data.export
		{
			cancel.store(true, Ordering::Relaxed);
		}
		self.unpark();
		if matches!(self.zone, Zone::Table | Zone::Card) {
			self.zone = Zone::Editor;
			self.focus = Some(FocusReq::Field(Field::Editor));
		}
	}

	fn toggle_native(&mut self) {
		self.native = !self.native;
		self.editor.deselect();
		self.caret_sure = true;
		prefs::save(prefs::Prefs { native_editing: self.native, confirm_writes: self.confirm_writes, ..prefs::load() });
		self.notice = Some(
			if self.native {
				"Mouse editing: click places the caret, ctrl+enter runs the statement at the caret"
			} else {
				"Select to run: shift+arrows select, ctrl+enter runs the selection (no mouse caret)"
			}
			.to_owned(),
		);
	}

	fn connect(&mut self) {
		if matches!(self.link.phase, Phase::NeedPassword { .. }) {
			self.send(Command::Password { password: self.link.password.text(), remember: self.link.remember });
			self.link.password.clear();
			self.link.phase = Phase::Connecting;
		}
	}

	// ---- sidebar: see sidebar_ui.rs -----------------------------------------------------------------------

	// ---- completion ---------------------------------------------------------------------------------------

	/// The candidates for the word at the caret, when the editor has the keys.
	fn completions(&self) -> Vec<Candidate> {
		let database = self.consoles.list[self.consoles.active].database.as_deref();
		let Some(cat) = self.link.catalog_for(database) else { return Vec::new() };
		if self.link.phase != Phase::Ready
			|| self.screen != Screen::Query
			|| self.zone != Zone::Editor
			|| self.export.as_ref().is_some_and(|e| matches!(e, ExportState::Prompt))
		{
			return Vec::new();
		}
		if self.editor.selection().is_some() {
			return Vec::new();
		}
		let sig = (self.editor.text(), self.editor.cursor());
		if self.comp_dismissed.as_ref() == Some(&sig) {
			return Vec::new();
		}
		completion::suggest(&sig.0, sig.1, cat)
	}

	/// New text or a new caret: start again at the first candidate, and forget a dismissal.
	fn sync_completion(&mut self) {
		let sig = (self.editor.text(), self.editor.cursor());
		if sig != self.comp_sig {
			self.comp_sel = 0;
			if self.comp_dismissed.as_ref() != Some(&sig) {
				self.comp_dismissed = None;
			}
			self.comp_sig = sig;
		}
	}

	fn accept_completion(&mut self) {
		let cands = self.completions();
		if let Some(c) = cands.get(self.comp_sel.min(cands.len().saturating_sub(1))) {
			self.editor.replace(c.from, c.to, &c.insert);
			self.zone = Zone::Editor;
			self.focus = Some(FocusReq::Field(Field::Editor));
		}
	}

	// ---- history ------------------------------------------------------------------------------------------

	/// The history entry shown at display index `i` (newest first).
	fn hist_entry(&self, i: usize) -> Option<&history::Entry> {
		let e = self.link.history.entries();
		e.len().checked_sub(1 + i).map(|k| &e[k])
	}

	fn hist_insert(&mut self) {
		let Some(sql) = self.hist_entry(self.hist_sel).map(|e| e.sql.clone()) else { return };
		let text = self.editor.text();
		if text.trim().is_empty() {
			self.editor.set_text(&format!("{sql};"));
		} else {
			let n = text.chars().count();
			self.editor.replace(n, n, &format!("\n\n{sql};"));
		}
		self.zone = Zone::Editor;
		self.set_screen(Screen::Query);
	}

	fn hist_run(&mut self) {
		let Some(sql) = self.hist_entry(self.hist_sel).map(|e| e.sql.clone()) else { return };
		if !self.ready_to_run() {
			return;
		}
		self.set_screen(Screen::Query);
		self.start_run(vec![(sql, None)]);
	}

	// ---- export -------------------------------------------------------------------------------------------

	fn export_open(&mut self) {
		if self.link.phase != Phase::Ready || matches!(self.export, Some(ExportState::Running { .. })) {
			return;
		}
		let Some(sql) = self.rows_sql.clone() else {
			self.notice = Some("Nothing to export: run a SELECT first".to_owned());
			return;
		};
		if !export::is_exportable(self.link.conn.kind.dialect(), &sql) {
			self.notice = Some("Only SELECT, WITH, VALUES and TABLE statements can be exported".to_owned());
			return;
		}
		let path = export::default_path(&self.link.conn.name, history::now_ms());
		self.export_path.clear();
		self.export_path.insert(&export::shorten_home(&path));
		self.export = Some(ExportState::Prompt);
		self.focus = Some(FocusReq::Field(Field::ExportPath));
	}

	fn export_go(&mut self) {
		let (Some(remote), Some(sql)) = (self.link.remote.clone(), self.rows_sql.clone()) else { return };
		let database = self.link.database_of(self.consoles.list[self.consoles.active].database.as_deref());
		let remote = remote.in_database(database.as_deref());
		if !matches!(self.export, Some(ExportState::Prompt)) {
			return;
		}
		let typed = self.export_path.text();
		if typed.trim().is_empty() {
			return;
		}
		let path = export::expand_home(&typed);
		let cancel = Arc::new(AtomicBool::new(false));
		let tag = (self.console_id() << 32) | self.live_tab_id().unwrap_or(0);
		export::spawn(
			remote,
			sql,
			path.clone(),
			self.link.events_tx.clone(),
			self.waker.clone(),
			Arc::clone(&cancel),
			tag,
		);
		self.export = Some(ExportState::Running {
			path,
			since: Instant::now(),
			progress: Progress { bytes: 0, rows: 0 },
			cancel,
		});
		self.focus = Some(FocusReq::Field(Field::Editor));
	}

	fn export_cancel(&mut self) {
		match &self.export {
			Some(ExportState::Running { cancel, .. }) => cancel.store(true, Ordering::Relaxed),
			Some(ExportState::Prompt) => {
				self.export = None;
				self.focus = Some(FocusReq::Field(Field::Editor));
			}
			_ => {}
		}
	}

	// ---- keys ---------------------------------------------------------------------------------------------

	/// Handles a key. Anything not recognised types into the focused field.
	fn on_key(&mut self, key: &Key) {
		if self.conn_ui.is_some() {
			self.conn_ui_key(key);
			return;
		}
		if self.chooser.is_some() {
			self.chooser_key(key);
			return;
		}
		self.key(key);
		self.sync_completion();
	}

	fn key(&mut self, key: &Key) {
		if chord(key, "q") {
			self.quit = true;
			return;
		}
		// A password prompt that has the keys takes them: Enter sends, Escape gives them back to the editor. Alt and
		// Ctrl chords are not typing: they stay the window's.
		if let Some(id) = self.pw_focus.clone() {
			let asking = self.link_of(&id).is_some_and(|l| matches!(l.phase, Phase::NeedPassword { .. }));
			let typing = !key.alt && (!(key.ctrl || key.meta) || chord(key, "z"));
			if asking && typing {
				if key.is("escape") {
					self.pw_focus = None;
					self.focus = Some(FocusReq::Field(Field::Editor));
				} else {
					self.with_link(&id, |a| {
						if key.is("enter") {
							a.connect();
						} else {
							edit_keys(&mut a.link.password, key, false);
						}
					});
				}
				return;
			}
			if !asking {
				self.pw_focus = None;
			}
		}
		self.ready_key(key);
	}

	fn ready_key(&mut self, key: &Key) {
		self.after_edit = false;
		if matches!(self.export, Some(ExportState::Prompt)) {
			if key.is("enter") {
				self.export_go();
			} else if key.is("escape") {
				self.export_cancel();
			} else {
				edit_keys(&mut self.export_path, key, false);
			}
			return;
		}
		if self.pending_write.is_some() {
			if key.is("enter") {
				self.update(Msg::WriteYes);
			} else if key.is("escape") {
				self.update(Msg::WriteNo);
			}
			return;
		}
		if self.confirming().is_some() {
			if key.is("enter") {
				self.update(Msg::CardYes);
			} else if key.is("escape") {
				self.card_confirm_cancel();
			}
			return;
		}
		if alt(key, "h") {
			self.set_screen(if self.screen == Screen::History { Screen::Query } else { Screen::History });
			return;
		}
		if self.screen == Screen::History {
			self.history_key(key);
			return;
		}
		if self.console_panel_key(key) || self.console_key(key) {
			return;
		}
		if (key.name == "enter" && (key.ctrl || key.meta) && !key.shift) || key.is("f5") {
			self.zone = Zone::Editor;
			self.focus = Some(FocusReq::Field(Field::Editor));
			self.run();
		} else if alt(key, "a") || (key.name == "enter" && (key.ctrl || key.meta) && key.shift) {
			self.run_all();
		} else if alt(key, "e") {
			self.export_open();
		} else if alt(key, "r") {
			let id = self.side_conn.clone().unwrap_or_else(|| self.link.id.clone());
			self.with_link(&id, Self::refresh_catalog);
		} else if alt(key, "y") {
			let id = self.side_conn.clone().unwrap_or_else(|| self.link.id.clone());
			self.update(Msg::SideSystem(id.to_string()));
		} else if alt(key, "b") {
			self.toggle_sidebar_zone();
		} else if alt(key, "]") {
			if let Some(i) = self.tabs.neighbour(1) {
				self.choose_tab(i);
			}
		} else if alt(key, "[") {
			if let Some(i) = self.tabs.neighbour(-1) {
				self.choose_tab(i);
			}
		} else if alt(key, "p") {
			self.tabs.toggle_pin(self.tabs.active);
		} else if alt(key, "w") {
			self.close_tab(self.tabs.active);
		} else if alt(key, "m") {
			self.toggle_native();
		} else if chord(key, "s") {
			self.card_save();
		} else if alt(key, "n") {
			self.card_new();
		} else if alt(key, "d") {
			self.card_delete_ask();
		} else if alt(key, "g") {
			if self.results.rows.is_empty() {
				return;
			}
			self.zone = Zone::Table;
			self.focus = Some(FocusReq::Blur);
			let at = self.rows.sel.unwrap_or(0);
			self.row_select(at);
		} else if chord(key, "l") {
			self.update(Msg::More);
		} else if key.is("escape") {
			self.escape();
		} else if self.zone == Zone::Table {
			self.table_key(key);
		} else if self.zone == Zone::Card {
			self.card_key(key);
		} else if self.zone == Zone::Sidebar {
			self.side_key(key);
		} else {
			self.editor_key(key);
		}
	}

	/// Escape backs out one layer: completion, a running statement, a card, the sidebar.
	fn escape(&mut self) {
		if !self.completions().is_empty() {
			self.comp_dismissed = Some((self.editor.text(), self.editor.cursor()));
		} else if self.zone == Zone::Editor && self.editor.selection().is_some() {
			self.editor.deselect();
		} else if self.busy() {
			self.cancel();
		} else if matches!(self.export, Some(ExportState::Running { .. })) {
			self.export_cancel();
		} else if matches!(self.export, Some(ExportState::Done { .. } | ExportState::Failed(_))) {
			self.export = None;
		} else if self.error.is_some() {
			self.error = None;
		} else if self.escape_rows() {
		} else if self.zone == Zone::Sidebar {
			self.zone = Zone::Editor;
			self.focus = Some(FocusReq::Field(Field::Editor));
		}
	}

	fn editor_key(&mut self, key: &Key) {
		let cands = self.completions();
		if !cands.is_empty() {
			let last = cands.len() - 1;
			let sel = self.comp_sel.min(last);
			match key.name.as_str() {
				"down" if !key.shift => {
					self.comp_sel = (sel + 1).min(last);
					return;
				}
				"up" if !key.shift => {
					self.comp_sel = sel.saturating_sub(1);
					return;
				}
				"tab" | "enter" if !key.shift && !key.ctrl && !key.alt && !key.meta => {
					self.comp_sel = sel;
					self.accept_completion();
					return;
				}
				"right" if !key.shift && !key.ctrl && !key.alt && !key.meta => {
					// → takes a completion that only continues the word, like a ghost.
					let typed: String = self.editor.chars()[cands[sel].from..cands[sel].to].iter().collect();
					if completion::ghost(&cands[sel], &typed).is_some() {
						self.comp_sel = sel;
						self.accept_completion();
						return;
					}
				}
				_ => {}
			}
		}
		if self.native
			&& (key.typed().is_some()
				|| (matches!(key.name.as_str(), "backspace" | "delete") && !(key.ctrl || key.alt || key.meta)))
		{
			// Typing and the deletes replace a native selection through an `edit`, never as keys: one that arrives as a
			// key found no selection, so the caret is where the program has it.
			self.caret_sure = true;
		}
		if let Some((motion, extend)) = nav_motion(key, 15) {
			if self.native
				&& matches!(key.name.as_str(), "left" | "right")
				&& !(key.shift || key.ctrl || key.alt || key.meta)
			{
				// A plain arrow that reaches the program found no selection to collapse (Tern would have eaten it).
				self.caret_sure = true;
			}
			self.editor.go(motion, extend);
			return;
		}
		if chord(key, "a") {
			self.editor.select_all();
			return;
		}
		if chord(key, "c") {
			self.pending_clip = self.editor.selected_text().or(self.pending_clip.take());
			return;
		}
		if chord(key, "x") {
			self.pending_clip = self.editor.cut().or(self.pending_clip.take());
			return;
		}
		edit_keys(&mut self.editor, key, true);
	}

	fn history_key(&mut self, key: &Key) {
		let n = self.link.history.entries().len();
		match key.name.as_str() {
			"down" | "j" => self.hist_sel = (self.hist_sel + 1).min(n.saturating_sub(1)),
			"up" | "k" => self.hist_sel = self.hist_sel.saturating_sub(1),
			"home" => self.hist_sel = 0,
			"end" => self.hist_sel = n.saturating_sub(1),
			"enter" => self.hist_run(),
			"i" => self.hist_insert(),
			"escape" => self.set_screen(Screen::Query),
			_ => {}
		}
	}

	/// Notices that ssh died after a tunnel was up, and ends a flash that ran its course.
	fn tick(&mut self) {
		self.poll_config();
		for l in std::iter::once(&mut self.link).chain(self.others.iter_mut()) {
			if let Some(t) = &mut l.tunnel
				&& t.state == TunnelState::Up
				&& !t.died
				&& t.watch.as_ref().is_some_and(|w| !w.alive())
			{
				t.died = true;
			}
		}
		if self.flash.as_ref().is_some_and(|f| Instant::now() >= f.until || f.text != self.editor.text()) {
			self.flash = None;
		}
		self.tick_consoles();
	}

	/// Everything the window remembers, written to its state file: which connections are expanded, which consoles are
	/// open and which has the keys, the console each connection had last and the sidebar's width (DEC-028).
	fn save_window(&self) {
		let name_of = |id: &ConnId| self.conn_name(id).to_owned();
		let open = |c: &consoles::Console| window::Open {
			conn: name_of(&c.conn),
			name: c.name.clone(),
			database: c.database.clone(),
		};
		let mut last: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
		for l in self.links() {
			if let Some(i) = self.consoles.latest_of(&l.id) {
				last.insert(l.conn.name.clone(), self.consoles.list[i].name.clone());
			}
		}
		let state = window::State {
			expanded: self.links().into_iter().filter(|l| l.open || l.was_open).map(|l| l.conn.name.clone()).collect(),
			consoles: self.consoles.list.iter().map(open).collect(),
			active: self.consoles.list.get(self.consoles.active).map(open),
			last,
			sidebar: Some(self.side_share),
			tree: self
				.links()
				.into_iter()
				.filter(|l| (l.open || l.was_open) && !l.expanded.is_empty())
				.map(|l| {
					let mut ids: Vec<String> = l.expanded.iter().cloned().collect();
					ids.sort();
					(l.conn.name.clone(), ids)
				})
				.collect(),
		};
		let _ = state.save_to(&self.roots.window);
	}

	/// Stops everything before the window goes: a running statement is cancelled, consoles are saved, exports are
	/// stopped and every worker is told to quit. Returns the workers to wait for.
	fn shutdown(&mut self) -> Vec<std::thread::JoinHandle<()>> {
		// Stop a running statement before leaving, so the server does not carry on for nobody.
		if self.busy() {
			self.cancel();
		}
		self.flush_all_consoles();
		self.park();
		for t in self
			.tabs
			.items
			.iter()
			.chain(self.consoles.list.iter().filter_map(|c| c.state.as_ref()).flat_map(|s| s.tabs.items.iter()))
		{
			if let Some(ExportState::Running { cancel, .. }) = &t.data.export {
				cancel.store(true, Ordering::Relaxed);
			}
		}
		if let Some(ExportState::Running { cancel, .. }) = &self.export {
			cancel.store(true, Ordering::Relaxed);
		}
		std::iter::once(&mut self.link).chain(self.others.iter_mut()).filter_map(Link::finish).collect()
	}
}

/// The index in a table row id (`r12`).
fn row_index(id: &str) -> Option<usize> {
	id.strip_prefix('r')?.parse().ok()
}

/// The index in a list item's id (`…items.12`).
fn item_index(item: &str) -> Option<usize> {
	item.rsplit('.').next()?.parse().ok()
}

/// The text of each batch, with where it starts in the editor, repeated for a `GO n`.
fn batch_texts(chars: &[char], batches: &[sqlsplit::Batch]) -> Vec<(String, Option<usize>)> {
	batches
		.iter()
		.flat_map(|b| {
			let text: String = chars[b.span.start..b.span.end].iter().collect();
			std::iter::repeat_n((text, Some(b.span.start)), b.repeat as usize)
		})
		.collect()
}

/// `1,234`.
fn format_count(n: u64) -> String {
	let s = n.to_string();
	let mut out = String::new();
	for (i, c) in s.chars().enumerate() {
		if i > 0 && (s.len() - i).is_multiple_of(3) {
			out.push(',');
		}
		out.push(c);
	}
	out
}

fn format_elapsed(d: Duration) -> String {
	let ms = d.as_millis();
	if ms >= 10_000 { format!("{:.1} s", d.as_secs_f64()) } else { format!("{ms} ms") }
}

/// `12.3 MB`.
fn format_bytes(n: u64) -> String {
	const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
	let mut v = n as f64;
	let mut u = 0;
	while v >= 1024.0 && u < UNITS.len() - 1 {
		v /= 1024.0;
		u += 1;
	}
	if u == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[u]) }
}

/// `LINE 2: select * frm t` and a caret line under the character `pos` (1-based) points at.
fn position_snippet(sql: &str, pos: usize) -> Option<String> {
	let chars: Vec<char> = sql.chars().collect();
	let at = pos.checked_sub(1)?.min(chars.len());
	let line_no = chars[..at].iter().filter(|c| **c == '\n').count() + 1;
	let start = chars[..at].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1);
	let end = chars[at..].iter().position(|c| *c == '\n').map_or(chars.len(), |i| at + i);
	let line: String = chars[start..end].iter().collect();
	let prefix = format!("LINE {line_no}: ");
	Some(format!("{prefix}{line}\n{}^", " ".repeat(prefix.chars().count() + (at - start))))
}

/// Whether `key` is Ctrl (or ⌘, which Tern reports for Ctrl on some platforms) with the letter `name`.
pub(crate) fn chord(key: &Key, name: &str) -> bool {
	key.name == name && (key.ctrl || key.meta) && !key.alt && !key.shift
}

/// Whether `key` is Alt with the letter `name`.
pub(crate) fn alt(key: &Key, name: &str) -> bool {
	key.name == name && key.alt && !key.ctrl && !key.meta
}

/// A caret move in the SQL editor, and whether it extends the selection (shift). Control or alt make word moves,
/// control on home and end the text's ends.
fn nav_motion(key: &Key, page: usize) -> Option<(Motion, bool)> {
	let ctrl = key.ctrl || key.meta;
	let word = ctrl || key.alt;
	let motion = match key.name.as_str() {
		"left" if word => Motion::WordLeft,
		"right" if word => Motion::WordRight,
		"left" => Motion::Left,
		"right" => Motion::Right,
		"up" => Motion::Up,
		"down" => Motion::Down,
		"home" if ctrl => Motion::TextStart,
		"end" if ctrl => Motion::TextEnd,
		"home" => Motion::Home,
		"end" => Motion::End,
		"page_up" => Motion::PageUp(page),
		"page_down" => Motion::PageDown(page),
		_ => return None,
	};
	Some((motion, key.shift))
}

/// `ESC ] 52 ; c ; <base64> BEL`: asks the terminal to put `text` on the clipboard.
fn osc52(text: &str) -> Vec<u8> {
	const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
	let mut out = b"\x1b]52;c;".to_vec();
	for chunk in text.as_bytes().chunks(3) {
		let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
		for i in 0..4 {
			if i <= chunk.len() {
				out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]);
			} else {
				out.push(b'=');
			}
		}
	}
	out.push(7);
	out
}

/// Applies a key to a text field. `multiline` fields take Enter and Tab; Up and Down move by line.
pub(crate) fn edit_keys(buf: &mut TextBuf, key: &Key, multiline: bool) {
	match key.name.as_str() {
		"backspace" => buf.backspace(),
		"delete" => buf.delete(),
		"left" if key.ctrl || key.alt => buf.word_left(),
		"right" if key.ctrl || key.alt => buf.word_right(),
		"left" => buf.left(),
		"right" => buf.right(),
		"home" => buf.home(),
		"end" => buf.end(),
		"up" if multiline => {
			buf.up();
		}
		"down" if multiline => {
			buf.down();
		}
		"enter" if multiline && !key.ctrl && !key.meta => buf.insert("\n"),
		"tab" if multiline && !key.shift => buf.insert("  "),
		"paste" => buf.insert(key.text.as_deref().unwrap_or_default()),
		"z" if chord(key, "z") => {
			buf.undo();
		}
		_ => {
			if let Some(text) = key.typed() {
				buf.insert(text);
			}
		}
	}
}

/// The SQL editor takes the height its region gives it and scrolls inside itself (keeping the caret in view), instead of
/// growing with its text: `maxLines` makes the field scroll and this makes its scroller as tall as the region.
const STYLE: &str = ".sf-editor.capped{display:flex;flex-direction:column;align-items:stretch;max-height:100%;position:relative}\n.sf-editor.capped .sf-ed-scroll{flex:1 1 0;min-height:0;max-height:none;overflow-y:auto;width:100%}\n.sf-editor.capped .sf-ed-mode{position:absolute;top:6px;right:10px}\n.sf-act .sf-editor{cursor:text}";

/// Runs the window until the person quits: every connection in `config` in the sidebar, and with `focus` (a
/// connection's name) that one expanded, connected and focused.
pub fn run(config: PathBuf, focus: Option<String>) -> Result<(), tern_sdk::Error> {
	let conns = config::load(&config).map_err(|e| tern_sdk::Error::Io(std::io::Error::other(e.to_string())))?;
	if conns.is_empty() {
		return Err(tern_sdk::Error::Io(std::io::Error::other(format!(
			"no connections in {}: run `tern-db add` to add one",
			config.display()
		))));
	}
	run_with(conns, config, focus)
}

/// [`run`] with the connections given: `tern-db open-file` shows one that is in no file. `config` is still the file the
/// add and manage screens write to.
pub fn run_with(conns: Vec<Connection>, config: PathBuf, focus: Option<String>) -> Result<(), tern_sdk::Error> {
	let options =
		Options::new().app("tern-db").version(env!("CARGO_PKG_VERSION")).feature(feature::EDIT).feature(feature::UNDO);
	let mut session = crate::stdio::connect::<Msg>(
		options,
		"tern-db draws through the Tern Surface Protocol: run it in a Tern pane.",
	)?;
	let title = focus.clone().unwrap_or_else(|| "Databases".to_owned());
	let sf: Surface = session.open(SurfaceOptions::screen().title(title).font(Font::Sans))?;
	session.stylesheet(sf, "tern-db", Some(&format!("{STYLE}\n{}", sidebar_ui::tint_css())))?;
	let mut app = App::new(conns, config, focus.as_deref(), session.waker(), Roots::user());
	session.render(sf, app.window_view())?;
	while !app.quit {
		// Wake often while something animates on a timer of ours.
		let wait = if app.flash.is_some() { 100 } else { 500 };
		match session.next(Some(Duration::from_millis(wait)))? {
			Some(Input::Key(key)) => app.on_key(&key),
			Some(Input::Msg(msg, _)) => app.update(msg),
			Some(Input::Event(_) | Input::Clipboard(_)) | None => {}
		}
		app.drain_events();
		app.tick();
		app.sync_completion();
		if let Some(text) = app.pending_clip.take() {
			session.write_raw(&osc52(&text))?;
		}
		session.render(sf, app.window_view())?;
		match app.take_focus() {
			Some(Some(id)) => session.focus(sf, Some(&id))?,
			Some(None) => session.focus(sf, None)?,
			None => {}
		}
	}
	let workers = app.shutdown();
	let (done_tx, done_rx) = channel();
	std::thread::spawn(move || {
		let _ = done_tx.send(workers.into_iter().any(|w| w.join().is_err()));
	});
	let worker_died = done_rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false);
	session.close()?;
	if worker_died {
		return Err(tern_sdk::Error::Io(std::io::Error::other("a database worker stopped unexpectedly")));
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	pub(super) fn conn(name: &str) -> Connection {
		Connection {
			name: name.to_owned(),
			kind: crate::config::Kind::Postgres,
			ssh: None,
			host: "localhost".to_owned(),
			port: 5432,
			database: "d".to_owned(),
			user: "u".to_owned(),
			read_only: true,
			sslmode: crate::config::SslMode::Disable,
			container: None,
			instance: None,
			auth: None,
			encrypt: None,
			trust_server_certificate: None,
			token_command: None,
			create: false,
			visibility: crate::config::Visibility::default(),
		}
	}

	/// A window of one connection, `tern-db unit test`, with nothing started.
	pub(super) fn app() -> App {
		app_of(&["tern-db unit test"])
	}

	/// A window of connections called `names`, none started, whose files are in a directory of its own.
	pub(super) fn app_of(names: &[&str]) -> App {
		let (roots, guard) = scratch();
		let config = roots.window.with_file_name("connections.toml");
		let mut a = App::new(names.iter().map(|n| conn(n)).collect(), config, None, None, roots);
		a.scratch = Some(guard);
		a
	}

	/// Removes the directory when the app that uses it is dropped.
	pub(super) struct Scratch(PathBuf);

	impl Drop for Scratch {
		fn drop(&mut self) {
			let _ = std::fs::remove_dir_all(&self.0);
		}
	}

	/// Directories of their own, so tests never touch the real ones.
	pub(super) fn scratch() -> (Roots, Scratch) {
		static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
		let n = N.fetch_add(1, Ordering::Relaxed);
		let dir = std::env::temp_dir().join(format!("tern-db-app-{}-{n}", std::process::id()));
		let roots =
			Roots { consoles: dir.join("consoles"), window: dir.join("window.json"), legacy: dir.join("workspace") };
		(roots, Scratch(dir))
	}

	/// Three tabs with a marker each; the first is live.
	fn app_with_three_tabs() -> App {
		let mut a = app();
		for n in 1..=3 {
			a.park();
			let i = a.tabs.push(crate::dialect::Dialect::Postgres, n, &format!("select {n}"), TabData::default());
			a.tabs.active = i;
			a.unpark();
			a.error_sql = format!("sql of {n}");
		}
		a.activate(0);
		a
	}

	#[test]
	fn switching_tabs_keeps_what_each_one_holds() {
		let mut a = app_with_three_tabs();
		assert_eq!(a.error_sql, "sql of 1");
		a.activate(2);
		assert_eq!(a.error_sql, "sql of 3");
		a.activate(1);
		assert_eq!(a.error_sql, "sql of 2");
		a.activate(0);
		assert_eq!(a.error_sql, "sql of 1");
	}

	#[test]
	fn working_on_another_tab_puts_the_live_one_back() {
		let mut a = app_with_three_tabs();
		let third = a.tabs.items[2].meta.id;
		let mut seen = String::new();
		assert!(a.with_tab(third, |t| {
			seen.clone_from(&t.error_sql);
			t.error_sql = "changed".to_owned();
		}));
		assert_eq!(seen, "sql of 3");
		assert_eq!((a.tabs.active, a.error_sql.as_str()), (0, "sql of 1"));
		a.activate(2);
		assert_eq!(a.error_sql, "changed");
		assert!(!a.with_tab(999, |_| unreachable!()));
	}

	#[test]
	fn closing_the_live_tab_shows_its_neighbour() {
		let mut a = app_with_three_tabs();
		a.activate(1);
		a.close_tab(1);
		assert_eq!(a.tabs.items.len(), 2);
		assert!(a.error_sql == "sql of 3" || a.error_sql == "sql of 1");
		let live = a.live_tab_id().unwrap();
		assert_eq!(a.tabs.items[a.tabs.active].meta.id, live);
		a.close_tab(0);
		a.close_tab(0);
		assert!(a.tabs.items.is_empty());
		assert!(a.error_sql.is_empty());
	}

	/// An app with an editor holding three statements, native editing on, ready to run.
	fn native_app() -> App {
		let mut a = app();
		a.native = true;
		a.link.phase = Phase::Ready;
		a.editor.set_text("select 11 as a;\nselect 22 as b;\nselect 33 as c;");
		a.editor.go(Motion::TextStart, false);
		a
	}

	/// What Tern sends when the caret moved without the program's keys: a zero-width `edit`.
	fn caret_edit(a: &mut App, at: usize) {
		let len = a.editor.len_utf16();
		a.update(Msg::Edit(Field::Editor, at, at, String::new(), at, len));
	}

	fn press(a: &mut App, name: &str, ctrl: bool) {
		a.ready_key(&Key { ctrl, ..Key::named(name) });
	}

	/// The statement a ctrl+enter would run now, or None when it refuses.
	fn run_now(a: &mut App) -> Option<String> {
		a.tabs = Tabs::default();
		a.run = None;
		a.link.busy_since = None;
		a.run_native();
		let i = a.tabs.items.len().checked_sub(1)?;
		Some(format!("{};", a.tabs.items[i].meta.sql))
	}

	#[test]
	fn native_mode_follows_the_caret_through_every_key_that_moves_it() {
		let mut a = native_app();
		// A click: Tern sends the new caret as an `edit`, then the click action.
		caret_edit(&mut a, 20);
		a.update(Msg::Pointer);
		assert!(a.caret_sure && a.editor.cursor() == 20);
		assert_eq!(run_now(&mut a).as_deref(), Some("select 22 as b;"));
		// Up, Down, Home and End are `edit` events too (Tern knows the soft-wrapped lines).
		for (at, expect) in
			[(3, "select 11 as a;"), (33, "select 33 as c;"), (16, "select 22 as b;"), (46, "select 33 as c;")]
		{
			caret_edit(&mut a, at);
			assert!(a.caret_sure);
			assert_eq!(run_now(&mut a).as_deref(), Some(expect), "caret at {at}");
		}
		// Left and Right, Ctrl+arrows, Ctrl+Home/End and the page keys reach the program as keys.
		a.editor.go(Motion::TextStart, false);
		for _ in 0..20 {
			press(&mut a, "right", false);
		}
		assert_eq!((a.editor.cursor(), run_now(&mut a).as_deref()), (20, Some("select 22 as b;")));
		press(&mut a, "left", false);
		assert_eq!(a.editor.cursor(), 19);
		press(&mut a, "right", true);
		assert!(a.editor.cursor() > 20, "ctrl+right moves by word");
		press(&mut a, "home", true);
		assert_eq!((a.editor.cursor(), run_now(&mut a).as_deref()), (0, Some("select 11 as a;")));
		press(&mut a, "end", true);
		assert_eq!(run_now(&mut a).as_deref(), Some("select 33 as c;"));
		press(&mut a, "page_up", false);
		assert_eq!(run_now(&mut a).as_deref(), Some("select 11 as a;"));
		press(&mut a, "page_down", false);
		assert_eq!(run_now(&mut a).as_deref(), Some("select 33 as c;"));
		// Typing at the caret, and undo of it.
		a.editor.go(Motion::TextStart, false);
		a.ready_key(&Key { text: Some("-- hi\n".into()), ..Key::named("x") });
		assert_eq!(a.editor.cursor(), 6);
		assert_eq!(run_now(&mut a).as_deref(), Some("select 11 as a;"));
		a.update(Msg::Undo(Field::Editor));
		assert!(a.caret_sure && a.editor.cursor() == 0 && !a.editor.text().starts_with("-- hi"));
	}

	#[test]
	fn after_a_mouse_gesture_that_may_have_selected_nothing_runs_until_the_caret_is_known_again() {
		let mut a = native_app();
		caret_edit(&mut a, 20);
		a.update(Msg::Pointer);
		assert!(run_now(&mut a).is_some());
		// A click that did not move the caret sends no `edit`: it may have been a drag or a double click.
		a.update(Msg::Pointer);
		assert!(!a.caret_sure);
		assert_eq!(run_now(&mut a), None, "nothing runs while the caret is uncertain");
		assert!(a.notice.as_deref().is_some_and(|n| n.contains("unknown")), "and it says why: {:?}", a.notice);
		// A plain arrow that reaches the program found no selection to collapse: the caret is known again.
		press(&mut a, "left", false);
		assert!(run_now(&mut a).is_some());
		// So does an `edit` (Tern collapsing a selection with an arrow sends one).
		a.update(Msg::Pointer);
		assert_eq!(run_now(&mut a), None);
		caret_edit(&mut a, 3);
		assert_eq!(run_now(&mut a).as_deref(), Some("select 11 as a;"));
		// Typing that arrives as keys found no selection either (Tern turns it into an `edit` over one).
		a.update(Msg::Pointer);
		a.ready_key(&Key { text: Some("x".into()), ..Key::named("x") });
		assert!(a.caret_sure);
		// An `edit` the program could not apply (keys in flight) says nothing about the caret.
		a.update(Msg::Edit(Field::Editor, 1, 1, String::new(), 1, 999));
		assert!(!a.caret_sure);
		assert_eq!(run_now(&mut a), None);
	}

	/// A writable, connected app.
	fn writable_app() -> App {
		let mut a = app();
		a.link.conn.read_only = false;
		a.link.phase = Phase::Ready;
		a
	}

	#[test]
	fn a_write_on_a_writable_session_waits_for_a_yes() {
		let mut a = writable_app();
		a.start_run(vec![("DELETE FROM \"Sets\" WHERE \"Year\" < 1995".to_owned(), None)]);
		assert!(a.tabs.items.is_empty(), "nothing ran yet");
		let p = a.pending_write.as_ref().expect("the strip asks");
		assert_eq!((p.verb.as_str(), p.writes), ("DELETE", 1));
		assert!(a.write_strip().is_some());
		// Esc cancels.
		a.ready_key(&Key::named("escape"));
		assert!(a.pending_write.is_none() && a.tabs.items.is_empty());
		// Enter runs it.
		a.start_run(vec![("UPDATE \"Sets\" SET \"Year\" = 1".to_owned(), None)]);
		a.ready_key(&Key::named("enter"));
		assert!(a.pending_write.is_none());
		assert_eq!(a.tabs.items.len(), 1);
		assert!(a.busy());
	}

	#[test]
	fn reads_run_without_asking_and_so_does_everything_when_it_cannot_write_or_the_switch_is_off() {
		let mut a = writable_app();
		a.start_run(vec![("SELECT * FROM \"Sets\" -- DELETE FROM x".to_owned(), None)]);
		assert!(a.pending_write.is_none() && a.tabs.items.len() == 1, "a SELECT is not asked about");
		// A read-only connection that was not unlocked: the server refuses writes, so there is nothing to confirm.
		let mut ro = app();
		ro.link.phase = Phase::Ready;
		ro.start_run(vec![("DELETE FROM t".to_owned(), None)]);
		assert!(ro.pending_write.is_none() && ro.tabs.items.len() == 1);
		// Unlocked for the session: the guard is on again.
		let mut unlocked = app();
		unlocked.link.phase = Phase::Ready;
		unlocked.link.unlocked = true;
		unlocked.start_run(vec![("DELETE FROM t".to_owned(), None)]);
		assert!(unlocked.pending_write.is_some());
		// `confirm_writes: false` in prefs.json turns it off.
		let mut off = writable_app();
		off.confirm_writes = false;
		off.start_run(vec![("DROP TABLE t".to_owned(), None)]);
		assert!(off.pending_write.is_none() && off.tabs.items.len() == 1);
	}

	#[test]
	fn run_all_asks_once_and_counts_the_writes() {
		let mut a = writable_app();
		a.editor.set_text("select 1;\ninsert into t values (1);\nselect 2;\nupdate t set a = 2;\ndelete from t;");
		a.run_all();
		let p = a.pending_write.as_ref().expect("asked");
		assert_eq!((p.stmts.len(), p.writes), (5, 3));
		assert_eq!(p.verbs, ["INSERT", "UPDATE", "DELETE"]);
		assert_eq!(p.verb, "INSERT", "the first write");
		assert!(a.tabs.items.is_empty());
		a.update(Msg::WriteYes);
		assert!(a.pending_write.is_none() && a.tabs.items.len() == 1, "the run started, once");
		// A script of reads does not ask.
		let mut b = writable_app();
		b.editor.set_text("select 1;\nselect 2;");
		b.run_all();
		assert!(b.pending_write.is_none() && b.run.is_some());
	}

	#[test]
	fn a_pending_write_is_dropped_when_the_console_changes() {
		let mut a = writable_app();
		a.start_run(vec![("delete from t".to_owned(), None)]);
		a.console_new();
		assert!(a.pending_write.is_none());
	}

	#[test]
	fn the_program_owned_mode_never_refuses_for_an_unknown_caret() {
		let mut a = native_app();
		a.native = false;
		a.caret_sure = false;
		a.editor.go(Motion::TextStart, false);
		assert!(run_now(&mut a).is_some());
	}

	#[test]
	fn navigation_keys_map_to_motions() {
		let key = |name: &str, shift: bool, ctrl: bool| Key { shift, ctrl, ..Key::named(name) };
		assert_eq!(nav_motion(&key("left", false, false), 15), Some((Motion::Left, false)));
		assert_eq!(nav_motion(&key("right", true, false), 15), Some((Motion::Right, true)));
		assert_eq!(nav_motion(&key("left", true, true), 15), Some((Motion::WordLeft, true)));
		assert_eq!(nav_motion(&key("home", false, false), 15), Some((Motion::Home, false)));
		assert_eq!(nav_motion(&key("end", true, true), 15), Some((Motion::TextEnd, true)));
		assert_eq!(nav_motion(&key("page_down", true, false), 15), Some((Motion::PageDown(15), true)));
		assert_eq!(nav_motion(&key("enter", false, false), 15), None);
	}

	#[test]
	fn the_clipboard_request_is_base64_in_an_osc_52() {
		assert_eq!(osc52("hi"), b"\x1b]52;c;aGk=\x07");
		assert_eq!(osc52("abc"), b"\x1b]52;c;YWJj\x07");
		assert_eq!(osc52("a"), b"\x1b]52;c;YQ==\x07");
		assert_eq!(osc52("é;"), b"\x1b]52;c;w6k7\x07");
	}

	#[test]
	fn the_caret_line_points_at_the_character() {
		let s = position_snippet("select 1\nfrm t", 12).unwrap();
		assert_eq!(s, "LINE 2: frm t\n          ^");
		assert_eq!(position_snippet("selec 1", 1).unwrap(), "LINE 1: selec 1\n        ^");
	}

	#[test]
	fn counts_sizes_and_durations_read_well() {
		assert_eq!(format_count(0), "0");
		assert_eq!(format_count(1000), "1,000");
		assert_eq!(format_count(1_234_567), "1,234,567");
		assert_eq!(format_elapsed(Duration::from_millis(12)), "12 ms");
		assert_eq!(format_elapsed(Duration::from_millis(12_340)), "12.3 s");
		assert_eq!(format_bytes(512), "512 B");
		assert_eq!(format_bytes(1536), "1.5 KB");
		assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
	}

	#[test]
	fn list_item_ids_end_in_their_index() {
		assert_eq!(item_index("main.body.side.rows.12"), Some(12));
		assert_eq!(item_index("layer.complete.items.0"), Some(0));
		assert_eq!(item_index("nope"), None);
	}

	#[test]
	fn only_ddl_tags_refresh_the_catalog() {
		for t in ["CREATE TABLE", "ALTER TABLE", "DROP INDEX", "COMMENT"] {
			assert!(changes_schema(t), "{t}");
		}
		for t in ["SELECT 5", "INSERT 0 1", "UPDATE 3", "SET", ""] {
			assert!(!changes_schema(t), "{t}");
		}
	}

	#[test]
	fn control_enter_does_not_type_a_newline() {
		let mut b = TextBuf::multiline();
		edit_keys(&mut b, &Key { ctrl: true, ..Key::named("enter") }, true);
		assert_eq!(b.text(), "");
		edit_keys(&mut b, &Key::named("enter"), true);
		assert_eq!(b.text(), "\n");
	}

	#[test]
	fn typed_text_and_paste_insert_and_ctrl_z_undoes() {
		let mut b = TextBuf::multiline();
		edit_keys(&mut b, &Key { text: Some("a".into()), ..Key::named("a") }, true);
		edit_keys(&mut b, &Key { text: Some("b\r\nc".into()), ..Key::named("paste") }, true);
		assert_eq!(b.text(), "ab\nc");
		edit_keys(&mut b, &Key { ctrl: true, ..Key::named("z") }, true);
		assert_eq!(b.text(), "a");
	}

	#[test]
	fn alt_chords_are_not_ctrl_chords() {
		assert!(alt(&Key { alt: true, ..Key::named("h") }, "h"));
		assert!(!alt(&Key { alt: true, ctrl: true, ..Key::named("h") }, "h"));
		assert!(!chord(&Key { alt: true, ctrl: true, ..Key::named("q") }, "q"));
		assert!(chord(&Key { meta: true, ..Key::named("q") }, "q"));
	}

	/// Two connections that are connected, A having the active console.
	fn two() -> App {
		let mut a = app_of(&["alpha", "beta"]);
		for id in [ConnId::of_name("alpha"), ConnId::of_name("beta")] {
			a.link_of_mut(&id).unwrap().phase = Phase::Ready;
		}
		a
	}

	#[test]
	fn a_peek_goes_to_the_active_console_of_that_connection_else_its_latest_else_a_new_one() {
		let mut a = two();
		let (alpha, beta) = (ConnId::of_name("alpha"), ConnId::of_name("beta"));
		assert_eq!(a.link.id, alpha);
		assert!(a.go_to_console_of(&alpha, None) && a.consoles.list.len() == 1, "the active console belongs to it");
		assert!(a.go_to_console_of(&beta, None));
		assert_eq!((a.consoles.list.len(), a.link.id.clone(), a.console_id()), (2, beta.clone(), 2), "a new one opens");
		a.console_new_for(&alpha, None);
		a.console_new_for(&beta, None);
		assert_eq!(a.consoles.list.len(), 4);
		a.switch_console(0);
		assert!(a.go_to_console_of(&beta, None));
		assert_eq!(a.console_id(), 4, "the one of B that had the keys last, not the first");
		assert_eq!(a.link.id, beta);
	}

	#[test]
	fn a_statement_on_one_connection_does_not_block_the_other_and_reports_into_its_own_console() {
		let mut a = two();
		let (alpha, beta) = (ConnId::of_name("alpha"), ConnId::of_name("beta"));
		a.start_run(vec![("select pg_sleep(5)".to_owned(), None)]);
		assert!(a.busy());
		let a_console = a.console_id();
		a.console_new_for(&beta, None);
		assert!(!a.busy(), "B has nothing running");
		assert!(a.ready_to_run(), "B may run while A is busy");
		a.start_run(vec![("select 1".to_owned(), None)]);
		assert!(a.busy() && a.link_of(&alpha).unwrap().busy_since.is_some());
		// A's result arrives while B's console is showing.
		a.on_event(&alpha, Event::Shape(Shape::default()));
		a.on_event(
			&alpha,
			Event::Finished(crate::driver::Completed { command: "SELECT 1".to_owned(), rows: 1, database: None }),
		);
		assert!(a.link_of(&alpha).unwrap().busy_since.is_none(), "A is free");
		assert!(a.busy(), "B is still running");
		assert_eq!(a.link.id, beta, "the link of the showing console is current again");
		a.switch_console(a.consoles.index_of(a_console).unwrap());
		assert!(a.results.have, "the console that ran it has the result");
	}

	#[test]
	fn new_console_goes_to_the_sidebar_selection_only_while_the_sidebar_has_the_keys() {
		let mut a = two();
		let beta = ConnId::of_name("beta");
		a.select_side(&beta, None);
		a.console_new();
		assert_eq!(a.link.id, beta);
		a.zone = Zone::Editor;
		a.select_side(&ConnId::of_name("alpha"), None);
		a.zone = Zone::Editor;
		a.console_new();
		assert_eq!(a.link.id, beta, "the editor has the keys: the active console's connection");
	}

	#[test]
	fn the_window_comes_back_as_it_was_left() {
		let mut a = two();
		let beta = ConnId::of_name("beta");
		a.set_open(&beta, false);
		a.set_open(&ConnId::of_name("alpha"), true);
		a.console_new_for(&beta, None);
		a.side_share = 0.35;
		a.save_window();
		let roots = Roots {
			consoles: a.roots.consoles.clone(),
			window: a.roots.window.clone(),
			legacy: a.roots.legacy.clone(),
		};
		let b = App::new(vec![tests::conn("alpha"), tests::conn("beta")], a.config.clone(), None, None, roots);
		assert_eq!(b.consoles.list.len(), 2);
		assert_eq!(b.link.id, beta, "the console that had the keys is active");
		assert_eq!(b.side_share, 0.35);
		let alpha_link = b.link_of(&ConnId::of_name("alpha")).unwrap();
		assert!(alpha_link.was_open && !alpha_link.open && !alpha_link.started(), "restored, not connected");
		// A connection asked for by name is expanded and has its last console.
		let roots = Roots {
			consoles: a.roots.consoles.clone(),
			window: a.roots.window.clone(),
			legacy: a.roots.legacy.clone(),
		};
		let c = App::new(vec![tests::conn("alpha"), tests::conn("beta")], a.config.clone(), Some("alpha"), None, roots);
		assert!(c.link.open && c.link.id == ConnId::of_name("alpha") && c.link.started());
		drop(c);
	}

	fn roots_of(a: &App) -> Roots {
		Roots { consoles: a.roots.consoles.clone(), window: a.roots.window.clone(), legacy: a.roots.legacy.clone() }
	}

	#[test]
	fn a_restored_window_connects_nothing_until_a_connection_is_asked_for() {
		let (alpha, beta) = (ConnId::of_name("alpha"), ConnId::of_name("beta"));
		let seed = app_of(&["alpha", "beta"]);
		let state = window::State {
			expanded: vec!["alpha".into(), "beta".into()],
			tree: [("alpha".to_owned(), vec!["d\u{1f}Lego".to_owned(), "d\u{1f}Lego\u{1f}dbo".to_owned()])].into(),
			..window::State::default()
		};
		std::fs::create_dir_all(seed.roots.window.parent().unwrap()).unwrap();
		state.save_to(&seed.roots.window).unwrap();
		let conns = || vec![tests::conn("alpha"), tests::conn("beta")];
		let mut a = App::new_with(conns(), seed.config.clone(), None, None, roots_of(&seed), prefs::Prefs::default());
		for id in [&alpha, &beta] {
			let l = a.link_of(id).unwrap();
			assert!(l.was_open && !l.open && !l.started() && l.phase == Phase::Disconnected, "{id:?}");
		}
		assert_eq!(a.link_of(&alpha).unwrap().expanded.len(), 2, "what was open inside comes back");
		// Closing the window again keeps what was open: nothing was lost by not connecting.
		a.save_window();
		let kept = window::State::load_from(&a.roots.window);
		assert_eq!(
			(kept.expanded.clone(), kept.tree.get("alpha").map(Vec::len)),
			(vec!["alpha".into(), "beta".into()], Some(2))
		);
		// A click connects that one, and only that one; the hint goes.
		a.conn_click(&alpha);
		let (l, other) = (a.link_of(&alpha).unwrap(), a.link_of(&beta).unwrap());
		assert!(l.started() && l.open && !l.was_open && l.phase == Phase::Connecting);
		assert!(!other.started() && other.was_open);
		assert_eq!(l.expanded.len(), 2, "the inner expansion waits for the catalog");
		// Today's behaviour is a preference away.
		let seed2 = app_of(&["alpha", "beta"]);
		state.save_to(&seed2.roots.window).unwrap();
		let prefs = prefs::Prefs { reconnect_on_launch: true, ..prefs::Prefs::default() };
		let b = App::new_with(conns(), seed2.config.clone(), None, None, roots_of(&seed2), prefs);
		assert!(b.links().iter().all(|l| l.started() && l.open && !l.was_open));
	}

	#[test]
	fn running_in_a_console_of_a_disconnected_connection_connects_it_first_then_runs() {
		let mut a = app();
		a.link.conn.kind = config::Kind::Mssql;
		assert_eq!(a.link.phase, Phase::Disconnected);
		a.start_run(vec![("select 1".to_owned(), None)]);
		assert!(a.link.started() && a.link.open, "the connection is being made");
		assert!(a.run.is_none() && a.tabs.items.is_empty(), "nothing ran yet");
		assert!(a.link.run_on_connect.is_some());
		let id = a.link.id.clone();
		let target = crate::driver::Target::new(a.link.conn.clone(), None);
		struct Quiet;
		impl crate::driver::Canceller for Quiet {
			fn cancel(&self) -> Result<(), DbError> {
				Ok(())
			}
		}
		let connected = Event::Connected {
			version: "SQL Server".to_owned(),
			identity: None,
			canceller: Arc::new(Quiet),
			remote: Remote { target, password: None },
		};
		a.on_event(&id, connected);
		assert!(a.link.run_on_connect.is_none());
		assert_eq!(a.tabs.items.len(), 1, "the statement started, in a tab of its own");
		assert!(a.busy());
		// A login that fails drops what was waiting.
		let mut b = app();
		b.start_run(vec![("select 1".to_owned(), None)]);
		let id = b.link.id.clone();
		b.on_event(&id, Event::ConnectFailed(DbError::connection("refused")));
		assert!(b.link.run_on_connect.is_none() && b.tabs.items.is_empty());
		// So does closing the connection.
		let mut c = app();
		c.start_run(vec![("select 1".to_owned(), None)]);
		c.link.stop();
		assert!(c.link.run_on_connect.is_none());
	}

	fn labels(a: &App) -> Vec<String> {
		a.tabs.items.iter().map(|t| t.meta.label.clone()).collect()
	}

	fn page(done: bool) -> Event {
		let p = crate::driver::Page { rows: Vec::new(), done, command: "SELECT 0".to_owned() };
		Event::Page { page: p, took: Duration::ZERO, capped: false }
	}

	#[test]
	fn a_batch_with_two_result_sets_and_a_print_gets_a_tab_per_set_and_a_messages_tab_and_stays_busy_until_it_ends() {
		let mut a = app();
		a.link.phase = Phase::Ready;
		a.link.conn.kind = config::Kind::Mssql;
		let id = a.link.id.clone();
		a.start_run(vec![("EXEC dbo.TwoSets".to_owned(), None)]);
		a.on_event(&id, Event::Message(Message::Info("hello".to_owned())));
		a.on_event(&id, Event::Shape(Shape::default()));
		a.on_event(&id, page(true));
		assert!(a.busy(), "a finished set is not the end of the batch");
		a.on_event(&id, Event::NextResult(Shape::default()));
		a.on_event(&id, page(true));
		a.on_event(&id, Event::Message(Message::Rows(1)));
		a.on_event(
			&id,
			Event::Finished(crate::driver::Completed { command: "SELECT 1".to_owned(), rows: 1, database: None }),
		);
		assert!(!a.busy());
		assert_eq!(
			labels(&a),
			["1.1 · EXEC TwoSets", "1.2 · EXEC TwoSets", "Messages"],
			"sets in order, messages last"
		);
		let lines = |a: &mut App, i: usize| {
			a.activate(i);
			a.results.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>()
		};
		assert_eq!(lines(&mut a, 2), ["hello", "(1 row affected)"], "in run order");
		assert!(a.tabs.items[2].meta.messages && !a.tabs.items[0].meta.messages);
	}

	#[test]
	fn a_lone_row_count_makes_no_messages_tab_but_two_do() {
		let mut a = app();
		a.link.phase = Phase::Ready;
		a.link.conn.kind = config::Kind::Mssql;
		let id = a.link.id.clone();
		let done =
			|| Event::Finished(crate::driver::Completed { command: "UPDATE 1".to_owned(), rows: 1, database: None });
		a.start_run(vec![("UPDATE t SET a = 1".to_owned(), None)]);
		a.on_event(&id, Event::Message(Message::Rows(1)));
		a.on_event(&id, done());
		assert_eq!(a.tabs.items.len(), 1);
		a.start_run(vec![("UPDATE t SET a = 1 UPDATE t SET b = 2".to_owned(), None)]);
		a.on_event(&id, Event::Message(Message::Rows(1)));
		a.on_event(&id, Event::Message(Message::Rows(2)));
		a.on_event(&id, done());
		assert_eq!(a.tabs.items.len(), 2);
		assert!(a.tabs.items[1].meta.messages);
	}

	#[test]
	fn the_window_follows_the_connections_file_when_someone_else_changes_it() {
		let mut a = app();
		let name = a.link.conn.name.clone();
		crate::connedit::append(&a.config, &conn(&name)).unwrap();
		let poll = |a: &mut App| {
			a.config_polled = Instant::now() - Duration::from_secs(5);
			a.poll_config();
		};
		poll(&mut a);
		assert!(a.notice.is_none() && a.links().len() == 1, "a file that is new to the window is read, and it matches");
		// A choice of databases made in another window or an editor reaches this connection without ending its login.
		a.link.phase = Phase::Ready;
		crate::connedit::set_visibility(
			&a.config,
			&name,
			&crate::config::Visibility { databases: Some(vec!["x".to_owned()]), ..Default::default() },
		)
		.unwrap();
		poll(&mut a);
		assert_eq!(a.link.conn.visibility.databases, Some(vec!["x".to_owned()]));
		assert_eq!(a.link.phase, Phase::Ready, "only what is shown changed: the connection stays as it is");
		assert!(a.notice.is_none(), "{:?}", a.notice);
		// A connection added elsewhere appears in the sidebar.
		crate::connedit::append(&a.config, &conn("second")).unwrap();
		poll(&mut a);
		assert_eq!(a.links().len(), 2);
		// A file with no connection in it is said once and does not end the window.
		std::fs::write(&a.config, "# emptied\n").unwrap();
		poll(&mut a);
		assert!(!a.quit && a.links().len() == 2);
		assert!(a.notice.as_deref().is_some_and(|n| n.contains("no connections")), "{:?}", a.notice);
		// Looking again at a file that did not change reads nothing.
		a.notice = None;
		poll(&mut a);
		assert!(a.notice.is_none());
	}

	#[test]
	fn a_sqlite_file_connects_without_a_prompt_and_its_tables_fill_the_sidebar() {
		let dir = std::env::temp_dir().join(format!("tern-db-app-sqlite-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).unwrap();
		let file = dir.join("shop.db");
		let setup = rusqlite::Connection::open(&file).unwrap();
		setup
			.execute_batch(
				"CREATE TABLE orders (id INTEGER PRIMARY KEY, item TEXT); CREATE VIEW open_orders AS SELECT * FROM orders;",
			)
			.unwrap();
		drop(setup);
		let (roots, guard) = scratch();
		let config = roots.window.with_file_name("connections.toml");
		let c = Connection::file("shop", file.to_string_lossy(), true, false);
		let mut a = App::new(vec![c], config, None, None, roots);
		a.scratch = Some(guard);
		assert_eq!(a.link.where_text(), file.to_string_lossy());
		a.start_link_here();
		let deadline = Instant::now() + Duration::from_secs(20);
		while a.link.side_rows.len() < 2 && Instant::now() < deadline {
			a.drain_events();
			std::thread::sleep(Duration::from_millis(20));
		}
		assert_eq!(a.link.phase, Phase::Ready, "a file has no login to ask about: {:?}", a.link.phase);
		assert!(a.link.version.as_deref().is_some_and(|v| v.starts_with("SQLite 3.")));
		let labels = |a: &App| a.link.side_rows.iter().map(|r| (r.depth, r.label.clone())).collect::<Vec<_>>();
		assert_eq!(labels(&a), [(0, "shop.db".to_owned()), (1, "main".to_owned())], "the file, with its one schema");
		let schema = a.link.side_rows[1].id.clone();
		a.link.expanded.insert(schema);
		a.rebuild_side();
		assert_eq!(
			labels(&a).iter().skip(2).map(|(_, l)| l.as_str()).collect::<Vec<_>>(),
			["open_orders", "orders"],
			"views and tables of main"
		);
		let orders = a.link.side_rows.iter().find(|r| r.label == "orders").unwrap();
		assert_eq!(orders.detail, "table");
		a.link.stop();
		let _ = std::fs::remove_dir_all(&dir);
	}
}
