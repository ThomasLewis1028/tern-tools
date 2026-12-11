//! Query history: one JSONL file per connection, newest last, capped at [`CAP`] entries.
//!
//! Files live in `$XDG_STATE_HOME/tern-db/history/` (default `~/.local/state/tern-db/history/`), mode 0600 in a
//! 0700 directory. An entry holds the SQL, when it ran, how long it took, how many rows and whether it worked.
//! Never a password and never a bound value: `PASSWORD '…'` literals are redacted on the way in, and phase 3
//! records its `UPDATE`s with placeholders (`$1`) instead of values.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::dialect::Dialect;
use crate::sqlsplit::redact_passwords;

/// How many entries a connection keeps.
pub const CAP: usize = 1000;

/// One statement that ran.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
	/// The SQL text, passwords redacted.
	pub sql: String,
	/// When it started, milliseconds since the Unix epoch.
	pub at: u64,
	/// How long it took, in milliseconds.
	pub ms: u64,
	/// Rows it returned or affected.
	pub rows: u64,
	/// Whether it succeeded.
	pub ok: bool,
	/// Why it failed (the server's message), when it did.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub error: Option<String>,
}

impl Entry {
	/// An entry for `sql` with its text made safe to keep.
	pub fn new(dialect: Dialect, sql: &str, at: u64, ms: u64, rows: u64, error: Option<String>) -> Self {
		Self { sql: redact_passwords(dialect, sql.trim()), at, ms, rows, ok: error.is_none(), error }
	}
}

/// `$XDG_STATE_HOME/tern-db/history`.
pub fn dir() -> PathBuf {
	crate::paths::state_dir().join("history")
}

/// A file name for a connection: readable, and unique even when two names sanitise alike.
pub fn file_name(connection: &str) -> String {
	format!("{}.jsonl", crate::paths::slug(connection))
}

/// One connection's history file.
pub struct History {
	path: PathBuf,
	entries: Vec<Entry>,
}

impl History {
	/// Opens (and reads) `connection`'s history under the default directory.
	pub fn open(connection: &str) -> Self {
		Self::open_in(&dir(), connection)
	}

	/// Opens `connection`'s history under `dir`. A missing file is an empty history; a damaged line is skipped.
	pub fn open_in(dir: &Path, connection: &str) -> Self {
		let path = dir.join(file_name(connection));
		let entries = std::fs::read_to_string(&path)
			.map(|text| text.lines().filter_map(|l| serde_json::from_str::<Entry>(l).ok()).collect::<Vec<_>>())
			.unwrap_or_default();
		let mut h = Self { path, entries };
		if h.entries.len() > CAP {
			let drop = h.entries.len() - CAP;
			h.entries.drain(..drop);
		}
		h
	}

	/// The entries, oldest first.
	pub fn entries(&self) -> &[Entry] {
		&self.entries
	}

	/// Adds an entry and writes it. Over the cap, the oldest go and the file is rewritten.
	pub fn record(&mut self, entry: Entry) -> std::io::Result<()> {
		if entry.sql.is_empty() {
			return Ok(());
		}
		self.entries.push(entry);
		if self.entries.len() > CAP {
			let drop = self.entries.len() - CAP;
			self.entries.drain(..drop);
			return self.rewrite();
		}
		if let Some(parent) = self.path.parent() {
			create_private_dir(parent)?;
		}
		let mut f = private_options().append(true).create(true).open(&self.path)?;
		let line = serde_json::to_string(self.entries.last().expect("just pushed")).map_err(std::io::Error::other)?;
		writeln!(f, "{line}")
	}

	/// Writes the whole history through a temporary file, so a crash never leaves half of it.
	fn rewrite(&self) -> std::io::Result<()> {
		if let Some(parent) = self.path.parent() {
			create_private_dir(parent)?;
		}
		let tmp = self.path.with_extension("jsonl.tmp");
		{
			let mut f = private_options().write(true).create(true).truncate(true).open(&tmp)?;
			for e in &self.entries {
				writeln!(f, "{}", serde_json::to_string(e).map_err(std::io::Error::other)?)?;
			}
		}
		std::fs::rename(tmp, &self.path)
	}
}

fn private_options() -> std::fs::OpenOptions {
	#[cfg_attr(not(unix), allow(unused_mut))]
	let mut o = std::fs::OpenOptions::new();
	#[cfg(unix)]
	{
		use std::os::unix::fs::OpenOptionsExt;
		o.mode(0o600);
	}
	o
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
	#[cfg(unix)]
	{
		use std::os::unix::fs::DirBuilderExt;
		std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
	}
	#[cfg(not(unix))]
	{
		std::fs::create_dir_all(dir)
	}
}

/// Milliseconds since the Unix epoch, now.
pub fn now_ms() -> u64 {
	std::time::SystemTime::now()
		.duration_since(std::time::UNIX_EPOCH)
		.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn tmp(name: &str) -> PathBuf {
		let d = std::env::temp_dir().join(format!("tern-db-hist-{name}-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&d);
		d
	}

	fn entry(n: u64) -> Entry {
		Entry::new(Dialect::Postgres, &format!("select {n}"), 1_000 + n, 5, 1, None)
	}

	#[test]
	fn entries_persist_across_opens() {
		let d = tmp("persist");
		let mut h = History::open_in(&d, "klods (ds1)");
		h.record(entry(1)).unwrap();
		h.record(Entry::new(
			Dialect::Postgres,
			"select boom",
			2_000,
			9,
			0,
			Some("relation \"boom\" does not exist".into()),
		))
		.unwrap();
		let again = History::open_in(&d, "klods (ds1)");
		assert_eq!(again.entries().len(), 2);
		assert_eq!(again.entries()[0].sql, "select 1");
		assert!(again.entries()[0].ok);
		assert!(!again.entries()[1].ok);
		assert_eq!(again.entries()[1].error.as_deref(), Some("relation \"boom\" does not exist"));
		let _ = std::fs::remove_dir_all(&d);
	}

	#[test]
	fn the_file_keeps_only_the_last_thousand() {
		let d = tmp("cap");
		let mut h = History::open_in(&d, "c");
		for n in 0..(CAP as u64 + 25) {
			h.record(entry(n)).unwrap();
		}
		assert_eq!(h.entries().len(), CAP);
		let again = History::open_in(&d, "c");
		assert_eq!(again.entries().len(), CAP);
		assert_eq!(again.entries()[0].sql, "select 25");
		assert_eq!(again.entries().last().unwrap().sql, format!("select {}", CAP as u64 + 24));
		let lines = std::fs::read_to_string(d.join(file_name("c"))).unwrap().lines().count();
		assert!(lines <= CAP + 1, "{lines} lines on disk");
		let _ = std::fs::remove_dir_all(&d);
	}

	#[test]
	fn a_damaged_line_is_skipped_and_the_rest_read() {
		let d = tmp("damaged");
		let mut h = History::open_in(&d, "c");
		h.record(entry(1)).unwrap();
		let path = d.join(file_name("c"));
		let mut text = std::fs::read_to_string(&path).unwrap();
		text.push_str("{not json\n");
		std::fs::write(&path, text).unwrap();
		let mut h = History::open_in(&d, "c");
		h.record(entry(2)).unwrap();
		assert_eq!(History::open_in(&d, "c").entries().len(), 2);
		let _ = std::fs::remove_dir_all(&d);
	}

	#[test]
	fn passwords_never_reach_the_file() {
		let d = tmp("secret");
		let mut h = History::open_in(&d, "c");
		h.record(Entry::new(Dialect::Postgres, "ALTER ROLE bob PASSWORD 'hunter2'", 1, 1, 0, None)).unwrap();
		let text = std::fs::read_to_string(d.join(file_name("c"))).unwrap();
		assert!(!text.contains("hunter2"), "{text}");
		assert!(text.contains("PASSWORD '***'"));
		let _ = std::fs::remove_dir_all(&d);
	}

	#[cfg(unix)]
	#[test]
	fn files_are_private() {
		use std::os::unix::fs::PermissionsExt;
		let d = tmp("mode");
		let mut h = History::open_in(&d.join("nested"), "c");
		h.record(entry(1)).unwrap();
		let f = d.join("nested").join(file_name("c"));
		assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
		assert_eq!(std::fs::metadata(f.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
		let _ = std::fs::remove_dir_all(&d);
	}

	#[test]
	fn connections_get_distinct_files_and_blank_statements_are_ignored() {
		assert_ne!(file_name("a b"), file_name("a-b"));
		assert!(file_name("klods (ds1)").starts_with("klods-ds1-"));
		assert!(file_name("???").starts_with("connection-"));
		let d = tmp("blank");
		let mut h = History::open_in(&d, "c");
		h.record(Entry::new(Dialect::Postgres, "   ", 1, 1, 0, None)).unwrap();
		assert!(h.entries().is_empty());
		assert!(!d.exists());
	}
}
