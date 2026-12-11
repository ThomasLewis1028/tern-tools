//! The second connection: the schema catalog is read here, so the sidebar loads and refreshes while the first
//! connection is busy or holds a paused cursor. PostgreSQL's catalog is one database's, so a database read here has
//! a session of its own, as in [`Sessions`].

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use tern_sdk::Waker;

use crate::driver::{DbError, ErrorKind, Remote, Sessions};
use crate::worker::Event;

/// What the UI asks of the catalog thread.
#[derive(Clone, Debug)]
pub enum MetaCommand {
	/// Read the catalog again.
	Refresh {
		/// Include the engine's own schemas.
		system: bool,
		/// The database; `None` is the connection's own.
		database: Option<String>,
	},
}

/// How long the catalog thread keeps a server session after the last load or refresh that used it (DEC-041).
pub const IDLE: Duration = Duration::from_secs(30);

/// Starts the catalog thread. It reads the catalog once at once (without system schemas), then on each
/// refresh. It holds a server session only while it has work and for [`IDLE`] after, each database's on its own: the
/// next refresh connects again. Dropping the returned sender ends it.
pub fn spawn(remote: Remote, events: Sender<Event>, waker: Option<Waker>) -> Sender<MetaCommand> {
	spawn_with(remote, events, waker, IDLE)
}

/// [`spawn`] with another idle time (the tests use a short one).
pub fn spawn_with(remote: Remote, events: Sender<Event>, waker: Option<Waker>, idle: Duration) -> Sender<MetaCommand> {
	let (tx, rx) = channel();
	let _ = tx.send(MetaCommand::Refresh { system: false, database: None });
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
		// Several refreshes may have queued up: each database is read once, with the latest wish for system objects.
		let mut wanted: Vec<Option<String>> = Vec::new();
		let (mut system, mut queue) = (false, vec![first]);
		while let Ok(c) = commands.try_recv() {
			queue.push(c);
		}
		for MetaCommand::Refresh { system: s, database } in queue {
			system = s;
			if !wanted.contains(&database) {
				wanted.push(database);
			}
		}
		for database in wanted {
			let result = load(&mut sessions, database.as_deref(), system);
			if !send(Event::Catalog(database, result)) {
				return;
			}
		}
	}
}

/// Reads the catalog of `database` on its session, connecting first (or again, once, when the connection has gone
/// away).
fn load(sessions: &mut Sessions, database: Option<&str>, system: bool) -> Result<crate::catalog::Catalog, DbError> {
	for attempt in 0..2 {
		match sessions.session(database)?.load_catalog(database, system) {
			Err(e) if e.kind == ErrorKind::Connection && attempt == 0 => sessions.lose(database),
			other => return other,
		}
	}
	Err(DbError::connection("the catalog connection keeps failing"))
}
