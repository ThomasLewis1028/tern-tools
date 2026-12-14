//! How a SQL Server login is proven: a SQL login, the Windows user, or a Microsoft Entra access token.
//!
//! The Entra token comes from [`entra`]: the Windows Azure CLI under WSL, the local `az`, or the connection's own
//! `token_command`. It is cached in memory until shortly before it expires and never logged, written to a file or put
//! in an error message.

use tiberius::AuthMethod;

use super::entra::{self, Tools};
use crate::config::{Auth, Connection};
use crate::driver::DbError;

/// What a login is made of: the tiberius authentication, and whose it is when that is known (Entra).
pub struct Resolved {
	pub method: AuthMethod,
	/// "Signed in as tlewis2@company.com via Windows Azure CLI".
	pub identity: Option<String>,
}

/// The authentication for `conn`. `password` is what the person typed or the keyring held.
pub fn resolve(conn: &Connection, password: Option<&str>) -> Result<Resolved, DbError> {
	let plain = |method| Resolved { method, identity: None };
	match conn.auth.unwrap_or(Auth::Sql) {
		Auth::Sql => {
			let pw = password.ok_or_else(|| DbError::connection("password missing"))?;
			Ok(plain(AuthMethod::sql_server(&conn.user, pw)))
		}
		Auth::Windows => windows(conn, password).map(plain),
		Auth::Entra => {
			let login = entra::login(&Tools::detect(), &entra::CACHE, conn.token_command.as_deref())
				.map_err(DbError::connection)?;
			let identity = Some(login.describe());
			Ok(Resolved { method: AuthMethod::aad_token(login.token), identity })
		}
	}
}

/// SSPI as the current Windows user (no `user`), or `DOMAIN\user` with a password.
#[cfg(windows)]
fn windows(conn: &Connection, password: Option<&str>) -> Result<AuthMethod, DbError> {
	if conn.user.is_empty() {
		return Ok(AuthMethod::Integrated);
	}
	let pw = password.ok_or_else(|| DbError::connection("password missing"))?;
	Ok(AuthMethod::windows(&conn.user, pw))
}

/// tiberius can do NTLM on Unix only through its `sspi-rs` feature, which cannot be built next to the Surface Protocol
/// SDK (their RustCrypto pre-releases conflict, DEC-030); Kerberos needs the system's GSSAPI library.
#[cfg(not(windows))]
fn windows(_: &Connection, _: Option<&str>) -> Result<AuthMethod, DbError> {
	Err(DbError::client(
		"Windows authentication is only available when tern-db runs on Windows (SSPI). Use auth = \"sql\" or \"entra\" \
		 from here.",
	))
}

/// Whether logging in asks for a password: a SQL login, or a Windows login that names its domain user.
pub fn uses_password(conn: &Connection) -> bool {
	match conn.auth.unwrap_or(Auth::Sql) {
		Auth::Sql => true,
		Auth::Windows => !conn.user.is_empty(),
		Auth::Entra => false,
	}
}

/// Forgets every cached token (a login that the server refused may have been with a revoked one).
pub fn forget_tokens() {
	entra::CACHE.forget();
}
