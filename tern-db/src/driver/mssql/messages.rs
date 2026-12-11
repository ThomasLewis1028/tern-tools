//! Server messages: `PRINT`, `RAISERROR` below severity 11 and the `(n rows affected)` counts.
//!
//! tiberius reads these off the wire and drops them: its result stream has rows and metadata only. It does log them
//! as `tracing` events at the point it decodes the tokens (`INFO` at DEBUG, `DONE` at TRACE). [`Capture`] is a
//! `tracing` subscriber that keeps just those events, so the driver can hand them to the sink in order.
//!
//! This depends on tiberius' source, so the crate is pinned (`=0.13.2`) and the events are recognised by where they
//! are logged (the file and line of the `event!` call in `tds/stream/token.rs`), not by their text, which an
//! `EnvChange` or a login message could also have. An upgrade must re-check [`INFO_LINE`], [`DONE_LINE`] and
//! [`DONE_IN_PROC_LINE`]; the integration test that runs a `PRINT` and an `INSERT` fails when they drift.

use std::sync::{Arc, Mutex};

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

use crate::driver::Message;

/// `event!(Level::DEBUG, "{}", info.message)` in tiberius-ng 0.13.2's `get_info`.
const INFO_LINE: u32 = 274;
/// `event!(Level::TRACE, "{}", done)` for a `DONE` token.
const DONE_LINE: u32 = 223;
/// The same for a `DONE_IN_PROC` token (a statement inside a procedure).
const DONE_IN_PROC_LINE: u32 = 235;

/// What the subscriber has heard, shared with the driver.
#[derive(Clone, Default)]
pub struct Capture {
	heard: Arc<Mutex<Vec<Message>>>,
}

impl Capture {
	/// Takes what has been heard since the last call.
	pub fn drain(&self) -> Vec<Message> {
		std::mem::take(&mut *self.heard.lock().expect("capture lock"))
	}

	/// A `Dispatch` that feeds this capture; install it around every call into tiberius.
	pub fn dispatch(&self) -> tracing::Dispatch {
		tracing::Dispatch::new(self.clone())
	}
}

fn from_token_rs(meta: &Metadata<'_>) -> bool {
	meta.target().starts_with("tiberius")
		&& meta.file().is_some_and(|f| f.replace('\\', "/").ends_with("stream/token.rs"))
}

impl Subscriber for Capture {
	fn enabled(&self, meta: &Metadata<'_>) -> bool {
		from_token_rs(meta)
			&& matches!(meta.line(), Some(INFO_LINE | DONE_LINE | DONE_IN_PROC_LINE))
			&& (*meta.level() == Level::DEBUG || *meta.level() == Level::TRACE)
	}

	fn new_span(&self, _: &Attributes<'_>) -> Id {
		Id::from_u64(1)
	}

	fn record(&self, _: &Id, _: &Record<'_>) {}

	fn record_follows_from(&self, _: &Id, _: &Id) {}

	fn event(&self, event: &Event<'_>) {
		let meta = event.metadata();
		if !self.enabled(meta) {
			return;
		}
		let mut text = Text(String::new());
		event.record(&mut text);
		let message = match meta.line() {
			Some(INFO_LINE) => Some(Message::Info(text.0)),
			Some(DONE_LINE | DONE_IN_PROC_LINE) => rows_of(&text.0).map(Message::Rows),
			_ => None,
		};
		if let Some(m) = message {
			self.heard.lock().expect("capture lock").push(m);
		}
	}

	fn enter(&self, _: &Id) {}

	fn exit(&self, _: &Id) {}
}

/// The `message` field of an event, as text.
struct Text(String);

impl Visit for Text {
	fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
		if field.name() == "message" {
			self.0 = format!("{value:?}");
		}
	}

	fn record_str(&mut self, field: &Field, value: &str) {
		if field.name() == "message" {
			self.0 = value.to_owned();
		}
	}
}

/// The row count of tiberius' rendering of a `DONE` token: `Done with status BitFlags<DoneStatus>(0b10000, Count)
/// (3 rows left)`. `None` when the token carries no count (`DONE_COUNT` is not set: a `SET`, a `USE`, `BEGIN TRAN`).
fn rows_of(done: &str) -> Option<u64> {
	if !done.contains("Count") {
		return None;
	}
	let tail = done.rsplit_once('(')?.1;
	if let Some(n) = tail.strip_suffix(" rows left)").or_else(|| tail.strip_suffix(" row left)")) {
		return n.parse().ok();
	}
	// `DONE_COUNT` with a count of 0 prints no tail at all.
	Some(0)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn counts_are_read_from_the_done_rendering() {
		let d = "Done with status BitFlags<DoneStatus>(0b10000, Count) (3 rows left)";
		assert_eq!(rows_of(d), Some(3));
		assert_eq!(rows_of("Done with status BitFlags<DoneStatus>(0b10000, Count) (1 row left)"), Some(1));
		assert_eq!(rows_of("Done with status BitFlags<DoneStatus>(0b10000, Count)"), Some(0));
		assert_eq!(rows_of("Done with status BitFlags<DoneStatus>(0b0, empty)"), None);
	}
}
