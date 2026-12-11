//! CSV export of a statement's full result, on its own connection.
//!
//! The statement runs again as `COPY (<statement>) TO STDOUT WITH (FORMAT csv, HEADER)` in a READ ONLY
//! transaction, so the file always holds every row (not the capped page on screen) and can never write.
//! The file is created with mode 0600 and never overwritten.

use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use tern_sdk::Waker;

use crate::dialect::Dialect;
use crate::driver::{Progress, Remote};
use crate::sqlsplit::leading_words;
use crate::value::civil_from_unix_ms;
use crate::worker::Event;

/// What an export thread reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportEvent {
	/// Bytes and rows written so far.
	Progress(Progress),
	/// It finished (or was cancelled: the file is then gone).
	Done {
		/// Where it went.
		path: PathBuf,
		/// Bytes in the file.
		bytes: u64,
		/// Data rows in the file.
		rows: u64,
		/// How long it took.
		took: Duration,
		/// The person stopped it.
		cancelled: bool,
	},
	/// It failed; the text says why.
	Failed(String),
}

/// Whether `sql` is a statement that can be exported: it reads and produces rows.
pub fn is_exportable(dialect: Dialect, sql: &str) -> bool {
	matches!(leading_words(dialect, sql, 1).first().map(String::as_str), Some("SELECT" | "WITH" | "VALUES" | "TABLE"))
}

/// `~/Downloads/<connection>-<UTC timestamp>.csv`.
pub fn default_path(connection: &str, now_ms: u64) -> PathBuf {
	let (y, mo, d, h, mi, s) = civil_from_unix_ms(now_ms);
	let slug: String = connection
		.chars()
		.map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
		.collect::<String>()
		.split('-')
		.filter(|p| !p.is_empty())
		.collect::<Vec<_>>()
		.join("-");
	let home = crate::paths::home().unwrap_or_else(|| PathBuf::from("."));
	home.join("Downloads")
		.join(format!("{}-{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}.csv", if slug.is_empty() { "export" } else { &slug }))
}

/// A path as typed: `~` and `~/…` mean the home directory.
pub fn expand_home(typed: &str) -> PathBuf {
	let typed = typed.trim();
	let home = crate::paths::home;
	match typed.strip_prefix("~/").or_else(|| typed.strip_prefix("~\\")) {
		Some(rest) => home().map_or_else(|| PathBuf::from(typed), |h| h.join(rest)),
		None if typed == "~" => home().unwrap_or_else(|| PathBuf::from(typed)),
		None => PathBuf::from(typed),
	}
}

/// Shows a path with the home directory as `~`.
pub fn shorten_home(path: &Path) -> String {
	if let Some(home) = crate::paths::home()
		&& let Ok(rest) = path.strip_prefix(&home)
	{
		return format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display());
	}
	path.display().to_string()
}

fn create_new(path: &Path) -> std::io::Result<std::fs::File> {
	let mut o = std::fs::OpenOptions::new();
	o.write(true).create_new(true);
	#[cfg(unix)]
	{
		use std::os::unix::fs::OpenOptionsExt;
		o.mode(0o600);
	}
	o.open(path)
}

/// Starts the export on its own thread and connection. `cancel` stops it; `tag` (the result tab it belongs to) comes
/// back with every event.
pub fn spawn(
	remote: Remote,
	sql: String,
	path: PathBuf,
	events: Sender<Event>,
	waker: Option<Waker>,
	cancel: Arc<AtomicBool>,
	tag: u64,
) {
	std::thread::Builder::new()
		.name("export".to_owned())
		.spawn(move || {
			let send = |e: ExportEvent| {
				let _ = events.send(Event::Export(tag, e));
				if let Some(w) = &waker {
					w.wake();
				}
			};
			let started = Instant::now();
			let outcome = run(&remote, &sql, &path, &cancel, started, &send);
			send(match outcome {
				Ok((progress, cancelled)) => ExportEvent::Done {
					path,
					bytes: progress.bytes,
					rows: progress.rows,
					took: started.elapsed(),
					cancelled,
				},
				Err(message) => ExportEvent::Failed(message),
			});
		})
		.expect("spawn the export thread");
}

fn run(
	remote: &Remote,
	sql: &str,
	path: &Path,
	cancel: &AtomicBool,
	started: Instant,
	send: &dyn Fn(ExportEvent),
) -> Result<(Progress, bool), String> {
	if !is_exportable(remote.target.connection.kind.dialect(), sql) {
		return Err("Only SELECT, WITH, VALUES and TABLE statements can be exported.".to_owned());
	}
	let sql = sql.trim().trim_end_matches(';').trim_end();
	let mut driver = remote.connect().map_err(|e| e.message.clone())?;
	let file = create_new(path).map_err(|e| {
		if e.kind() == std::io::ErrorKind::AlreadyExists {
			format!("{} already exists; tern-db does not overwrite files.", path.display())
		} else {
			format!("cannot create {}: {e}", path.display())
		}
	})?;
	let mut out = BufWriter::new(file);
	let mut last = (Instant::now(), Progress { bytes: 0, rows: 0 });
	let result = driver.export_csv(sql, &mut out, &mut |p| {
		last.1 = p;
		if last.0.elapsed() >= Duration::from_millis(100) {
			last.0 = Instant::now();
			send(ExportEvent::Progress(p));
		}
		!cancel.load(Ordering::Relaxed)
	});
	let _ = started;
	match result {
		Ok(done) if done.cancelled => {
			drop(out);
			let _ = std::fs::remove_file(path);
			Ok((Progress { bytes: done.bytes, rows: done.rows }, true))
		}
		Ok(done) => Ok((Progress { bytes: done.bytes, rows: done.rows }, false)),
		Err(e) => {
			drop(out);
			let _ = std::fs::remove_file(path);
			Err(e.message.clone())
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn is_exportable(sql: &str) -> bool {
		super::is_exportable(Dialect::Postgres, sql)
	}

	#[test]
	fn only_row_producing_reads_can_be_exported() {
		for ok in [
			"select 1",
			"  -- c\n SELECT 1",
			"with x as (select 1) select * from x",
			"values (1)",
			"table users",
			"(select 1)",
		] {
			assert!(is_exportable(ok), "{ok}");
		}
		for no in [
			"insert into t values (1)",
			"update t set a=1",
			"delete from t",
			"create table t()",
			"drop table t",
			"",
			"explain select 1",
			"copy t to stdout",
		] {
			assert!(!is_exportable(no), "{no}");
		}
	}

	#[test]
	fn the_default_path_is_in_downloads_with_a_sortable_utc_stamp() {
		let p = default_path("klods (ds1)", 1_796_928_827_921);
		let name = p.file_name().unwrap().to_string_lossy().into_owned();
		assert!(name.starts_with("klods-ds1-") && name.ends_with(".csv"), "{name}");
		assert!(p.parent().unwrap().ends_with("Downloads"));
		let stamp = name.trim_start_matches("klods-ds1-").trim_end_matches(".csv");
		assert_eq!(stamp.len(), "20261210-190347".len());
		assert_eq!(&stamp[..8], "20261210");
	}

	#[test]
	fn tilde_means_home() {
		let home = crate::paths::home().unwrap();
		assert_eq!(expand_home("~/x.csv"), home.join("x.csv"));
		assert_eq!(expand_home(" /tmp/x.csv "), PathBuf::from("/tmp/x.csv"));
		assert_eq!(
			shorten_home(&home.join("Downloads").join("a.csv")),
			format!("~{0}Downloads{0}a.csv", std::path::MAIN_SEPARATOR)
		);
	}
}
