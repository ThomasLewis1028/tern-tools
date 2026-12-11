//! How a SQL Server login is proven: a SQL login, the Windows user, or a Microsoft Entra access token.
//!
//! The token comes from a command (`az account get-access-token …` by default): it is cached in memory until shortly
//! before it expires and asked for again after that. It is never logged, never written to a file and never put in an
//! error message.

use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tiberius::AuthMethod;

use crate::config::{Auth, Connection, default_token_command};
use crate::driver::DbError;

/// A token is asked for again this long before it expires.
const REFRESH_BEFORE: Duration = Duration::from_secs(120);

/// A cached token: the text is the secret.
struct Cached {
	command: String,
	token: String,
	expires: SystemTime,
}

static CACHE: Mutex<Vec<Cached>> = Mutex::new(Vec::new());

/// The tiberius authentication for `conn`. `password` is what the person typed or the keyring held.
pub fn resolve(conn: &Connection, password: Option<&str>) -> Result<AuthMethod, DbError> {
	match conn.auth.unwrap_or(Auth::Sql) {
		Auth::Sql => {
			let pw = password.ok_or_else(|| DbError::connection("password missing"))?;
			Ok(AuthMethod::sql_server(&conn.user, pw))
		}
		Auth::Windows => windows(conn, password),
		Auth::Entra => {
			let command = conn.token_command.clone().unwrap_or_else(default_token_command);
			Ok(AuthMethod::aad_token(entra_token(&command)?))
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

/// A token for SQL Server from `command`, cached until it is about to expire.
pub fn entra_token(command: &str) -> Result<String, DbError> {
	let now = SystemTime::now();
	{
		let cache = CACHE.lock().expect("token cache lock");
		if let Some(c) = cache.iter().find(|c| c.command == command)
			&& c.expires > now + REFRESH_BEFORE
		{
			return Ok(c.token.clone());
		}
	}
	let token = run_token_command(command).map_err(DbError::connection)?;
	// A token that says when it expires is kept until then; one that does not (a stub, a custom command) is asked for
	// every time.
	if let Some(expires) = expiry(&token) {
		let mut cache = CACHE.lock().expect("token cache lock");
		cache.retain(|c| c.command != command);
		cache.push(Cached { command: command.to_owned(), token: token.clone(), expires });
	}
	Ok(token)
}

/// Forgets every cached token (a login that the server refused may have been with a revoked one).
pub fn forget_tokens() {
	CACHE.lock().expect("token cache lock").clear();
}

/// `command` as the platform shell runs it: `sh -c` on Unix, `cmd /S /C "…"` on Windows, whose quoting rules are its own,
/// so the line goes through unescaped.
fn shell(command: &str) -> Command {
	#[cfg(windows)]
	{
		use std::os::windows::process::CommandExt;
		let mut c = Command::new("cmd");
		c.args(["/S", "/C"]).raw_arg(format!("\"{command}\""));
		c
	}
	#[cfg(not(windows))]
	{
		let mut c = Command::new("sh");
		c.args(["-c", command]);
		c
	}
}

/// Runs the token command through the shell and returns what it printed. On failure the message is the command's own
/// stderr, verbatim, and says what to do.
fn run_token_command(command: &str) -> Result<String, String> {
	let mut cmd = shell(command);
	let out = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).output().map_err(|e| {
		format!("Could not run the Entra token command `{command}`: {e}. Install the Azure CLI and run `az login`.")
	})?;
	let stderr = String::from_utf8_lossy(&out.stderr);
	if !out.status.success() {
		return Err(format!(
			"The Entra token command `{command}` failed ({}):\n{}\nRun `az login` and try again.",
			out.status,
			stderr.trim_end()
		));
	}
	let token = String::from_utf8_lossy(&out.stdout).trim().to_owned();
	if token.is_empty() {
		return Err(format!(
			"The Entra token command `{command}` printed no token.{}\nRun `az login` and try again.",
			if stderr.trim().is_empty() { String::new() } else { format!("\n{}", stderr.trim_end()) }
		));
	}
	Ok(token)
}

/// The `exp` claim of a JWT: when it stops being valid.
fn expiry(token: &str) -> Option<SystemTime> {
	let payload = token.split('.').nth(1)?;
	let bytes = base64url_decode(payload)?;
	let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
	let exp = claims.get("exp")?.as_u64()?;
	Some(UNIX_EPOCH + Duration::from_secs(exp))
}

fn base64url_decode(s: &str) -> Option<Vec<u8>> {
	let mut out = Vec::with_capacity(s.len() * 3 / 4);
	let (mut acc, mut bits) = (0u32, 0u32);
	for c in s.trim_end_matches('=').bytes() {
		let v = match c {
			b'A'..=b'Z' => c - b'A',
			b'a'..=b'z' => c - b'a' + 26,
			b'0'..=b'9' => c - b'0' + 52,
			b'-' | b'+' => 62,
			b'_' | b'/' => 63,
			_ => return None,
		};
		acc = (acc << 6) | u32::from(v);
		bits += 6;
		if bits >= 8 {
			bits -= 8;
			out.push((acc >> bits) as u8);
			acc &= (1 << bits) - 1;
		}
	}
	Some(out)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// `header.{"exp":N}.signature` with the payload base64url-encoded by hand.
	fn jwt(exp: u64) -> String {
		let payload = format!("{{\"exp\":{exp}}}");
		const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
		let mut out = String::new();
		for chunk in payload.as_bytes().chunks(3) {
			let n = chunk.iter().enumerate().fold(0u32, |a, (i, b)| a | u32::from(*b) << (16 - 8 * i));
			for i in 0..=chunk.len() {
				out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
			}
		}
		format!("e30.{out}.sig")
	}

	#[test]
	fn a_jwt_says_when_it_expires() {
		let exp = 4_102_444_800; // 2100-01-01
		assert_eq!(expiry(&jwt(exp)), Some(UNIX_EPOCH + Duration::from_secs(exp)));
		assert_eq!(expiry("not-a-jwt"), None);
		assert_eq!(expiry("a.b.c"), None);
	}

	// The failing cases are written in `sh`.
	#[cfg(unix)]
	#[test]
	fn the_command_decides_the_token_and_failures_show_stderr_verbatim() {
		let ok = run_token_command("echo stub-token").unwrap();
		assert_eq!(ok, "stub-token");
		let e = run_token_command("echo 'ERROR: Please run az login to setup account.' >&2; exit 1").unwrap_err();
		assert!(e.contains("ERROR: Please run az login to setup account.") && e.contains("Run `az login`"), "{e}");
		assert!(!e.contains("stub-token"));
		let e = run_token_command("true").unwrap_err();
		assert!(e.contains("printed no token"), "{e}");
	}

	// The same through `cmd /S /C`, whose quoting and redirection are its own.
	#[cfg(windows)]
	#[test]
	fn the_windows_shell_runs_the_token_command_and_shows_stderr_verbatim() {
		assert_eq!(run_token_command("echo stub-token").unwrap(), "stub-token");
		let e = run_token_command("echo ERROR: Please run az login to setup account. 1>&2 & exit /b 1").unwrap_err();
		assert!(e.contains("ERROR: Please run az login to setup account.") && e.contains("Run `az login`"), "{e}");
	}

	#[test]
	fn a_token_that_names_its_expiry_is_cached_and_one_that_does_not_is_not() {
		let cmd = format!("echo {}", jwt(4_102_444_800));
		let a = entra_token(&cmd).unwrap();
		assert_eq!(entra_token(&cmd).unwrap(), a);
		assert!(CACHE.lock().unwrap().iter().any(|c| c.command == cmd));
		let plain = "echo stub-uncached";
		entra_token(plain).unwrap();
		assert!(!CACHE.lock().unwrap().iter().any(|c| c.command == plain));
		forget_tokens();
	}
}
