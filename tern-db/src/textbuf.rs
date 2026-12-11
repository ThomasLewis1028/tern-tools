//! The text model behind an `editor` or `input`: Tern draws the field, the
//! program owns the text. Offsets on the wire are UTF-16 units; the buffer
//! keeps characters and converts at the edge.

/// One undo step: the text and caret before a change.
#[derive(Clone, Debug)]
struct Snapshot {
	chars: Vec<char>,
	cursor: usize,
}

/// What the last change was, so a run of typing undoes as one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Last {
	None,
	Typing,
	Other,
}

/// Editable text with a caret and an undo history.
#[derive(Clone, Debug)]
pub struct TextBuf {
	chars: Vec<char>,
	/// The caret, in characters.
	cursor: usize,
	multiline: bool,
	undo: Vec<Snapshot>,
	last: Last,
	/// The other end of the selection, in characters, when there is one (program-owned: see [`Motion`]).
	anchor: Option<usize>,
}

/// Where a caret move goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
	/// One character left.
	Left,
	/// One character right.
	Right,
	/// One line up.
	Up,
	/// One line down.
	Down,
	/// Start of the line.
	Home,
	/// End of the line.
	End,
	/// Start of the previous word.
	WordLeft,
	/// End of the next word.
	WordRight,
	/// Start of the text.
	TextStart,
	/// End of the text.
	TextEnd,
	/// This many lines up.
	PageUp(usize),
	/// This many lines down.
	PageDown(usize),
}

impl TextBuf {
	/// Whether Enter adds a line.
	pub const fn is_multiline(&self) -> bool {
		self.multiline
	}

	/// Whether there is nothing but whitespace.
	pub fn is_blank(&self) -> bool {
		self.chars.iter().all(|c| c.is_whitespace())
	}

	/// An empty multi-line buffer.
	pub const fn multiline() -> Self {
		Self { chars: Vec::new(), cursor: 0, multiline: true, undo: Vec::new(), last: Last::None, anchor: None }
	}

	/// An empty single-line buffer: line breaks are dropped on the way in.
	pub const fn single_line() -> Self {
		Self { chars: Vec::new(), cursor: 0, multiline: false, undo: Vec::new(), last: Last::None, anchor: None }
	}

	/// The text.
	pub fn text(&self) -> String {
		self.chars.iter().collect()
	}

	/// The caret as a UTF-16 offset.
	pub fn cursor_utf16(&self) -> usize {
		self.chars[..self.cursor].iter().map(|c| c.len_utf16()).sum()
	}

	/// The text's length in UTF-16 units.
	pub fn len_utf16(&self) -> usize {
		self.chars.iter().map(|c| c.len_utf16()).sum()
	}

	/// Forgets the text and the history.
	pub fn clear(&mut self) {
		self.chars.clear();
		self.cursor = 0;
		self.anchor = None;
		self.undo.clear();
		self.last = Last::None;
	}

	fn checkpoint(&mut self, typing: bool) {
		if !(typing && self.last == Last::Typing) {
			self.undo.push(Snapshot { chars: self.chars.clone(), cursor: self.cursor });
			if self.undo.len() > 200 {
				self.undo.remove(0);
			}
		}
		self.last = if typing { Last::Typing } else { Last::Other };
	}

	fn clean(&self, s: &str) -> Vec<char> {
		let s = s.replace("\r\n", "\n").replace('\r', "\n");
		if self.multiline { s.chars().collect() } else { s.chars().filter(|c| *c != '\n').collect() }
	}

	/// Types or pastes `s` at the caret, in place of the selection when there is one.
	pub fn insert(&mut self, s: &str) {
		let new = self.clean(s);
		if new.is_empty() {
			return;
		}
		if let Some((a, b)) = self.selection() {
			self.checkpoint(false);
			let n = new.len();
			self.chars.splice(a..b, new);
			self.cursor = a + n;
			self.anchor = None;
			return;
		}
		self.checkpoint(new.len() == 1 && new[0] != '\n');
		let n = new.len();
		self.chars.splice(self.cursor..self.cursor, new);
		self.cursor += n;
	}

	/// Deletes the character before the caret.
	pub fn backspace(&mut self) {
		if self.delete_selection() {
			return;
		}
		if self.cursor > 0 {
			self.checkpoint(false);
			self.cursor -= 1;
			self.chars.remove(self.cursor);
		}
	}

	/// Deletes the character after the caret.
	pub fn delete(&mut self) {
		if self.delete_selection() {
			return;
		}
		if self.cursor < self.chars.len() {
			self.checkpoint(false);
			self.chars.remove(self.cursor);
		}
	}

	/// Moves the caret one character left.
	pub const fn left(&mut self) {
		self.cursor = self.cursor.saturating_sub(1);
		self.last = Last::Other;
	}

	/// Moves the caret one character right.
	pub const fn right(&mut self) {
		if self.cursor < self.chars.len() {
			self.cursor += 1;
		}
		self.last = Last::Other;
	}

	fn line_start(&self, at: usize) -> usize {
		self.chars[..at].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1)
	}

	fn line_end(&self, at: usize) -> usize {
		self.chars[at..].iter().position(|c| *c == '\n').map_or(self.chars.len(), |i| at + i)
	}

	/// Moves to the start of the caret's line.
	pub fn home(&mut self) {
		self.cursor = self.line_start(self.cursor);
		self.last = Last::Other;
	}

	/// Moves to the end of the caret's line.
	pub fn end(&mut self) {
		self.cursor = self.line_end(self.cursor);
		self.last = Last::Other;
	}

	/// Moves up a logical line, keeping the column; false on the first line.
	pub fn up(&mut self) -> bool {
		let start = self.line_start(self.cursor);
		if start == 0 {
			return false;
		}
		let col = self.cursor - start;
		let prev_start = self.line_start(start - 1);
		self.cursor = prev_start + col.min(start - 1 - prev_start);
		self.last = Last::Other;
		true
	}

	/// Moves down a logical line, keeping the column; false on the last line.
	pub fn down(&mut self) -> bool {
		let end = self.line_end(self.cursor);
		if end >= self.chars.len() {
			return false;
		}
		let col = self.cursor - self.line_start(self.cursor);
		let next_start = end + 1;
		let next_end = self.line_end(next_start);
		self.cursor = next_start + col.min(next_end - next_start);
		self.last = Last::Other;
		true
	}

	/// Moves to the start of the previous word.
	pub fn word_left(&mut self) {
		let mut i = self.cursor;
		while i > 0 && !is_word(self.chars[i - 1]) {
			i -= 1;
		}
		while i > 0 && is_word(self.chars[i - 1]) {
			i -= 1;
		}
		self.cursor = i;
		self.last = Last::Other;
	}

	/// Moves to the end of the next word.
	pub fn word_right(&mut self) {
		let mut i = self.cursor;
		while i < self.chars.len() && !is_word(self.chars[i]) {
			i += 1;
		}
		while i < self.chars.len() && is_word(self.chars[i]) {
			i += 1;
		}
		self.cursor = i;
		self.last = Last::Other;
	}

	/// Character index of a UTF-16 offset; an offset inside a surrogate pair rounds down.
	fn char_at(&self, utf16: usize) -> usize {
		let mut units = 0;
		for (i, c) in self.chars.iter().enumerate() {
			let next = units + c.len_utf16();
			if utf16 < next || (utf16 == units) {
				return i;
			}
			units = next;
		}
		self.chars.len()
	}

	/// The caret, in characters.
	pub const fn cursor(&self) -> usize {
		self.cursor
	}

	/// The text as characters.
	pub fn chars(&self) -> &[char] {
		&self.chars
	}

	/// The selected characters `(from, to)`, when some are selected.
	pub fn selection(&self) -> Option<(usize, usize)> {
		let a = self.anchor?;
		let (a, b) = (a.min(self.chars.len()), self.cursor);
		(a != b).then_some((a.min(b), a.max(b)))
	}

	/// The selected text.
	pub fn selected_text(&self) -> Option<String> {
		self.selection().map(|(a, b)| self.chars[a..b].iter().collect())
	}

	/// The selection's anchor as a UTF-16 offset: the end that is not the caret.
	pub fn anchor_utf16(&self) -> Option<usize> {
		let a = self.anchor?.min(self.chars.len());
		(a != self.cursor).then(|| self.chars[..a].iter().map(|c| c.len_utf16()).sum())
	}

	/// Selects everything, the caret at the end.
	pub fn select_all(&mut self) {
		self.anchor = Some(0);
		self.cursor = self.chars.len();
		self.last = Last::Other;
	}

	/// Drops the selection, leaving the caret where it is.
	pub const fn deselect(&mut self) {
		self.anchor = None;
	}

	fn delete_selection(&mut self) -> bool {
		let Some((a, b)) = self.selection() else {
			self.anchor = None;
			return false;
		};
		self.checkpoint(false);
		self.chars.drain(a..b);
		self.cursor = a;
		self.anchor = None;
		true
	}

	/// Cuts the selection out and returns it.
	pub fn cut(&mut self) -> Option<String> {
		let t = self.selected_text()?;
		self.delete_selection();
		Some(t)
	}

	/// Moves the caret. With `extend` the selection grows or shrinks from where it started; without, a selection
	/// collapses (Left to its start, Right to its end) or just goes, and the caret moves.
	pub fn go(&mut self, motion: Motion, extend: bool) {
		if extend {
			self.anchor.get_or_insert(self.cursor);
		} else if let Some((a, b)) = self.selection() {
			self.anchor = None;
			match motion {
				Motion::Left => {
					self.cursor = a;
					return;
				}
				Motion::Right => {
					self.cursor = b;
					return;
				}
				_ => {}
			}
		} else {
			self.anchor = None;
		}
		match motion {
			Motion::Left => self.left(),
			Motion::Right => self.right(),
			Motion::Up => {
				if !self.up() {
					self.cursor = 0;
				}
			}
			Motion::Down => {
				if !self.down() {
					self.cursor = self.chars.len();
				}
			}
			Motion::Home => self.home(),
			Motion::End => self.end(),
			Motion::WordLeft => self.word_left(),
			Motion::WordRight => self.word_right(),
			Motion::TextStart => self.cursor = 0,
			Motion::TextEnd => self.cursor = self.chars.len(),
			Motion::PageUp(n) => {
				for _ in 0..n {
					if !self.up() {
						break;
					}
				}
			}
			Motion::PageDown(n) => {
				for _ in 0..n {
					if !self.down() {
						break;
					}
				}
			}
		}
		self.last = Last::Other;
		if self.anchor == Some(self.cursor) {
			self.anchor = None;
		}
	}

	/// Replaces the characters `from..to` with `text` (one undo step) and puts the caret after it.
	pub fn replace(&mut self, from: usize, to: usize, text: &str) {
		let to = to.min(self.chars.len());
		let from = from.min(to);
		self.checkpoint(false);
		let new = self.clean(text);
		let n = new.len();
		self.chars.splice(from..to, new);
		self.cursor = from + n;
		self.anchor = None;
	}

	/// A multi-line buffer that starts with `text` (caret at the end, nothing to undo): a file just opened.
	pub fn loaded(text: &str) -> Self {
		let mut b = Self::multiline();
		b.chars = b.clean(text);
		b.cursor = b.chars.len();
		b
	}

	/// Replaces everything with `text` (one undo step), caret at the end.
	pub fn set_text(&mut self, text: &str) {
		let len = self.chars.len();
		self.replace(0, len, text);
	}

	/// Replaces everything with `text` (one undo step), keeping the caret where it was when the new text reaches it.
	pub fn reload(&mut self, text: &str) {
		let at = self.cursor;
		self.set_text(text);
		self.cursor = at.min(self.chars.len());
	}

	/// Applies a native `edit` event: replace UTF-16 `[from, to)` with `text`, caret at `cursor`.
	/// False, applying nothing, when `len` is not the text Tern saw (keys in flight).
	pub fn apply_edit(&mut self, from: usize, to: usize, text: &str, cursor: usize, len: usize) -> bool {
		if len != self.len_utf16() {
			return false;
		}
		let (a, b) = (self.char_at(from), self.char_at(to.max(from)));
		let new = self.clean(text);
		if a != b || !new.is_empty() {
			self.checkpoint(false);
			self.chars.splice(a..b, new);
		}
		self.cursor = self.char_at(cursor).min(self.chars.len());
		self.anchor = None;
		if a == b && text.is_empty() {
			self.last = Last::Other;
		}
		true
	}

	/// Undoes the last change; false when there is nothing to undo.
	pub fn undo(&mut self) -> bool {
		let Some(s) = self.undo.pop() else { return false };
		self.chars = s.chars;
		self.cursor = s.cursor;
		self.anchor = None;
		self.last = Last::Other;
		true
	}
}

fn is_word(c: char) -> bool {
	c.is_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn typing_moves_the_caret_in_utf16_units() {
		let mut b = TextBuf::multiline();
		b.insert("a😀é");
		assert_eq!(b.cursor_utf16(), 4);
		assert_eq!(b.len_utf16(), 4);
		b.left();
		b.insert("界");
		assert_eq!(b.text(), "a😀界é");
	}

	#[test]
	fn native_edit_is_ignored_when_the_length_is_stale() {
		let mut b = TextBuf::multiline();
		b.insert("select 1");
		assert!(!b.apply_edit(0, 6, "SELECT", 6, 99));
		assert_eq!(b.text(), "select 1");
		assert!(b.apply_edit(0, 6, "SELECT", 6, 8));
		assert_eq!(b.text(), "SELECT 1");
		assert_eq!(b.cursor_utf16(), 6);
	}

	#[test]
	fn native_edit_over_a_surrogate_pair_offsets_by_utf16() {
		let mut b = TextBuf::multiline();
		b.insert("a😀b");
		// Replace the emoji (UTF-16 1..3).
		assert!(b.apply_edit(1, 3, "-", 2, 4));
		assert_eq!(b.text(), "a-b");
	}

	#[test]
	fn undo_steps_back_a_typing_run_as_one() {
		let mut b = TextBuf::multiline();
		for c in "abc".chars() {
			b.insert(&c.to_string());
		}
		b.backspace();
		assert_eq!(b.text(), "ab");
		assert!(b.undo());
		assert_eq!(b.text(), "abc");
		assert!(b.undo());
		assert_eq!(b.text(), "");
		assert!(!b.undo());
	}

	#[test]
	fn up_and_down_keep_the_column_and_report_the_edges() {
		let mut b = TextBuf::multiline();
		b.insert("select\nfrom\nwhere x");
		assert!(b.up());
		assert!(b.up());
		assert!(!b.up());
		assert_eq!(b.cursor_utf16(), 4);
		assert!(b.down());
		assert!(b.down());
		assert!(!b.down());
	}

	#[test]
	fn replace_and_set_text_are_one_undo_step_each() {
		let mut b = TextBuf::multiline();
		b.insert("select * from se");
		b.replace(14, 16, "\"Sets\"");
		assert_eq!(b.text(), "select * from \"Sets\"");
		assert_eq!(b.cursor(), 20);
		b.set_text("select 1");
		assert_eq!(b.text(), "select 1");
		assert!(b.undo());
		assert_eq!(b.text(), "select * from \"Sets\"");
		assert!(b.undo());
		assert_eq!(b.text(), "select * from se");
	}

	#[test]
	fn single_line_buffers_drop_line_breaks() {
		let mut b = TextBuf::single_line();
		b.insert("pa\r\nss\nword");
		assert_eq!(b.text(), "password");
	}

	#[test]
	fn word_moves_skip_punctuation() {
		let mut b = TextBuf::multiline();
		b.insert("select a, b_c");
		b.word_left();
		assert_eq!(b.cursor_utf16(), 10);
		b.word_left();
		assert_eq!(b.cursor_utf16(), 7);
		b.word_right();
		assert_eq!(b.cursor_utf16(), 8);
	}
}

#[cfg(test)]
mod selection_tests {
	use super::*;

	fn buf(text: &str, cursor: usize) -> TextBuf {
		let mut b = TextBuf::multiline();
		b.set_text(text);
		b.go(Motion::TextStart, false);
		for _ in 0..cursor {
			b.go(Motion::Right, false);
		}
		b.undo = Vec::new();
		b
	}

	#[test]
	fn shift_moves_grow_and_shrink_a_selection_from_the_anchor() {
		let mut b = buf("select 1", 2);
		b.go(Motion::Right, true);
		b.go(Motion::Right, true);
		assert_eq!(b.selection(), Some((2, 4)));
		assert_eq!(b.selected_text().as_deref(), Some("le"));
		assert_eq!(b.anchor_utf16(), Some(2));
		b.go(Motion::Left, true);
		b.go(Motion::Left, true);
		assert_eq!(b.selection(), None, "back at the anchor: nothing selected");
		b.go(Motion::Left, true);
		assert_eq!((b.selection(), b.cursor()), (Some((1, 2)), 1), "the other way round");
	}

	#[test]
	fn plain_moves_collapse_a_selection() {
		let mut b = buf("select 1", 2);
		b.go(Motion::WordRight, true);
		assert_eq!(b.selection(), Some((2, 6)));
		b.go(Motion::Left, false);
		assert_eq!((b.selection(), b.cursor()), (None, 2), "Left goes to the start");
		b.go(Motion::WordRight, true);
		b.go(Motion::Right, false);
		assert_eq!((b.selection(), b.cursor()), (None, 6), "Right goes to the end");
		b.go(Motion::Right, true);
		b.go(Motion::Home, false);
		assert_eq!((b.selection(), b.cursor()), (None, 0), "other moves just move");
	}

	#[test]
	fn lines_words_and_the_whole_text_select() {
		let mut b = buf("one two\nthree\nfour", 4);
		b.go(Motion::End, true);
		assert_eq!(b.selected_text().as_deref(), Some("two"));
		b.go(Motion::Down, true);
		assert_eq!(b.selected_text().as_deref(), Some("two\nthree"), "↓ keeps the column, clamped to the line");
		b.go(Motion::TextEnd, true);
		assert_eq!(b.selected_text().as_deref(), Some("two\nthree\nfour"));
		b.go(Motion::PageUp(5), true);
		assert_eq!(b.cursor(), 4, "PageUp climbs to the first line, keeping the column");
		assert_eq!(b.selection(), None, "which is where the anchor was");
		b.select_all();
		assert_eq!(b.selected_text().as_deref(), Some("one two\nthree\nfour"));
		assert_eq!(b.cursor(), 18);
		b.go(Motion::TextStart, true);
		assert_eq!(b.selection(), None, "select-all's anchor is the start, so extending to it ends the selection");
	}

	#[test]
	fn typing_pasting_and_deleting_replace_the_selection_in_one_undo_step() {
		let mut b = buf("select 1", 7);
		b.go(Motion::Right, true);
		b.insert("2");
		assert_eq!((b.text().as_str(), b.selection()), ("select 2", None));
		b.go(Motion::WordLeft, true);
		b.backspace();
		assert_eq!(b.text(), "select ");
		assert!(b.undo());
		assert_eq!(b.text(), "select 2");
		b.select_all();
		b.insert("a\nb");
		assert_eq!(b.text(), "a\nb");
		b.select_all();
		b.delete();
		assert_eq!(b.text(), "");
	}

	#[test]
	fn cut_returns_what_it_removed_and_edits_that_move_the_text_drop_the_selection() {
		let mut b = buf("abcdef", 1);
		b.go(Motion::Right, true);
		b.go(Motion::Right, true);
		assert_eq!(b.cut().as_deref(), Some("bc"));
		assert_eq!((b.text().as_str(), b.cursor()), ("adef", 1));
		assert_eq!(b.cut(), None);
		b.select_all();
		b.replace(0, 1, "x");
		assert_eq!(b.selection(), None);
		b.select_all();
		b.set_text("new");
		assert_eq!(b.selection(), None);
		b.select_all();
		assert!(b.undo());
		assert_eq!(b.selection(), None);
	}

	#[test]
	fn a_selection_is_in_utf16_units_on_the_wire() {
		let mut b = buf("a😀b", 1);
		b.go(Motion::Right, true);
		assert_eq!((b.anchor_utf16(), b.cursor_utf16()), (Some(1), 3));
	}
}
