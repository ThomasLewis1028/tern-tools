//! One connection as the app holds it: the worker thread (which owns the ssh tunnel and the login), what the
//! login and the tunnel are doing, the editing and catalog helpers, the statement in flight, the history, and the
//! connection's section of the sidebar. Everything here belongs to a [`ConnId`]; the rest of [`App`] is the window
//! (consoles, results, the sidebar's frame).
//!
//! A window holds one `Link` for every configured connection (DEC-027). The link of the active console is
//! `App::link`, the others are parked in `App::others`; `App::with_link` and `App::use_link` swap them, so the code
//! that works on "the" connection never says which. A link costs nothing until it is started: it has no worker, no
//! tunnel and no threads while it is `Disconnected`.

use std::sync::mpsc::Receiver;
use std::thread::JoinHandle;

use super::*;
use crate::registry::ConnId;

/// A run held until its connection is up: the console that asked and its statements (with where each starts).
pub(super) type HeldRun = (u64, Vec<(String, Option<usize>)>);

pub(super) struct Link {
	/// What names the connection's files and, in a window of several, its events.
	pub id: ConnId,
	pub conn: Connection,
	/// Its place in the configuration: the order of the sidebar.
	pub order: usize,
	/// The sidebar section is open (the connection was expanded).
	pub open: bool,
	/// The connection was expanded when the window last closed and has not been connected since: it is shown as a
	/// disconnected row with a hint and its section comes back (with what was open in it) when it connects (DEC-040).
	pub was_open: bool,
	/// A run that asked for this connection while it was not connected: the console that asked and its statements.
	/// It starts when the login is done and is dropped when the login fails or the connection is closed.
	pub run_on_connect: Option<HeldRun>,
	/// Where the worker, the catalog thread, the editing thread and the exports of this connection report. A new
	/// pair is made at every start, so nothing a stopped worker still sends reaches the next one.
	pub events_tx: Sender<Event>,
	pub events: Receiver<Event>,
	/// To the worker; `None` while disconnected.
	pub commands: Option<Sender<Command>>,
	worker: Option<JoinHandle<()>>,
	pub phase: Phase,
	pub version: Option<String>,
	/// Whose Entra token logged in: "Signed in as … via …".
	pub identity: Option<String>,
	pub tunnel: Option<TunnelUi>,
	pub canceller: Option<Arc<dyn Canceller>>,
	pub remote: Option<Remote>,
	/// Writes were allowed for this session on a read-only connection.
	pub unlocked: bool,
	/// The editing connection's thread, once logged in.
	pub edit_tx: Option<Sender<EditCommand>>,
	/// Tables described so far, by database (`""` for an engine with one) and OID, which only means something within
	/// its database; forgotten when the schema changes.
	pub table_cache: HashMap<(String, u32), Arc<TableInfo>>,
	// The statement in flight (one at a time on each connection).
	/// When the running statement or fetch began.
	pub busy_since: Option<Instant>,
	pub cancelling: bool,
	/// The statement in flight, for the history.
	pub cur: Option<Cur>,
	/// The console the statement on the connection belongs to.
	pub run_console: Option<u64>,
	/// The console whose cursor is open on the connection.
	pub cursor_console: Option<u64>,
	pub history: History,
	/// The editor's share of the editor-over-results split of this connection's consoles.
	pub split: f64,
	// The login.
	pub password: TextBuf,
	pub remember: bool,
	/// Why the password the person asked to remember was not stored; shown in the card until it disconnects.
	pub keyring_failed: Option<String>,
	// The sidebar.
	/// The catalogs read so far, by database; `""` for an engine with one database per connection.
	pub catalogs: HashMap<String, Catalog>,
	/// Every database the login can open on the server, as of the last listing (DEC-044): what is shown is chosen from
	/// these.
	pub server_dbs: Vec<DatabaseName>,
	/// The database a console without one of its own works in (SQL Server: the login's default).
	pub default_database: Option<String>,
	/// Databases whose catalog has been asked for and has not come yet.
	pub db_loading: HashSet<String>,
	/// What each catalog (read or on its way) covers, so a changed choice of schemas reads it again.
	pub scopes: HashMap<String, Scope>,
	pub catalog_err: Option<String>,
	pub catalog_loading: bool,
	pub show_system: bool,
	pub meta: Option<Sender<MetaCommand>>,
	pub expanded: HashSet<String>,
	pub side_rows: Vec<sidebar::Row>,
	pub side_sel: Option<String>,
}

impl Link {
	/// A link for `conn` with nothing running: it connects when [`Link::start`] is called.
	pub(super) fn idle(conn: Connection, order: usize) -> Self {
		let (events_tx, events) = channel();
		let history = History::open(&conn.name);
		let split = layout::load(&conn.name).unwrap_or(layout::DEFAULT_SPLIT);
		Self {
			id: ConnId::of(&conn),
			conn,
			order,
			open: false,
			was_open: false,
			run_on_connect: None,
			events_tx,
			events,
			commands: None,
			worker: None,
			phase: Phase::Disconnected,
			version: None,
			identity: None,
			tunnel: None,
			canceller: None,
			remote: None,
			unlocked: false,
			edit_tx: None,
			table_cache: HashMap::new(),
			busy_since: None,
			cancelling: false,
			cur: None,
			run_console: None,
			cursor_console: None,
			history,
			split,
			password: TextBuf::single_line(),
			remember: false,
			keyring_failed: None,
			catalogs: HashMap::new(),
			server_dbs: Vec::new(),
			default_database: None,
			db_loading: HashSet::new(),
			scopes: HashMap::new(),
			catalog_err: None,
			catalog_loading: false,
			show_system: false,
			meta: None,
			expanded: HashSet::new(),
			side_rows: Vec::new(),
			side_sel: None,
		}
	}

	/// Whether a worker is (or was, and has not been stopped) behind this link.
	pub(super) fn started(&self) -> bool {
		self.commands.is_some()
	}

	/// The databases the sidebar lists, in the server's order: the ones chosen (or every one that is not the engine's
	/// own), whose catalogs are read.
	pub(super) fn shown_databases(&self) -> Vec<String> {
		self.conn
			.visibility
			.databases_shown(&self.server_dbs, self.show_system)
			.into_iter()
			.map(str::to_owned)
			.collect()
	}

	/// Whether `database` is one the sidebar shows.
	pub(super) fn shows_database(&self, database: &str) -> bool {
		self.conn.visibility.shows_database(&self.server_dbs, self.show_system, database)
	}

	/// What a read of `database`'s catalog covers: the schemas chosen for it, else every one that is not the engine's
	/// own (those too with the "System" toggle).
	pub(super) fn scope_of(&self, database: &str) -> Scope {
		match self.conn.visibility.schemas_of(database) {
			Some(chosen) => Scope::only(chosen.to_vec()),
			None => Scope { system: self.show_system, schemas: None },
		}
	}

	/// The catalog of `database` (`None`: the one a console without a database works in).
	pub(super) fn catalog_for(&self, database: Option<&str>) -> Option<&Catalog> {
		let key = database.or(self.default_database.as_deref()).unwrap_or("");
		self.catalogs.get(key)
	}

	/// The database a console bound to `database` works in: its own, else the connection's default; `None` for an
	/// engine with one database per connection.
	pub(super) fn database_of(&self, database: Option<&str>) -> Option<String> {
		database.map(str::to_owned).or_else(|| self.default_database.clone())
	}

	/// The state of a connection that is being made.
	fn begin(&mut self) {
		self.phase = Phase::Connecting;
		self.tunnel =
			self.conn.ssh.as_ref().map(|_| TunnelUi { state: TunnelState::Starting, watch: None, died: false });
	}

	/// Starts the worker: it brings the tunnel up and logs in on its own thread, reporting on this link's events.
	pub(super) fn start(&mut self, waker: Option<Waker>) {
		if self.started() {
			return;
		}
		self.was_open = false;
		let (commands, rx) = channel();
		self.worker = Some(worker::spawn(self.conn.clone(), rx, self.events_tx.clone(), waker));
		self.commands = Some(commands);
		self.begin();
	}

	/// Sends a command to the worker, when there is one.
	pub(super) fn send(&self, command: Command) {
		if let Some(c) = &self.commands {
			let _ = c.send(command);
		}
	}

	/// Stops the worker and everything that hangs off it, and leaves the link as if it had never connected. A
	/// statement that is running is cancelled first, so the server does not carry on for nobody. The worker is
	/// joined on a thread of its own: it ends the ssh tunnel when it goes.
	pub(super) fn stop(&mut self) {
		if self.busy_since.is_some()
			&& let Some(c) = &self.canceller
		{
			let c = Arc::clone(c);
			std::thread::spawn(move || {
				let _ = c.cancel();
			});
		}
		self.send(Command::Quit);
		self.commands = None;
		if let Some(h) = self.worker.take() {
			std::thread::spawn(move || {
				let _ = h.join();
			});
		}
		// A new channel: what the stopped threads still send goes nowhere.
		let (events_tx, events) = channel();
		self.events_tx = events_tx;
		self.events = events;
		self.phase = Phase::Disconnected;
		self.version = None;
		self.tunnel = None;
		self.canceller = None;
		self.remote = None;
		self.unlocked = false;
		self.edit_tx = None;
		self.meta = None;
		self.table_cache.clear();
		self.busy_since = None;
		self.cancelling = false;
		self.cur = None;
		self.run_console = None;
		self.cursor_console = None;
		self.password.clear();
		self.keyring_failed = None;
		self.run_on_connect = None;
		self.catalogs.clear();
		self.server_dbs.clear();
		self.default_database = None;
		self.db_loading.clear();
		self.scopes.clear();
		self.catalog_err = None;
		self.catalog_loading = false;
		self.side_rows.clear();
		self.side_sel = None;
	}

	/// Stops the worker at the end of the window and waits a little for it, so the ssh tunnel is gone when the
	/// program is.
	pub(super) fn finish(&mut self) -> Option<JoinHandle<()>> {
		self.send(Command::Quit);
		self.commands = None;
		self.worker.take()
	}

	/// The status as a tone and a word.
	pub(super) fn status(&self) -> (&'static str, &'static str) {
		match &self.phase {
			Phase::Disconnected => ("muted", "disconnected"),
			Phase::Connecting => ("pending", "connecting"),
			Phase::NeedPassword { .. } => ("pending", "password needed"),
			Phase::Ready => ("success", "connected"),
			Phase::Failed(_) => ("error", "not connected"),
		}
	}

	/// The place the connection is reached through, for a row: the ssh alias, or `container …`, or the host.
	pub(super) fn where_text(&self) -> String {
		let c = &self.conn;
		if c.kind.is_file() {
			return c.database.clone();
		}
		match (&c.ssh, &c.container) {
			(Some(alias), Some(_)) => format!("container · {alias}"),
			(None, Some(_)) => "container".to_owned(),
			(Some(alias), None) => alias.clone(),
			(None, None) => format!("{}:{}", c.host, c.port),
		}
	}
}
