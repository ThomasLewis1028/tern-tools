//! Where a Microsoft Entra access token for Azure SQL comes from, and whose it is.
//!
//! Without a `token_command` the sources are tried in this order (DEC-048):
//!
//! 1. In WSL, the **Windows** Azure CLI through interop (`cmd.exe /c az account get-access-token …`). It signs in
//!    through the Windows account broker (WAM) and hands out tokens silently, as "Microsoft Entra Integrated" does in
//!    SSMS; WSL's own `az` would need an interactive `az login` of its own. Text output from a Windows program
//!    through interop is fine (only the Surface Protocol cannot cross it).
//! 2. The local `az` (`az.cmd` on Windows).
//! 3. An error that lists what was tried and what to do.
//!
//! An explicit `token_command` is the only source when it is set. The token is a secret: it is cached in memory
//! until shortly before it expires, never logged, never written to a file and never put in an error message. Who it
//! belongs to is read from its own claims, locally.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// What the token is for.
pub const RESOURCE: &str = "https://database.windows.net/";

/// A token is asked for again this long before it expires.
const REFRESH_BEFORE: Duration = Duration::from_secs(300);

/// Claims that name the signed-in account, best first.
const ACCOUNT_CLAIMS: [&str; 4] = ["upn", "unique_name", "preferred_username", "email"];

/// A token and whose it is. `Debug` leaves the token out.
#[derive(Clone)]
pub struct Login {
	/// The access token: the secret.
	pub token: String,
	/// The account it was issued to, from its claims.
	pub account: Option<String>,
	/// Where it came from: "Windows Azure CLI", "Azure CLI", "token_command".
	pub via: &'static str,
}

impl std::fmt::Debug for Login {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Login").field("account", &self.account).field("via", &self.via).finish_non_exhaustive()
	}
}

impl Login {
	/// "Signed in as tlewis2@company.com via Windows Azure CLI".
	pub fn describe(&self) -> String {
		match &self.account {
			Some(a) => format!("Signed in as {a} via {}", self.via),
			None => format!("Signed in via {}", self.via),
		}
	}
}

/// The programs and the platform the sources run on; [`Tools::detect`] for real, a struct literal in tests.
#[derive(Clone, Debug)]
pub struct Tools {
	/// Whether this is WSL, where the Windows Azure CLI is within reach.
	pub wsl: bool,
	/// `cmd.exe`, as interop provides it.
	pub cmd_exe: OsString,
	/// The local Azure CLI.
	pub az: OsString,
	/// Where `cmd.exe` is run: a Windows path, so that it does not warn about a WSL working directory.
	pub windows_cwd: Option<PathBuf>,
}

impl Tools {
	/// This machine. `TERN_DB_WSL=1|0` overrides the WSL detection (for tests and odd setups).
	pub fn detect() -> Self {
		let interop = Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists()
			|| Path::new("/proc/sys/fs/binfmt_misc/WSLInterop-late").exists();
		Tools {
			wsl: is_wsl(
				std::env::var("TERN_DB_WSL").ok().as_deref(),
				std::env::var("WSL_DISTRO_NAME").ok().as_deref(),
				interop,
			),
			cmd_exe: "cmd.exe".into(),
			az: if cfg!(windows) { "az.cmd" } else { "az" }.into(),
			windows_cwd: Some(PathBuf::from("/mnt/c")).filter(|p| p.is_dir()),
		}
	}
}

/// WSL: the override says so, else the distribution variable or the interop registration does.
pub fn is_wsl(over: Option<&str>, distro: Option<&str>, interop: bool) -> bool {
	match over.map(str::trim) {
		Some("1" | "true" | "yes") => true,
		Some("0" | "false" | "no") => false,
		_ => cfg!(target_os = "linux") && (distro.is_some_and(|d| !d.is_empty()) || interop),
	}
}

struct Cached {
	key: String,
	login: Login,
	expires: SystemTime,
}

/// Tokens by the command (or "" for the default sources) that produced them.
pub struct Cache(Mutex<Vec<Cached>>);

impl Cache {
	pub const fn new() -> Self {
		Cache(Mutex::new(Vec::new()))
	}

	/// Forgets every token (a login the server refused may have been with a revoked one).
	pub fn forget(&self) {
		self.0.lock().expect("token cache lock").clear();
	}

	#[cfg(all(test, unix))]
	fn holds(&self, key: &str) -> bool {
		self.0.lock().expect("token cache lock").iter().any(|c| c.key == key)
	}
}

impl Default for Cache {
	fn default() -> Self {
		Self::new()
	}
}

/// The process-wide cache.
pub static CACHE: Cache = Cache::new();

/// A login for SQL Server: the cached one while it has more than five minutes left, else a fresh one.
pub fn login(tools: &Tools, cache: &Cache, command: Option<&str>) -> Result<Login, String> {
	let key = command.unwrap_or_default();
	let now = SystemTime::now();
	{
		let held = cache.0.lock().expect("token cache lock");
		if let Some(c) = held.iter().find(|c| c.key == key)
			&& c.expires > now + REFRESH_BEFORE
		{
			return Ok(c.login.clone());
		}
	}
	let login = match command {
		Some(command) => run_command(command)?,
		None => acquire(tools)?,
	};
	// A token that says when it expires is kept until then; one that does not (a stub, a custom command) is asked
	// for every time.
	if let Some(expires) = claims(&login.token).and_then(|c| expiry(&c)) {
		let mut held = cache.0.lock().expect("token cache lock");
		held.retain(|c| c.key != key);
		held.push(Cached { key: key.to_owned(), login: login.clone(), expires });
	}
	Ok(login)
}

/// The default sources, in order.
fn acquire(tools: &Tools) -> Result<Login, String> {
	let mut tried: Vec<(&str, String)> = Vec::new();
	if tools.wsl {
		match windows_az(tools) {
			Ok(token) => return Ok(login_of(token, "Windows Azure CLI")),
			Err(why) => tried.push(("the Windows Azure CLI (cmd.exe /c az)", why)),
		}
	}
	match local_az(tools) {
		Ok(token) => return Ok(login_of(token, "Azure CLI")),
		Err(why) => tried.push(("the local Azure CLI (az)", why)),
	}
	Err(nothing_worked(&tried, tools))
}

fn login_of(token: String, via: &'static str) -> Login {
	let account = claims(&token).and_then(|c| account(&c));
	Login { token, account, via }
}

fn nothing_worked(tried: &[(&str, String)], tools: &Tools) -> String {
	let mut out = String::from("No Microsoft Entra token for Azure SQL could be had. Tried:");
	for (what, why) in tried {
		out.push_str(&format!("\n  - {what}: {}", why.trim().replace('\n', "\n    ")));
	}
	if tools.wsl {
		out.push_str(
			"\nFix: run `az login` in PowerShell on Windows (tern-db then uses it from WSL; if the Windows Azure CLI is \
			 missing, `winget install Microsoft.AzureCLI`), or run `az login` here in WSL. Or set `token_command` on the \
			 connection.",
		);
	} else if cfg!(windows) {
		out.push_str(
			"\nFix: run `az login` in PowerShell (`winget install Microsoft.AzureCLI` installs the Azure CLI). Or set \
			 `token_command` on the connection.",
		);
	} else {
		out.push_str(
			"\nFix: install the Azure CLI (https://aka.ms/installazurecli) and run `az login`. Or set `token_command` on \
			 the connection.",
		);
	}
	out
}

/// The arguments that make `az` print only the token.
fn az_args() -> [&'static str; 7] {
	["account", "get-access-token", "--resource", RESOURCE, "--query", "accessToken", "-o"]
}

/// The Windows Azure CLI through interop. cmd.exe is run from a Windows directory (it complains about a WSL one on
/// stdout) and the output is read for its last token-looking line either way.
fn windows_az(tools: &Tools) -> Result<String, String> {
	let mut cmd = Command::new(&tools.cmd_exe);
	cmd.args(["/c", "az"]).args(az_args()).arg("tsv");
	if let Some(cwd) = &tools.windows_cwd {
		cmd.current_dir(cwd);
	}
	let out = run(cmd, &tools.cmd_exe)?;
	if !out.status.success() {
		let stderr = text(&out.stderr);
		let stdout = text(&out.stdout);
		let said = if stderr.trim().is_empty() { stdout } else { stderr };
		if said.contains("is not recognized") || said.contains("not found") && !said.contains("az login") {
			return Err("it is not installed on Windows (`winget install Microsoft.AzureCLI`)".to_owned());
		}
		return Err(failed(&out.status, &said));
	}
	token_line(&text(&out.stdout)).ok_or_else(|| "it printed no token".to_owned())
}

/// The local Azure CLI, run directly.
fn local_az(tools: &Tools) -> Result<String, String> {
	let mut cmd = Command::new(&tools.az);
	cmd.args(az_args()).arg("tsv");
	let out = run(cmd, &tools.az)?;
	if !out.status.success() {
		return Err(failed(&out.status, &text(&out.stderr)));
	}
	token_line(&text(&out.stdout)).ok_or_else(|| "it printed no token".to_owned())
}

fn run(mut cmd: Command, program: &OsStr) -> Result<std::process::Output, String> {
	cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).output().map_err(|e| {
		if e.kind() == std::io::ErrorKind::NotFound {
			format!("`{}` was not found", program.to_string_lossy())
		} else {
			format!("`{}` could not be run: {e}", program.to_string_lossy())
		}
	})
}

fn failed(status: &std::process::ExitStatus, stderr: &str) -> String {
	let said = stderr.trim();
	if said.is_empty() { format!("it failed ({status})") } else { format!("it failed ({status}): {said}") }
}

fn text(bytes: &[u8]) -> String {
	String::from_utf8_lossy(bytes).replace('\r', "")
}

/// The last line that is a single word: the token, whatever a wrapper printed before it.
fn token_line(stdout: &str) -> Option<String> {
	stdout.lines().map(str::trim).rev().find(|l| !l.is_empty() && !l.contains(char::is_whitespace)).map(str::to_owned)
}

/// The platform shell: `sh -c` on Unix, `cmd /S /C "…"` on Windows, whose quoting rules are its own.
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

/// An explicit `token_command`, through the shell; what it prints is the token. On failure the message is the
/// command's own stderr, verbatim, and says what to do.
fn run_command(command: &str) -> Result<Login, String> {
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
	Ok(login_of(token, "token_command"))
}

/// The claims of a JWT (its payload), read without checking the signature: only to say whose it is and when it ends.
pub fn claims(token: &str) -> Option<serde_json::Value> {
	let payload = token.split('.').nth(1)?;
	serde_json::from_slice(&base64url_decode(payload)?).ok()
}

/// The account a token was issued to: `upn`, `unique_name`, `preferred_username` or `email`, first that is there.
pub fn account(claims: &serde_json::Value) -> Option<String> {
	ACCOUNT_CLAIMS
		.iter()
		.filter_map(|k| claims.get(k)?.as_str())
		.map(str::trim)
		.find(|s| !s.is_empty())
		.map(str::to_owned)
}

/// The `exp` claim: when the token stops being valid.
pub fn expiry(claims: &serde_json::Value) -> Option<SystemTime> {
	Some(UNIX_EPOCH + Duration::from_secs(claims.get("exp")?.as_u64()?))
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

	const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

	/// `header.payload.sig`, unsigned, with the claims base64url-encoded by hand.
	fn jwt(claims: &str) -> String {
		let mut out = String::new();
		for chunk in claims.as_bytes().chunks(3) {
			let n = chunk.iter().enumerate().fold(0u32, |a, (i, b)| a | u32::from(*b) << (16 - 8 * i));
			for i in 0..=chunk.len() {
				out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
			}
		}
		format!("e30.{out}.sig")
	}

	const FAR: u64 = 4_102_444_800; // 2100-01-01

	#[test]
	fn a_token_says_whose_it_is_and_when_it_ends() {
		let both = jwt(&format!(r#"{{"upn":"tlewis2@company.com","unique_name":"other","exp":{FAR}}}"#));
		let c = claims(&both).unwrap();
		assert_eq!(account(&c).as_deref(), Some("tlewis2@company.com"), "upn comes first");
		assert_eq!(expiry(&c), Some(UNIX_EPOCH + Duration::from_secs(FAR)));
		let unique = claims(&jwt(r#"{"unique_name":"a@b.c","preferred_username":"x"}"#)).unwrap();
		assert_eq!(account(&unique).as_deref(), Some("a@b.c"));
		let preferred = claims(&jwt(r#"{"upn":" ","preferred_username":"p@q.r"}"#)).unwrap();
		assert_eq!(account(&preferred).as_deref(), Some("p@q.r"), "a blank claim is skipped");
		assert_eq!(account(&claims(&jwt(r#"{"email":"e@f.g"}"#)).unwrap()).as_deref(), Some("e@f.g"));
		let none = claims(&jwt(r#"{"appid":"123"}"#)).unwrap();
		assert_eq!((account(&none), expiry(&none)), (None, None));
		assert!(claims("not-a-jwt").is_none() && claims("a.b.c").is_none());
	}

	#[test]
	fn wsl_is_the_override_or_the_distribution_or_the_interop_registration() {
		assert!(is_wsl(Some("1"), None, false));
		assert!(!is_wsl(Some("0"), Some("Ubuntu"), true));
		if cfg!(target_os = "linux") {
			assert!(is_wsl(None, Some("Ubuntu"), false));
			assert!(is_wsl(None, None, true));
			assert!(!is_wsl(None, Some(""), false));
			assert!(!is_wsl(None, None, false));
		}
	}

	#[test]
	fn the_debug_of_a_login_leaves_the_token_out() {
		let l = Login { token: "secret.token.value".to_owned(), account: Some("a@b.c".to_owned()), via: "Azure CLI" };
		let shown = format!("{l:?}");
		assert!(!shown.contains("secret") && shown.contains("a@b.c"), "{shown}");
		assert_eq!(l.describe(), "Signed in as a@b.c via Azure CLI");
		let anon = Login { account: None, ..l };
		assert_eq!(anon.describe(), "Signed in via Azure CLI");
	}

	#[test]
	fn a_wrappers_noise_before_the_token_and_crlf_line_ends_are_dropped() {
		let out = "CMD.EXE was started with the above path as the current directory.\r\nUNC paths are not supported.  Defaulting to Windows directory.\r\naaa.bbb.ccc\r\n";
		assert_eq!(token_line(&text(out.as_bytes())).as_deref(), Some("aaa.bbb.ccc"));
		assert_eq!(token_line("\r\n \r\n"), None);
	}

	// The sources are shell scripts standing in for cmd.exe and az.
	#[cfg(unix)]
	mod sources {
		use super::*;
		use std::os::unix::fs::PermissionsExt;

		struct Stubs {
			dir: PathBuf,
		}

		impl Stubs {
			fn new(name: &str) -> Self {
				let dir = std::env::temp_dir().join(format!("tern-db-entra-{name}-{}", std::process::id()));
				let _ = std::fs::remove_dir_all(&dir);
				std::fs::create_dir_all(&dir).unwrap();
				Stubs { dir }
			}

			/// A script `name` that records its arguments and then runs `body`.
			fn script(&self, name: &str, body: &str) -> OsString {
				let path = self.dir.join(name);
				let log = self.dir.join(format!("{name}.ran"));
				std::fs::write(&path, format!("#!/bin/sh\necho \"$@\" >> '{}'\n{body}\n", log.display())).unwrap();
				std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
				path.into_os_string()
			}

			fn ran(&self, name: &str) -> Option<String> {
				std::fs::read_to_string(self.dir.join(format!("{name}.ran"))).ok()
			}

			fn tools(&self, wsl: bool, cmd_exe: OsString, az: OsString) -> Tools {
				Tools { wsl, cmd_exe, az, windows_cwd: None }
			}
		}

		impl Drop for Stubs {
			fn drop(&mut self) {
				let _ = std::fs::remove_dir_all(&self.dir);
			}
		}

		fn token(account: &str) -> String {
			jwt(&format!(r#"{{"upn":"{account}","exp":{FAR}}}"#))
		}

		fn echo(token: &str) -> String {
			format!("printf '%s\\r\\n' '{token}'")
		}

		#[test]
		fn in_wsl_the_windows_azure_cli_is_asked_first_and_its_crlf_output_is_the_token() {
			let s = Stubs::new("win");
			let t = token("tlewis2@company.com");
			let cmd =
				s.script("cmd.exe", &format!("printf 'CMD.EXE was started with the above path\\r\\n'; {}", echo(&t)));
			let az = s.script("az", "exit 9");
			let cache = Cache::new();
			let got = login(&s.tools(true, cmd, az), &cache, None).unwrap();
			assert_eq!((got.token.as_str(), got.via), (t.as_str(), "Windows Azure CLI"));
			assert_eq!(got.account.as_deref(), Some("tlewis2@company.com"));
			let args = s.ran("cmd.exe").unwrap();
			assert!(
				args.starts_with("/c az account get-access-token --resource https://database.windows.net/"),
				"{args}"
			);
			assert!(s.ran("az").is_none(), "the local az was not needed");
			assert!(cache.holds(""), "a token with an expiry is kept");
			// The second ask is the cached token: cmd.exe does not run again.
			login(&s.tools(true, "/nonexistent/cmd.exe".into(), "/nonexistent/az".into()), &cache, None).unwrap();
			assert_eq!(s.ran("cmd.exe").unwrap().lines().count(), 1);
		}

		#[test]
		fn without_a_windows_azure_cli_the_local_one_answers() {
			let s = Stubs::new("fallback");
			let cmd =
				s.script("cmd.exe", "echo \"'az' is not recognized as an internal or external command,\" >&2; exit 1");
			let az = s.script("az", &echo(&token("wsl@company.com")));
			let got = login(&s.tools(true, cmd, az), &Cache::new(), None).unwrap();
			assert_eq!((got.via, got.account.as_deref()), ("Azure CLI", Some("wsl@company.com")));
			assert!(s.ran("cmd.exe").is_some() && s.ran("az").is_some());
		}

		#[test]
		fn outside_wsl_cmd_exe_is_never_asked() {
			let s = Stubs::new("native");
			let cmd = s.script("cmd.exe", "echo should.not.run");
			let az = s.script("az", &echo(&token("me@company.com")));
			let got = login(&s.tools(false, cmd, az), &Cache::new(), None).unwrap();
			assert_eq!(got.via, "Azure CLI");
			assert!(s.ran("cmd.exe").is_none());
		}

		#[test]
		fn an_explicit_token_command_wins_over_every_source() {
			let s = Stubs::new("explicit");
			let cmd = s.script("cmd.exe", "echo win.token");
			let az = s.script("az", "echo local.token");
			let t = token("cmd@company.com");
			let got = login(&s.tools(true, cmd, az), &Cache::new(), Some(&format!("echo {t}"))).unwrap();
			assert_eq!(
				(got.token.as_str(), got.via, got.account.as_deref()),
				(t.as_str(), "token_command", Some("cmd@company.com"))
			);
			assert!(s.ran("cmd.exe").is_none() && s.ran("az").is_none());
			// Its failures stay its own, verbatim.
			let e = login(
				&s.tools(true, "x".into(), "y".into()),
				&Cache::new(),
				Some("echo 'ERROR: Please run az login to setup account.' >&2; exit 1"),
			)
			.unwrap_err();
			assert!(e.contains("ERROR: Please run az login to setup account.") && e.contains("Run `az login`"), "{e}");
			assert!(!e.contains("Tried:"), "{e}");
		}

		#[test]
		fn when_nothing_works_the_message_lists_what_was_tried_and_the_fix() {
			let s = Stubs::new("none");
			let cmd =
				s.script("cmd.exe", "echo \"'az' is not recognized as an internal or external command\" >&2; exit 1");
			let az = s.script("az", "echo 'ERROR: Please run az login to setup account.' >&2; exit 1");
			let e = login(&s.tools(true, cmd, az), &Cache::new(), None).unwrap_err();
			assert!(
				e.contains("Tried:")
					&& e.contains("Windows Azure CLI")
					&& e.contains("winget install Microsoft.AzureCLI"),
				"{e}"
			);
			assert!(e.contains("local Azure CLI") && e.contains("ERROR: Please run az login to setup account."), "{e}");
			assert!(e.contains("run `az login` in PowerShell on Windows") && e.contains("here in WSL"), "{e}");
			let off = login(&s.tools(false, "nope".into(), "/nonexistent/az".into()), &Cache::new(), None).unwrap_err();
			assert!(
				!off.contains("Windows Azure CLI")
					&& off.contains("was not found")
					&& off.contains("aka.ms/installazurecli"),
				"{off}"
			);
		}

		#[test]
		fn a_missing_cmd_exe_is_a_reason_not_a_crash() {
			let s = Stubs::new("nocmd");
			let az = s.script("az", &echo(&token("a@b.c")));
			let got = login(&s.tools(true, "/nonexistent/cmd.exe".into(), az), &Cache::new(), None).unwrap();
			assert_eq!(got.via, "Azure CLI");
		}

		#[test]
		fn a_token_without_an_expiry_is_asked_for_every_time_and_forget_clears_the_cache() {
			let s = Stubs::new("cache");
			let plain = s.script("az", "echo plain.token");
			let cache = Cache::new();
			let tools = s.tools(false, "x".into(), plain);
			login(&tools, &cache, None).unwrap();
			login(&tools, &cache, None).unwrap();
			assert_eq!(s.ran("az").unwrap().lines().count(), 2);
			assert!(!cache.holds(""));
			let good = s.script("az2", &echo(&token("a@b.c")));
			login(&s.tools(false, "x".into(), good), &cache, None).unwrap();
			assert!(cache.holds(""));
			cache.forget();
			assert!(!cache.holds(""));
		}
	}
}
