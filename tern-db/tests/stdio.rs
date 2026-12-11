//! `tern-db --tsp-stdio` against a scripted Tern over plain pipes: no tty, no console. The test is the terminal side:
//! it answers `hello`, waits for the form to be drawn, presses Escape and checks that the program closes its surface
//! and exits.

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HELLO_REPLY: &[u8] = b"\x1b_tsp;r;{\"r\":\"hello\",\"v\":1,\"credits\":8}\x1b\\";

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
	haystack.windows(needle.len()).any(|w| w == needle)
}

/// A throwaway home, so the program reads and writes no real configuration.
fn home(name: &str) -> std::path::PathBuf {
	let dir = std::env::temp_dir().join(format!("tern-db-stdio-{}-{name}", std::process::id()));
	let _ = std::fs::remove_dir_all(&dir);
	std::fs::create_dir_all(&dir).unwrap();
	dir
}

fn spawn(args: &[&str], env: &[(&str, &str)], home: &std::path::Path) -> Child {
	let mut command = Command::new(env!("CARGO_BIN_EXE_tern-db"));
	command
		.args(args)
		.env("HOME", home)
		.env("USERPROFILE", home)
		.env("APPDATA", home)
		.env("LOCALAPPDATA", home)
		.env("XDG_CONFIG_HOME", home)
		.env("XDG_DATA_HOME", home)
		.env_remove("TERN_TSP")
		.env_remove("TERN_DB_TSP_STDIO")
		.stdin(Stdio::piped())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped());
	for (k, v) in env {
		command.env(k, v);
	}
	command.spawn().unwrap()
}

/// Everything the child writes to stdout, collected on a thread.
fn collect(child: &mut Child) -> Arc<Mutex<Vec<u8>>> {
	let out = Arc::new(Mutex::new(Vec::new()));
	let mut stdout = child.stdout.take().unwrap();
	let sink = Arc::clone(&out);
	std::thread::spawn(move || {
		let mut buf = [0u8; 4096];
		while let Ok(n) = stdout.read(&mut buf) {
			if n == 0 {
				break;
			}
			sink.lock().unwrap().extend_from_slice(&buf[..n]);
		}
	});
	out
}

fn wait_for(out: &Arc<Mutex<Vec<u8>>>, needle: &[u8], what: &str) {
	let deadline = Instant::now() + Duration::from_secs(10);
	while Instant::now() < deadline {
		if contains(&out.lock().unwrap(), needle) {
			return;
		}
		std::thread::sleep(Duration::from_millis(10));
	}
	panic!("never saw {what}; output so far: {:?}", String::from_utf8_lossy(&out.lock().unwrap()));
}

fn wait_exit(child: &mut Child) -> std::process::ExitStatus {
	let deadline = Instant::now() + Duration::from_secs(10);
	while Instant::now() < deadline {
		if let Some(status) = child.try_wait().unwrap() {
			return status;
		}
		std::thread::sleep(Duration::from_millis(10));
	}
	let _ = child.kill();
	panic!("tern-db did not exit");
}

/// hello -> the form is drawn -> Escape -> the surface is closed and the program exits 0.
fn drive(mut child: Child) {
	let out = collect(&mut child);
	let mut stdin = child.stdin.take().unwrap();
	wait_for(&out, b"\x1b_tsp;q;", "the hello query");
	// No DA1 probe: the hello reply is the only signal.
	assert!(!contains(&out.lock().unwrap(), b"\x1b[c"), "the DA1 probe was sent");
	// A console host may add its own DA1 answer; it must not matter.
	stdin.write_all(b"\x1b[?1;0c").unwrap();
	stdin.write_all(HELLO_REPLY).unwrap();
	stdin.flush().unwrap();
	wait_for(&out, b"\x1b_tsp;o;", "the surface being opened");
	wait_for(&out, b"\x1b_tsp;f;", "a frame");
	stdin.write_all(b"\x1b").unwrap();
	stdin.flush().unwrap();
	let status = wait_exit(&mut child);
	assert!(status.success(), "exit status {status:?}");
	wait_for(&out, b"\x1b_tsp;x;", "the surface being closed");
}

#[test]
fn the_flag_draws_the_add_form_over_pipes_and_closes_on_escape() {
	let home = home("flag");
	drive(spawn(&["--tsp-stdio", "add"], &[], &home));
}

#[test]
fn the_environment_variable_does_the_same() {
	let home = home("env");
	drive(spawn(&["add"], &[("TERN_DB_TSP_STDIO", "1")], &home));
}

#[test]
fn nobody_answering_is_a_message_and_status_2_not_a_hang() {
	let home = home("silent");
	let mut child = spawn(&["--tsp-stdio", "add"], &[], &home);
	let _stdin = child.stdin.take();
	let started = Instant::now();
	let _out = collect(&mut child);
	let mut stderr = child.stderr.take().unwrap();
	let status = wait_exit(&mut child);
	let mut message = String::new();
	stderr.read_to_string(&mut message).unwrap();
	assert_eq!(status.code(), Some(2));
	assert!(message.contains("Tern did not answer"), "{message}");
	assert!(started.elapsed() < Duration::from_secs(9));
}

#[test]
fn without_the_flag_pipes_are_not_a_tern_pane() {
	let home = home("plain");
	let mut child = spawn(&["add"], &[], &home);
	let _out = collect(&mut child);
	let mut stderr = child.stderr.take().unwrap();
	let status = wait_exit(&mut child);
	let mut message = String::new();
	stderr.read_to_string(&mut message).unwrap();
	assert_eq!(status.code(), Some(2));
	assert!(message.contains("run them in a Tern pane"), "{message}");
}
