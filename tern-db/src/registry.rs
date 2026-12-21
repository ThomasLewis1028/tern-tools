//! The connections the program knows and what names them. A [`ConnId`] is what everything that belongs to a
//! connection is keyed by: its history, its layout, its consoles, and in the app its link (worker, login, sidebar
//! section; DEC-020, DEC-027).

use std::fmt;

use crate::config::Connection;
use crate::paths;

/// A connection's identity: stable across runs, readable, and distinct even for names that sanitise alike
/// (`test-rw-1cda0620`). It is the file-name slug of the connection's name.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnId(String);

impl ConnId {
	/// The id of the connection called `name`.
	pub fn of_name(name: &str) -> Self {
		Self(paths::slug(name))
	}

	/// The id of `conn`.
	pub fn of(conn: &Connection) -> Self {
		Self::of_name(&conn.name)
	}

	/// The id as text.
	pub fn as_str(&self) -> &str {
		&self.0
	}
}

impl fmt::Display for ConnId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0)
	}
}

/// How many colours connections are told apart by.
pub const HUES: usize = 24;

/// The colour slot of a connection, from 0 to [`HUES`]` - 1`: derived from its id, so it is the same in every
/// run and for the same name on every machine. The stylesheet turns it into a tint (`h7`).
pub fn hue(id: &ConnId) -> usize {
	// FNV-1a over the id: the id's own trailing hash is already one, but this does not depend on its shape.
	let mut h: u64 = 0xcbf2_9ce4_8422_2325;
	for b in id.as_str().bytes() {
		h ^= u64::from(b);
		h = h.wrapping_mul(0x0100_0000_01b3);
	}
	((h >> 16) % HUES as u64) as usize
}

/// The configured connections, in the order of the configuration file.
#[derive(Clone, Debug, Default)]
pub struct Registry {
	conns: Vec<Connection>,
}

impl Registry {
	/// A registry of `conns`.
	pub fn new(conns: Vec<Connection>) -> Self {
		Self { conns }
	}

	/// A registry of one connection: what `tern-db open NAME` shows.
	pub fn single(conn: Connection) -> Self {
		Self::new(vec![conn])
	}

	/// The connection with this id.
	pub fn get(&self, id: &ConnId) -> Option<&Connection> {
		self.conns.iter().find(|c| ConnId::of(c) == *id)
	}

	/// The connection with this name.
	pub fn by_name(&self, name: &str) -> Option<&Connection> {
		self.conns.iter().find(|c| c.name == name)
	}

	/// Every connection with its id.
	pub fn iter(&self) -> impl Iterator<Item = (ConnId, &Connection)> {
		self.conns.iter().map(|c| (ConnId::of(c), c))
	}

	/// How many.
	pub fn len(&self) -> usize {
		self.conns.len()
	}

	/// Whether there are none.
	pub fn is_empty(&self) -> bool {
		self.conns.is_empty()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::config::{Kind, SslMode};

	fn conn(name: &str) -> Connection {
		Connection {
			name: name.to_owned(),
			kind: Kind::Postgres,
			ssh: None,
			host: "h".to_owned(),
			port: 5432,
			database: "d".to_owned(),
			user: "u".to_owned(),
			read_only: true,
			sslmode: SslMode::Disable,
			container: None,
			instance: None,
			auth: None,
			encrypt: None,
			trust_server_certificate: None,
			token_command: None,
			create: false,
			visibility: crate::config::Visibility::default(),
		}
	}

	#[test]
	fn an_id_is_the_slug_that_names_the_connections_files() {
		let c = conn("klods (ds1)");
		assert_eq!(ConnId::of(&c).as_str(), paths::slug("klods (ds1)"));
		assert_eq!(ConnId::of(&c), ConnId::of_name("klods (ds1)"));
		assert_ne!(ConnId::of_name("a b"), ConnId::of_name("a-b"));
	}

	#[test]
	fn connections_are_found_by_id_and_by_name() {
		let r = Registry::new(vec![conn("one"), conn("two")]);
		assert_eq!(r.len(), 2);
		assert_eq!(r.get(&ConnId::of_name("two")).map(|c| c.name.as_str()), Some("two"));
		assert!(r.get(&ConnId::of_name("three")).is_none());
		assert_eq!(r.by_name("one").map(|c| c.port), Some(5432));
		assert_eq!(r.iter().map(|(id, _)| id.to_string()).collect::<Vec<_>>().len(), 2);
		assert!(Registry::default().is_empty());
	}
}
