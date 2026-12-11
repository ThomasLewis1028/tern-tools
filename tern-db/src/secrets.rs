//! Passwords: `~/.pgpass`, then the Secret Service keyring, then the UI.
//!
//! Nothing here writes a secret to a file. A `~/.pgpass` entry is matched on the
//! connection's *configured* host, port, database and user: the `host` in
//! `connections.toml`, as the ssh host (or this machine) sees it, never the
//! `127.0.0.1:<port>` the tunnel listens on.

use std::path::PathBuf;

use crate::config::{Connection, Kind};

/// Where a password came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
	/// A matching `~/.pgpass` line.
	Pgpass,
	/// The Secret Service keyring.
	Keyring,
	/// Typed into the password prompt.
	Prompt,
}

impl Source {
	/// For messages.
	pub const fn label(self) -> &'static str {
		match self {
			Self::Pgpass => "~/.pgpass",
			Self::Keyring => "the keyring",
			Self::Prompt => "the prompt",
		}
	}
}

/// One `~/.pgpass` line: five fields, any of the first four may be `*`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PgpassEntry {
	host: String,
	port: String,
	database: String,
	user: String,
	password: String,
}

/// Splits a pgpass line at unescaped colons, resolving `\:` and `\\`.
fn split_line(line: &str) -> Vec<String> {
	let mut fields = vec![String::new()];
	let mut chars = line.chars();
	while let Some(c) = chars.next() {
		match c {
			'\\' => {
				if let Some(next) = chars.next() {
					fields.last_mut().expect("one field").push(next);
				}
			}
			':' => fields.push(String::new()),
			c => fields.last_mut().expect("one field").push(c),
		}
	}
	fields
}

/// Parses pgpass text; comments, blank lines and lines without five fields are skipped.
pub fn parse_pgpass(text: &str) -> Vec<PgpassEntry> {
	text.lines()
		.filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
		.filter_map(|l| {
			let f = split_line(l.trim_end_matches('\r'));
			// The password is the last field and may itself hold unescaped colons only if escaped, so exactly 5.
			(f.len() == 5).then(|| {
				let mut it = f.into_iter();
				PgpassEntry {
					host: it.next().expect("host"),
					port: it.next().expect("port"),
					database: it.next().expect("database"),
					user: it.next().expect("user"),
					password: it.next().expect("password"),
				}
			})
		})
		.collect()
}

/// The password of the first entry matching `conn`'s host, port, database and user.
pub fn pgpass_lookup(entries: &[PgpassEntry], conn: &Connection) -> Option<String> {
	let port = conn.port.to_string();
	let hit = |pat: &str, value: &str| pat == "*" || pat == value;
	entries
		.iter()
		.find(|e| {
			hit(&e.host, &conn.host)
				&& hit(&e.port, &port)
				&& hit(&e.database, &conn.database)
				&& hit(&e.user, &conn.user)
		})
		.map(|e| e.password.clone())
}

/// `$PGPASSFILE`, else `~/.pgpass`; on Windows `%APPDATA%\postgresql\pgpass.conf`, where libpq looks.
pub fn pgpass_path() -> Option<PathBuf> {
	let default = || {
		#[cfg(windows)]
		{
			dirs::config_dir().map(|d| d.join("postgresql").join("pgpass.conf"))
		}
		#[cfg(not(windows))]
		{
			crate::paths::home().map(|h| h.join(".pgpass"))
		}
	};
	std::env::var_os("PGPASSFILE").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(default)
}

/// What reading the secret stores found.
#[derive(Debug, Default)]
pub struct Found {
	/// The password and where it came from, if any store had one.
	pub password: Option<(String, Source)>,
	/// Things worth telling the person (an unreadable pgpass, a keyring that is not running).
	pub notes: Vec<String>,
}

/// Whether logging in to `conn` takes a password (PostgreSQL always may; SQL Server for a SQL login or a Windows login
/// with a named user, not for Entra or the current Windows user).
pub fn needs_password(conn: &Connection) -> bool {
	match conn.kind {
		Kind::Postgres => true,
		Kind::Mssql => crate::driver::mssql::uses_password(conn),
	}
}

/// Looks for `conn`'s password: pgpass first, then the keyring.
pub fn find_password(conn: &Connection) -> Found {
	let mut found = Found::default();
	if !needs_password(conn) {
		return found;
	}
	// `~/.pgpass` is PostgreSQL's file; SQL Server's password is in the keyring or typed.
	if conn.kind == Kind::Postgres
		&& let Some(path) = pgpass_path()
	{
		match std::fs::read_to_string(&path) {
			Ok(text) => {
				if too_open(&path) {
					// libpq refuses such a file too.
					found.notes.push(format!("ignored {}: group or world access (chmod 0600)", path.display()));
				} else if let Some(pw) = pgpass_lookup(&parse_pgpass(&text), conn) {
					found.password = Some((pw, Source::Pgpass));
					return found;
				}
			}
			Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
			Err(e) => found.notes.push(format!("cannot read {}: {e}", path.display())),
		}
	}
	match keyring_get(conn) {
		Ok(Some(pw)) => found.password = Some((pw, Source::Keyring)),
		Ok(None) => {}
		Err(e) => found.notes.push(format!("keyring unavailable: {e}")),
	}
	found
}

#[cfg(unix)]
fn too_open(path: &std::path::Path) -> bool {
	use std::os::unix::fs::PermissionsExt;
	std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o077 != 0)
}

#[cfg(not(unix))]
fn too_open(_: &std::path::Path) -> bool {
	false
}

/// The keyring service name; `TERN_DB_KEYRING_SERVICE` swaps it for tests.
fn service() -> String {
	std::env::var("TERN_DB_KEYRING_SERVICE").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "tern-db".to_owned())
}

/// The keyring user: the same tuple pgpass matches on, so a renamed connection keeps its password.
fn keyring_user(conn: &Connection) -> String {
	format!("{}@{}:{}/{}", conn.user, conn.host, conn.port, conn.database)
}

fn keyring_get(conn: &Connection) -> Result<Option<String>, keyring::Error> {
	match keyring::Entry::new(&service(), &keyring_user(conn))?.get_password() {
		Ok(pw) => Ok(Some(pw)),
		Err(keyring::Error::NoEntry) => Ok(None),
		Err(e) => Err(e),
	}
}

/// Stores `password` in the keyring for `conn`.
pub fn keyring_set(conn: &Connection, password: &str) -> Result<(), keyring::Error> {
	keyring::Entry::new(&service(), &keyring_user(conn))?.set_password(password)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::{Kind, SslMode};

	fn conn(host: &str, port: u16, db: &str, user: &str) -> Connection {
		Connection {
			name: "c".into(),
			kind: Kind::Postgres,
			ssh: Some("ds1".into()),
			host: host.into(),
			port,
			database: db.into(),
			user: user.into(),
			read_only: true,
			sslmode: SslMode::Prefer,
			container: None,
			instance: None,
			auth: None,
			encrypt: None,
			trust_server_certificate: None,
			token_command: None,
		}
	}

	#[test]
	fn first_matching_line_wins_and_wildcards_match() {
		let e = parse_pgpass(
			"# a comment\n\nother:5432:klods:klods:no\nlocalhost:*:klods:klods:first\nlocalhost:5432:klods:klods:second\n",
		);
		assert_eq!(e.len(), 3);
		assert_eq!(pgpass_lookup(&e, &conn("localhost", 5432, "klods", "klods")).as_deref(), Some("first"));
		assert_eq!(pgpass_lookup(&e, &conn("other", 5432, "klods", "klods")).as_deref(), Some("no"));
		assert_eq!(pgpass_lookup(&e, &conn("localhost", 5432, "klods", "someone")), None);
		assert_eq!(pgpass_lookup(&e, &conn("localhost", 5432, "other", "klods")), None);
	}

	#[test]
	fn matching_uses_the_configured_host_not_the_tunnel() {
		let e = parse_pgpass("127.0.0.1:*:*:*:tunnel\ndb.internal:5432:app:app:real\n");
		// The configured host is what the ssh host sees; the tunnel's 127.0.0.1 never takes part.
		assert_eq!(pgpass_lookup(&e, &conn("db.internal", 5432, "app", "app")).as_deref(), Some("real"));
		assert_eq!(pgpass_lookup(&e, &conn("db.other", 5432, "app", "app")), None);
	}

	#[test]
	fn escaped_colons_and_backslashes_stay_in_the_field() {
		let e = parse_pgpass("h:5432:d:u:pa\\:ss\\\\word\n");
		assert_eq!(e[0].password, "pa:ss\\word");
		assert_eq!(parse_pgpass("a\\:b:5432:d:u:p\n")[0].host, "a:b");
	}

	#[test]
	fn malformed_lines_are_skipped() {
		assert!(parse_pgpass("too:few:fields\nway:too:many:fields:here:x\n").is_empty());
	}

	#[test]
	fn the_keyring_user_is_the_pgpass_tuple() {
		assert_eq!(keyring_user(&conn("h", 6543, "d", "u")), "u@h:6543/d");
	}
}
