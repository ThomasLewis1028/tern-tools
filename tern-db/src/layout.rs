//! The editor-over-results divider, remembered per connection: `$XDG_STATE_HOME/tern-db/layout/<name>.json`.
//!
//! Like the history it is state, not configuration, and it holds nothing but a number.

use std::path::PathBuf;

use crate::history;

/// The editor's share when nothing was saved: it keeps the larger part, the results get the rest.
pub const DEFAULT_SPLIT: f64 = 0.45;
/// The smallest share either pane may have.
pub const MIN_SPLIT: f64 = 0.12;

fn path(connection: &str) -> PathBuf {
	let mut p = history::dir();
	p.pop();
	p.push("layout");
	p.push(history::file_name(connection).replace(".jsonl", ".json"));
	p
}

/// The saved editor share for `connection`, when it is a sensible one.
pub fn load(connection: &str) -> Option<f64> {
	let text = std::fs::read_to_string(path(connection)).ok()?;
	let v: serde_json::Value = serde_json::from_str(&text).ok()?;
	let share = v.get("split")?.as_f64()?;
	(MIN_SPLIT..=1.0 - MIN_SPLIT).contains(&share).then_some(share)
}

/// Remembers the editor share. A failure to write is not worth telling the person about.
pub fn save(connection: &str, split: f64) {
	let p = path(connection);
	if let Some(dir) = p.parent() {
		let _ = std::fs::create_dir_all(dir);
	}
	let _ = std::fs::write(p, format!("{{\"split\": {split:.4}}}\n"));
}

/// Keeps a share inside what the panes can hold.
pub fn clamp(split: f64) -> f64 {
	split.clamp(MIN_SPLIT, 1.0 - MIN_SPLIT)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_share_is_kept_inside_what_the_panes_can_hold() {
		assert_eq!(clamp(0.5), 0.5);
		assert_eq!(clamp(0.0), MIN_SPLIT);
		assert_eq!(clamp(1.0), 1.0 - MIN_SPLIT);
	}

	#[test]
	fn the_file_sits_beside_the_history_and_is_per_connection() {
		let a = path("klods (ds1)");
		let b = path("other");
		assert_ne!(a, b);
		assert_eq!(a.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()), Some("layout"));
		assert!(a.file_name().unwrap().to_string_lossy().starts_with("klods-ds1-"), "{a:?}");
		assert_eq!(a.extension().and_then(|e| e.to_str()), Some("json"));
	}
}
