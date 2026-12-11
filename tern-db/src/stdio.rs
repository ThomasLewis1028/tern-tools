//! TSP over plain standard input and output, for a `tern-db` that is not given a console.
//!
//! The SDK's `Session::connect` needs stdin and stdout to be a terminal. A Windows program started from WSL through its
//! interop gets pipes instead, so there is no console to ask. `tern-db --tsp-stdio` (or `TERN_DB_TSP_STDIO=1`) then runs
//! the same protocol over the pipes with [`StdioTerminal`], on the assumption that the other end of them is Tern's pane:
//! the Linux side of the interop is left in raw mode by the caller (`stty raw -echo`), so bytes pass through untouched.
//!
//! Differences from a console, all deliberate:
//! * Only Tern's `hello` reply counts as a handshake. The DA1 probe is not sent, and a DA1 answer (which a Windows
//!   console host may add on its own) is dropped, so no "somebody else answered first" race can reject the session.
//! * Nothing is restored on exit: there is no console mode to undo. The SDK still writes its close and mode-reset bytes.
//! * The terminal's size arrives as TSP `resize` events like everything else; there is nothing to ask the OS.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use tern_sdk::term::Terminal;
use tern_sdk::{Error, Options, Session, Waker};

/// Set by `main` from `--tsp-stdio` / `TERN_DB_TSP_STDIO`.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Turns the stdio mode on for this process.
pub fn enable() {
	ENABLED.store(true, Ordering::Relaxed);
}

/// Whether the stdio mode is on.
pub fn enabled() -> bool {
	ENABLED.load(Ordering::Relaxed)
}

/// How long the stdio mode waits for Tern's `hello` reply: a relay through WSL and a console host is slower than a pty.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest a blocked read waits before it looks again, so a [`Waker`] (which a plain pipe cannot be polled for) is
/// noticed within this long.
const SLICE: Duration = Duration::from_millis(25);

/// Connects a session: over the console as the SDK does, or over stdin and stdout in the stdio mode. When Tern does not
/// answer, prints `not_tern` and exits with status 2 (in the stdio mode a message of its own).
///
/// # Errors
/// When the connection fails other than by not being answered.
pub fn connect<M>(options: Options, not_tern: &str) -> Result<Session<M>, Error> {
	if enabled() {
		let options = Options { timeout: HELLO_TIMEOUT, ..options };
		return match Session::with_terminal(StdioTerminal::stdio(), options)? {
			Some(session) => Ok(session),
			None => {
				eprintln!(
					"tern-db --tsp-stdio: Tern did not answer on standard input and output within {} s. It has to run in a Tern pane, \
					 with the pane's terminal behind stdin and stdout (in WSL: `stty raw -echo` first).",
					HELLO_TIMEOUT.as_secs()
				);
				std::process::exit(2);
			}
		};
	}
	match Session::connect(options)? {
		Some(session) => Ok(session),
		None => {
			eprintln!("{not_tern}");
			std::process::exit(2);
		}
	}
}

/// A [`Terminal`] over a reader and a writer: a thread reads the input, because a pipe has no timed read.
pub struct StdioTerminal {
	input: Receiver<io::Result<Vec<u8>>>,
	/// Bytes of the last chunk that did not fit the caller's buffer.
	rest: VecDeque<u8>,
	/// The input is closed.
	eof: bool,
	output: Box<dyn Write + Send>,
	waker: Option<Waker>,
}

impl StdioTerminal {
	/// This process's standard input and output.
	pub fn stdio() -> Self {
		Self::new(io::stdin(), io::stdout())
	}

	/// A terminal reading `reader` (on a thread of its own) and writing `writer`.
	pub fn new(mut reader: impl Read + Send + 'static, writer: impl Write + Send + 'static) -> Self {
		let (tx, input) = mpsc::channel();
		std::thread::spawn(move || {
			let mut buf = [0u8; 4096];
			loop {
				match reader.read(&mut buf) {
					Ok(0) => break,
					Ok(n) => {
						if tx.send(Ok(buf[..n].to_vec())).is_err() {
							return;
						}
					}
					Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
					Err(e) => {
						let _ = tx.send(Err(e));
						return;
					}
				}
			}
			// Dropping the sender is the end of input.
		});
		Self { input, rest: VecDeque::new(), eof: false, output: Box::new(writer), waker: Waker::new().ok() }
	}
}

/// Drops a trailing DA1 request, the one the handshake appends to `hello`.
fn without_da1_request(bytes: &[u8]) -> &[u8] {
	bytes.strip_suffix(b"\x1b[c").unwrap_or(bytes)
}

/// Removes DA1 answers (`ESC [ ? 1 ; 0 c`) from `bytes`.
fn without_da1_answers(bytes: &[u8]) -> Vec<u8> {
	let mut out = Vec::with_capacity(bytes.len());
	let mut i = 0;
	while i < bytes.len() {
		if bytes[i..].starts_with(b"\x1b[?") {
			let params = &bytes[i + 3..];
			let len = params.iter().take_while(|b| b.is_ascii_digit() || **b == b';').count();
			if params.get(len) == Some(&b'c') {
				i += 3 + len + 1;
				continue;
			}
		}
		out.push(bytes[i]);
		i += 1;
	}
	out
}

impl Terminal for StdioTerminal {
	fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
		let bytes = without_da1_request(bytes);
		if bytes.is_empty() {
			return Ok(());
		}
		self.output.write_all(bytes)?;
		self.output.flush()
	}

	fn read(&mut self, buf: &mut [u8], timeout: Option<Duration>) -> io::Result<Option<usize>> {
		let deadline = timeout.map(|t| Instant::now() + t);
		loop {
			if !self.rest.is_empty() {
				let n = buf.len().min(self.rest.len());
				for (slot, byte) in buf.iter_mut().zip(self.rest.drain(..n)) {
					*slot = byte;
				}
				return Ok(Some(n));
			}
			if self.eof {
				return Ok(Some(0));
			}
			let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
			let wait = left.map_or(SLICE, |l| l.min(SLICE));
			match self.input.recv_timeout(wait) {
				Ok(Ok(chunk)) => self.rest.extend(without_da1_answers(&chunk)),
				Ok(Err(e)) => return Err(e),
				Err(RecvTimeoutError::Disconnected) => self.eof = true,
				Err(RecvTimeoutError::Timeout) => {
					// Return at each slice so the session sees a wake; it asks again until its own deadline.
					return Ok(None);
				}
			}
		}
	}

	fn waker(&self) -> Option<Waker> {
		self.waker.clone()
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::sync::{Arc, Mutex};

	/// A reader fed chunk by chunk from the test.
	struct Fed(Receiver<Vec<u8>>);
	impl Read for Fed {
		fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
			match self.0.recv() {
				Ok(chunk) => {
					let n = chunk.len().min(buf.len());
					buf[..n].copy_from_slice(&chunk[..n]);
					Ok(n)
				}
				Err(_) => Ok(0),
			}
		}
	}

	/// A writer the test can read back.
	#[derive(Clone, Default)]
	struct Sink(Arc<Mutex<Vec<u8>>>);
	impl Write for Sink {
		fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
			self.0.lock().unwrap().extend_from_slice(bytes);
			Ok(bytes.len())
		}
		fn flush(&mut self) -> io::Result<()> {
			Ok(())
		}
	}

	fn terminal() -> (StdioTerminal, mpsc::Sender<Vec<u8>>, Sink) {
		let (tx, rx) = mpsc::channel();
		let sink = Sink::default();
		(StdioTerminal::new(Fed(rx), sink.clone()), tx, sink)
	}

	#[test]
	fn a_read_with_no_input_times_out_instead_of_blocking() {
		let (mut term, _tx, _) = terminal();
		let started = Instant::now();
		let got = term.read(&mut [0u8; 16], Some(Duration::from_millis(10))).unwrap();
		assert_eq!(got, None);
		assert!(started.elapsed() < Duration::from_secs(2));
	}

	#[test]
	fn input_arrives_in_pieces_the_size_of_the_callers_buffer() {
		let (mut term, tx, _) = terminal();
		tx.send(b"abcdefgh".to_vec()).unwrap();
		let mut small = [0u8; 3];
		let mut got = Vec::new();
		for _ in 0..3 {
			let n = term.read(&mut small, Some(Duration::from_secs(2))).unwrap().unwrap();
			got.extend_from_slice(&small[..n]);
		}
		assert_eq!(got, b"abcdefgh");
		assert_eq!(term.read(&mut small, Some(Duration::from_millis(5))).unwrap(), None);
	}

	#[test]
	fn a_closed_input_reads_as_zero_after_the_buffered_bytes() {
		let (mut term, tx, _) = terminal();
		tx.send(b"xy".to_vec()).unwrap();
		drop(tx);
		let mut buf = [0u8; 8];
		assert_eq!(term.read(&mut buf, Some(Duration::from_secs(2))).unwrap(), Some(2));
		assert_eq!(term.read(&mut buf, Some(Duration::from_secs(2))).unwrap(), Some(0));
		assert_eq!(term.read(&mut buf, Some(Duration::from_secs(2))).unwrap(), Some(0));
	}

	#[test]
	fn the_da1_probe_is_not_sent_and_a_da1_answer_is_dropped() {
		let (mut term, tx, sink) = terminal();
		term.write(b"\x1b_tsp;q;{}\x1b\\\x1b[c").unwrap();
		assert_eq!(&*sink.0.lock().unwrap(), b"\x1b_tsp;q;{}\x1b\\");
		tx.send(b"\x1b[?1;0c\x1b_tsp;r;{\"r\":\"hello\"}\x1b\\a".to_vec()).unwrap();
		let mut buf = [0u8; 64];
		let n = term.read(&mut buf, Some(Duration::from_secs(2))).unwrap().unwrap();
		assert_eq!(&buf[..n], b"\x1b_tsp;r;{\"r\":\"hello\"}\x1b\\a");
	}

	#[test]
	fn other_escape_sequences_pass_through_untouched() {
		assert_eq!(without_da1_answers(b"\x1b[A\x1b[?2004h\x1b[<u\x1b[?6c"), b"\x1b[A\x1b[?2004h\x1b[<u");
		assert_eq!(without_da1_request(b"\x1b[2J"), b"\x1b[2J");
	}

	#[test]
	fn a_write_that_is_only_the_da1_probe_writes_nothing() {
		let (mut term, _tx, sink) = terminal();
		term.write(b"\x1b[c").unwrap();
		assert!(sink.0.lock().unwrap().is_empty());
	}
}
