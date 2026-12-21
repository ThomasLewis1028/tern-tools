//! `connections.toml`: where the connections live, and the rules they must keep.
//!
//! The file holds no secrets. Every error names the connection and the field.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// The database engine a connection speaks to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
	/// PostgreSQL.
	Postgres,
	/// Microsoft SQL Server and Azure SQL (TDS).
	Mssql,
	/// A SQLite database file on this machine.
	Sqlite,
}

impl Kind {
	/// The word in `connections.toml`.
	pub const fn key(self) -> &'static str {
		match self {
			Self::Postgres => "postgres",
			Self::Mssql => "mssql",
			Self::Sqlite => "sqlite",
		}
	}

	/// What the person calls it.
	pub const fn label(self) -> &'static str {
		match self {
			Self::Postgres => "PostgreSQL",
			Self::Mssql => "SQL Server",
			Self::Sqlite => "SQLite",
		}
	}

	/// The port a server of this kind listens on unless told otherwise; 0 for a file, which has none.
	pub const fn default_port(self) -> u16 {
		match self {
			Self::Postgres => 5432,
			Self::Mssql => 1433,
			Self::Sqlite => 0,
		}
	}

	/// Whether the database is a file on this machine rather than a server: no host, port, login, tunnel or password.
	pub const fn is_file(self) -> bool {
		matches!(self, Self::Sqlite)
	}

	/// The SQL this engine speaks.
	pub const fn dialect(self) -> crate::dialect::Dialect {
		match self {
			Self::Postgres => crate::dialect::Dialect::Postgres,
			Self::Mssql => crate::dialect::Dialect::TSql,
			Self::Sqlite => crate::dialect::Dialect::Sqlite,
		}
	}
}

/// How a SQL Server login is proven.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
	/// A SQL login: `user` and a password.
	Sql,
	/// Windows / Active Directory: the current Windows user (SSPI), or `DOMAIN\user` with a password.
	Windows,
	/// Microsoft Entra ID: an access token from `token_command`.
	Entra,
}

impl Auth {
	/// The word in `connections.toml`.
	pub const fn key(self) -> &'static str {
		match self {
			Self::Sql => "sql",
			Self::Windows => "windows",
			Self::Entra => "entra",
		}
	}
}

/// Whether the SQL Server link is encrypted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Encrypt {
	/// Always, and fail when the server cannot.
	Required,
	/// When the server offers it.
	On,
	/// The login only (Azure SQL refuses this).
	Off,
}

impl Encrypt {
	/// The word in `connections.toml`.
	pub const fn key(self) -> &'static str {
		match self {
			Self::Required => "required",
			Self::On => "on",
			Self::Off => "off",
		}
	}
}

/// Whether `host` is an Azure SQL logical server, which insists on encryption.
pub fn is_azure_host(host: &str) -> bool {
	host.to_ascii_lowercase().ends_with(".database.windows.net")
}

/// Where `auth = "entra"` gets its token without a `token_command`, for the form's hint (DEC-048).
pub const ENTRA_SOURCES: &str = "the Windows Azure CLI when in WSL, then az";

/// How hard a direct or tunnelled connection insists on TLS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SslMode {
	/// Never.
	Disable,
	/// If the server offers it.
	Prefer,
	/// Always.
	Require,
}

/// Which databases and schemas of a server the sidebar shows and reads (DEC-044). Nothing is ever hidden on the server;
/// a hidden one is simply never queried.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Visibility {
	/// `databases = [..]`: exactly these databases. `None`: every database but the engine's own (`master`, `tempdb`…).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub databases: Option<Vec<String>>,
	/// `[connection.schemas]`: per database, exactly these schemas. A database without an entry shows every schema but
	/// the engine's own.
	#[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
	pub schemas: std::collections::BTreeMap<String, Vec<String>>,
}

impl Visibility {
	/// Whether nothing was chosen: every database and schema shows (the engine's own behind the "System" toggle).
	pub fn is_default(&self) -> bool {
		self.databases.is_none() && self.schemas.is_empty()
	}

	/// The databases of `all` (a server's, in its order) that show: the chosen ones, or every one that is not the
	/// engine's own, or is when `system` is on.
	pub fn databases_shown<'a>(&self, all: &'a [crate::catalog::DatabaseName], system: bool) -> Vec<&'a str> {
		all.iter()
			.filter(|d| match &self.databases {
				Some(chosen) => chosen.contains(&d.name),
				None => system || !d.system,
			})
			.map(|d| d.name.as_str())
			.collect()
	}

	/// Whether database `name` shows.
	pub fn shows_database(&self, all: &[crate::catalog::DatabaseName], system: bool, name: &str) -> bool {
		self.databases_shown(all, system).contains(&name)
	}

	/// The schemas chosen for `database`, or `None` for every one that is not the engine's own.
	pub fn schemas_of(&self, database: &str) -> Option<&[String]> {
		self.schemas.get(database).map(Vec::as_slice)
	}
}

/// One validated connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Connection {
	/// What the connection is called; unique.
	pub name: String,
	/// The engine.
	pub kind: Kind,
	/// An `ssh` alias to tunnel through, if any.
	pub ssh: Option<String>,
	/// The database host as the ssh host (or this machine) sees it.
	pub host: String,
	/// The database port.
	pub port: u16,
	/// The database name. SQLite: the path of the database file (`path` in `connections.toml`), with a leading `~/`
	/// meaning the home directory.
	pub database: String,
	/// The role.
	pub user: String,
	/// Whether every statement runs in a READ ONLY transaction (default true).
	pub read_only: bool,
	/// TLS preference.
	pub sslmode: SslMode,
	/// A container on `ssh` (or this machine) whose network address is looked up at every connect, for a server that
	/// publishes no port (DEC-025). `port` is then the port inside the container.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub container: Option<String>,
	/// SQL Server: the named instance, found through SQL Browser (UDP 1434). Direct connections only.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub instance: Option<String>,
	/// SQL Server: how the login is proven.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub auth: Option<Auth>,
	/// SQL Server: whether the link is encrypted.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub encrypt: Option<Encrypt>,
	/// SQL Server: accept any server certificate (a self-signed on-prem server needs this).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub trust_server_certificate: Option<bool>,
	/// SQL Server with `auth = "entra"`: the command that prints the access token; `None` is the Azure CLI, Windows's under WSL first ([`ENTRA_SOURCES`]).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub token_command: Option<String>,
	/// SQLite: make the file when it is missing. Off by default, so a mistyped path is an error and not a new, empty
	/// database. Needs `read_only = false`.
	#[serde(skip_serializing_if = "std::ops::Not::not")]
	pub create: bool,
	/// The databases and schemas the sidebar shows (DEC-044).
	#[serde(flatten)]
	pub visibility: Visibility,
}

impl Connection {
	/// A SQLite connection to the file at `path`: everything that belongs to a server is empty.
	pub fn file(name: impl Into<String>, path: impl Into<String>, read_only: bool, create: bool) -> Self {
		Self {
			name: name.into(),
			kind: Kind::Sqlite,
			ssh: None,
			host: "localhost".to_owned(),
			port: Kind::Sqlite.default_port(),
			database: path.into(),
			user: String::new(),
			read_only,
			sslmode: SslMode::Prefer,
			container: None,
			instance: None,
			auth: None,
			encrypt: None,
			trust_server_certificate: None,
			token_command: None,
			create,
			visibility: Visibility::default(),
		}
	}

	/// The SQLite file this connection opens, with `~/` expanded; `None` for a server.
	pub fn file_path(&self) -> Option<PathBuf> {
		self.kind.is_file().then(|| crate::export::expand_home(&self.database))
	}

	/// Where the database is, for a row or a title: `host:port/database`, or the file's path.
	pub fn address(&self) -> String {
		if self.kind.is_file() {
			self.database.clone()
		} else {
			format!("{}:{}/{}", self.host, self.port, self.database)
		}
	}
}

/// A configuration problem, worded for a person.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
	/// The file could not be read.
	#[error("cannot read {}: {source}", path.display())]
	Read {
		/// The file.
		path: PathBuf,
		/// Why.
		source: std::io::Error,
	},
	/// The file is not valid TOML.
	#[error("{}: {message}", path.display())]
	Syntax {
		/// The file.
		path: PathBuf,
		/// The parser's message, with its line.
		message: String,
	},
	/// A field is missing or wrong.
	#[error("{}: {what}: field `{field}` {problem}", path.display())]
	Field {
		/// The file.
		path: PathBuf,
		/// `connection #2 ("name")`.
		what: String,
		/// The field's name.
		field: String,
		/// What is wrong with it.
		problem: String,
	},
	/// The file is valid but unusable as a whole.
	#[error("{}: {message}", path.display())]
	Whole {
		/// The file.
		path: PathBuf,
		/// What is wrong.
		message: String,
	},
	/// No connection has this name.
	#[error("no connection named {name:?}{}", known_hint(known))]
	Unknown {
		/// What was asked for.
		name: String,
		/// The names that exist.
		known: Vec<String>,
	},
}

fn known_hint(known: &[String]) -> String {
	if known.is_empty() {
		" (no connections are configured)".to_owned()
	} else {
		format!(" (known: {})", known.iter().map(|n| format!("{n:?}")).collect::<Vec<_>>().join(", "))
	}
}

/// The configuration file: `$XDG_CONFIG_HOME/tern-db/connections.toml`, else `~/.config/…`; on Windows
/// `%APPDATA%\tern-db\connections.toml` (DEC-035).
pub fn config_path() -> PathBuf {
	#[cfg(windows)]
	{
		dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("tern-db").join("connections.toml")
	}
	#[cfg(not(windows))]
	config_path_from(
		std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
		std::env::var_os("HOME").map(PathBuf::from),
	)
}

#[cfg(not(windows))]
fn config_path_from(xdg: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
	let base = xdg
		.filter(|p| p.is_absolute())
		.or_else(|| home.map(|h| h.join(".config")))
		.unwrap_or_else(|| PathBuf::from(".config"));
	base.join("tern-db").join("connections.toml")
}

/// Loads and validates the configuration file. A missing file is no connections.
pub fn load(path: &Path) -> Result<Vec<Connection>, ConfigError> {
	let text = match std::fs::read_to_string(path) {
		Ok(t) => t,
		Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
		Err(source) => return Err(ConfigError::Read { path: path.to_owned(), source }),
	};
	parse(&text, path)
}

/// Parses and validates configuration text; `path` only names the file in errors.
pub fn parse(text: &str, path: &Path) -> Result<Vec<Connection>, ConfigError> {
	let root: toml::Table = text
		.parse()
		.map_err(|e: toml::de::Error| ConfigError::Syntax { path: path.to_owned(), message: e.to_string() })?;
	let whole = |message: String| ConfigError::Whole { path: path.to_owned(), message };
	if let Some(key) = root.keys().find(|k| k.as_str() != "connection") {
		return Err(whole(format!("unknown top-level key `{key}` (only [[connection]] tables are read)")));
	}
	let Some(list) = root.get("connection") else { return Ok(Vec::new()) };
	let toml::Value::Array(list) = list else {
		return Err(whole("`connection` must be an array of tables: write [[connection]]".to_owned()));
	};
	let mut out: Vec<Connection> = Vec::new();
	for (i, item) in list.iter().enumerate() {
		let toml::Value::Table(table) = item else {
			return Err(whole(format!("connection #{}: must be a table", i + 1)));
		};
		let label = table
			.get("name")
			.and_then(toml::Value::as_str)
			.map_or_else(|| format!("connection #{}", i + 1), |n| format!("connection #{} ({n:?})", i + 1));
		let conn = validate(table, &label, path)?;
		if out.iter().any(|c| c.name == conn.name) {
			return Err(ConfigError::Field {
				path: path.to_owned(),
				what: label,
				field: "name".to_owned(),
				problem: format!("duplicates an earlier connection ({:?}); names must be unique", conn.name),
			});
		}
		out.push(conn);
	}
	Ok(out)
}

const FIELDS: [&str; 19] = [
	"name",
	"kind",
	"ssh",
	"host",
	"port",
	"database",
	"user",
	"read_only",
	"sslmode",
	"container",
	"instance",
	"auth",
	"encrypt",
	"trust_server_certificate",
	"token_command",
	"path",
	"create",
	"databases",
	"schemas",
];

/// The fields only a SQL Server connection has.
const MSSQL_ONLY: [&str; 5] = ["instance", "auth", "encrypt", "trust_server_certificate", "token_command"];

/// The fields only a SQLite connection has.
const SQLITE_ONLY: [&str; 2] = ["path", "create"];

/// The fields a server has and a file does not.
const SERVER_ONLY: [&str; 13] = [
	"ssh",
	"host",
	"port",
	"database",
	"user",
	"sslmode",
	"container",
	"instance",
	"auth",
	"encrypt",
	"trust_server_certificate",
	"token_command",
	"databases",
];

fn validate(t: &toml::Table, what: &str, path: &Path) -> Result<Connection, ConfigError> {
	let err = |field: &str, problem: String| ConfigError::Field {
		path: path.to_owned(),
		what: what.to_owned(),
		field: field.to_owned(),
		problem,
	};
	if let Some(key) = t.keys().find(|k| !FIELDS.contains(&k.as_str())) {
		return Err(err(key, format!("is not a known field (known: {})", FIELDS.join(", "))));
	}
	let string = |field: &str| -> Result<Option<String>, ConfigError> {
		match t.get(field) {
			None => Ok(None),
			Some(toml::Value::String(s)) => Ok(Some(s.clone())),
			Some(other) => Err(err(field, format!("must be a string, not {}", other.type_str()))),
		}
	};
	let required = |field: &str| -> Result<String, ConfigError> {
		string(field)?
			.filter(|s| !s.trim().is_empty())
			.ok_or_else(|| err(field, "is required and must not be empty".to_owned()))
	};

	let name = required("name")?;
	if name.chars().any(char::is_control) {
		return Err(err("name", "must not contain control characters".to_owned()));
	}
	let kind = match string("kind")?.as_deref() {
		None | Some("postgres") => Kind::Postgres,
		Some("mssql") => Kind::Mssql,
		Some("sqlite") => Kind::Sqlite,
		Some(other) => {
			return Err(err("kind", format!("is {other:?}; use \"postgres\", \"mssql\" or \"sqlite\"")));
		}
	};
	if kind == Kind::Sqlite {
		return validate_sqlite(t, name, &err, string("path")?);
	}
	if let Some(f) = SQLITE_ONLY.iter().find(|f| t.contains_key(**f)) {
		return Err(err(f, "only applies to kind = \"sqlite\"".to_owned()));
	}
	match kind {
		Kind::Postgres => {
			if let Some(f) = MSSQL_ONLY.iter().find(|f| t.contains_key(**f)) {
				return Err(err(f, "only applies to kind = \"mssql\"".to_owned()));
			}
		}
		Kind::Mssql => {
			if t.contains_key("sslmode") {
				return Err(err(
					"sslmode",
					"only applies to kind = \"postgres\"; use `encrypt` for SQL Server".to_owned(),
				));
			}
		}
		Kind::Sqlite => unreachable!("returned above"),
	}
	let ssh = string("ssh")?.filter(|s| !s.is_empty());
	if let Some(alias) = &ssh
		&& (alias.starts_with('-') || alias.chars().any(|c| c.is_whitespace() || c.is_control()))
	{
		return Err(err("ssh", format!("{alias:?} is not an ssh host alias (no spaces, must not start with `-`)")));
	}
	let host = string("host")?.unwrap_or_else(|| "localhost".to_owned());
	if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) || host.starts_with('-') {
		return Err(err("host", format!("{host:?} is not a host name or address")));
	}
	let port = match t.get("port") {
		None => kind.default_port(),
		Some(toml::Value::Integer(n)) => u16::try_from(*n)
			.ok()
			.filter(|p| *p != 0)
			.ok_or_else(|| err("port", format!("must be 1-65535, got {n}")))?,
		Some(other) => return Err(err("port", format!("must be an integer, not {}", other.type_str()))),
	};
	let auth = match (kind, string("auth")?.as_deref()) {
		(Kind::Postgres | Kind::Sqlite, _) => None,
		(Kind::Mssql, None | Some("sql")) => Some(Auth::Sql),
		(Kind::Mssql, Some("windows")) => Some(Auth::Windows),
		(Kind::Mssql, Some("entra")) => Some(Auth::Entra),
		(Kind::Mssql, Some(other)) => {
			return Err(err("auth", format!("is {other:?}; use \"sql\", \"windows\" or \"entra\"")));
		}
	};
	let (database, user) = match kind {
		Kind::Postgres => (required("database")?, required("user")?),
		Kind::Sqlite => unreachable!("returned above"),
		Kind::Mssql => {
			// The database is optional: the login's default is used. The user is for SQL logins (required) and for a
			// Windows login that names its domain user; Entra gets its identity from the token.
			let user = match auth {
				Some(Auth::Sql) => required("user")?,
				_ => string("user")?.unwrap_or_default(),
			};
			(string("database")?.unwrap_or_default(), user)
		}
	};
	let read_only = match t.get("read_only") {
		None => true,
		Some(toml::Value::Boolean(b)) => *b,
		Some(other) => return Err(err("read_only", format!("must be true or false, not {}", other.type_str()))),
	};
	let sslmode = match string("sslmode")?.as_deref() {
		None | Some("prefer") => SslMode::Prefer,
		Some("disable") => SslMode::Disable,
		Some("require") => SslMode::Require,
		Some(other) => {
			return Err(err("sslmode", format!("is {other:?}; use \"disable\", \"prefer\" or \"require\"")));
		}
	};
	let container = string("container")?.filter(|s| !s.is_empty());
	if let Some(c) = &container {
		if !is_container_name(c) {
			return Err(err(
				"container",
				format!(
					"{c:?} is not a container name (letters, digits, `_`, `.` and `-`; it must not start with `-`)"
				),
			));
		}
		// The container's address is the host: an explicit one would say two things.
		if t.contains_key("host") && host != "localhost" {
			return Err(err(
				"container",
				format!(
					"conflicts with host = {host:?}: the container's address is looked up at every connect; drop one of them"
				),
			));
		}
	}
	let mut instance = None;
	let mut encrypt = None;
	let mut trust_server_certificate = None;
	let mut token_command = None;
	if kind == Kind::Mssql {
		instance = string("instance")?.filter(|s| !s.is_empty());
		if let Some(i) = &instance {
			if !i.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '#' | '@' | '-')) {
				return Err(err(
					"instance",
					format!("{i:?} is not an instance name (letters, digits and `_ $ # @ -`)"),
				));
			}
			let because = if ssh.is_some() {
				Some("an ssh tunnel (SQL Browser is UDP, which `ssh -L` cannot carry)")
			} else if container.is_some() {
				Some("`container`")
			} else if t.contains_key("port") {
				Some("`port` (SQL Browser tells the port)")
			} else {
				None
			};
			if let Some(b) = because {
				return Err(err("instance", format!("cannot be used with {b}")));
			}
		}
		encrypt = Some(match string("encrypt")?.as_deref() {
			None | Some("required") => Encrypt::Required,
			Some("on") => Encrypt::On,
			Some("off") => Encrypt::Off,
			Some(other) => {
				return Err(err("encrypt", format!("is {other:?}; use \"required\", \"on\" or \"off\"")));
			}
		});
		if encrypt == Some(Encrypt::Off) && is_azure_host(&host) {
			return Err(err(
				"encrypt",
				format!("cannot be \"off\": {host} is an Azure SQL server, which forces encryption"),
			));
		}
		trust_server_certificate = Some(match t.get("trust_server_certificate") {
			None => false,
			Some(toml::Value::Boolean(b)) => *b,
			Some(other) => {
				return Err(err(
					"trust_server_certificate",
					format!("must be true or false, not {}", other.type_str()),
				));
			}
		});
		token_command = string("token_command")?.filter(|s| !s.trim().is_empty());
		if token_command.is_some() && auth != Some(Auth::Entra) {
			return Err(err("token_command", "only applies to auth = \"entra\"".to_owned()));
		}
		if token_command.as_ref().is_some_and(|c| c.chars().any(|ch| ch.is_control())) {
			return Err(err("token_command", "must not contain control characters".to_owned()));
		}
		if auth == Some(Auth::Windows) && !user.is_empty() && !user.contains('\\') && !user.contains('@') {
			return Err(err(
				"user",
				format!(
					"{user:?} must name its domain for a Windows login (`DOMAIN\\user` or `user@domain`), or be left out to use the current Windows user"
				),
			));
		}
	}
	let visibility = Visibility { databases: name_list(t, "databases", &err)?, schemas: schema_lists(t, &err)? };
	Ok(Connection {
		name,
		kind,
		ssh,
		host,
		port,
		database,
		user,
		read_only,
		sslmode,
		container,
		instance,
		auth,
		encrypt,
		trust_server_certificate,
		token_command,
		create: false,
		visibility,
	})
}

/// A SQLite connection: a name, the file's `path`, whether it may write (`read_only`) and whether a missing file is made
/// (`create`). Everything that belongs to a server is refused rather than ignored.
fn validate_sqlite(
	t: &toml::Table,
	name: String,
	err: &dyn Fn(&str, String) -> ConfigError,
	path: Option<String>,
) -> Result<Connection, ConfigError> {
	if let Some(f) = SERVER_ONLY.iter().find(|f| t.contains_key(**f)) {
		let hint = if *f == "database" { "; the file is `path`" } else { "" };
		return Err(err(f, format!("does not apply to kind = \"sqlite\"{hint}")));
	}
	if t.contains_key("schemas") {
		return Err(err("schemas", "does not apply to kind = \"sqlite\"".to_owned()));
	}
	let path = path
		.filter(|p| !p.trim().is_empty())
		.ok_or_else(|| err("path", "is required and must not be empty".to_owned()))?;
	if path.chars().any(char::is_control) {
		return Err(err("path", "must not contain control characters".to_owned()));
	}
	let expanded = crate::export::expand_home(&path);
	if !expanded.is_absolute() {
		return Err(err("path", format!("{path:?} must be an absolute path, or start with `~/`")));
	}
	let flag = |field: &str, default: bool| match t.get(field) {
		None => Ok(default),
		Some(toml::Value::Boolean(b)) => Ok(*b),
		Some(other) => Err(err(field, format!("must be true or false, not {}", other.type_str()))),
	};
	let read_only = flag("read_only", true)?;
	let create = flag("create", false)?;
	if create && read_only {
		return Err(err("create", "needs read_only = false: a read-only connection cannot make the file".to_owned()));
	}
	Ok(Connection::file(name, path, read_only, create))
}

/// `field = ["a", "b"]`: names that are not empty, each once, in the order written. `None` when the key is absent.
fn name_list(
	t: &toml::Table,
	field: &str,
	err: &dyn Fn(&str, String) -> ConfigError,
) -> Result<Option<Vec<String>>, ConfigError> {
	match t.get(field) {
		None => Ok(None),
		Some(toml::Value::Array(a)) => names(a, field, "", err).map(Some),
		Some(other) => Err(err(field, format!("must be an array of names, not {}", other.type_str()))),
	}
}

/// `[connection.schemas]`: a table of `database = ["schema", …]`.
fn schema_lists(
	t: &toml::Table,
	err: &dyn Fn(&str, String) -> ConfigError,
) -> Result<std::collections::BTreeMap<String, Vec<String>>, ConfigError> {
	let mut out = std::collections::BTreeMap::new();
	match t.get("schemas") {
		None => {}
		Some(toml::Value::Table(m)) => {
			for (db, v) in m {
				let toml::Value::Array(a) = v else {
					return Err(err(
						"schemas",
						format!("{db:?} must be an array of schema names, not {}", v.type_str()),
					));
				};
				out.insert(db.clone(), names(a, "schemas", &format!("{db:?}: "), err)?);
			}
		}
		Some(other) => {
			return Err(err(
				"schemas",
				format!("must be a table of database = [schema names], not {}", other.type_str()),
			));
		}
	}
	Ok(out)
}

fn names(
	a: &[toml::Value],
	field: &str,
	of: &str,
	err: &dyn Fn(&str, String) -> ConfigError,
) -> Result<Vec<String>, ConfigError> {
	let mut out: Vec<String> = Vec::new();
	for (i, v) in a.iter().enumerate() {
		let Some(name) = v.as_str().filter(|n| !n.trim().is_empty() && !n.chars().any(char::is_control)) else {
			return Err(err(field, format!("{of}entry {} must be a name: a string that is not empty", i + 1)));
		};
		if !out.iter().any(|n| n == name) {
			out.push(name.to_owned());
		}
	}
	Ok(out)
}

/// Whether `s` can be a Docker or Podman container name (the rules of the engines, and safe to put in a command).
pub fn is_container_name(s: &str) -> bool {
	let mut chars = s.chars();
	chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
		&& chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
		&& s.len() <= 128
}

/// A file path that is absolute wherever the tests run: Windows wants a drive.
#[cfg(test)]
pub(crate) const TEST_FILE: &str = if cfg!(windows) { "C:/data/app.db" } else { "/data/app.db" };

/// Finds a connection by exact name.
pub fn find(connections: Vec<Connection>, name: &str) -> Result<Connection, ConfigError> {
	let known = connections.iter().map(|c| c.name.clone()).collect();
	connections
		.into_iter()
		.find(|c| c.name == name)
		.ok_or_else(|| ConfigError::Unknown { name: name.to_owned(), known })
}

#[cfg(test)]
mod tests {
	use super::*;

	fn parse_str(s: &str) -> Result<Vec<Connection>, String> {
		parse(s, Path::new("c.toml")).map_err(|e| e.to_string())
	}

	const GOOD: &str = r#"
[[connection]]
name = "klods (ds1)"
kind = "postgres"
ssh = "ds1"
host = "localhost"
port = 5432
database = "klods"
user = "klods"
"#;

	#[test]
	fn a_full_connection_validates_with_read_only_defaulting_on() {
		let c = parse_str(GOOD).unwrap();
		assert_eq!(c.len(), 1);
		assert_eq!(c[0].name, "klods (ds1)");
		assert_eq!(c[0].ssh.as_deref(), Some("ds1"));
		assert!(c[0].read_only);
		assert_eq!(c[0].sslmode, SslMode::Prefer);
	}

	#[test]
	fn defaults_fill_kind_host_and_port() {
		let c = parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\nread_only=false").unwrap();
		assert_eq!((c[0].host.as_str(), c[0].port, c[0].kind), ("localhost", 5432, Kind::Postgres));
		assert!(!c[0].read_only);
	}

	#[test]
	fn errors_name_the_connection_and_the_field() {
		let e = parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\nport=70000").unwrap_err();
		assert!(e.contains("connection #1 (\"a\")") && e.contains("field `port`") && e.contains("70000"), "{e}");
		let e = parse_str("[[connection]]\nname='a'\nuser='u'").unwrap_err();
		assert!(e.contains("field `database`") && e.contains("required"), "{e}");
		let e = parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\nread_only='yes'").unwrap_err();
		assert!(e.contains("field `read_only`") && e.contains("true or false"), "{e}");
		let e = parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\nsslmode='verify-full'").unwrap_err();
		assert!(e.contains("field `sslmode`"), "{e}");
		let e = parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\nkind='mariadb'").unwrap_err();
		assert!(e.contains("field `kind`") && e.contains("postgres"), "{e}");
	}

	#[test]
	fn unknown_fields_and_duplicate_names_are_rejected() {
		let e = parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\npasword='x'").unwrap_err();
		assert!(e.contains("field `pasword`") && e.contains("not a known field"), "{e}");
		let two = format!("{GOOD}{GOOD}");
		let e = parse_str(&two).unwrap_err();
		assert!(e.contains("connection #2") && e.contains("field `name`") && e.contains("unique"), "{e}");
	}

	#[test]
	fn a_container_is_validated_and_conflicts_with_an_explicit_host() {
		let c =
			parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\nssh='ds1'\ncontainer='wiki-js-db-1'").unwrap();
		assert_eq!(c[0].container.as_deref(), Some("wiki-js-db-1"));
		assert_eq!(
			(c[0].host.as_str(), c[0].port),
			("localhost", 5432),
			"the defaults stay: the port is the one in the container"
		);
		// No ssh is fine: the container is on this machine.
		assert!(parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\ncontainer='pg'").is_ok());
		// localhost is the default, so saying it is not a conflict; any other host is.
		assert!(
			parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\nhost='localhost'\ncontainer='pg'").is_ok()
		);
		let e =
			parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\nhost='10.0.0.5'\ncontainer='pg'").unwrap_err();
		assert!(e.contains("field `container`") && e.contains("conflicts with host"), "{e}");
		// A name that could be an option or carry shell syntax is refused.
		for bad in ["-rm", "a b", "a;b", "a$(x)", "../x", ""] {
			let toml = format!("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\ncontainer='{bad}'");
			let r = parse_str(&toml);
			if bad.is_empty() {
				assert!(r.unwrap()[0].container.is_none(), "an empty container is none");
			} else {
				assert!(r.unwrap_err().contains("field `container`"), "{bad}");
			}
		}
	}

	#[test]
	fn an_ssh_alias_cannot_be_an_option() {
		let e = parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\nssh='-oProxyCommand=x'").unwrap_err();
		assert!(e.contains("field `ssh`"), "{e}");
	}

	#[test]
	fn a_missing_file_is_no_connections_and_toml_errors_carry_the_file() {
		assert!(load(Path::new("/nonexistent/tern-db.toml")).unwrap().is_empty());
		let e = parse_str("[[connection").unwrap_err();
		assert!(e.starts_with("c.toml:"), "{e}");
	}

	#[test]
	fn unknown_connection_lists_the_known_ones() {
		let c = parse_str(GOOD).unwrap();
		let e = find(c, "nope").unwrap_err().to_string();
		assert!(e.contains("\"nope\"") && e.contains("klods (ds1)"), "{e}");
	}

	// The unit cannot be tested with Unix paths on Windows, where the real function uses `dirs`.
	#[cfg(unix)]
	#[test]
	fn config_path_respects_xdg_then_home() {
		assert_eq!(
			config_path_from(Some("/x".into()), Some("/h".into())),
			PathBuf::from("/x/tern-db/connections.toml")
		);
		assert_eq!(config_path_from(None, Some("/h".into())), PathBuf::from("/h/.config/tern-db/connections.toml"));
		assert_eq!(
			config_path_from(Some("relative".into()), Some("/h".into())),
			PathBuf::from("/h/.config/tern-db/connections.toml")
		);
	}

	#[test]
	fn a_sql_server_connection_has_its_own_defaults_and_fields() {
		let c = parse_str("[[connection]]\nname='w'\nkind='mssql'\nhost='sql.corp'\nuser='sa'").unwrap();
		let c = &c[0];
		assert_eq!((c.kind, c.port, c.database.as_str()), (Kind::Mssql, 1433, ""));
		assert_eq!(
			(c.auth, c.encrypt, c.trust_server_certificate),
			(Some(Auth::Sql), Some(Encrypt::Required), Some(false))
		);
		assert!(c.read_only);
		let c = parse_str(
			"[[connection]]\nname='e'\nkind='mssql'\nhost='x.database.windows.net'\nauth='entra'\ndatabase='app'\ntoken_command='echo t'",
		)
		.unwrap();
		assert_eq!(
			(c[0].auth, c[0].user.as_str(), c[0].token_command.as_deref()),
			(Some(Auth::Entra), "", Some("echo t"))
		);
		let c = parse_str("[[connection]]\nname='i'\nkind='mssql'\nhost='h'\nuser='u'\ninstance='SQLEXPRESS'").unwrap();
		assert_eq!(c[0].instance.as_deref(), Some("SQLEXPRESS"));
	}

	#[test]
	fn sql_server_validation_names_the_field() {
		let e = |t: &str| parse_str(&format!("[[connection]]\nname='a'\nkind='mssql'\nhost='h'\n{t}")).unwrap_err();
		assert!(e("auth='kerberos'").contains("field `auth`"));
		assert!(e("auth='sql'").contains("field `user`") && e("auth='sql'").contains("required"));
		assert!(e("user='u'\nencrypt='maybe'").contains("field `encrypt`"));
		assert!(e("user='u'\nsslmode='require'").contains("field `sslmode`"));
		assert!(e("user='u'\ntrust_server_certificate='yes'").contains("field `trust_server_certificate`"));
		assert!(e("user='u'\ntoken_command='echo'").contains("field `token_command`"));
		assert!(e("user='u'\ninstance='A B'").contains("field `instance`"));
		assert!(e("user='u'\ninstance='I'\nport=1500").contains("field `instance`"));
		assert!(e("user='u'\ninstance='I'\nssh='ds1'").contains("ssh tunnel"));
		assert!(e("auth='windows'\nuser='thomas'").contains("domain"));
		assert!(parse_str("[[connection]]\nname='a'\nkind='mssql'\nhost='h'\nauth='windows'").is_ok());
		assert!(
			parse_str("[[connection]]\nname='a'\nkind='mssql'\nhost='h'\nauth='windows'\nuser='MILKY\\thomas'").is_ok()
		);
		// Azure SQL forces encryption.
		let az =
			parse_str("[[connection]]\nname='a'\nkind='mssql'\nhost='s.database.windows.net'\nuser='u'\nencrypt='off'")
				.unwrap_err();
		assert!(az.contains("field `encrypt`") && az.contains("Azure"), "{az}");
		// The SQL Server fields are refused on a PostgreSQL connection.
		let pg = parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\nencrypt='on'").unwrap_err();
		assert!(pg.contains("field `encrypt`") && pg.contains("mssql"), "{pg}");
		assert!(is_azure_host("X.Database.Windows.Net") && !is_azure_host("db.corp"));
	}

	#[test]
	fn the_databases_and_schemas_to_show_are_read_and_their_mistakes_name_the_field() {
		let ok = parse_str(
			"[[connection]]\nname='a'\nkind='mssql'\nhost='h'\nuser='u'\ndatabases = ['CRM', 'Accounting', 'CRM']\n\n[connection.schemas]\nCRM = ['dbo']\n'Auction online' = ['sales', 'dbo']\n",
		)
		.unwrap();
		let v = &ok[0].visibility;
		assert_eq!(
			v.databases.as_deref(),
			Some(&["CRM".to_owned(), "Accounting".to_owned()][..]),
			"each once, in order"
		);
		assert_eq!(v.schemas_of("Auction online"), Some(&["sales".to_owned(), "dbo".to_owned()][..]));
		assert_eq!(v.schemas_of("Accounting"), None, "no entry: every schema but the engine's own");
		assert!(!v.is_default());
		// Absent means every database but the engine's own.
		let plain = parse_str(GOOD).unwrap();
		assert!(plain[0].visibility.is_default() && plain[0].visibility.databases.is_none());
		// An empty list is a choice too: nothing shows.
		let none = parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\ndatabases = []").unwrap();
		assert_eq!(none[0].visibility.databases, Some(Vec::new()));
		// PostgreSQL has them too.
		assert!(parse_str("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\ndatabases=['d']").is_ok());
		let e =
			|extra: &str| parse_str(&format!("[[connection]]\nname='a'\ndatabase='d'\nuser='u'\n{extra}")).unwrap_err();
		assert!(e("databases = 'CRM'").contains("field `databases`"), "{}", e("databases = 'CRM'"));
		assert!(
			e("databases = ['a', '']").contains("field `databases`") && e("databases = ['a', '']").contains("entry 2")
		);
		assert!(e("databases = [1]").contains("field `databases`"));
		assert!(e("schemas = ['dbo']").contains("field `schemas`"));
		let bad = e("[connection.schemas]\nCRM = 'dbo'");
		assert!(bad.contains("field `schemas`") && bad.contains("\"CRM\""), "{bad}");
		let bad = e("[connection.schemas]\nCRM = ['dbo', ' ']");
		assert!(bad.contains("field `schemas`") && bad.contains("entry 2"), "{bad}");
	}

	#[test]
	fn the_choice_picks_databases_in_the_servers_order_and_the_engines_own_only_when_named_or_asked_for() {
		use crate::catalog::DatabaseName;
		let all = |names: &[(&str, bool)]| -> Vec<DatabaseName> {
			names.iter().map(|(n, s)| DatabaseName { name: (*n).to_owned(), system: *s }).collect()
		};
		let server = all(&[("master", true), ("tempdb", true), ("Accounting", false), ("CRM", false)]);
		let mut v = Visibility::default();
		assert_eq!(v.databases_shown(&server, false), ["Accounting", "CRM"]);
		assert_eq!(v.databases_shown(&server, true), ["master", "tempdb", "Accounting", "CRM"], "the System toggle");
		v.databases = Some(vec!["CRM".to_owned(), "master".to_owned(), "Gone".to_owned()]);
		assert_eq!(
			v.databases_shown(&server, false),
			["master", "CRM"],
			"server order; a name the server lost is not shown"
		);
		assert!(v.shows_database(&server, false, "master") && !v.shows_database(&server, false, "Accounting"));
	}

	fn file() -> String {
		format!("\n[[connection]]\nname = \"app data\"\nkind = \"sqlite\"\npath = \"{TEST_FILE}\"\n")
	}

	#[test]
	fn a_sqlite_connection_is_a_file_and_read_only_by_default() {
		let c = parse_str(&file()).unwrap().remove(0);
		assert_eq!((c.kind, c.database.as_str(), c.read_only, c.create), (Kind::Sqlite, TEST_FILE, true, false));
		assert_eq!((c.host.as_str(), c.port, c.user.as_str(), c.ssh.as_deref()), ("localhost", 0, "", None));
		assert_eq!(c.address(), TEST_FILE);
		let c = parse_str(&format!("{}read_only = false\ncreate = true\n", file())).unwrap().remove(0);
		assert!((!c.read_only, c.create) == (true, true));
		let home = parse_str("[[connection]]\nname = \"h\"\nkind = \"sqlite\"\npath = \"~/x.db\"\n").unwrap().remove(0);
		assert!(home.file_path().unwrap().is_absolute(), "~/ is the home directory");
	}

	#[test]
	fn a_sqlite_connection_refuses_what_a_file_does_not_have_and_what_cannot_work() {
		let bad = |extra: &str| parse_str(&format!("{}{extra}\n", file())).unwrap_err();
		for field in [
			"host = \"h\"",
			"port = 1",
			"user = \"u\"",
			"ssh = \"s\"",
			"container = \"c\"",
			"sslmode = \"disable\"",
			"auth = \"sql\"",
		] {
			let e = bad(field);
			assert!(e.contains("does not apply to kind = \"sqlite\""), "{field}: {e}");
		}
		assert!(bad("database = \"x\"").contains("the file is `path`"));
		assert!(bad("create = true").contains("needs read_only = false"));
		assert!(bad("create = \"yes\"").contains("must be true or false"));
		let e = parse_str("[[connection]]\nname = \"a\"\nkind = \"sqlite\"\n").unwrap_err();
		assert!(e.contains("`path` is required"), "{e}");
		let e = parse_str("[[connection]]\nname = \"a\"\nkind = \"sqlite\"\npath = \"data.db\"\n").unwrap_err();
		assert!(e.contains("absolute path"), "a relative path depends on where the program started: {e}");
		let e = parse_str(&GOOD.replace("kind = \"postgres\"", "kind = \"postgres\"\npath = \"/x\"")).unwrap_err();
		assert!(e.contains("only applies to kind = \"sqlite\""), "{e}");
	}
}
