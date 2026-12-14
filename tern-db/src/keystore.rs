//! Where remembered passwords are kept, and the `tern-db secret` command that lets the Windows build keep them for WSL.
//!
//! A [`Backend`] stores a password under a user key (`user@host:port/database`) in the service `tern-db`. [`Native`] is
//! the platform's own store: the Secret Service on Linux, Keychain on macOS, Windows Credential Manager on Windows.
//! [`WindowsHelper`] is for WSL, which has no Secret Service: it runs the Windows `tern-db.exe secret …` through
//! interop, which keeps the password in Windows Credential Manager under the same service and key, so the entry is the
//! one a native Windows tern-db uses. Interop carries plain text fine (only the Surface Protocol cannot cross it).
//!
//! The helper's protocol (DEC-049): `tern-db secret get|set|delete --user KEY`. `set` reads `{"password":"…"}` from
//! stdin (never argv); `get` prints `{"password":"…"}` on one line (JSON survives CRLF and trailing spaces). Exit
//! codes: 0 ok, 3 no entry, 2 a command line the program does not know (a tern-db older than 0.1.9), anything else an
//! error with the reason on stderr. The password is never logged.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The exit code of `secret get` and `secret delete` when there is no entry.
pub const EXIT_NO_ENTRY: u8 = 3;

/// The exit code of an error (its reason is on stderr).
pub const EXIT_ERROR: u8 = 1;

/// How long the helper has to answer.
pub const HELPER_TIMEOUT: Duration = Duration::from_secs(10);

/// A store failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreError {
	/// What happened, for a person.
	pub message: String,
	/// The store cannot work at all (no helper, one too old, one that does not answer): do not ask it again.
	pub unavailable: bool,
}

impl StoreError {
	pub fn new(message: impl Into<String>) -> Self {
		Self { message: message.into(), unavailable: false }
	}

	fn unavailable(message: impl Into<String>) -> Self {
		Self { message: message.into(), unavailable: true }
	}
}

impl std::fmt::Display for StoreError {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str(&self.message)
	}
}

/// A place passwords are kept, by user key.
pub trait Backend: Send + Sync {
	/// The password under `user`; `None` when there is none.
	fn get(&self, user: &str) -> Result<Option<String>, StoreError>;
	/// Keeps `password` under `user`.
	fn set(&self, user: &str, password: &str) -> Result<(), StoreError>;
	/// Forgets the password under `user`; none there is not an error.
	fn delete(&self, user: &str) -> Result<(), StoreError>;
}

/// The platform's own store, through the `keyring` crate.
pub struct Native {
	pub service: String,
}

impl Native {
	fn entry(&self, user: &str) -> Result<keyring::Entry, StoreError> {
		keyring::Entry::new(&self.service, user).map_err(|e| StoreError::new(e.to_string()))
	}
}

impl Backend for Native {
	fn get(&self, user: &str) -> Result<Option<String>, StoreError> {
		match self.entry(user)?.get_password() {
			Ok(pw) => Ok(Some(pw)),
			Err(keyring::Error::NoEntry) => Ok(None),
			Err(e) => Err(StoreError::new(e.to_string())),
		}
	}

	fn set(&self, user: &str, password: &str) -> Result<(), StoreError> {
		self.entry(user)?.set_password(password).map_err(|e| StoreError::new(e.to_string()))
	}

	fn delete(&self, user: &str) -> Result<(), StoreError> {
		match self.entry(user)?.delete_credential() {
			Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
			Err(e) => Err(StoreError::new(e.to_string())),
		}
	}
}

/// The Windows `tern-db.exe`, run through WSL interop.
pub struct WindowsHelper {
	pub program: OsString,
	/// Run from here (`/mnt/c`): cmd-style programs warn about a WSL working directory.
	pub cwd: Option<PathBuf>,
	pub timeout: Duration,
}

impl WindowsHelper {
	pub fn new(program: OsString) -> Self {
		let cwd = Some(PathBuf::from("/mnt/c")).filter(|p| p.is_dir());
		Self { program, cwd, timeout: HELPER_TIMEOUT }
	}

	/// Runs `secret <op> --user <user>` with `stdin` and returns the exit code and stdout.
	fn run(&self, op: &str, user: &str, stdin: Option<&str>) -> Result<(i32, String), StoreError> {
		let name = self.program.to_string_lossy().into_owned();
		let mut cmd = Command::new(&self.program);
		cmd.args(["secret", op, "--user", user]);
		if let Some(cwd) = &self.cwd {
			cmd.current_dir(cwd);
		}
		cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
		let mut child = crate::wsl::spawn(&mut cmd).map_err(|e| {
			StoreError::unavailable(format!("the Windows tern-db.exe ({name}) could not be started: {e}"))
		})?;
		// The password goes in through stdin and the pipe is closed, so the helper sees the end of it.
		if let Some(mut pipe) = child.stdin.take() {
			let payload = stdin.unwrap_or_default().to_owned();
			let sent = pipe.write_all(payload.as_bytes());
			drop(pipe);
			if let Err(e) = sent
				&& e.kind() != std::io::ErrorKind::BrokenPipe
			{
				let _ = child.kill();
				let _ = child.wait();
				return Err(StoreError::unavailable(format!(
					"the Windows tern-db.exe ({name}) did not take its input: {e}"
				)));
			}
		}
		let read = |pipe: Option<Box<dyn Read + Send>>| {
			std::thread::spawn(move || {
				let mut buf = Vec::new();
				if let Some(mut p) = pipe {
					let _ = p.read_to_end(&mut buf);
				}
				buf
			})
		};
		let out = read(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
		let err = read(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
		let deadline = Instant::now() + self.timeout;
		let status = loop {
			match child.try_wait() {
				Ok(Some(status)) => break status,
				Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
				Ok(None) => {
					let _ = child.kill();
					let _ = child.wait();
					return Err(StoreError::unavailable(format!(
						"the Windows tern-db.exe ({name}) did not answer within {} s",
						self.timeout.as_secs()
					)));
				}
				Err(e) => {
					return Err(StoreError::unavailable(format!("the Windows tern-db.exe ({name}) was lost: {e}")));
				}
			}
		};
		let stdout = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
		let stderr = String::from_utf8_lossy(&err.join().unwrap_or_default()).replace('\r', "");
		let code = status.code().unwrap_or(-1);
		match code {
			0 | 3 => Ok((code, stdout)),
			// clap's exit code for a command line it does not know: no `secret` command here.
			2 => Err(StoreError::unavailable(format!(
				"the Windows tern-db.exe ({name}) is older than 0.1.9 and has no `secret` command: update tern-db.exe \
				 (the Tern plugin's \"Update tern-db\" does)"
			))),
			_ => {
				let said = stderr.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("it failed");
				Err(StoreError::new(format!("the Windows tern-db.exe failed ({code}): {said}")))
			}
		}
	}
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Payload {
	password: String,
}

impl Backend for WindowsHelper {
	fn get(&self, user: &str) -> Result<Option<String>, StoreError> {
		let (code, stdout) = self.run("get", user, None)?;
		if code == i32::from(EXIT_NO_ENTRY) {
			return Ok(None);
		}
		// The last line that is JSON: whatever a wrapper printed before it does not matter.
		let line = stdout.lines().map(str::trim).rfind(|l| l.starts_with('{'));
		line.and_then(|l| serde_json::from_str::<Payload>(l).ok())
			.map(|p| Some(p.password))
			.ok_or_else(|| StoreError::new("the Windows tern-db.exe answered something that is not a password"))
	}

	fn set(&self, user: &str, password: &str) -> Result<(), StoreError> {
		let body = serde_json::to_string(&Payload { password: password.to_owned() }).expect("a string serialises");
		self.run("set", user, Some(&body)).map(|_| ())
	}

	fn delete(&self, user: &str) -> Result<(), StoreError> {
		self.run("delete", user, None).map(|_| ())
	}
}

/// Which `tern-db secret` operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
	Get,
	Set,
	Delete,
}

/// `tern-db secret <op> --user <user>` against `backend`: reads stdin for `set`, writes stdout for `get`, the reason to
/// stderr, and returns the exit code. Never writes the password anywhere else.
pub fn run_secret(
	op: Op,
	user: &str,
	backend: &dyn Backend,
	stdin: &mut dyn Read,
	stdout: &mut dyn Write,
	stderr: &mut dyn Write,
) -> u8 {
	let mut fail = |message: String| {
		let _ = writeln!(stderr, "{message}");
		EXIT_ERROR
	};
	match op {
		Op::Get => match backend.get(user) {
			Ok(Some(password)) => {
				let body = serde_json::to_string(&Payload { password }).expect("a string serialises");
				match writeln!(stdout, "{body}").and_then(|()| stdout.flush()) {
					Ok(()) => 0,
					Err(e) => fail(format!("could not write the answer: {e}")),
				}
			}
			Ok(None) => EXIT_NO_ENTRY,
			Err(e) => fail(e.message),
		},
		Op::Set => {
			let mut text = String::new();
			if let Err(e) = stdin.read_to_string(&mut text) {
				return fail(format!("could not read stdin: {e}"));
			}
			let Ok(Payload { password }) = serde_json::from_str::<Payload>(text.trim()) else {
				return fail("stdin must be {\"password\":\"…\"}".to_owned());
			};
			if password.is_empty() {
				return fail("the password is empty".to_owned());
			}
			match backend.set(user, &password) {
				Ok(()) => 0,
				Err(e) => fail(e.message),
			}
		}
		Op::Delete => match backend.delete(user) {
			Ok(()) => 0,
			Err(e) => fail(e.message),
		},
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::collections::HashMap;
	use std::sync::Mutex;

	/// A store in memory.
	#[derive(Default)]
	struct Memory(Mutex<HashMap<String, String>>);

	impl Backend for Memory {
		fn get(&self, user: &str) -> Result<Option<String>, StoreError> {
			Ok(self.0.lock().unwrap().get(user).cloned())
		}
		fn set(&self, user: &str, password: &str) -> Result<(), StoreError> {
			self.0.lock().unwrap().insert(user.to_owned(), password.to_owned());
			Ok(())
		}
		fn delete(&self, user: &str) -> Result<(), StoreError> {
			self.0.lock().unwrap().remove(user);
			Ok(())
		}
	}

	fn secret(op: Op, user: &str, store: &dyn Backend, input: &str) -> (u8, String, String) {
		let (mut out, mut err) = (Vec::new(), Vec::new());
		let code = run_secret(op, user, store, &mut input.as_bytes(), &mut out, &mut err);
		(code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
	}

	#[test]
	fn the_secret_command_round_trips_a_password_that_is_hard_to_frame() {
		let store = Memory::default();
		let key = "sa@sql01:1433/Lego";
		assert_eq!(secret(Op::Get, key, &store, "").0, EXIT_NO_ENTRY, "no entry is exit 3");
		// CRLF, trailing spaces, quotes, a backslash and non-ASCII all survive.
		let hard = "pa\r\nss \"q\" \\ æøå  ";
		let body = serde_json::to_string(&Payload { password: hard.to_owned() }).unwrap();
		assert_eq!(secret(Op::Set, key, &store, &body), (0, String::new(), String::new()));
		let (code, out, _) = secret(Op::Get, key, &store, "");
		assert_eq!(code, 0);
		assert_eq!(out.lines().count(), 1, "one line: {out:?}");
		assert_eq!(serde_json::from_str::<Payload>(&out).unwrap().password, hard);
		assert_eq!(secret(Op::Delete, key, &store, "").0, 0);
		assert_eq!(secret(Op::Get, key, &store, "").0, EXIT_NO_ENTRY);
		assert_eq!(secret(Op::Delete, key, &store, "").0, 0, "deleting what is not there is fine");
	}

	#[test]
	fn set_refuses_what_is_not_a_password_and_says_so_on_stderr() {
		let store = Memory::default();
		for bad in ["", "plain-text", "{\"password\":\"\"}", "{\"other\":1}"] {
			let (code, out, err) = secret(Op::Set, "u", &store, bad);
			assert_eq!((code, out.as_str()), (EXIT_ERROR, ""), "{bad:?}");
			assert!(err.contains("stdin must be") || err.contains("empty"), "{err}");
		}
		assert!(store.0.lock().unwrap().is_empty());
	}

	#[test]
	fn a_store_that_fails_is_exit_1_with_the_reason_and_never_the_password() {
		struct Broken;
		impl Backend for Broken {
			fn get(&self, _: &str) -> Result<Option<String>, StoreError> {
				Err(StoreError::new("the vault is locked"))
			}
			fn set(&self, _: &str, _: &str) -> Result<(), StoreError> {
				Err(StoreError::new("the vault is locked"))
			}
			fn delete(&self, _: &str) -> Result<(), StoreError> {
				Err(StoreError::new("the vault is locked"))
			}
		}
		for (op, input) in [(Op::Get, ""), (Op::Set, "{\"password\":\"hunter2\"}"), (Op::Delete, "")] {
			let (code, out, err) = secret(op, "u", &Broken, input);
			assert_eq!(code, EXIT_ERROR);
			assert!(err.contains("the vault is locked") && !err.contains("hunter2") && !out.contains("hunter2"));
		}
	}

	// The helper is a shell script standing in for the Windows tern-db.exe.
	#[cfg(unix)]
	mod helper {
		use super::*;
		use std::os::unix::fs::PermissionsExt;

		struct Stub {
			dir: PathBuf,
		}

		impl Stub {
			fn new(name: &str, body: &str) -> (Self, WindowsHelper) {
				let dir = std::env::temp_dir().join(format!("tern-db-helper-{name}-{}", std::process::id()));
				let _ = std::fs::remove_dir_all(&dir);
				std::fs::create_dir_all(&dir).unwrap();
				let path = dir.join("tern-db.exe");
				// Every call is logged: its arguments, and its stdin.
				let script =
					format!("#!/bin/sh\necho \"$@\" >> '{d}/args'\ncat > '{d}/stdin'\n{body}\n", d = dir.display());
				std::fs::write(&path, script).unwrap();
				std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
				let helper =
					WindowsHelper { program: path.into_os_string(), cwd: None, timeout: Duration::from_secs(5) };
				(Stub { dir }, helper)
			}

			fn args(&self) -> String {
				std::fs::read_to_string(self.dir.join("args")).unwrap_or_default()
			}

			fn stdin(&self) -> String {
				std::fs::read_to_string(self.dir.join("stdin")).unwrap_or_default()
			}
		}

		impl Drop for Stub {
			fn drop(&mut self) {
				let _ = std::fs::remove_dir_all(&self.dir);
			}
		}

		#[test]
		fn get_hit_reads_the_json_line_and_ignores_noise_and_crlf() {
			let (stub, helper) = Stub::new("hit", "printf 'banner\\r\\n{\"password\":\"p w \\\\\\\\ x\"}\\r\\n'");
			assert_eq!(helper.get("sa@h:1433/d").unwrap().as_deref(), Some("p w \\ x"));
			assert_eq!(stub.args().trim(), "secret get --user sa@h:1433/d");
		}

		#[test]
		fn get_miss_is_none_and_delete_of_nothing_is_fine() {
			let (_stub, helper) = Stub::new("miss", "exit 3");
			assert_eq!(helper.get("u").unwrap(), None);
			assert!(helper.delete("u").is_ok());
		}

		#[test]
		fn an_error_carries_the_helpers_last_stderr_line_and_is_not_unavailable() {
			let (_stub, helper) = Stub::new("err", "echo 'Credential Manager said: access denied' >&2; exit 1");
			let e = helper.get("u").unwrap_err();
			assert!(!e.unavailable && e.message.contains("access denied") && e.message.contains("(1)"), "{e}");
		}

		#[test]
		fn set_sends_the_password_through_stdin_and_never_argv() {
			let (stub, helper) = Stub::new("set", "exit 0");
			helper.set("sa@h:1433/d", "s3cret \"x\"").unwrap();
			assert!(!stub.args().contains("s3cret"), "argv: {}", stub.args());
			assert_eq!(stub.args().trim(), "secret set --user sa@h:1433/d");
			let sent: Payload = serde_json::from_str(stub.stdin().trim()).unwrap();
			assert_eq!(sent.password, "s3cret \"x\"");
		}

		#[test]
		fn a_helper_without_the_secret_command_is_old_and_unavailable() {
			// clap's usage error.
			let (_stub, helper) = Stub::new("old", "echo \"error: unrecognized subcommand 'secret'\" >&2; exit 2");
			let e = helper.get("u").unwrap_err();
			assert!(e.unavailable && e.message.contains("older than 0.1.9") && e.message.contains("update"), "{e}");
		}

		#[test]
		fn a_helper_that_does_not_answer_is_unavailable_after_the_timeout() {
			let (_stub, mut helper) = Stub::new("slow", "sleep 5");
			helper.timeout = Duration::from_millis(200);
			let started = Instant::now();
			let e = helper.get("u").unwrap_err();
			assert!(started.elapsed() < Duration::from_secs(4));
			assert!(e.unavailable && e.message.contains("did not answer"), "{e}");
		}

		#[test]
		fn a_missing_helper_is_unavailable_with_its_name() {
			let helper =
				WindowsHelper { program: "/nonexistent/tern-db.exe".into(), cwd: None, timeout: HELPER_TIMEOUT };
			let e = helper.set("u", "p").unwrap_err();
			assert!(e.unavailable && e.message.contains("/nonexistent/tern-db.exe"), "{e}");
		}

		#[test]
		fn garbage_from_get_is_an_error_not_a_password() {
			let (_stub, helper) = Stub::new("junk", "echo 'not json'");
			let e = helper.get("u").unwrap_err();
			assert!(!e.unavailable && e.message.contains("not a password"), "{e}");
		}
	}
}
