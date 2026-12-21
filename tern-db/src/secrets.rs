//! Passwords: `~/.pgpass`, then the password store (the Secret Service, or under WSL Windows Credential Manager through
//! the Windows `tern-db.exe`, DEC-049), then the UI.
//!
//! Nothing here writes a secret to a file. A `~/.pgpass` entry is matched on the
//! connection's *configured* host, port, database and user: the `host` in
//! `connections.toml`, as the ssh host (or this machine) sees it, never the
//! `127.0.0.1:<port>` the tunnel listens on.

use std::path::PathBuf;

use crate::config::{Connection, Kind};
use crate::keystore::{Backend, Native, StoreError, WindowsHelper};

/// Where a password came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
	/// A matching `~/.pgpass` line.
	Pgpass,
	/// The password store: the Secret Service, or Windows Credential Manager.
	Keyring,
	/// Typed into the password prompt.
	Prompt,
}

impl Source {
	/// For messages.
	pub fn label(self) -> &'static str {
		match self {
			Self::Pgpass => "~/.pgpass",
			Self::Keyring => store_name(),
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
/// with a named user, not for Entra or the current Windows user; SQLite never: a file has no login).
pub fn needs_password(conn: &Connection) -> bool {
	match conn.kind {
		Kind::Postgres => true,
		Kind::Mssql => crate::driver::mssql::uses_password(conn),
		Kind::Sqlite => false,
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
	// No store here: nothing to find, and nothing to report (the password prompt says so).
	if keyring_unavailable().is_some() {
		return found;
	}
	match keyring_get(conn) {
		Ok(Some(pw)) => found.password = Some((pw, Source::Keyring)),
		Ok(None) => {}
		Err(e) => found.notes.push(format!("{} unavailable: {e}", store_name())),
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

/// Why no password can be kept here, or `None` when one can. The store is the Secret Service when the session bus has
/// one; under WSL otherwise the Windows `tern-db.exe` (Windows Credential Manager); else none. Nothing is run to
/// find out: the helper is only looked for, and one that turns out unusable on its first call (too old, silent) is
/// remembered as unavailable from then on.
pub fn keyring_unavailable() -> Option<String> {
	match store() {
		Err(why) => Some(why.clone()),
		Ok(s) => s.broken.lock().expect("broken lock").clone(),
	}
}

/// What passwords are kept in, for messages: "the keyring" or "Windows Credential Manager".
pub fn store_name() -> &'static str {
	store().as_ref().map_or("the keyring", |s| s.name)
}

/// For the "Remember password" switch.
pub fn store_hint() -> String {
	match store() {
		Ok(s) if s.windows => "Stored in Windows Credential Manager (through tern-db.exe), never in a file.".to_owned(),
		_ => "Stored in the Secret Service, never in a file.".to_owned(),
	}
}

/// The Secret Service verdict, asked once: the bus is checked, never the Secret Service, so there is no unlock prompt.
fn native_unavailable() -> Option<&'static str> {
	static WHY: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
	*WHY.get_or_init(|| {
		if session_bus_missing(std::env::var_os("DBUS_SESSION_BUS_ADDRESS").as_deref(), runtime_dir().as_deref()) {
			Some("there is no Secret Service here (no D-Bus session bus)")
		} else {
			secret_service_verdict(ask_bus())
		}
	})
}

/// The store in use.
pub struct ActiveStore {
	backend: Box<dyn Backend>,
	/// "the keyring" or "Windows Credential Manager".
	name: &'static str,
	/// It is Windows Credential Manager through the helper.
	windows: bool,
	/// Set once the store proved unusable (a helper that is too old or does not answer).
	broken: std::sync::Mutex<Option<String>>,
}

impl ActiveStore {
	pub fn new(backend: Box<dyn Backend>, name: &'static str, windows: bool) -> Self {
		Self { backend, name, windows, broken: std::sync::Mutex::new(None) }
	}

	fn note(&self, e: StoreError) -> String {
		if e.unavailable {
			*self.broken.lock().expect("broken lock") = Some(e.message.clone());
		}
		e.message
	}
}

/// Picks the store: the Secret Service when it is there, else under WSL the Windows helper, else none, with a reason
/// that names every store that was tried.
pub fn choose(
	native: Option<&str>,
	wsl: bool,
	helper: impl FnOnce() -> Result<std::ffi::OsString, String>,
	service: &str,
) -> Result<ActiveStore, String> {
	let Some(why_not_native) = native else {
		return Ok(ActiveStore::new(Box::new(Native { service: service.to_owned() }), "the keyring", false));
	};
	if !wsl {
		return Err(why_not_native.to_owned());
	}
	match helper() {
		Ok(program) => Ok(ActiveStore::new(Box::new(WindowsHelper::new(program)), "Windows Credential Manager", true)),
		Err(why) => Err(format!("{why_not_native}, and for Windows Credential Manager {why}")),
	}
}

fn store() -> &'static Result<ActiveStore, String> {
	static STORE: std::sync::OnceLock<Result<ActiveStore, String>> = std::sync::OnceLock::new();
	STORE.get_or_init(|| choose(native_unavailable(), crate::wsl::detect(), crate::wsl::windows_helper, &service()))
}

/// What the session bus daemon said about `org.freedesktop.secrets`.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BusAnswer {
	/// Something owns the name: a Secret Service is running.
	Owned,
	/// Nothing owns it but the daemon can start a service that will.
	Activatable,
	/// Neither: no Secret Service can appear on this bus.
	Neither,
	/// The bus did not connect or did not answer.
	NoBus,
}

/// Whether the keyring can work given what the bus daemon said, as the reason it cannot.
fn secret_service_verdict(answer: BusAnswer) -> Option<&'static str> {
	match answer {
		BusAnswer::Owned | BusAnswer::Activatable => None,
		BusAnswer::Neither | BusAnswer::NoBus => Some("there is no Secret Service on the D-Bus session bus"),
	}
}

/// Asks the session bus daemon `NameHasOwner` and `ListActivatableNames` for `org.freedesktop.secrets`. Runs on a thread
/// that is given a few seconds, so a bus that accepts the connection and never answers cannot hold the caller.
#[cfg(all(unix, not(target_os = "macos")))]
fn ask_bus() -> BusAnswer {
	const NAME: &str = "org.freedesktop.secrets";
	fn ask() -> zbus::Result<BusAnswer> {
		let bus = zbus::blocking::Connection::session()?;
		let daemon = zbus::blocking::fdo::DBusProxy::new(&bus)?;
		let name = zbus::names::BusName::try_from(NAME)?;
		if daemon.name_has_owner(name)? {
			return Ok(BusAnswer::Owned);
		}
		Ok(if daemon.list_activatable_names()?.iter().any(|n| n.as_str() == NAME) {
			BusAnswer::Activatable
		} else {
			BusAnswer::Neither
		})
	}
	let (tx, rx) = std::sync::mpsc::channel();
	std::thread::spawn(move || {
		let _ = tx.send(ask().unwrap_or(BusAnswer::NoBus));
	});
	rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or(BusAnswer::NoBus)
}

/// macOS and Windows have their own keyrings and no bus to ask.
#[cfg(not(all(unix, not(target_os = "macos"))))]
fn ask_bus() -> BusAnswer {
	BusAnswer::Owned
}

/// `$XDG_RUNTIME_DIR`, else `/run/user/<euid>`: where zbus looks for the session bus when no address is set.
#[cfg(unix)]
fn runtime_dir() -> Option<PathBuf> {
	// SAFETY: `geteuid` has no preconditions.
	let euid = unsafe { libc::geteuid() };
	Some(std::env::var_os("XDG_RUNTIME_DIR").map_or_else(|| PathBuf::from(format!("/run/user/{euid}")), PathBuf::from))
}

#[cfg(not(unix))]
fn runtime_dir() -> Option<PathBuf> {
	None
}

/// Whether the platform's keyring needs a D-Bus session bus and none is configured: neither an address in the environment
/// nor the socket systemd places in the runtime directory.
fn session_bus_missing(address: Option<&std::ffi::OsStr>, runtime_dir: Option<&std::path::Path>) -> bool {
	if !cfg!(all(unix, not(target_os = "macos"))) {
		return false;
	}
	address.is_none_or(|a| a.is_empty()) && !runtime_dir.is_some_and(|d| d.join("bus").exists())
}

/// The keyring service name; `TERN_DB_KEYRING_SERVICE` swaps it for tests.
pub fn service() -> String {
	std::env::var("TERN_DB_KEYRING_SERVICE").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "tern-db".to_owned())
}

/// The keyring user: the same tuple pgpass matches on, so a renamed connection keeps its password.
fn keyring_user(conn: &Connection) -> String {
	format!("{}@{}:{}/{}", conn.user, conn.host, conn.port, conn.database)
}

fn keyring_get(conn: &Connection) -> Result<Option<String>, String> {
	get_in(store().as_ref().map_err(Clone::clone)?, conn)
}

/// Stores `password` for `conn` in the password store.
pub fn keyring_set(conn: &Connection, password: &str) -> Result<(), String> {
	set_in(store().as_ref().map_err(Clone::clone)?, conn, password)
}

/// Forgets the stored password of `conn` (the server refused it). Nothing to forget, or no store, is fine.
pub fn keyring_forget(conn: &Connection) {
	if let Ok(store) = store() {
		forget_in(store, conn);
	}
}

fn get_in(store: &ActiveStore, conn: &Connection) -> Result<Option<String>, String> {
	store.backend.get(&keyring_user(conn)).map_err(|e| store.note(e))
}

fn set_in(store: &ActiveStore, conn: &Connection, password: &str) -> Result<(), String> {
	store.backend.set(&keyring_user(conn), password).map_err(|e| store.note(e))
}

fn forget_in(store: &ActiveStore, conn: &Connection) {
	let _ = store.backend.delete(&keyring_user(conn)).map_err(|e| store.note(e));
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
			create: false,
			visibility: crate::config::Visibility::default(),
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
	#[cfg(all(unix, not(target_os = "macos")))]
	fn a_session_bus_is_an_address_or_the_runtime_socket() {
		use std::ffi::OsStr;
		let dir = std::env::temp_dir().join(format!("tern-db-bus-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		assert!(session_bus_missing(None, None));
		assert!(session_bus_missing(Some(OsStr::new("")), Some(&dir)));
		assert!(!session_bus_missing(Some(OsStr::new("unix:path=/run/user/1000/bus")), None));
		std::fs::write(dir.join("bus"), "").unwrap();
		assert!(!session_bus_missing(None, Some(&dir)));
		std::fs::remove_dir_all(&dir).unwrap();
	}

	/// Re-runs the test binary on `child` with no D-Bus session bus in its environment.
	#[cfg(all(unix, not(target_os = "macos")))]
	fn without_a_bus(child: &str) {
		let empty = std::env::temp_dir().join(format!("tern-db-nobus-{}", std::process::id()));
		std::fs::create_dir_all(&empty).unwrap();
		let status = std::process::Command::new(std::env::current_exe().unwrap())
			.args(["--exact", child, "--nocapture", "--test-threads=1"])
			.env_remove("DBUS_SESSION_BUS_ADDRESS")
			.env("XDG_RUNTIME_DIR", &empty)
			.env("TERN_DB_TEST_NO_BUS", "1")
			.status()
			.unwrap();
		let _ = std::fs::remove_dir(&empty);
		assert!(status.success(), "{child} failed without a session bus");
	}

	#[test]
	#[cfg(all(unix, not(target_os = "macos")))]
	fn without_a_bus_a_lookup_ends_quietly_and_a_store_fails_cleanly() {
		if std::env::var_os("TERN_DB_TEST_NO_BUS").is_none() {
			return without_a_bus("secrets::tests::without_a_bus_a_lookup_ends_with_a_note_not_a_crash");
		}
		assert!(keyring_unavailable().is_some());
		let started = std::time::Instant::now();
		let found = find_password(&conn("localhost", 5432, "klods", "nobody"));
		assert!(started.elapsed() < std::time::Duration::from_secs(10));
		assert!(found.password.is_none());
		assert!(found.notes.is_empty(), "{:?}", found.notes);
		assert!(keyring_set(&conn("localhost", 5432, "klods", "nobody"), "x").is_err());
	}

	#[test]
	fn a_secret_service_is_a_name_owner_or_an_activatable_one() {
		assert_eq!(secret_service_verdict(BusAnswer::Owned), None);
		assert_eq!(secret_service_verdict(BusAnswer::Activatable), None);
		let why = Some("there is no Secret Service on the D-Bus session bus");
		assert_eq!(secret_service_verdict(BusAnswer::Neither), why);
		assert_eq!(secret_service_verdict(BusAnswer::NoBus), why);
	}

	/// Runs a private `dbus-daemon` (with `service_files` as its activatable services), then the test binary on `child`
	/// with that bus as the session bus; `child` compares `ask_bus()` with `TERN_DB_TEST_EXPECT`. `None` for a bus
	/// address nothing listens on. Skipped where there is no `dbus-daemon`.
	#[cfg(all(unix, not(target_os = "macos")))]
	fn against_a_bus(child: &str, expect: &str, daemon: bool, service_files: &[(&str, &str)]) {
		let dir = std::env::temp_dir().join(format!("tern-db-bus-{}-{expect}", std::process::id()));
		let services = dir.join("services");
		std::fs::create_dir_all(&services).unwrap();
		for (name, text) in service_files {
			std::fs::write(services.join(name), text).unwrap();
		}
		let socket = dir.join("bus");
		let mut bus = None;
		if daemon {
			let conf = dir.join("bus.conf");
			std::fs::write(
				&conf,
				format!(
					"<busconfig><type>session</type><listen>unix:path={}</listen><auth>EXTERNAL</auth>\
					 <servicedir>{}</servicedir><policy context=\"default\"><allow send_destination=\"*\"/>\
					 <allow receive_sender=\"*\"/><allow own=\"*\"/></policy></busconfig>",
					socket.display(),
					services.display()
				),
			)
			.unwrap();
			let Ok(spawned) = std::process::Command::new("dbus-daemon")
				.arg(format!("--config-file={}", conf.display()))
				.arg("--nofork")
				.stdout(std::process::Stdio::null())
				.stderr(std::process::Stdio::null())
				.spawn()
			else {
				let _ = std::fs::remove_dir_all(&dir);
				return;
			};
			bus = Some(spawned);
			let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
			while !socket.exists() && std::time::Instant::now() < until {
				std::thread::sleep(std::time::Duration::from_millis(20));
			}
		}
		let status = std::process::Command::new(std::env::current_exe().unwrap())
			.args(["--exact", child, "--nocapture", "--test-threads=1"])
			.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", socket.display()))
			.env("TERN_DB_TEST_EXPECT", expect)
			.status()
			.unwrap();
		if let Some(mut b) = bus {
			let _ = b.kill();
			let _ = b.wait();
		}
		let _ = std::fs::remove_dir_all(&dir);
		assert!(status.success(), "{child} failed against a bus expecting {expect}");
	}

	#[test]
	#[cfg(all(unix, not(target_os = "macos")))]
	fn the_bus_daemon_tells_activatable_from_absent_from_unreachable() {
		const CHILD: &str = "secrets::tests::the_bus_daemon_tells_activatable_from_absent_from_unreachable";
		let Some(expect) = std::env::var_os("TERN_DB_TEST_EXPECT") else {
			against_a_bus(CHILD, "Neither", true, &[]);
			against_a_bus(
				CHILD,
				"Activatable",
				true,
				&[(
					"org.freedesktop.secrets.service",
					"[D-BUS Service]\nName=org.freedesktop.secrets\nExec=/bin/true\n",
				)],
			);
			against_a_bus(CHILD, "NoBus", false, &[]);
			return;
		};
		let got = format!("{:?}", ask_bus());
		assert_eq!(got, expect.to_str().unwrap());
		assert_eq!(keyring_unavailable().is_none(), got == "Activatable");
	}

	/// A store in memory that counts what it is asked.
	#[derive(Default)]
	struct Memory {
		held: std::sync::Mutex<std::collections::HashMap<String, String>>,
		asked: std::sync::atomic::AtomicUsize,
	}

	impl Backend for std::sync::Arc<Memory> {
		fn get(&self, user: &str) -> Result<Option<String>, StoreError> {
			self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
			Ok(self.held.lock().unwrap().get(user).cloned())
		}
		fn set(&self, user: &str, password: &str) -> Result<(), StoreError> {
			self.held.lock().unwrap().insert(user.to_owned(), password.to_owned());
			Ok(())
		}
		fn delete(&self, user: &str) -> Result<(), StoreError> {
			self.held.lock().unwrap().remove(user);
			Ok(())
		}
	}

	#[test]
	fn the_secret_service_wins_and_the_helper_is_not_even_looked_for() {
		let s = choose(None, true, || panic!("the helper was looked for"), "tern-db").unwrap();
		assert_eq!((s.name, s.windows), ("the keyring", false));
	}

	#[test]
	fn outside_wsl_there_is_no_helper_and_the_reason_is_the_secret_services() {
		let why = choose(Some("there is no Secret Service"), false, || panic!("the helper was used"), "tern-db")
			.err()
			.unwrap();
		assert_eq!(why, "there is no Secret Service");
	}

	#[test]
	fn under_wsl_without_a_secret_service_the_windows_helper_is_the_store() {
		let s = choose(Some("no bus"), true, || Ok("/mnt/c/x/tern-db.exe".into()), "tern-db").unwrap();
		assert_eq!((s.name, s.windows), ("Windows Credential Manager", true));
		assert!(s.broken.lock().unwrap().is_none());
	}

	#[test]
	fn when_neither_store_works_the_reason_names_both() {
		let why = choose(
			Some("there is no Secret Service"),
			true,
			|| Err("there is no Windows tern-db.exe".into()),
			"tern-db",
		)
		.err()
		.unwrap();
		assert!(
			why.contains("Secret Service")
				&& why.contains("Windows Credential Manager")
				&& why.contains("no Windows tern-db.exe"),
			"{why}"
		);
	}

	#[test]
	fn a_stored_password_is_found_and_forgotten_when_the_server_refuses_it() {
		let c = conn("sql01", 1433, "Lego", "sa");
		let memory = std::sync::Arc::new(Memory::default());
		let store = ActiveStore::new(Box::new(memory.clone()), "the keyring", false);
		assert_eq!(get_in(&store, &c).unwrap(), None);
		set_in(&store, &c, "old").unwrap();
		assert_eq!(get_in(&store, &c).unwrap().as_deref(), Some("old"));
		forget_in(&store, &c);
		assert_eq!(get_in(&store, &c).unwrap(), None);
		forget_in(&store, &c);
	}

	#[test]
	fn a_store_that_proved_unusable_is_remembered_as_unavailable() {
		struct Old;
		impl Backend for Old {
			fn get(&self, _: &str) -> Result<Option<String>, StoreError> {
				Err(StoreError { message: "tern-db.exe is older than 0.1.9".into(), unavailable: true })
			}
			fn set(&self, _: &str, _: &str) -> Result<(), StoreError> {
				unreachable!()
			}
			fn delete(&self, _: &str) -> Result<(), StoreError> {
				unreachable!()
			}
		}
		let store = ActiveStore::new(Box::new(Old), "Windows Credential Manager", true);
		let c = conn("h", 1, "d", "u");
		assert!(store.broken.lock().unwrap().is_none());
		assert!(get_in(&store, &c).unwrap_err().contains("older than 0.1.9"));
		assert!(store.broken.lock().unwrap().as_deref().is_some_and(|m| m.contains("0.1.9")));
	}

	#[test]
	fn the_keyring_user_is_the_pgpass_tuple() {
		assert_eq!(keyring_user(&conn("h", 6543, "d", "u")), "u@h:6543/d");
	}
}
