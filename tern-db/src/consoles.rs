//! Scratch consoles: each is a plain file, `$XDG_DATA_HOME/tern-db/consoles/<connection slug>/<name>.sql`, that Tern's
//! file editor can open too. This module is the files only (names, atomic saves, noticing that a file changed on
//! disk); which consoles are open is the window's state ([`crate::window`]), and the editor, results and tabs of a
//! console live in the app.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::paths;
use crate::registry::ConnId;

/// `$XDG_DATA_HOME/tern-db/consoles`: one directory per connection, named by its [`ConnId`].
pub fn root() -> PathBuf {
	paths::data_dir().join("consoles")
}

/// The name of the first console of a connection.
pub const FIRST: &str = "console";
/// The longest console name, in characters.
const MAX_NAME: usize = 60;

/// Why a console name was refused.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
	/// Nothing is left of it once it is cleaned.
	#[error("a console needs a name")]
	Empty,
	/// A console of that name exists.
	#[error("there is already a console named {0}")]
	Taken(String),
}

/// What a typed name becomes as a file name: no path separators, controls or leading dots, no `.sql` twice,
/// at most 60 characters. `Err(Empty)` when nothing is left.
pub fn clean_name(input: &str) -> Result<String, NameError> {
	let mut s: String = input
		.trim()
		.chars()
		.map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '\0') { '-' } else { c })
		.collect();
	if let Some(stem) = s.strip_suffix(".sql").or_else(|| s.strip_suffix(".SQL")) {
		s = stem.to_owned();
	}
	let s: String = s.trim().trim_start_matches('.').trim().chars().take(MAX_NAME).collect();
	let s = s.trim().to_owned();
	if s.is_empty() { Err(NameError::Empty) } else { Ok(s) }
}

/// The identity of a file's content as the file system shows it, cheap to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
	mtime: Option<SystemTime>,
	len: u64,
}

impl Stamp {
	fn of(meta: &fs::Metadata) -> Self {
		Self { mtime: meta.modified().ok(), len: meta.len() }
	}
}

/// A file as last read or written by us.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
	/// Its text.
	pub text: String,
	/// What the file system said of it then.
	pub stamp: Stamp,
}

impl Snapshot {
	/// Stands in for a file that could not be read or created: the console works, and saving keeps trying.
	pub fn unsaved() -> Self {
		Self { text: String::new(), stamp: Stamp { mtime: None, len: 0 } }
	}
}

/// What a console's file is now, against what was last seen.
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
	/// As last seen.
	Same,
	/// Different content: the new snapshot.
	Modified(Snapshot),
	/// The file is gone.
	Gone,
}

/// One connection's consoles directory.
#[derive(Clone, Debug)]
pub struct Store {
	dir: PathBuf,
}

impl Store {
	/// The consoles of connection `id` under `$XDG_DATA_HOME`: they belong to the connection, not to a window.
	pub fn for_conn(id: &ConnId) -> Self {
		Self::under(&root(), id)
	}

	/// The consoles of connection `id` in the consoles directory `root`.
	pub fn under(root: &Path, id: &ConnId) -> Self {
		Self::in_dir(root.join(id.as_str()))
	}

	/// The consoles in `dir`.
	pub fn in_dir(dir: PathBuf) -> Self {
		Self { dir }
	}

	/// The directory.
	pub fn dir(&self) -> &Path {
		&self.dir
	}

	/// The file of console `name`.
	pub fn path(&self, name: &str) -> PathBuf {
		self.dir.join(format!("{name}.sql"))
	}

	/// Whether console `name` exists.
	pub fn exists(&self, name: &str) -> bool {
		self.path(name).is_file()
	}

	/// The names of the consoles on disk, sorted.
	pub fn list(&self) -> Vec<String> {
		let mut names: Vec<String> = fs::read_dir(&self.dir)
			.into_iter()
			.flatten()
			.flatten()
			.filter_map(|e| {
				let name = e.file_name().to_string_lossy().into_owned();
				let stem = name.strip_suffix(".sql")?;
				(e.file_type().ok()?.is_file() && !stem.starts_with('.')).then(|| stem.to_owned())
			})
			.collect();
		names.sort_by_key(|n| n.to_lowercase());
		names
	}

	/// `base`, or `base 2`, `base 3`… when that file exists.
	pub fn unique(&self, base: &str) -> String {
		if !self.exists(base) {
			return base.to_owned();
		}
		(2..).map(|n| format!("{base} {n}")).find(|n| !self.exists(n)).unwrap_or_else(|| base.to_owned())
	}

	/// Reads console `name`.
	pub fn read(&self, name: &str) -> std::io::Result<Snapshot> {
		let p = self.path(name);
		let text = fs::read_to_string(&p)?;
		// The stamp after the read: a write in between shows as a change at the next check.
		Ok(Snapshot { stamp: Stamp::of(&fs::metadata(&p)?), text })
	}

	/// Writes console `name` atomically: a temporary file in the same directory, flushed, then renamed over the
	/// target, so a reader (Tern's file editor, a crash) never sees half a file. A new file is private to the user.
	pub fn write(&self, name: &str, text: &str) -> std::io::Result<Snapshot> {
		paths::private_dir(&self.dir)?;
		let target = self.path(name);
		let tmp = self.dir.join(format!(".{name}.sql.{}.tmp", std::process::id()));
		paths::replace_file(&tmp, &target, text)?;
		Ok(Snapshot { text: text.to_owned(), stamp: Stamp::of(&fs::metadata(&target)?) })
	}

	/// Compares the file with what was last seen: a stat first, the content only when that differs. A file touched
	/// without changing its text updates `known`'s stamp and reads as `Same`.
	pub fn check(&self, name: &str, known: &mut Snapshot) -> Change {
		let p = self.path(name);
		let Ok(meta) = fs::metadata(&p) else { return Change::Gone };
		let stamp = Stamp::of(&meta);
		if stamp == known.stamp {
			return Change::Same;
		}
		match self.read(name) {
			Ok(s) if s.text == known.text => {
				known.stamp = s.stamp;
				Change::Same
			}
			Ok(s) => Change::Modified(s),
			Err(_) => Change::Gone,
		}
	}

	/// Renames console `from` to the cleaned `to`; the new name, or why not.
	pub fn rename(&self, from: &str, to: &str) -> Result<String, RenameError> {
		let to = clean_name(to)?;
		if to == from {
			return Ok(to);
		}
		if self.exists(&to) {
			return Err(NameError::Taken(to).into());
		}
		fs::rename(self.path(from), self.path(&to))?;
		Ok(to)
	}

	/// Deletes console `name`'s file.
	pub fn delete(&self, name: &str) -> std::io::Result<()> {
		fs::remove_file(self.path(name))
	}
}

/// Why a rename failed.
#[derive(Debug, thiserror::Error)]
pub enum RenameError {
	/// The new name.
	#[error(transparent)]
	Name(#[from] NameError),
	/// The file system.
	#[error("cannot rename: {0}")]
	Io(#[from] std::io::Error),
}

/// Which consoles of a connection were open, in what order, and which one had the keys, as the per-connection
/// workspace files of before the window held several connections (DEC-022) say. They are only read, to seed a
/// connection whose consoles the window state does not know yet (DEC-028).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Workspace {
	/// Console names, in strip order.
	pub open: Vec<String>,
	/// The active one.
	pub active: Option<String>,
}

impl Workspace {
	/// Where the old workspace of connection `id` was kept.
	pub fn path(id: &ConnId) -> PathBuf {
		paths::state_dir().join("workspace").join(format!("{id}.json"))
	}

	pub fn load_from(p: &Path) -> Self {
		let Ok(text) = fs::read_to_string(p) else { return Self::default() };
		let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return Self::default() };
		let open = v
			.get("open")
			.and_then(|o| o.as_array())
			.map(|a| a.iter().filter_map(|n| n.as_str().map(str::to_owned)).collect())
			.unwrap_or_default();
		let active = v.get("active").and_then(|a| a.as_str()).map(str::to_owned);
		Self { open, active }
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn store(tag: &str) -> Store {
		let dir = std::env::temp_dir().join(format!("tern-db-consoles-{}-{tag}", std::process::id()));
		let _ = fs::remove_dir_all(&dir);
		Store::in_dir(dir.join("nested"))
	}

	fn cleanup(s: &Store) {
		let _ = fs::remove_dir_all(s.dir().parent().unwrap());
	}

	#[test]
	fn names_become_safe_file_names() {
		assert_eq!(clean_name("  scratch  "), Ok("scratch".to_owned()));
		assert_eq!(clean_name("a/b\\c:d"), Ok("a-b-c-d".to_owned()));
		assert_eq!(clean_name("report.sql"), Ok("report".to_owned()));
		assert_eq!(clean_name("..hidden"), Ok("hidden".to_owned()));
		assert_eq!(clean_name("../../etc/passwd"), Ok("-..-etc-passwd".to_owned()));
		assert_eq!(clean_name("Räksmörgås 2"), Ok("Räksmörgås 2".to_owned()));
		assert_eq!(clean_name("   "), Err(NameError::Empty));
		assert_eq!(clean_name("...sql"), Err(NameError::Empty));
		assert_eq!(clean_name(&"x".repeat(100)).unwrap().chars().count(), 60);
	}

	#[test]
	fn a_name_never_leaves_the_directory() {
		for evil in ["../x", "a/../../b", "/etc/passwd", "..", "."] {
			let n = clean_name(evil).unwrap_or_else(|_| "ok".into());
			assert!(!n.contains('/') && !n.starts_with('.'), "{evil} -> {n}");
		}
	}

	#[test]
	fn consoles_are_found_by_name_and_new_ones_get_free_names() {
		let s = store("list");
		assert!(s.list().is_empty(), "no directory yet");
		s.write("console", "select 1;").unwrap();
		s.write("Beta", "").unwrap();
		fs::write(s.dir().join("notes.txt"), "x").unwrap();
		fs::write(s.dir().join(".hidden.sql"), "x").unwrap();
		assert_eq!(s.list(), ["Beta", "console"]);
		assert_eq!(s.unique("console"), "console 2");
		s.write("console 2", "").unwrap();
		assert_eq!(s.unique("console"), "console 3");
		assert_eq!(s.unique("fresh"), "fresh");
		cleanup(&s);
	}

	#[test]
	fn a_save_replaces_the_file_whole_leaves_nothing_behind_and_is_private() {
		let s = store("atomic");
		let first = s.write("a", "one").unwrap();
		assert_eq!(first.text, "one");
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			assert_eq!(fs::metadata(s.path("a")).unwrap().permissions().mode() & 0o777, 0o600);
			// An existing file keeps the mode its owner gave it.
			fs::set_permissions(s.path("a"), fs::Permissions::from_mode(0o640)).unwrap();
		}
		s.write("a", "two\nlines\n").unwrap();
		assert_eq!(fs::read_to_string(s.path("a")).unwrap(), "two\nlines\n");
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			assert_eq!(fs::metadata(s.path("a")).unwrap().permissions().mode() & 0o777, 0o640);
		}
		let left: Vec<String> =
			fs::read_dir(s.dir()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
		assert_eq!(left, ["a.sql"], "no temporary file");
		// A failed write (the target is a directory) leaves no temporary file either.
		fs::create_dir(s.dir().join("d.sql")).unwrap();
		assert!(s.write("d", "x").is_err());
		assert!(fs::read_dir(s.dir()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
		cleanup(&s);
	}

	#[test]
	fn a_change_on_disk_is_noticed_and_our_own_save_is_not() {
		let s = store("change");
		let mut known = s.write("a", "select 1;").unwrap();
		assert_eq!(s.check("a", &mut known), Change::Same, "what we wrote");
		// Another program writes different text (a longer file, so the stamp differs whatever the clock says).
		fs::write(s.path("a"), "select 1;\nselect 2;\n").unwrap();
		match s.check("a", &mut known) {
			Change::Modified(now) => assert_eq!(now.text, "select 1;\nselect 2;\n"),
			other => panic!("{other:?}"),
		}
		// Touched without a change of content: the same, and the stamp is learnt.
		let mut known = s.read("a").unwrap();
		fs::write(s.path("a"), "select 1;\nselect 2;\n").unwrap();
		known.stamp.len += 1;
		assert_eq!(s.check("a", &mut known), Change::Same);
		assert_eq!(known.stamp, s.read("a").unwrap().stamp);
		fs::remove_file(s.path("a")).unwrap();
		assert_eq!(s.check("a", &mut known), Change::Gone);
		cleanup(&s);
	}

	#[test]
	fn renaming_refuses_a_taken_name_and_deleting_removes_the_file() {
		let s = store("rename");
		s.write("a", "1").unwrap();
		s.write("b", "2").unwrap();
		assert!(matches!(s.rename("a", "b"), Err(RenameError::Name(NameError::Taken(_)))));
		assert!(matches!(s.rename("a", " "), Err(RenameError::Name(NameError::Empty))));
		assert_eq!(s.rename("a", "c.sql").unwrap(), "c");
		assert_eq!(s.list(), ["b", "c"]);
		assert_eq!(s.read("c").unwrap().text, "1");
		s.delete("c").unwrap();
		assert_eq!(s.list(), ["b"]);
		cleanup(&s);
	}

	#[test]
	fn an_old_workspace_says_which_consoles_were_open_in_what_order() {
		let s = store("ws");
		let p = s.dir().join("ws.json");
		assert_eq!(Workspace::load_from(&p), Workspace::default());
		fs::create_dir_all(s.dir()).unwrap();
		fs::write(&p, r#"{"open": ["b", "console"], "active": "console"}"#).unwrap();
		let w = Workspace { open: vec!["b".into(), "console".into()], active: Some("console".into()) };
		assert_eq!(Workspace::load_from(&p), w);
		fs::write(&p, "[1").unwrap();
		assert_eq!(Workspace::load_from(&p), Workspace::default());
		cleanup(&s);
	}
}
