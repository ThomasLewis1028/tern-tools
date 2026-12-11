//! An `ssh -L` tunnel to the database, owned by the program and killed with it.
//!
//! The tunnel uses the user's `~/.ssh/config` through the alias in
//! `connections.toml`: keys, jump hosts and `User` all come from there.

use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the tunnel may take to come up.
pub const READY_TIMEOUT: Duration = Duration::from_secs(10);

/// What went wrong with a tunnel.
#[derive(Debug, thiserror::Error)]
pub enum TunnelError {
	/// `ssh` could not be started.
	#[error("cannot run `{program}`: {source}")]
	Spawn {
		/// The program.
		program: String,
		/// Why.
		source: std::io::Error,
	},
	/// No local port could be picked.
	#[error("cannot pick a free local port: {0}")]
	Port(std::io::Error),
	/// `ssh` exited before the port opened.
	#[error("ssh exited ({status}) before the tunnel came up{}", stderr_hint(stderr))]
	Exited {
		/// The exit status.
		status: String,
		/// What ssh printed.
		stderr: String,
	},
	/// The port never opened.
	#[error("the tunnel did not come up within {} s{}", READY_TIMEOUT.as_secs(), stderr_hint(stderr))]
	Timeout {
		/// What ssh printed so far.
		stderr: String,
	},
}

fn stderr_hint(stderr: &str) -> String {
	let s = stderr.trim();
	if s.is_empty() { String::new() } else { format!(":\n{s}") }
}

/// A running `ssh -N -L` process. Dropping it kills `ssh`.
pub struct Tunnel {
	child: Arc<Mutex<Child>>,
	stderr: Arc<Mutex<String>>,
	/// The local port the database is reachable on, at 127.0.0.1.
	pub port: u16,
}

/// A handle that can wait for the tunnel and ask whether it still runs, from another thread.
#[derive(Clone)]
pub struct Watch {
	child: Arc<Mutex<Child>>,
	stderr: Arc<Mutex<String>>,
	port: u16,
}

impl Tunnel {
	/// Starts `ssh` forwarding a free local port to `host:port` as the alias `ssh` sees it.
	///
	/// The program is `$TERN_DB_SSH` or `ssh`. Returns before the tunnel is up: see [`Watch::wait_ready`].
	pub fn start(alias: &str, host: &str, port: u16) -> Result<Self, TunnelError> {
		Self::start_with(&ssh_program(), alias, host, port)
	}

	/// [`start`](Self::start) with an explicit program.
	pub fn start_with(program: &str, alias: &str, host: &str, port: u16) -> Result<Self, TunnelError> {
		let local = free_port().map_err(TunnelError::Port)?;
		let host = if host.contains(':') { format!("[{host}]") } else { host.to_owned() };
		let mut cmd = Command::new(program);
		cmd.args([
			"-N",
			"-o",
			"BatchMode=yes",
			"-o",
			"ExitOnForwardFailure=yes",
			"-o",
			"ServerAliveInterval=15",
			"-o",
			"ControlMaster=no",
			"-o",
			"ControlPath=none",
			"-L",
			&format!("127.0.0.1:{local}:{host}:{port}"),
			"--",
			alias,
		])
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.stderr(Stdio::piped());
		die_with_parent(&mut cmd);
		let mut child = cmd.spawn().map_err(|source| TunnelError::Spawn { program: program.to_owned(), source })?;
		bind_to_process(&child);
		let stderr = Arc::new(Mutex::new(String::new()));
		if let Some(mut pipe) = child.stderr.take() {
			let sink = Arc::clone(&stderr);
			// Drains ssh's stderr so it never blocks, and keeps it for the error message.
			std::thread::spawn(move || {
				let mut buf = [0u8; 1024];
				while let Ok(n) = pipe.read(&mut buf) {
					if n == 0 {
						break;
					}
					let mut s = sink.lock().expect("stderr lock");
					if s.len() < 8192 {
						s.push_str(&String::from_utf8_lossy(&buf[..n]));
					}
				}
			});
		}
		Ok(Self { child: Arc::new(Mutex::new(child)), stderr, port: local })
	}

	/// A handle for another thread.
	pub fn watch(&self) -> Watch {
		Watch { child: Arc::clone(&self.child), stderr: Arc::clone(&self.stderr), port: self.port }
	}

	/// Whether `ssh` is still running.
	pub fn alive(&self) -> bool {
		self.watch().alive()
	}
}

impl Watch {
	/// Whether `ssh` is still running.
	pub fn alive(&self) -> bool {
		matches!(self.child.lock().expect("child lock").try_wait(), Ok(None))
	}

	/// What `ssh` has printed so far.
	pub fn stderr(&self) -> String {
		self.stderr.lock().expect("stderr lock").clone()
	}

	/// Waits until the local port accepts connections, `ssh` exits, or `timeout` passes.
	pub fn wait_ready(&self, timeout: Duration) -> Result<(), TunnelError> {
		let deadline = Instant::now() + timeout;
		let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
		loop {
			if let Some(status) = self.child.lock().expect("child lock").try_wait().ok().flatten() {
				// Give the stderr reader a moment to drain what ssh said before it died.
				std::thread::sleep(Duration::from_millis(50));
				return Err(TunnelError::Exited { status: status.to_string(), stderr: self.stderr() });
			}
			if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
				return Ok(());
			}
			if Instant::now() >= deadline {
				return Err(TunnelError::Timeout { stderr: self.stderr() });
			}
			std::thread::sleep(Duration::from_millis(100));
		}
	}
}

impl Drop for Tunnel {
	fn drop(&mut self) {
		if let Ok(mut child) = self.child.lock() {
			let _ = child.kill();
			let _ = child.wait();
		}
	}
}

/// The program that makes the tunnel: `$TERN_DB_SSH`, else `ssh` (`ssh.exe`, Windows' OpenSSH, on Windows).
pub fn ssh_program() -> String {
	let default = if cfg!(windows) { "ssh.exe" } else { "ssh" };
	std::env::var("TERN_DB_SSH").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| default.to_owned())
}

/// Asks the OS for a free port on 127.0.0.1.
fn free_port() -> std::io::Result<u16> {
	let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
	Ok(listener.local_addr()?.port())
}

/// On Linux the kernel kills `ssh` when this process dies for any reason, `SIGKILL` included.
#[cfg(target_os = "linux")]
fn die_with_parent(cmd: &mut Command) {
	use std::os::unix::process::CommandExt;
	// SAFETY: runs between fork and exec; `prctl` is async-signal-safe and touches no Rust state.
	unsafe {
		cmd.pre_exec(|| {
			if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
				return Err(std::io::Error::last_os_error());
			}
			// The parent may already be gone.
			if libc::getppid() == 1 {
				libc::_exit(1);
			}
			Ok(())
		});
	}
}

/// On Windows `ssh.exe` joins a job object that kills its members when this process ends, however it ends. No console
/// window is made for it.
#[cfg(windows)]
fn die_with_parent(cmd: &mut Command) {
	use std::os::windows::process::CommandExt;
	const CREATE_NO_WINDOW: u32 = 0x0800_0000;
	cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(any(target_os = "linux", windows)))]
fn die_with_parent(_: &mut Command) {}

/// Puts a started child in the job that dies with this process.
#[cfg(windows)]
fn bind_to_process(child: &Child) {
	use std::os::windows::io::AsRawHandle;
	use std::sync::OnceLock;
	use windows_sys::Win32::Foundation::HANDLE;
	use windows_sys::Win32::System::JobObjects::{
		AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
		JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
	};
	// One job for the process, made on first use and never closed: its handle goes with the process, and that is
	// what kills the members.
	static JOB: OnceLock<usize> = OnceLock::new();
	let job = *JOB.get_or_init(|| {
		// SAFETY: plain Win32 calls with a zeroed, correctly sized structure that outlives them.
		unsafe {
			let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
			if job.is_null() {
				return 0;
			}
			let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
			info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
			SetInformationJobObject(
				job,
				JobObjectExtendedLimitInformation,
				std::ptr::addr_of!(info).cast(),
				std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
			);
			job as usize
		}
	});
	if job != 0 {
		// SAFETY: both handles are valid; failure leaves the child unbound, which `Drop` still covers.
		unsafe {
			AssignProcessToJobObject(job as HANDLE, child.as_raw_handle() as HANDLE);
		}
	}
}

#[cfg(not(windows))]
fn bind_to_process(_: &Child) {}

// The tests stand in for `ssh` with shell scripts.
#[cfg(all(test, unix))]
mod tests {
	use super::*;
	use std::io::Write;
	use std::os::unix::fs::PermissionsExt;

	fn stub(dir: &std::path::Path, name: &str, body: &str) -> String {
		let path = dir.join(name);
		let mut f = std::fs::File::create(&path).unwrap();
		write!(f, "#!/bin/sh\n{body}\n").unwrap();
		std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
		path.to_string_lossy().into_owned()
	}

	#[test]
	fn a_tunnel_that_exits_reports_its_stderr() {
		let dir = std::env::temp_dir().join(format!("tern-db-t1-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let prog = stub(&dir, "ssh", "echo 'Permission denied (publickey).' >&2\nexit 255");
		let t = Tunnel::start_with(&prog, "ds1", "localhost", 5432).unwrap();
		let err = t.watch().wait_ready(Duration::from_secs(5)).unwrap_err().to_string();
		assert!(err.contains("before the tunnel came up") && err.contains("Permission denied"), "{err}");
		assert!(!t.alive());
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn the_stub_receives_the_forward_and_the_alias_after_double_dash() {
		let dir = std::env::temp_dir().join(format!("tern-db-t2-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let out = dir.join("args");
		let prog = stub(&dir, "ssh", &format!("printf '%s\\n' \"$@\" > {}\nsleep 30", out.display()));
		let t = Tunnel::start_with(&prog, "ds1", "::1", 5432).unwrap();
		let args = loop {
			if let Ok(s) = std::fs::read_to_string(&out)
				&& s.lines().count() >= 15
			{
				break s;
			}
			std::thread::sleep(Duration::from_millis(20));
		};
		let lines: Vec<&str> = args.lines().collect();
		assert!(lines.contains(&"BatchMode=yes") && lines.contains(&"ExitOnForwardFailure=yes"), "{lines:?}");
		let l = lines.iter().position(|a| *a == "-L").unwrap();
		assert_eq!(lines[l + 1], format!("127.0.0.1:{}:[::1]:5432", t.port));
		assert_eq!(&lines[lines.len() - 2..], ["--", "ds1"]);
		drop(t);
		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn dropping_the_tunnel_kills_ssh_and_a_listening_port_is_ready() {
		let dir = std::env::temp_dir().join(format!("tern-db-t3-{}", std::process::id()));
		std::fs::create_dir_all(&dir).unwrap();
		let prog = stub(&dir, "ssh", "sleep 30");
		let t = Tunnel::start_with(&prog, "ds1", "localhost", 5432).unwrap();
		let watch = t.watch();
		// Nothing listens yet: the wait times out, with ssh still running.
		let err = watch.wait_ready(Duration::from_millis(300)).unwrap_err();
		assert!(matches!(err, TunnelError::Timeout { .. }), "{err}");
		assert!(watch.alive());
		// A listener on the tunnel's port makes it ready.
		let _listener = TcpListener::bind((Ipv4Addr::LOCALHOST, t.port)).unwrap();
		watch.wait_ready(Duration::from_secs(2)).unwrap();
		drop(t);
		assert!(!watch.alive());
		let _ = std::fs::remove_dir_all(&dir);
	}
}

// On Windows there is no shell to write `ssh` stand-ins in: `cmd.exe`, which rejects the ssh arguments and exits, shows
// the spawn, the job binding and the exit report work.
#[cfg(all(test, windows))]
mod windows_tests {
	use super::*;

	#[test]
	fn a_program_that_exits_is_reported_with_its_status() {
		let t = Tunnel::start_with("cmd.exe", "ds1", "localhost", 5432).unwrap();
		let err = t.watch().wait_ready(Duration::from_secs(10)).unwrap_err().to_string();
		assert!(err.contains("before the tunnel came up"), "{err}");
		assert!(!t.alive());
	}

	#[test]
	fn a_program_that_is_missing_is_a_spawn_error_naming_it() {
		let err = Tunnel::start_with("no-such-ssh.exe", "ds1", "localhost", 5432).err().unwrap().to_string();
		assert!(err.contains("no-such-ssh.exe"), "{err}");
	}
}
