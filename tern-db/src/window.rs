//! What the window remembers between runs: `$XDG_STATE_HOME/tern-db/window.json`, one file per user (DEC-028).
//!
//! The expanded connections, the consoles that are open across all connections (in strip order), the active one,
//! the console each connection had last and the sidebar's share of the width. Connections are named by their
//! configured name, so the file survives edits of everything else about them. It holds no SQL and no secrets: the
//! consoles' text lives in their own files.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// One open console: the connection it belongs to, its name and the database it works in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Open {
	/// The connection's configured name.
	pub conn: String,
	/// The console's name (its file stem).
	pub name: String,
	/// The database it is bound to (SQL Server); `None` is the connection's own.
	pub database: Option<String>,
}

/// The window's remembered state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
	/// Connections whose sidebar section is open, in sidebar order.
	pub expanded: Vec<String>,
	/// Open consoles, in strip order.
	pub consoles: Vec<Open>,
	/// The console that had the keys.
	pub active: Option<Open>,
	/// The console each connection had last, by connection name.
	pub last: BTreeMap<String, String>,
	/// The sidebar's share of the window's width.
	pub sidebar: Option<f64>,
	/// What is open inside each connection's section (databases, schemas, tables): the row ids, by connection name.
	pub tree: BTreeMap<String, Vec<String>>,
}

/// The sidebar's share when nothing was saved: wide enough for `Docker host (ds1) · SQL Server` style names.
pub const DEFAULT_SIDEBAR: f64 = 0.34;
/// The smallest and largest share the sidebar may have.
pub const MIN_SIDEBAR: f64 = 0.12;
/// See [`MIN_SIDEBAR`].
pub const MAX_SIDEBAR: f64 = 0.6;

/// Keeps a share inside what the panes can hold.
pub fn clamp_sidebar(share: f64) -> f64 {
	share.clamp(MIN_SIDEBAR, MAX_SIDEBAR)
}

/// `$XDG_STATE_HOME/tern-db/window.json`.
pub fn path() -> PathBuf {
	crate::paths::state_dir().join("window.json")
}

impl State {
	/// Reads the state; anything missing or unreadable is the default.
	pub fn load_from(p: &Path) -> Self {
		let Ok(text) = std::fs::read_to_string(p) else { return Self::default() };
		let Ok(v) = serde_json::from_str::<Value>(&text) else { return Self::default() };
		let strings = |key: &str| -> Vec<String> {
			v.get(key)
				.and_then(Value::as_array)
				.map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect())
				.unwrap_or_default()
		};
		let open = |o: &Value| {
			Some(Open {
				conn: o.get("conn")?.as_str()?.to_owned(),
				name: o.get("name")?.as_str()?.to_owned(),
				database: o.get("database").and_then(Value::as_str).map(str::to_owned),
			})
		};
		Self {
			expanded: strings("expanded"),
			consoles: v
				.get("consoles")
				.and_then(Value::as_array)
				.map(|a| a.iter().filter_map(open).collect())
				.unwrap_or_default(),
			active: v.get("active").and_then(open),
			last: v
				.get("last")
				.and_then(Value::as_object)
				.map(|o| o.iter().filter_map(|(k, n)| Some((k.clone(), n.as_str()?.to_owned()))).collect())
				.unwrap_or_default(),
			sidebar: v.get("sidebar").and_then(Value::as_f64).filter(|s| (MIN_SIDEBAR..=MAX_SIDEBAR).contains(s)),
			tree: v
				.get("tree")
				.and_then(Value::as_object)
				.map(|o| {
					o.iter()
						.map(|(k, ids)| {
							let ids = ids.as_array().map_or_else(Vec::new, |a| {
								a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()
							});
							(k.clone(), ids)
						})
						.collect()
				})
				.unwrap_or_default(),
		}
	}

	/// Writes the state through a temporary file, so a crash never leaves half of it.
	pub fn save_to(&self, p: &Path) -> std::io::Result<()> {
		if let Some(dir) = p.parent() {
			crate::paths::private_dir(dir)?;
		}
		let open = |o: &Open| match &o.database {
			Some(d) => json!({ "conn": o.conn, "name": o.name, "database": d }),
			None => json!({ "conn": o.conn, "name": o.name }),
		};
		let mut v = json!({
			"expanded": self.expanded,
			"consoles": self.consoles.iter().map(open).collect::<Vec<_>>(),
			"last": self.last,
		});
		if !self.tree.is_empty() {
			v["tree"] = json!(self.tree);
		}
		if let Some(a) = &self.active {
			v["active"] = open(a);
		}
		if let Some(s) = self.sidebar {
			v["sidebar"] = json!((s * 10_000.0).round() / 10_000.0);
		}
		let tmp = p.with_extension("json.tmp");
		std::fs::write(&tmp, format!("{v}\n"))?;
		std::fs::rename(tmp, p)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn file(tag: &str) -> PathBuf {
		std::env::temp_dir().join(format!("tern-db-window-{}-{tag}", std::process::id())).join("window.json")
	}

	fn cleanup(p: &Path) {
		let _ = std::fs::remove_dir_all(p.parent().unwrap());
	}

	#[test]
	fn the_state_comes_back_as_it_was_saved() {
		let p = file("roundtrip");
		let open = |c: &str, n: &str| Open { conn: c.to_owned(), name: n.to_owned(), database: None };
		let s = State {
			expanded: vec!["klods (ds1)".into(), "work db".into()],
			consoles: vec![open("klods (ds1)", "console"), open("work db", "console 2"), open("klods (ds1)", "report")],
			active: Some(open("work db", "console 2")),
			last: [("klods (ds1)".to_owned(), "report".to_owned())].into(),
			sidebar: Some(0.31),
			tree: [("klods (ds1)".to_owned(), vec!["d:Lego".to_owned(), "d:Lego/public".to_owned()])].into(),
		};
		s.save_to(&p).unwrap();
		assert_eq!(State::load_from(&p), s);
		assert!(!p.with_extension("json.tmp").exists(), "no temporary file is left");
		cleanup(&p);
	}

	#[test]
	fn a_missing_or_damaged_file_is_the_default_and_odd_values_are_dropped() {
		let p = file("damaged");
		assert_eq!(State::load_from(&p), State::default());
		std::fs::create_dir_all(p.parent().unwrap()).unwrap();
		std::fs::write(&p, "[1").unwrap();
		assert_eq!(State::load_from(&p), State::default());
		std::fs::write(
			&p,
			r#"{"expanded":["a",3],"consoles":[{"conn":"a","name":"x"},{"conn":"a"},7],"sidebar":0.99,"last":{"a":"x","b":1}}"#,
		)
		.unwrap();
		let s = State::load_from(&p);
		assert_eq!(s.expanded, ["a"]);
		assert_eq!(s.consoles, [Open { conn: "a".into(), name: "x".into(), database: None }]);
		assert_eq!((s.sidebar, s.active), (None, None), "a share the panes cannot hold is not kept");
		assert_eq!(s.last.len(), 1);
		cleanup(&p);
	}
}
