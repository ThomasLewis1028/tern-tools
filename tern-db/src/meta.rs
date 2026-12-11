//! The second connection: the schema catalog is read here, so the sidebar loads and refreshes while the first
//! connection is busy or holds a paused cursor.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use tern_sdk::Waker;

use crate::driver::{DbError, Driver, ErrorKind, Remote};
use crate::worker::Event;

/// What the UI asks of the catalog thread.
#[derive(Clone, Debug)]
pub enum MetaCommand {
	/// Read the catalog again.
	Refresh {
		/// Include the engine's own schemas (and databases).
		system: bool,
		/// The database (SQL Server); `None` is the connection's own.
		database: Option<String>,
	},
}

/// How long the catalog thread keeps its server session after the last load or refresh (DEC-041).
pub const IDLE: Duration = Duration::from_secs(30);

/// Starts the catalog thread. It reads the catalog once at once (without system schemas), then on each
/// refresh. It holds a server session only while it has work and for [`IDLE`] after: the next refresh connects
/// again. Dropping the returned sender ends it.
pub fn spawn(remote: Remote, events: Sender<Event>, waker: Option<Waker>) -> Sender<MetaCommand> {
	spawn_with(remote, events, waker, IDLE)
}

/// [`spawn`] with another idle time (the tests use a short one).
pub fn spawn_with(remote: Remote, events: Sender<Event>, waker: Option<Waker>, idle: Duration) -> Sender<MetaCommand> {
	let (tx, rx) = channel();
	let _ = tx.send(MetaCommand::Refresh { system: false, database: None });
	std::thread::Builder::new()
		.name("catalog".to_owned())
		.spawn(move || serve(&remote, &rx, &events, waker.as_ref(), idle))
		.expect("spawn the catalog thread");
	tx
}

fn serve(
	remote: &Remote,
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
	let mut driver: Option<Box<dyn Driver>> = None;
	loop {
		// With a session open, wait only `idle` for work: then let it go. The ssh tunnel is the worker's, not ours.
		let first = if driver.is_some() {
			match commands.recv_timeout(idle) {
				Ok(c) => c,
				Err(RecvTimeoutError::Timeout) => {
					driver = None;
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
			let result = load(remote, &mut driver, database.as_deref(), system);
			if !send(Event::Catalog(database, result)) {
				return;
			}
		}
	}
}

/// Reads the catalog, connecting first (or again, once, when the connection has gone away).
fn load(
	remote: &Remote,
	driver: &mut Option<Box<dyn Driver>>,
	database: Option<&str>,
	system: bool,
) -> Result<crate::catalog::Catalog, DbError> {
	for attempt in 0..2 {
		if driver.is_none() {
			*driver = Some(remote.connect()?);
		}
		match driver.as_mut().expect("connected").load_catalog(database, system) {
			Err(e) if e.kind == ErrorKind::Connection && attempt == 0 => *driver = None,
			other => return other,
		}
	}
	Err(DbError::connection("the catalog connection keeps failing"))
}
