//! Adding, changing, duplicating and deleting `[[connection]]` blocks in `connections.toml` without disturbing the
//! rest of the file: it is edited with `toml_edit`, so comments, blank lines, key order and the formatting of every
//! block the edit does not touch survive (DEC-026).
//!
//! Every operation reads the file afresh, makes its change, checks that the result still validates, and writes it
//! atomically (a temporary file in the same directory, flushed, then renamed over the target).

use std::path::Path;

use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, Value, value};

use crate::config::{self, Connection, SslMode, Visibility};

/// Why an edit was not made.
#[derive(Debug, thiserror::Error)]
pub enum EditError {
	/// A connection of that name exists.
	#[error("there is already a connection named {0:?}")]
	Duplicate(String),
	/// No connection has that name.
	#[error("no connection named {0:?}")]
	Missing(String),
	/// The file is not valid TOML, or the result would not be a valid configuration.
	#[error("{0}")]
	Invalid(String),
	/// The file system.
	#[error("{0}")]
	Io(#[from] std::io::Error),
}

/// Adds `c` as a new `[[connection]]` block at the end. Refuses a name that is taken.
pub fn append(path: &Path, c: &Connection) -> Result<(), EditError> {
	let (mut doc, existed) = load(path)?;
	if find(&doc, &c.name).is_some() {
		return Err(EditError::Duplicate(c.name.clone()));
	}
	let mut table = Table::new();
	fill(&mut table, c);
	// A blank line between blocks, as a person writes them.
	if existed && !doc.to_string().trim().is_empty() {
		table.decor_mut().set_prefix("\n");
	}
	blocks_mut(&mut doc)?.push(table);
	save(path, &doc)
}

/// Replaces the connection called `old` with `c` in place: its comments, its place in the file and the formatting of
/// the values it keeps stay. Refuses a new name that another connection has.
pub fn replace(path: &Path, old: &str, c: &Connection) -> Result<(), EditError> {
	let (mut doc, _) = load(path)?;
	let at = find(&doc, old).ok_or_else(|| EditError::Missing(old.to_owned()))?;
	if c.name != old && find(&doc, &c.name).is_some() {
		return Err(EditError::Duplicate(c.name.clone()));
	}
	let table = blocks_mut(&mut doc)?.get_mut(at).ok_or_else(|| EditError::Missing(old.to_owned()))?;
	fill(table, c);
	save(path, &doc)
}

/// Sets which databases and schemas the connection called `name` shows (DEC-044): its `databases` list and its
/// `[connection.schemas]` table change; everything else in the block and the file, comments and order included, stays.
pub fn set_visibility(path: &Path, name: &str, v: &Visibility) -> Result<(), EditError> {
	let (mut doc, _) = load(path)?;
	let at = find(&doc, name).ok_or_else(|| EditError::Missing(name.to_owned()))?;
	let table = blocks_mut(&mut doc)?.get_mut(at).ok_or_else(|| EditError::Missing(name.to_owned()))?;
	fill_visibility(table, v);
	save(path, &doc)
}

/// Removes the connection called `name` (and the comments written directly above its block).
pub fn delete(path: &Path, name: &str) -> Result<(), EditError> {
	let (mut doc, _) = load(path)?;
	let at = find(&doc, name).ok_or_else(|| EditError::Missing(name.to_owned()))?;
	let blocks = blocks_mut(&mut doc)?;
	// Text above the first block that is set apart by a blank line is the file's own (its header), not the block's.
	let header = if at == 0 {
		file_header(blocks.get(0).and_then(|t| t.decor().prefix()).and_then(|p| p.as_str()))
	} else {
		String::new()
	};
	blocks.remove(at);
	let empty = blocks.is_empty();
	if !header.is_empty() {
		match blocks.get_mut(at) {
			Some(next) => {
				let own = next.decor().prefix().and_then(|p| p.as_str()).unwrap_or_default().to_owned();
				next.decor_mut().set_prefix(format!("{header}{own}"));
			}
			None => {
				let tail = doc.trailing().as_str().unwrap_or_default().to_owned();
				doc.set_trailing(format!("{header}{tail}"));
			}
		}
	}
	if empty {
		doc.remove("connection");
	}
	save(path, &doc)
}

/// Copies the connection called `name` under a free name (`name copy`, `name copy 2`…) at the end of the file and
/// returns the new name.
pub fn duplicate(path: &Path, name: &str) -> Result<String, EditError> {
	let (mut doc, _) = load(path)?;
	let at = find(&doc, name).ok_or_else(|| EditError::Missing(name.to_owned()))?;
	let taken = names(&doc);
	let fresh = std::iter::once(format!("{name} copy"))
		.chain((2..).map(|n| format!("{name} copy {n}")))
		.find(|n| !taken.contains(n))
		.unwrap_or_else(|| format!("{name} copy"));
	let blocks = blocks_mut(&mut doc)?;
	let mut table = blocks.get(at).cloned().ok_or_else(|| EditError::Missing(name.to_owned()))?;
	table.insert("name", value(fresh.as_str()));
	// The copy does not inherit the original's comments.
	table.decor_mut().clear();
	table.decor_mut().set_prefix("\n");
	blocks.push(table);
	save(path, &doc)?;
	Ok(fresh)
}

/// The part of a first block's leading text that is the file's: everything up to the last blank line.
fn file_header(prefix: Option<&str>) -> String {
	let Some(p) = prefix else { return String::new() };
	p.rfind("\n\n").map_or_else(String::new, |i| p[..i + 2].to_owned())
}

/// Whether `c` would pass the rules of the configuration: the field at fault (when there is one) and what is wrong.
pub fn check(c: &Connection) -> Result<(), (Option<String>, String)> {
	let mut table = Table::new();
	fill(&mut table, c);
	let mut blocks = ArrayOfTables::new();
	blocks.push(table);
	let mut doc = DocumentMut::new();
	doc.insert("connection", Item::ArrayOfTables(blocks));
	match config::parse(&doc.to_string(), Path::new("connections.toml")) {
		Ok(_) => Ok(()),
		Err(config::ConfigError::Field { field, problem, .. }) => {
			Err((Some(field.clone()), format!("{field} {problem}")))
		}
		Err(e) => Err((None, e.to_string())),
	}
}

/// The names in `doc`, in order.
fn names(doc: &DocumentMut) -> Vec<String> {
	doc.get("connection")
		.and_then(Item::as_array_of_tables)
		.map(|a| a.iter().filter_map(|t| t.get("name").and_then(Item::as_str).map(str::to_owned)).collect())
		.unwrap_or_default()
}

fn find(doc: &DocumentMut, name: &str) -> Option<usize> {
	names(doc).iter().position(|n| n == name)
}

/// The `[[connection]]` array, created when the file has none.
fn blocks_mut(doc: &mut DocumentMut) -> Result<&mut ArrayOfTables, EditError> {
	if doc.get("connection").is_none() {
		doc.insert("connection", Item::ArrayOfTables(ArrayOfTables::new()));
	}
	doc.get_mut("connection")
		.and_then(Item::as_array_of_tables_mut)
		.ok_or_else(|| EditError::Invalid("`connection` must be an array of tables: write [[connection]]".to_owned()))
}

/// Reads the file as an editable document; a missing file is an empty one. Whether it existed.
fn load(path: &Path) -> Result<(DocumentMut, bool), EditError> {
	match std::fs::read_to_string(path) {
		Ok(text) => {
			let doc =
				text.parse::<DocumentMut>().map_err(|e| EditError::Invalid(format!("{}: {e}", path.display())))?;
			Ok((doc, true))
		}
		Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((DocumentMut::new(), false)),
		Err(e) => Err(e.into()),
	}
}

/// Checks the result against the rules of the configuration, then writes it.
fn save(path: &Path, doc: &DocumentMut) -> Result<(), EditError> {
	let text = doc.to_string();
	config::parse(&text, path).map_err(|e| EditError::Invalid(e.to_string()))?;
	write_atomic(path, &text)?;
	Ok(())
}

/// Writes `text` to `path` through a temporary file in the same directory. A new file is private to the user; an
/// existing one keeps its permissions.
pub fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
	let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
	crate::paths::private_dir(dir)?;
	let tmp = dir.join(format!(
		".{}.{}.tmp",
		path.file_name().map_or_else(|| "file".into(), |n| n.to_string_lossy()),
		std::process::id()
	));
	crate::paths::replace_file(&tmp, path, text)
}

/// Puts `c`'s fields in `table`: existing keys keep their place and trailing comments, defaults are left out.
fn fill(table: &mut Table, c: &Connection) {
	set(table, "name", Some(Value::from(c.name.as_str())));
	if c.kind.is_file() {
		fill_file(table, c);
		return;
	}
	set(table, "path", None);
	set(table, "create", None);
	set(table, "ssh", c.ssh.as_deref().map(Value::from));
	set(table, "container", c.container.as_deref().map(Value::from));
	set(table, "host", (c.host != "localhost").then(|| Value::from(c.host.as_str())));
	set(table, "kind", (c.kind != crate::config::Kind::Postgres).then(|| Value::from(c.kind.key())));
	set(table, "port", (c.port != c.kind.default_port()).then(|| Value::from(i64::from(c.port))));
	set(table, "database", Some(Value::from(c.database.as_str())));
	set(table, "user", Some(Value::from(c.user.as_str())));
	set(table, "read_only", Some(Value::from(c.read_only)));
	set(
		table,
		"sslmode",
		match (c.kind, c.sslmode) {
			(crate::config::Kind::Postgres, SslMode::Disable) => Some(Value::from("disable")),
			(crate::config::Kind::Postgres, SslMode::Require) => Some(Value::from("require")),
			_ => None,
		},
	);
	// SQL Server's own fields; defaults are left out.
	let mssql = c.kind == crate::config::Kind::Mssql;
	set(table, "instance", c.instance.as_deref().filter(|_| mssql).map(Value::from));
	set(table, "auth", c.auth.filter(|a| mssql && *a != crate::config::Auth::Sql).map(|a| Value::from(a.key())));
	set(
		table,
		"encrypt",
		c.encrypt.filter(|e| mssql && *e != crate::config::Encrypt::Required).map(|e| Value::from(e.key())),
	);
	set(table, "trust_server_certificate", c.trust_server_certificate.filter(|t| mssql && *t).map(Value::from));
	set(table, "token_command", c.token_command.as_deref().filter(|_| mssql).map(Value::from));
	fill_visibility(table, &c.visibility);
}

/// A SQLite connection: a file. Everything of a server is removed, which is what a connection that changes kind needs.
fn fill_file(table: &mut Table, c: &Connection) {
	for key in [
		"ssh",
		"container",
		"host",
		"port",
		"database",
		"user",
		"sslmode",
		"instance",
		"auth",
		"encrypt",
		"trust_server_certificate",
		"token_command",
		"databases",
		"schemas",
	] {
		set(table, key, None);
	}
	set(table, "kind", Some(Value::from(c.kind.key())));
	set(table, "path", Some(Value::from(c.database.as_str())));
	set(table, "read_only", Some(Value::from(c.read_only)));
	set(table, "create", c.create.then(|| Value::from(true)));
}

/// `databases = [...]` and the `[connection.schemas]` table. A list that already says the same is left as written.
fn fill_visibility(table: &mut Table, v: &Visibility) {
	set_list(table, "databases", v.databases.as_deref());
	if v.schemas.is_empty() {
		table.remove("schemas");
		return;
	}
	if !table.get("schemas").is_some_and(Item::is_table) {
		let mut sub = Table::new();
		sub.set_implicit(false);
		table.insert("schemas", Item::Table(sub));
	}
	let Some(sub) = table.get_mut("schemas").and_then(Item::as_table_mut) else { return };
	let stale: Vec<String> = sub.iter().map(|(k, _)| k.to_owned()).filter(|k| !v.schemas.contains_key(k)).collect();
	for k in stale {
		sub.remove(&k);
	}
	for (db, list) in &v.schemas {
		set_list(sub, db, Some(list));
	}
}

/// Sets `key` to an array of strings keeping the old value's comment, leaves it alone when it already holds exactly
/// these, and removes it for `None`.
fn set_list(table: &mut Table, key: &str, list: Option<&[String]>) {
	let Some(list) = list else {
		table.remove(key);
		return;
	};
	let old = table.get(key).and_then(Item::as_array);
	if old.is_some_and(|a| a.len() == list.len() && a.iter().zip(list).all(|(v, n)| v.as_str() == Some(n.as_str()))) {
		return;
	}
	let mut array: Array = list.iter().map(String::as_str).collect();
	if let Some(old) = old {
		*array.decor_mut() = old.decor().clone();
	}
	table.insert(key, Item::Value(Value::Array(array)));
}

/// Sets `key` to `new` keeping the old value's comment, or removes it for `None`.
fn set(table: &mut Table, key: &str, new: Option<Value>) {
	match new {
		None => {
			table.remove(key);
		}
		Some(mut v) => {
			if let Some(old) = table.get(key).and_then(Item::as_value) {
				if old.as_str() == v.as_str() && old.as_integer() == v.as_integer() && old.as_bool() == v.as_bool() {
					return;
				}
				let decor = old.decor().clone();
				*v.decor_mut() = decor;
			}
			table.insert(key, Item::Value(v));
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::Kind;
	use std::path::PathBuf;

	struct Dir(PathBuf);

	impl Dir {
		fn new(tag: &str) -> Self {
			let p = std::env::temp_dir().join(format!("tern-db-edit-{}-{tag}", std::process::id()));
			let _ = std::fs::remove_dir_all(&p);
			std::fs::create_dir_all(&p).unwrap();
			Self(p)
		}

		fn file(&self) -> PathBuf {
			self.0.join("tern-db").join("connections.toml")
		}
	}

	impl Drop for Dir {
		fn drop(&mut self) {
			let _ = std::fs::remove_dir_all(&self.0);
		}
	}

	fn conn(name: &str) -> Connection {
		Connection {
			name: name.to_owned(),
			kind: Kind::Postgres,
			ssh: Some("ds1.portainer".to_owned()),
			host: "localhost".to_owned(),
			port: 5115,
			database: "quartermaster".to_owned(),
			user: "qm".to_owned(),
			read_only: true,
			sslmode: SslMode::Prefer,
			container: None,
			instance: None,
			auth: None,
			encrypt: None,
			trust_server_certificate: None,
			token_command: None,
			create: false,
			visibility: Visibility::default(),
		}
	}

	const HAND: &str = "# Thomas's databases\n\n# the klods one, on ds1\n[[connection]]\nname = \"klods (ds1)\"   # keep this name\nssh = \"ds1\"\nport = 5105 # published by docker\ndatabase = \"klods\"\nuser = \"klods\"\nread_only = false\n\n\n# the other\n[[connection]]\nname='other'\ndatabase=\"d\"\nuser = 'u'\n";

	#[test]
	fn appending_creates_the_file_and_keeps_every_comment_in_an_existing_one() {
		let d = Dir::new("append");
		let f = d.file();
		append(&f, &conn("quartermaster (ds1)")).unwrap();
		let first = std::fs::read_to_string(&f).unwrap();
		assert!(first.contains("[[connection]]\nname = \"quartermaster (ds1)\"\nssh = \"ds1.portainer\"\nport = 5115\ndatabase = \"quartermaster\"\nuser = \"qm\"\nread_only = true\n"), "{first}");
		assert!(!first.contains("host") && !first.contains("sslmode"), "defaults are left out: {first}");
		assert_eq!(config::load(&f).unwrap().len(), 1);
		// An existing hand-written file: everything above survives, byte for byte.
		std::fs::write(&f, HAND).unwrap();
		append(&f, &conn("quartermaster (ds1)")).unwrap();
		let after = std::fs::read_to_string(&f).unwrap();
		assert!(after.starts_with(HAND), "the old text is untouched:\n{after}");
		assert!(after.ends_with("\n[[connection]]\nname = \"quartermaster (ds1)\"\nssh = \"ds1.portainer\"\nport = 5115\ndatabase = \"quartermaster\"\nuser = \"qm\"\nread_only = true\n"), "{after}");
		let all = config::load(&f).unwrap();
		assert_eq!(
			all.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
			["klods (ds1)", "other", "quartermaster (ds1)"]
		);
	}

	#[test]
	fn a_taken_name_is_refused_and_nothing_is_written() {
		let d = Dir::new("dup");
		let f = d.file();
		std::fs::create_dir_all(f.parent().unwrap()).unwrap();
		std::fs::write(&f, HAND).unwrap();
		assert!(matches!(append(&f, &conn("other")), Err(EditError::Duplicate(n)) if n == "other"));
		assert!(matches!(replace(&f, "klods (ds1)", &conn("other")), Err(EditError::Duplicate(_))));
		assert_eq!(std::fs::read_to_string(&f).unwrap(), HAND);
		assert!(matches!(delete(&f, "nope"), Err(EditError::Missing(_))));
		// A connection the validator would refuse is not written either.
		let mut bad = conn("bad");
		bad.container = Some("a b".to_owned());
		assert!(matches!(append(&f, &bad), Err(EditError::Invalid(_))));
		assert_eq!(std::fs::read_to_string(&f).unwrap(), HAND);
	}

	#[test]
	fn editing_changes_the_block_in_place_and_keeps_its_comments() {
		let d = Dir::new("replace");
		let f = d.file();
		std::fs::create_dir_all(f.parent().unwrap()).unwrap();
		std::fs::write(&f, HAND).unwrap();
		let mut c = config::load(&f).unwrap().remove(0);
		c.port = 5200;
		c.database = "klods2".to_owned();
		c.ssh = None;
		c.container = Some("klods-postgres-1".to_owned());
		replace(&f, "klods (ds1)", &c).unwrap();
		let after = std::fs::read_to_string(&f).unwrap();
		assert!(
			after.starts_with(
				"# Thomas's databases\n\n# the klods one, on ds1\n[[connection]]\nname = \"klods (ds1)\"   # keep this name\n"
			),
			"{after}"
		);
		assert!(after.contains("port = 5200 # published by docker\n"), "the comment on a changed value stays: {after}");
		assert!(
			after.contains("database = \"klods2\"") && after.contains("container = \"klods-postgres-1\""),
			"{after}"
		);
		assert!(!after.contains("ssh = \"ds1\""), "a field that went away is removed: {after}");
		assert!(
			after.ends_with("# the other\n[[connection]]\nname='other'\ndatabase=\"d\"\nuser = 'u'\n"),
			"the other block is untouched: {after}"
		);
		// A rename.
		c.name = "klods renamed".to_owned();
		replace(&f, "klods (ds1)", &c).unwrap();
		assert_eq!(config::load(&f).unwrap()[0].name, "klods renamed");
	}

	#[test]
	fn deleting_removes_one_block_and_leaves_the_rest() {
		let d = Dir::new("delete");
		let f = d.file();
		std::fs::create_dir_all(f.parent().unwrap()).unwrap();
		std::fs::write(&f, HAND).unwrap();
		delete(&f, "klods (ds1)").unwrap();
		let after = std::fs::read_to_string(&f).unwrap();
		assert!(after.starts_with("# Thomas's databases\n"), "the file's own header stays: {after}");
		assert!(after.contains("# the other\n[[connection]]\nname='other'"), "{after}");
		assert!(!after.contains("klods"), "{after}");
		delete(&f, "other").unwrap();
		assert!(config::load(&f).unwrap().is_empty());
		assert!(std::fs::read_to_string(&f).unwrap().contains("# Thomas's databases"));
	}

	#[test]
	fn duplicating_copies_a_block_under_a_free_name() {
		let d = Dir::new("copy");
		let f = d.file();
		std::fs::create_dir_all(f.parent().unwrap()).unwrap();
		std::fs::write(&f, HAND).unwrap();
		assert_eq!(duplicate(&f, "klods (ds1)").unwrap(), "klods (ds1) copy");
		assert_eq!(duplicate(&f, "klods (ds1)").unwrap(), "klods (ds1) copy 2");
		let all = config::load(&f).unwrap();
		assert_eq!(all.len(), 4);
		assert_eq!((all[2].port, all[2].read_only, all[2].database.as_str()), (5105, false, "klods"));
		let text = std::fs::read_to_string(&f).unwrap();
		assert_eq!(text.matches("keep this name").count(), 1, "the original's comments are not copied: {text}");
	}

	#[test]
	fn the_write_is_atomic_and_private_and_a_broken_file_is_not_touched() {
		let d = Dir::new("atomic");
		let f = d.file();
		append(&f, &conn("a")).unwrap();
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
		}
		let left: Vec<String> = std::fs::read_dir(f.parent().unwrap())
			.unwrap()
			.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
			.collect();
		assert_eq!(left, ["connections.toml"], "no temporary file");
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
			append(&f, &conn("b")).unwrap();
			assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o644, "an existing mode is kept");
		}
		std::fs::write(&f, "[[connection\n").unwrap();
		assert!(matches!(append(&f, &conn("c")), Err(EditError::Invalid(_))));
		assert_eq!(std::fs::read_to_string(&f).unwrap(), "[[connection\n");
	}

	#[test]
	fn a_sql_server_block_keeps_its_fields_and_leaves_defaults_out() {
		let t = Dir::new("mssql");
		let mut c = conn("work");
		c.kind = crate::config::Kind::Mssql;
		c.port = 1433;
		c.ssh = None;
		c.database = "app".to_owned();
		c.auth = Some(crate::config::Auth::Entra);
		c.encrypt = Some(crate::config::Encrypt::Required);
		c.trust_server_certificate = Some(false);
		c.token_command = Some("az account get-access-token".to_owned());
		c.user = String::new();
		append(&t.file(), &c).unwrap();
		let text = std::fs::read_to_string(t.file()).unwrap();
		assert!(text.contains("kind = \"mssql\"") && text.contains("auth = \"entra\""), "{text}");
		assert!(
			!text.contains("port") && !text.contains("encrypt") && !text.contains("trust") && !text.contains("sslmode"),
			"{text}"
		);
		assert_eq!(config::load(&t.file()).unwrap()[0], c);
	}

	#[test]
	fn the_chosen_databases_and_schemas_are_written_beside_the_comments_and_removed_when_everything_shows_again() {
		let d = Dir::new("visibility");
		let f = d.file();
		std::fs::create_dir_all(f.parent().unwrap()).unwrap();
		std::fs::write(&f, HAND).unwrap();
		let mut v = Visibility {
			databases: Some(vec!["CRM".to_owned(), "Auction online".to_owned()]),
			..Visibility::default()
		};
		v.schemas.insert("CRM".to_owned(), vec!["dbo".to_owned()]);
		v.schemas.insert("Auction online".to_owned(), vec!["sales".to_owned(), "dbo".to_owned()]);
		set_visibility(&f, "klods (ds1)", &v).unwrap();
		let text = std::fs::read_to_string(&f).unwrap();
		for kept in [
			"# Thomas's databases",
			"# the klods one, on ds1",
			"name = \"klods (ds1)\"   # keep this name",
			"port = 5105 # published by docker",
			"# the other",
			"name='other'",
		] {
			assert!(text.contains(kept), "{kept}: {text}");
		}
		assert!(text.contains("databases = [\"CRM\", \"Auction online\"]"), "{text}");
		assert!(text.contains("[connection.schemas]\n"), "{text}");
		assert!(
			text.contains("CRM = [\"dbo\"]") && text.contains("\"Auction online\" = [\"sales\", \"dbo\"]"),
			"{text}"
		);
		let loaded = config::load(&f).unwrap();
		assert_eq!(loaded[0].visibility, v);
		assert!(loaded[1].visibility.is_default(), "the other block is untouched");
		// Writing the same thing again changes nothing; clearing it takes both keys away.
		let before = text.clone();
		set_visibility(&f, "klods (ds1)", &v).unwrap();
		assert_eq!(std::fs::read_to_string(&f).unwrap(), before);
		set_visibility(&f, "klods (ds1)", &Visibility::default()).unwrap();
		let cleared = std::fs::read_to_string(&f).unwrap();
		assert_eq!(cleared, HAND, "no trace is left");
	}

	#[test]
	fn editing_a_connection_in_the_form_keeps_what_it_shows() {
		let d = Dir::new("visibility-form");
		let f = d.file();
		let mut c = conn("qm");
		c.visibility.databases = Some(vec!["a".to_owned()]);
		c.visibility.schemas.insert("a".to_owned(), vec!["s".to_owned()]);
		append(&f, &c).unwrap();
		c.user = "other".to_owned();
		replace(&f, "qm", &c).unwrap();
		assert_eq!(config::load(&f).unwrap()[0], c);
	}

	#[test]
	fn a_sqlite_connection_is_written_as_a_file_and_leaves_no_server_keys_behind() {
		let d = Dir::new("sqlite");
		let f = d.file();
		append(&f, &conn("qm")).unwrap();
		let file = Connection::file("qm", config::TEST_FILE, false, true);
		replace(&f, "qm", &file).unwrap();
		let text = std::fs::read_to_string(&f).unwrap();
		assert!(
			text.contains("kind = \"sqlite\"") && text.contains(&format!("path = \"{}\"", config::TEST_FILE)),
			"{text}"
		);
		assert!(text.contains("create = true") && text.contains("read_only = false"), "{text}");
		for stale in ["host", "port", "database", "user", "ssh", "sslmode"] {
			assert!(!text.contains(&format!("{stale} =")), "{stale} stayed: {text}");
		}
		assert_eq!(config::load(&f).unwrap()[0], file);
		// And back to a server: the file's keys go.
		replace(&f, "qm", &conn("qm")).unwrap();
		let text = std::fs::read_to_string(&f).unwrap();
		assert!(!text.contains("path") && !text.contains("create"), "{text}");
		assert_eq!(config::load(&f).unwrap()[0], conn("qm"));
	}

	#[test]
	fn a_sqlite_connection_that_cannot_work_is_refused_before_it_is_saved() {
		let (field, message) = check(&Connection::file("x", "data.db", true, false)).unwrap_err();
		assert_eq!(field.as_deref(), Some("path"));
		assert!(message.contains("absolute path"), "{message}");
		assert!(check(&Connection::file("x", config::TEST_FILE, true, true)).is_err(), "create needs read_only off");
	}
}
