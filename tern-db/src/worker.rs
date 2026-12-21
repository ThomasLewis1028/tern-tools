//! The worker thread: the tunnel, the login and every statement run here, so the UI thread never blocks.
//!
//! The UI sends [`Command`]s and reads [`Event`]s; each event wakes the UI's input wait.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tern_sdk::Waker;

use crate::catalog::Catalog;
use crate::config::Connection;
use crate::driver::{
	self, Canceller, Completed, DbError, ErrorKind, Follow, Message, Page, Remote, Request, Sessions, Shape, Sink,
	Target,
};
use crate::export::ExportEvent;
use crate::rowedit::EditDone;
use crate::secrets::{self, Source};
use crate::tunnel::{READY_TIMEOUT, Tunnel, Watch};

/// Rows per page: the first fetch and every "Load more".
pub const PAGE_SIZE: usize = 500;
/// Rows kept and drawn per statement. The table is one prop that is re-sent whole with every page, so an
/// ever-growing result would cost more with each "Load more"; past this the cursor is closed and the full
/// result is for the CSV export.
pub const DISPLAY_CAP: usize = 2000;

/// What the UI asks of the worker.
#[derive(Debug)]
pub enum Command {
	/// A password for the login prompt.
	Password {
		/// The password.
		password: String,
		/// Store it in the keyring once the login works.
		remember: bool,
	},
	/// Try the tunnel or the login again.
	Retry,
	/// Run a statement (a batch, for SQL Server) in `database`: on the session to it for PostgreSQL, on the one
	/// session after `USE` for SQL Server.
	Run {
		/// The SQL.
		sql: String,
		/// The database to run it in; `None` is the connection's own.
		database: Option<String>,
	},
	/// Fetch the next page of the open cursor.
	More,
	/// Lift the READ ONLY wrapper for the rest of this session. Nothing is written to the configuration.
	AllowWrites,
	/// Stop.
	Quit,
}

/// How the tunnel is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelState {
	/// ssh started, the port is not open yet.
	Starting,
	/// The local port accepts connections.
	Up,
	/// It did not come up; the text is what to show.
	Failed(String),
}

/// What the worker reports.
// A message in a channel, built once and moved once: boxing the catalog would only add a copy of every field.
#[allow(clippy::large_enum_variant)]
pub enum Event {
	/// A tunnel was started; the handle watches it.
	TunnelWatch(Watch),
	/// The tunnel changed state.
	Tunnel(TunnelState),
	/// The login needs a password from the person.
	NeedPassword {
		/// A password was tried and refused.
		rejected: bool,
		/// Where the refused password came from.
		source: Option<Source>,
	},
	/// Something worth showing that is not an error of the statement.
	Notice(String),
	/// The server's databases and the one the session is in, read without any catalog (DEC-044).
	Databases(Result<crate::catalog::DatabaseList, DbError>),
	/// The schemas of a database, listed for the picker.
	Schemas(String, Result<Vec<crate::catalog::SchemaName>, DbError>),
	/// The password the person asked to remember could not be stored in the keyring; the connection works, and the
	/// next one will ask again. The reason, for the connection's card.
	KeyringFailed(String),
	/// Connected.
	Connected {
		/// `PostgreSQL 17.2`.
		version: String,
		/// Whose Entra token logged in, when one did: "Signed in as tlewis2@company.com via Windows Azure CLI".
		identity: Option<String>,
		/// Cancels the running statement, on whichever session it runs.
		canceller: Arc<dyn Canceller>,
		/// What it takes to open more connections to this database.
		remote: Remote,
	},
	/// The connection could not be made.
	ConnectFailed(DbError),
	/// A statement began.
	Started,
	/// The columns of the result's first result set.
	Shape(Shape),
	/// A batch's next result set: its columns. The rows come as `Page`s, as for the first.
	NextResult(Shape),
	/// A message the server sent while the statement ran.
	Message(Message),
	/// A page of rows and how long fetching it took.
	Page {
		/// The rows.
		page: Page,
		/// Time since this fetch was asked for.
		took: Duration,
		/// The display cap was reached and the cursor closed with rows left unread.
		capped: bool,
	},
	/// The schema catalog of a database (`None`: the connection's own) was read (on its own connection).
	Catalog(Option<String>, Result<Catalog, DbError>),
	/// An export on its own connection reports.
	Export(u64, ExportEvent),
	/// The editing connection answers.
	Edit(EditDone),
	/// The statement finished.
	Finished(Completed),
	/// The statement failed or was cancelled.
	Failed {
		/// What the server said.
		error: DbError,
		/// Time since the statement began (or the last fetch).
		took: Duration,
	},
}

/// Starts the worker for `conn`. `waker` interrupts the UI's input wait after each event.
pub fn spawn(
	conn: Connection,
	commands: Receiver<Command>,
	events: Sender<Event>,
	waker: Option<Waker>,
) -> JoinHandle<()> {
	std::thread::Builder::new()
		.name("worker".to_owned())
		.spawn(move || {
			let read_only = AtomicBool::new(conn.read_only);
			Worker { conn, read_only, commands, events, waker, tunnel: None, cancel: Arc::new(Running::default()) }
				.run();
		})
		.expect("spawn the worker thread")
}

/// What a statement left behind.
enum Outcome {
	/// Ready for the next one.
	Continue,
	/// The connection is gone: log in again.
	Lost,
	/// The UI left.
	Quit,
}

/// Cancels the statement running now. PostgreSQL has a session per database and a cancel reaches only the session it
/// was made for, so the worker points this at the session each statement runs on; the UI keeps one handle for the
/// life of the connection.
#[derive(Default)]
struct Running(Mutex<Option<Arc<dyn Canceller>>>);

impl Running {
	fn set(&self, canceller: Box<dyn Canceller>) {
		*self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::from(canceller));
	}
}

impl Canceller for Running {
	fn cancel(&self) -> Result<(), DbError> {
		// Not held across the round trip to the server: the worker may start another statement meanwhile.
		let session = self.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
		session.map_or(Ok(()), |c| c.cancel())
	}
}

struct Worker {
	conn: Connection,
	/// Statements run READ ONLY: the connection is configured read-only and has not been unlocked.
	read_only: AtomicBool,
	commands: Receiver<Command>,
	events: Sender<Event>,
	waker: Option<Waker>,
	tunnel: Option<Tunnel>,
	/// What the UI cancels with.
	cancel: Arc<Running>,
}

impl Worker {
	/// False when the UI is gone.
	fn send(&self, event: Event) -> bool {
		let ok = self.events.send(event).is_ok();
		if let Some(w) = &self.waker {
			w.wake();
		}
		ok
	}

	fn run(mut self) {
		let Some(mut sessions) = self.connect() else { return };
		let mut next = None;
		loop {
			let command = match next.take() {
				Some(c) => c,
				None => match self.commands.recv() {
					Ok(c) => c,
					Err(_) => return,
				},
			};
			match command {
				Command::Run { sql, database } => match self.statement(&mut sessions, &sql, database, &mut next) {
					Outcome::Continue => {}
					Outcome::Quit => return,
					Outcome::Lost => {
						// The connection broke (or the tunnel died): log in again, then carry on. The other databases'
						// sessions go with it: they lived on the same connection path.
						let Some(s) = self.connect() else { return };
						sessions = s;
					}
				},
				Command::Quit => return,
				Command::AllowWrites => self.read_only.store(false, Ordering::Relaxed),
				Command::Password { .. } | Command::Retry | Command::More => {}
			}
		}
	}

	/// The tunnel, the password and the login, until connected. `None`: quit. Sessions to the other databases of a
	/// PostgreSQL server open when a statement first runs in one.
	fn connect(&mut self) -> Option<Sessions> {
		let mut found = secrets::find_password(&self.conn);
		for note in std::mem::take(&mut found.notes) {
			self.send(Event::Notice(note));
		}
		let mut password = found.password.take();
		let mut remember = false;
		loop {
			let via = match self.open_tunnel() {
				Ok(via) => via,
				Err(false) => return None,
				Err(true) => continue,
			};
			let target = Target::new(self.conn.clone(), via);
			match driver::connect(&target, password.as_ref().map(|(p, _)| p.as_str())) {
				Ok(driver) => {
					if remember && let Some((pw, _)) = &password {
						match secrets::keyring_set(&self.conn, pw) {
							Ok(()) => {
								self.send(Event::Notice(format!("password stored in {}", secrets::store_name())));
							}
							Err(e) => {
								self.send(Event::Notice(format!(
									"could not store the password in {}: {e}",
									secrets::store_name()
								)));
								self.send(Event::KeyringFailed(e));
							}
						}
					}
					let version = driver.server_version().to_owned();
					let identity = driver.identity().map(str::to_owned);
					self.cancel.set(driver.canceller());
					let canceller: Arc<dyn Canceller> = Arc::clone(&self.cancel) as Arc<dyn Canceller>;
					let remote = Remote { target, password: password.map(|(p, _)| p) };
					self.send(Event::Connected { version, identity, canceller, remote: remote.clone() });
					return Some(Sessions::with_first(remote, driver));
				}
				Err(e) if e.is_auth() && secrets::needs_password(&self.conn) => {
					let source = password.take().map(|(_, s)| s);
					// A stored password the server refused is stale: it is not offered again.
					if source == Some(Source::Keyring) {
						secrets::keyring_forget(&self.conn);
					}
					self.send(Event::NeedPassword { rejected: source.is_some(), source });
					loop {
						match self.commands.recv() {
							Ok(Command::Password { password: pw, remember: r }) => {
								password = Some((pw, Source::Prompt));
								remember = r;
								break;
							}
							Ok(Command::Quit) | Err(_) => return None,
							Ok(_) => {}
						}
					}
				}
				Err(e) => {
					self.send(Event::ConnectFailed(e));
					if !self.wait_retry() {
						return None;
					}
				}
			}
		}
	}

	/// Waits for Retry; false on Quit.
	fn wait_retry(&self) -> bool {
		loop {
			match self.commands.recv() {
				Ok(Command::Retry) => return true,
				Ok(Command::Quit) | Err(_) => return false,
				Ok(_) => {}
			}
		}
	}

	/// Makes sure the tunnel (if the connection has one) is up. Returns the address to dial instead of the
	/// configured one. `Err(true)`: failed, the person asked to retry; `Err(false)`: quit.
	fn open_tunnel(&mut self) -> Result<Option<(String, u16)>, bool> {
		// A container has no published port: its address on the host's network is asked for at every connect, because
		// it changes when the container is recreated (DEC-025). A tunnel made for the old address is not reused.
		let mut host = self.conn.host.clone();
		if let Some(container) = self.conn.container.clone() {
			self.tunnel = None;
			self.send(Event::Notice(format!("looking up the address of container {container}")));
			match crate::discover::container_ip(&crate::discover::Exec::new(self.conn.ssh.clone()), &container) {
				Ok(ip) => host = ip.to_string(),
				Err(why) => {
					self.send(Event::ConnectFailed(DbError::connection(format!(
						"Cannot reach container {container}: {why}"
					))));
					return Err(self.wait_retry());
				}
			}
		}
		let Some(alias) = self.conn.ssh.clone() else {
			// On this machine there is no tunnel: the container's address is dialled directly.
			return Ok(self.conn.container.as_ref().map(|_| (host, self.conn.port)));
		};
		if let Some(t) = &self.tunnel
			&& t.alive()
		{
			return Ok(Some(("127.0.0.1".to_owned(), t.port)));
		}
		self.tunnel = None;
		self.send(Event::Tunnel(TunnelState::Starting));
		let started = Tunnel::start(&alias, &host, self.conn.port);
		let tunnel = match started {
			Ok(t) => t,
			Err(e) => {
				self.send(Event::Tunnel(TunnelState::Failed(e.to_string())));
				return Err(self.wait_retry());
			}
		};
		let watch = tunnel.watch();
		self.send(Event::TunnelWatch(watch.clone()));
		let port = tunnel.port;
		match watch.wait_ready(READY_TIMEOUT) {
			Ok(()) => {
				self.tunnel = Some(tunnel);
				self.send(Event::Tunnel(TunnelState::Up));
				Ok(Some(("127.0.0.1".to_owned(), port)))
			}
			Err(e) => {
				drop(tunnel);
				self.send(Event::Tunnel(TunnelState::Failed(e.to_string())));
				Err(self.wait_retry())
			}
		}
	}

	/// Runs one statement on the session for `database`. A command that arrived while a cursor was paused is left in
	/// `next`.
	fn statement(
		&self,
		sessions: &mut Sessions,
		sql: &str,
		database: Option<String>,
		next: &mut Option<Command>,
	) -> Outcome {
		self.send(Event::Started);
		let read_only = self.read_only.load(Ordering::Relaxed);
		// SQL Server has no read-only transaction: the statement is looked at first (DEC-032).
		let dialect = self.conn.kind.dialect();
		if read_only && dialect.guards_client_side() {
			let class = crate::writeguard::classify(dialect, sql);
			if !class.read_only {
				let error = refusal(&class.verb);
				let alive = self.send(Event::Failed { error, took: Duration::ZERO });
				return if alive { Outcome::Continue } else { Outcome::Quit };
			}
		}
		// A batch may return several result sets, and the stream cannot be paused on one to read the next: T-SQL reads each
		// set to the display cap at once, so there is no "Load more" on SQL Server (DEC-037).
		// SQLite reads to the cap at once too: an open statement holds the file's read lock, which blocks other programs'
		// writes for as long as the person looks at the page.
		let page_size = if dialect == crate::dialect::Dialect::Postgres { PAGE_SIZE } else { DISPLAY_CAP };
		let request = Request { sql: sql.to_owned(), page_size, read_only, database };
		let driver = match sessions.session(request.database.as_deref()) {
			Ok(d) => d,
			Err(error) => {
				// No login to that database: a refusal is the statement's answer; a broken route is a lost connection.
				let lost = error.kind == ErrorKind::Connection;
				let alive = self.send(Event::Failed { error, took: Duration::ZERO });
				return if !alive {
					Outcome::Quit
				} else if lost {
					Outcome::Lost
				} else {
					Outcome::Continue
				};
			}
		};
		self.cancel.set(driver.canceller());
		let mut sink =
			WorkerSink { worker: self, started: Instant::now(), next: None, gone: false, total: 0, shapes: 0 };
		let result = driver.execute(&request, &mut sink);
		let took = sink.started.elapsed();
		let WorkerSink { next: pending, gone, .. } = sink;
		let mut lost = false;
		// A cursor the person walked away from (to run another statement) ends silently: the screen has moved on.
		let abandoned = matches!(pending, Some(Command::Run { .. }));
		let alive = match result {
			Ok(_) if abandoned => true,
			Ok(done) => self.send(Event::Finished(done)),
			Err(error) => {
				if error.kind == ErrorKind::Connection {
					// The first login's connection going is the whole connection going (log in again). Another
					// database's session is only dropped: the next statement there logs in to it again.
					if sessions.is_first(request.database.as_deref()) {
						lost = true;
					} else {
						sessions.lose(request.database.as_deref());
					}
				}
				self.send(Event::Failed { error, took })
			}
		};
		let quit = matches!(pending, Some(Command::Quit));
		*next = pending;
		if !alive || gone || quit {
			Outcome::Quit
		} else if lost {
			Outcome::Lost
		} else {
			Outcome::Continue
		}
	}
}

/// The error a read-only SQL Server connection answers a write with, without sending it.
fn refusal(verb: &str) -> DbError {
	let mut e = DbError::client(format!(
		"Refused: this connection is read-only, so the {} statement was not sent.",
		if verb.is_empty() { "write" } else { verb }
	));
	let info = e.info_mut();
	info.severity = "REFUSED".to_owned();
	info.hint = Some(
		"\"Allow writes this session\" lifts it. SQL Server cannot enforce read-only on the server: tern-db reads \
		 the statement first and runs the rest inside BEGIN TRAN … ROLLBACK, which is a guard, not a boundary. For real \
		 protection log in as a read-only user."
			.to_owned(),
	);
	e
}

struct WorkerSink<'a> {
	worker: &'a Worker,
	/// When the current fetch was asked for.
	started: Instant,
	/// A command that ended the pause.
	next: Option<Command>,
	gone: bool,
	/// Rows sent so far for the current result set.
	total: usize,
	/// Result sets begun in this statement.
	shapes: usize,
}

impl Sink for WorkerSink<'_> {
	fn shape(&mut self, shape: &Shape) {
		self.shapes += 1;
		self.total = 0;
		let event = if self.shapes == 1 { Event::Shape(shape.clone()) } else { Event::NextResult(shape.clone()) };
		self.worker.send(event);
	}

	fn message(&mut self, message: Message) {
		self.worker.send(Event::Message(message));
	}

	fn page(&mut self, page: Page) -> Follow {
		let done = page.done;
		let took = self.started.elapsed();
		self.total += page.rows.len();
		let capped = !done && self.total >= DISPLAY_CAP;
		if !self.worker.send(Event::Page { page, took, capped }) {
			self.gone = true;
			return Follow::Stop;
		}
		if done || capped {
			return Follow::Stop;
		}
		// The cursor stays open until the person loads more or moves on.
		loop {
			match self.worker.commands.recv() {
				Ok(Command::More) => {
					self.started = Instant::now();
					return Follow::More;
				}
				Ok(c @ (Command::Run { .. } | Command::Quit)) => {
					self.next = Some(c);
					return Follow::Stop;
				}
				Ok(Command::AllowWrites) => self.worker.read_only.store(false, Ordering::Relaxed),
				Ok(Command::Password { .. } | Command::Retry) => {}
				Err(_) => {
					self.gone = true;
					return Follow::Stop;
				}
			}
		}
	}
}
