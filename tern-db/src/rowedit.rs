//! The editing connection: describing a table and reading, updating, inserting and deleting single rows.
//!
//! A connection of its own (like the catalog's, DEC-006) so a row can be edited while the statement's cursor is
//! paused on the first connection. It connects when the first command arrives, and again if the connection has
//! gone away. A table is read and written on the session of its database (an OID means something in one database
//! only), as in [`Sessions`]. A write is never retried: after a connection error nobody knows whether it was applied, so the
//! person is told to reload the row.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use tern_sdk::Waker;

use crate::driver::{DbError, Driver, Edited, ErrorKind, Remote, Sessions};
use crate::edit::{RowData, TableInfo};
use crate::worker::Event;

/// What the UI asks of the editing thread. `id` comes back with the answer.
#[derive(Clone, Debug)]
pub enum EditCommand {
	/// Describe the table with this OID.
	Describe {
		/// Request id.
		id: u64,
		/// The database the OID is in; `None` is the connection's own.
		database: Option<String>,
		/// The table.
		oid: u32,
	},
	/// Read one row by key.
	Read {
		/// Request id.
		id: u64,
		/// The table.
		table: Arc<TableInfo>,
		/// Columns wanted (table column indexes).
		cols: Vec<usize>,
		/// Key values as text, in `table.key` order.
		key: Vec<String>,
	},
	/// Update one row.
	Update {
		/// Request id.
		id: u64,
		/// The table.
		table: Arc<TableInfo>,
		/// Columns to return.
		cols: Vec<usize>,
		/// Key values as text.
		key: Vec<String>,
		/// The row version the person edited.
		xmin: String,
		/// `(column, value)` to set.
		changes: Vec<(usize, Option<String>)>,
		/// Writes are allowed (the connection is read-write, or was unlocked for the session).
		write: bool,
	},
	/// Insert one row.
	Insert {
		/// Request id.
		id: u64,
		/// The table.
		table: Arc<TableInfo>,
		/// Columns to return.
		cols: Vec<usize>,
		/// `(column, value)` given; the rest take their defaults.
		values: Vec<(usize, Option<String>)>,
		/// Writes are allowed.
		write: bool,
	},
	/// Delete one row.
	Delete {
		/// Request id.
		id: u64,
		/// The table.
		table: Arc<TableInfo>,
		/// Key values as text.
		key: Vec<String>,
		/// The row version the person saw.
		xmin: String,
		/// Writes are allowed.
		write: bool,
	},
}

/// What a command produced.
#[derive(Clone, Debug)]
pub enum EditOutput {
	/// The table, described.
	Described(Arc<TableInfo>),
	/// The row as it is now; `None`: it is gone.
	Row(Option<RowData>),
	/// The updated row; `None`: nothing matched (a conflict).
	Updated(Option<RowData>),
	/// The inserted row.
	Inserted(RowData),
	/// Whether a row was deleted; `false`: nothing matched (a conflict).
	Deleted(bool),
}

/// The answer to one command.
#[derive(Clone, Debug)]
pub struct EditDone {
	/// The request id.
	pub id: u64,
	/// The statement with `$n` placeholders, for the history; `None` for reads.
	pub sql: Option<String>,
	/// How long it took.
	pub took: Duration,
	/// What it produced.
	pub result: Result<EditOutput, DbError>,
}

/// Starts the thread. Dropping the returned sender ends it.
pub fn spawn(remote: Remote, events: Sender<Event>, waker: Option<Waker>) -> Sender<EditCommand> {
	let (tx, rx) = channel();
	std::thread::Builder::new()
		.name("rowedit".to_owned())
		.spawn(move || serve(remote, &rx, &events, waker.as_ref()))
		.expect("spawn the editing thread");
	tx
}

fn serve(remote: Remote, commands: &Receiver<EditCommand>, events: &Sender<Event>, waker: Option<&Waker>) {
	let mut sessions = Sessions::new(remote);
	while let Ok(command) = commands.recv() {
		let done = run(&mut sessions, command);
		let ok = events.send(Event::Edit(done)).is_ok();
		if let Some(w) = waker {
			w.wake();
		}
		if !ok {
			return;
		}
	}
}

/// Runs one command on the session of its table's database, opening it first when there is none.
pub fn run(sessions: &mut Sessions, command: EditCommand) -> EditDone {
	let started = Instant::now();
	let (id, sql, result) = match command {
		EditCommand::Describe { id, database, oid } => {
			// Reads are safe to repeat: one new connection when the old one has gone away. SQL Server's one session
			// is moved to the database the OID belongs to; a PostgreSQL session is in it already.
			let r = with(sessions, database.as_deref(), true, |d| {
				let described = match database.as_deref() {
					Some(db) => d.use_database(db).and_then(|()| d.describe_table(oid)),
					None => d.describe_table(oid),
				};
				(None, described)
			})
			.1;
			(id, None, r.map(|t| EditOutput::Described(Arc::new(t))))
		}
		EditCommand::Read { id, table, cols, key } => {
			let r = with(sessions, table.database.as_deref(), true, |d| {
				let e = d.read_row(&table, &cols, &key);
				(None, e.result)
			})
			.1;
			(id, None, r.map(EditOutput::Row))
		}
		EditCommand::Update { id, table, cols, key, xmin, changes, write } => {
			let (sql, r) = with(sessions, table.database.as_deref(), false, |d| {
				edited(d.update_row(&table, &cols, &key, &xmin, &changes, write))
			});
			(id, sql, r.map(EditOutput::Updated))
		}
		EditCommand::Insert { id, table, cols, values, write } => {
			let (sql, r) = with(sessions, table.database.as_deref(), false, |d| {
				edited(d.insert_row(&table, &cols, &values, write))
			});
			(id, sql, r.map(EditOutput::Inserted))
		}
		EditCommand::Delete { id, table, key, xmin, write } => {
			let (sql, r) =
				with(sessions, table.database.as_deref(), false, |d| edited(d.delete_row(&table, &key, &xmin, write)));
			(id, sql, r.map(EditOutput::Deleted))
		}
	};
	EditDone { id, sql, took: started.elapsed(), result }
}

fn edited<T>(e: Edited<T>) -> (Option<String>, Result<T, DbError>) {
	(Some(e.sql), e.result)
}

/// Calls `f` on the session for `database`. A broken connection is dropped; with `retry` it is replaced once and `f`
/// runs again.
fn with<T>(
	sessions: &mut Sessions,
	database: Option<&str>,
	retry: bool,
	mut f: impl FnMut(&mut dyn Driver) -> (Option<String>, Result<T, DbError>),
) -> (Option<String>, Result<T, DbError>) {
	for attempt in 0..2 {
		let driver = match sessions.session(database) {
			Ok(d) => d,
			Err(e) => return (None, Err(e)),
		};
		let (sql, r) = f(driver);
		match r {
			Err(e) if e.kind == ErrorKind::Connection => {
				sessions.lose(database);
				if !(retry && attempt == 0) {
					return (sql, Err(e));
				}
			}
			other => return (sql, other),
		}
	}
	(None, Err(DbError::connection("the editing connection keeps failing")))
}
