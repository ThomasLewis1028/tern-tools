//! The second connection: the schema catalog is read here, so the sidebar loads and refreshes while the first
//! connection is busy or holds a paused cursor. PostgreSQL's catalog is one database's, so a database read here has
//! a session of its own, as in [`Sessions`].

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use tern_sdk::Waker;

use crate::catalog::{Catalog, DatabaseList, SchemaName, Scope};
use crate::driver::{DbError, ErrorKind, Remote, Sessions};
use crate::worker::Event;

/// What the UI asks of the catalog thread.
#[derive(Clone, Debug)]
pub enum MetaCommand {
	/// Read the catalog again: the schemas `scope` names, and nothing else.
	Refresh {
		/// What to cover.
		scope: Scope,
		/// The database; `None` is the connection's own.
		database: Option<String>,
	},
	/// List the databases of the server (and which one the session is in). No catalog is read.
	Databases,
	/// List the schemas of a database (the picker). Nothing inside them is read.
	Schemas {
		/// The database.
		database: String,
	},
}

/// How long the catalog thread keeps a server session after the last load or refresh that used it (DEC-041).
pub const IDLE: Duration = Duration::from_secs(30);

/// Starts the catalog thread. It lists the server's databases at once and does nothing else until asked: which catalogs
/// to read depends on what the person chose to show (DEC-044). It holds a server session only while it has work and for
/// [`IDLE`] after, each database's on its own: the next command connects again. Dropping the returned sender ends it.
pub fn spawn(remote: Remote, events: Sender<Event>, waker: Option<Waker>) -> Sender<MetaCommand> {
	spawn_with(remote, events, waker, IDLE)
}

/// [`spawn`] with another idle time (the tests use a short one).
pub fn spawn_with(remote: Remote, events: Sender<Event>, waker: Option<Waker>, idle: Duration) -> Sender<MetaCommand> {
	let (tx, rx) = channel();
	let _ = tx.send(MetaCommand::Databases);
	std::thread::Builder::new()
		.name("catalog".to_owned())
		.spawn(move || serve(remote, &rx, &events, waker.as_ref(), idle))
		.expect("spawn the catalog thread");
	tx
}

fn serve(
	remote: Remote,
	commands: &Receiver<MetaCommand>,
	events: &Sender<Event>,
	waker: Option<&Waker>,
	idle: Duration,
) {
	let send = |e: Event| {
		let ok = events.send(e).is_ok();
		if let Some(w) = waker {
			w.wake();
		}
		ok
	};
	let mut sessions = Sessions::new(remote);
	loop {
		// With a session open, wait only until the first goes idle: then let it go. The ssh tunnel is the worker's, not
		// ours.
		let first = if let Some(wait) = sessions.next_idle(idle) {
			match commands.recv_timeout(wait) {
				Ok(c) => c,
				Err(RecvTimeoutError::Timeout) => {
					sessions.drop_idle(idle);
					continue;
				}
				Err(RecvTimeoutError::Disconnected) => return,
			}
		} else {
			match commands.recv() {
				Ok(c) => c,
				Err(_) => return,
			}
		};
		// Several commands may have queued up: each is answered once, the catalog of a database with the latest scope
		// asked for it.
		let mut queue = vec![first];
		while let Ok(c) = commands.try_recv() {
			queue.push(c);
		}
		let mut refresh: Vec<(Option<String>, Scope)> = Vec::new();
		let (mut databases, mut schemas) = (false, Vec::<String>::new());
		for c in queue {
			match c {
				MetaCommand::Refresh { scope, database } => match refresh.iter_mut().find(|(d, _)| *d == database) {
					Some(slot) => slot.1 = scope,
					None => refresh.push((database, scope)),
				},
				MetaCommand::Databases => databases = true,
				MetaCommand::Schemas { database } => {
					if !schemas.contains(&database) {
						schemas.push(database);
					}
				}
			}
		}
		if databases {
			let result = list_databases(&mut sessions);
			if !send(Event::Databases(result)) {
				return;
			}
		}
		for (database, scope) in refresh {
			let result = load(&mut sessions, database.as_deref(), &scope);
			if !send(Event::Catalog(database, result)) {
				return;
			}
		}
		for database in schemas {
			let result = list_schemas(&mut sessions, &database);
			if !send(Event::Schemas(database, result)) {
				return;
			}
		}
	}
}

/// Runs `f` on the session of `database` (the connection's own for `None`), logging in first, or again once when the
/// connection has gone away.
fn on_session<T>(
	sessions: &mut Sessions,
	database: Option<&str>,
	f: impl Fn(&mut dyn crate::driver::Driver) -> Result<T, DbError>,
) -> Result<T, DbError> {
	for attempt in 0..2 {
		match f(sessions.session(database)?) {
			Err(e) if e.kind == ErrorKind::Connection && attempt == 0 => sessions.lose(database),
			other => return other,
		}
	}
	Err(DbError::connection("the catalog connection keeps failing"))
}

fn load(sessions: &mut Sessions, database: Option<&str>, scope: &Scope) -> Result<Catalog, DbError> {
	on_session(sessions, database, |d| d.load_catalog(database, scope))
}

fn list_databases(sessions: &mut Sessions) -> Result<DatabaseList, DbError> {
	on_session(sessions, None, |d| d.list_databases())
}

fn list_schemas(sessions: &mut Sessions, database: &str) -> Result<Vec<SchemaName>, DbError> {
	on_session(sessions, Some(database), |d| d.list_schemas(Some(database)))
}
