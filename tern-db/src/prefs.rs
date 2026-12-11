//! Preferences of the person, not of a connection: `$XDG_STATE_HOME/tern-db/prefs.json`.

use std::path::{Path, PathBuf};

/// What is remembered between runs, for every connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefs {
	/// The SQL editor uses Tern's own editing: a click places the caret, a drag selects. Off, the program draws a
	/// selection it can see and run (DEC-016, DEC-019).
	pub native_editing: bool,
	/// A statement that may write asks first on a writable session (DEC-023). Set `false` in the file to turn it off.
	pub confirm_writes: bool,
	/// Connections that were expanded when the window closed connect again when it opens (DEC-040). Off: they come
	/// back as disconnected rows and connect when the person clicks one or runs a statement in one of its consoles.
	pub reconnect_on_launch: bool,
}

impl Default for Prefs {
	fn default() -> Self {
		Self { native_editing: true, confirm_writes: true, reconnect_on_launch: false }
	}
}

fn path() -> PathBuf {
	crate::paths::state_dir().join("prefs.json")
}

/// The saved preferences; defaults for anything missing or unreadable.
pub fn load() -> Prefs {
	load_from(&path())
}

/// Remembers `prefs`. A failure to write is not worth telling the person about.
pub fn save(prefs: Prefs) {
	let _ = save_to(&path(), prefs);
}

pub(crate) fn load_from(p: &Path) -> Prefs {
	let mut out = Prefs::default();
	let Ok(text) = std::fs::read_to_string(p) else { return out };
	let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else { return out };
	if let Some(on) = v.get("native_editing").and_then(serde_json::Value::as_bool) {
		out.native_editing = on;
	}
	if let Some(on) = v.get("confirm_writes").and_then(serde_json::Value::as_bool) {
		out.confirm_writes = on;
	}
	if let Some(on) = v.get("reconnect_on_launch").and_then(serde_json::Value::as_bool) {
		out.reconnect_on_launch = on;
	}
	out
}

pub(crate) fn save_to(p: &Path, prefs: Prefs) -> std::io::Result<()> {
	if let Some(dir) = p.parent() {
		crate::paths::private_dir(dir)?;
	}
	std::fs::write(
		p,
		format!(
			"{{\"native_editing\": {}, \"confirm_writes\": {}, \"reconnect_on_launch\": {}}}\n",
			prefs.native_editing, prefs.confirm_writes, prefs.reconnect_on_launch
		),
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn the_mouse_is_the_default_and_the_choice_is_remembered() {
		let dir = std::env::temp_dir().join(format!("tern-db-prefs-{}", std::process::id()));
		let file = dir.join("nested").join("prefs.json");
		assert!(load_from(&file).native_editing, "nothing saved: native");
		save_to(&file, Prefs { native_editing: false, confirm_writes: true, reconnect_on_launch: false }).unwrap();
		assert!(!load_from(&file).native_editing);
		assert!(load_from(&file).confirm_writes, "the guard is on unless the file says otherwise");
		save_to(&file, Prefs { native_editing: true, confirm_writes: false, reconnect_on_launch: true }).unwrap();
		assert!(load_from(&file).reconnect_on_launch, "the choice is remembered");
		assert!(!load_from(&file).confirm_writes && load_from(&file).native_editing);
		std::fs::write(&file, "{\"native_editing\": false}").unwrap();
		assert_eq!(
			load_from(&file),
			Prefs { native_editing: false, confirm_writes: true, reconnect_on_launch: false },
			"a file from before the switch"
		);
		std::fs::write(&file, "not json").unwrap();
		assert!(load_from(&file).native_editing, "garbage: the default");
		let _ = std::fs::remove_dir_all(dir);
	}
}
