//! A SQL lexer and statement splitter: just enough of an engine's lexical structure to find where statements start
//! and end, and to tell code from strings and comments.
//!
//! PostgreSQL: `'…'` strings (with `''`), `E'…'` strings (with backslash escapes), `"…"` identifiers (with `""`),
//! dollar-quoted bodies (`$$…$$`, `$tag$…$tag$`), `--` comments, nested `/* */` comments, `$1` parameters and `;`.
//!
//! Transact-SQL: `'…'` and `N'…'` strings, `"…"` and `[…]` identifiers (with `]]`), `--` comments, nested `/* */`
//! comments, `@variables` and `#temp` names, `;`, and the client-side batch separator `GO [n]` on a line of its own.
//!
//! Everything is in characters (not bytes, not UTF-16), matching [`crate::textbuf::TextBuf`].

use crate::dialect::Dialect;

/// What a token is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
	/// Whitespace.
	Space,
	/// A bare word: keyword or unquoted identifier.
	Word,
	/// A number.
	Number,
	/// `"quoted identifier"`, `[bracketed]`, `` `backticked` ``.
	QuotedIdent,
	/// `'string'`, `E'string'`.
	Str,
	/// `$$ body $$` or `$tag$ body $tag$`.
	Dollar,
	/// `-- …` up to the end of the line.
	LineComment,
	/// `/* … */`, nested.
	BlockComment,
	/// `;`.
	Semicolon,
	/// T-SQL's `GO [n]` on a line of its own: the client-side end of a batch.
	Go,
	/// `$1`; SQLite's `?`, `?1`, `:name`, `@name`, `$name`.
	Param,
	/// Any other single character (`.`, `,`, `(`, `*`, …).
	Punct,
}

/// One token: a half-open range of characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
	/// What it is.
	pub kind: Kind,
	/// First character.
	pub start: usize,
	/// One past the last character.
	pub end: usize,
	/// A string, quoted identifier, dollar body or block comment that found its end. Always true for the rest.
	pub closed: bool,
}

impl Token {
	/// Whether this token is text a statement is made of (not whitespace or a comment).
	pub const fn significant(&self) -> bool {
		!matches!(self.kind, Kind::Space | Kind::LineComment | Kind::BlockComment | Kind::Go)
	}
}

fn is_word_start(c: char) -> bool {
	c.is_alphabetic() || c == '_'
}

fn is_word_char(c: char) -> bool {
	c.is_alphanumeric() || c == '_' || c == '$'
}

/// Lexes `chars` into tokens that cover it completely and in order.
pub fn lex(dialect: Dialect, chars: &[char]) -> Vec<Token> {
	match dialect {
		Dialect::Postgres => lex_pg(chars),
		Dialect::TSql => lex_tsql(chars),
		Dialect::Sqlite => lex_sqlite(chars),
	}
}

fn lex_pg(chars: &[char]) -> Vec<Token> {
	let n = chars.len();
	let mut out = Vec::new();
	let mut i = 0;
	while i < n {
		let c = chars[i];
		let start = i;
		let (kind, end, closed) = if c.is_whitespace() {
			let mut j = i + 1;
			while j < n && chars[j].is_whitespace() {
				j += 1;
			}
			(Kind::Space, j, true)
		} else if c == '-' && chars.get(i + 1) == Some(&'-') {
			let mut j = i + 2;
			while j < n && chars[j] != '\n' {
				j += 1;
			}
			(Kind::LineComment, j, true)
		} else if c == '/' && chars.get(i + 1) == Some(&'*') {
			let (j, closed) = block_comment(chars, i);
			(Kind::BlockComment, j, closed)
		} else if c == '\'' {
			let (j, closed) = quoted(chars, i, '\'', false);
			(Kind::Str, j, closed)
		} else if c == '"' {
			let (j, closed) = quoted(chars, i, '"', false);
			(Kind::QuotedIdent, j, closed)
		} else if c == ';' {
			(Kind::Semicolon, i + 1, true)
		} else if c == '$' {
			if let Some((j, closed)) = dollar(chars, i) {
				(Kind::Dollar, j, closed)
			} else if chars.get(i + 1).is_some_and(char::is_ascii_digit) {
				let mut j = i + 1;
				while j < n && chars[j].is_ascii_digit() {
					j += 1;
				}
				(Kind::Param, j, true)
			} else {
				(Kind::Punct, i + 1, true)
			}
		} else if c.is_ascii_digit() {
			let mut j = i + 1;
			while j < n && (chars[j].is_alphanumeric() || chars[j] == '_') {
				j += 1;
			}
			(Kind::Number, j, true)
		} else if is_word_start(c) {
			let mut j = i + 1;
			while j < n && is_word_char(chars[j]) {
				j += 1;
			}
			// E'…' is a string with backslash escapes; the word is its prefix.
			if j == i + 1 && (c == 'e' || c == 'E') && chars.get(j) == Some(&'\'') {
				let (k, closed) = quoted(chars, j, '\'', true);
				(Kind::Str, k, closed)
			} else {
				(Kind::Word, j, true)
			}
		} else {
			(Kind::Punct, i + 1, true)
		};
		out.push(Token { kind, start, end, closed });
		i = end;
	}
	out
}

/// The end of a quoted run starting at `open` (the quote character): `(end, closed)`.
fn quoted(chars: &[char], open: usize, quote: char, backslash: bool) -> (usize, bool) {
	let n = chars.len();
	let mut j = open + 1;
	while j < n {
		if backslash && chars[j] == '\\' {
			j += 2;
			continue;
		}
		if chars[j] == quote {
			if chars.get(j + 1) == Some(&quote) {
				j += 2;
				continue;
			}
			return (j + 1, true);
		}
		j += 1;
	}
	(n, false)
}

/// A nested block comment starting at `open` (`/`): `(end, closed)`.
fn block_comment(chars: &[char], open: usize) -> (usize, bool) {
	let n = chars.len();
	let mut depth = 0usize;
	let mut j = open;
	while j < n {
		if chars[j] == '/' && chars.get(j + 1) == Some(&'*') {
			depth += 1;
			j += 2;
		} else if chars[j] == '*' && chars.get(j + 1) == Some(&'/') {
			depth -= 1;
			j += 2;
			if depth == 0 {
				return (j, true);
			}
		} else {
			j += 1;
		}
	}
	(n, false)
}

/// A dollar-quoted body starting at `open` (`$`): `(end, closed)`; `None` when this is not a dollar quote.
fn dollar(chars: &[char], open: usize) -> Option<(usize, bool)> {
	let n = chars.len();
	let mut j = open + 1;
	if j < n && is_word_start(chars[j]) && chars[j] != '$' {
		j += 1;
		while j < n && (chars[j].is_alphanumeric() || chars[j] == '_') {
			j += 1;
		}
	}
	if chars.get(j) != Some(&'$') {
		return None;
	}
	let tag = &chars[open..=j];
	let mut k = j + 1;
	while k + tag.len() <= n {
		if chars[k..k + tag.len()] == *tag {
			return Some((k + tag.len(), true));
		}
		k += 1;
	}
	Some((n, false))
}

/// Transact-SQL: `'…'`, `N'…'`, `"…"`, `[…]`, comments, `@vars`, `#temp` and the `GO [n]` batch separator.
fn lex_tsql(chars: &[char]) -> Vec<Token> {
	let n = chars.len();
	let mut out = Vec::new();
	let mut i = 0;
	// Whether only whitespace has been seen since the last line break.
	let mut line_start = true;
	while i < n {
		let c = chars[i];
		let start = i;
		let (kind, end, closed) = if c.is_whitespace() {
			let mut j = i + 1;
			while j < n && chars[j].is_whitespace() {
				j += 1;
			}
			if chars[i..j].contains(&'\n') {
				line_start = true;
			}
			(Kind::Space, j, true)
		} else if c == '-' && chars.get(i + 1) == Some(&'-') {
			let mut j = i + 2;
			while j < n && chars[j] != '\n' {
				j += 1;
			}
			(Kind::LineComment, j, true)
		} else if c == '/' && chars.get(i + 1) == Some(&'*') {
			let (j, closed) = block_comment(chars, i);
			(Kind::BlockComment, j, closed)
		} else if c == '\'' {
			let (j, closed) = quoted(chars, i, '\'', false);
			(Kind::Str, j, closed)
		} else if c == '"' {
			let (j, closed) = quoted(chars, i, '"', false);
			(Kind::QuotedIdent, j, closed)
		} else if c == '[' {
			let (j, closed) = bracketed(chars, i);
			(Kind::QuotedIdent, j, closed)
		} else if c == ';' {
			(Kind::Semicolon, i + 1, true)
		} else if c.is_ascii_digit() {
			let mut j = i + 1;
			while j < n && (chars[j].is_alphanumeric() || chars[j] == '_') {
				j += 1;
			}
			(Kind::Number, j, true)
		} else if is_word_start(c)
			|| c == '@'
			|| c == '#'
			|| (c == '$' && chars.get(i + 1).is_some_and(|d| is_word_start(*d)))
		{
			let mut j = i + 1;
			while j < n && (is_word_char(chars[j]) || chars[j] == '@' || chars[j] == '#') {
				j += 1;
			}
			// N'…' is a Unicode string; the word is its prefix.
			if j == i + 1 && (c == 'n' || c == 'N') && chars.get(j) == Some(&'\'') {
				let (k, closed) = quoted(chars, j, '\'', false);
				(Kind::Str, k, closed)
			} else if line_start && j == i + 2 && (c == 'g' || c == 'G') && (chars[i + 1] == 'o' || chars[i + 1] == 'O')
			{
				match go_end(chars, j) {
					Some(k) => (Kind::Go, k, true),
					None => (Kind::Word, j, true),
				}
			} else {
				(Kind::Word, j, true)
			}
		} else {
			(Kind::Punct, i + 1, true)
		};
		if kind != Kind::Space {
			line_start = false;
		}
		out.push(Token { kind, start, end, closed });
		i = end;
	}
	out
}

/// SQLite: `'…'`, `"…"`, `` `…` `` and `[…]` names, `--` and `/* */` comments (which do not nest), `?`, `?NNN`, `:name`, `@name`
/// and `$name` parameters. A BLOB literal `x'…'` is a string with a word for a prefix.
fn lex_sqlite(chars: &[char]) -> Vec<Token> {
	let n = chars.len();
	let mut out = Vec::new();
	let mut i = 0;
	while i < n {
		let c = chars[i];
		let start = i;
		let (kind, end, closed) = if c.is_whitespace() {
			let mut j = i + 1;
			while j < n && chars[j].is_whitespace() {
				j += 1;
			}
			(Kind::Space, j, true)
		} else if c == '-' && chars.get(i + 1) == Some(&'-') {
			let mut j = i + 2;
			while j < n && chars[j] != '\n' {
				j += 1;
			}
			(Kind::LineComment, j, true)
		} else if c == '/' && chars.get(i + 1) == Some(&'*') {
			let mut j = i + 2;
			let mut closed = false;
			while j < n {
				if chars[j] == '*' && chars.get(j + 1) == Some(&'/') {
					j += 2;
					closed = true;
					break;
				}
				j += 1;
			}
			(Kind::BlockComment, j, closed)
		} else if c == '\'' {
			let (j, closed) = quoted(chars, i, '\'', false);
			(Kind::Str, j, closed)
		} else if c == '"' || c == '`' {
			let (j, closed) = quoted(chars, i, c, false);
			(Kind::QuotedIdent, j, closed)
		} else if c == '[' {
			// No `]]` escape in SQLite: the first `]` ends it.
			let mut j = i + 1;
			while j < n && chars[j] != ']' {
				j += 1;
			}
			let closed = j < n;
			(Kind::QuotedIdent, if closed { j + 1 } else { n }, closed)
		} else if c == ';' {
			(Kind::Semicolon, i + 1, true)
		} else if c == '?' {
			let mut j = i + 1;
			while j < n && chars[j].is_ascii_digit() {
				j += 1;
			}
			(Kind::Param, j, true)
		} else if matches!(c, ':' | '@' | '$') && chars.get(i + 1).is_some_and(|d| is_word_start(*d)) {
			let mut j = i + 1;
			while j < n && is_word_char(chars[j]) {
				j += 1;
			}
			(Kind::Param, j, true)
		} else if c.is_ascii_digit() {
			let mut j = i + 1;
			while j < n && (chars[j].is_alphanumeric() || chars[j] == '_' || chars[j] == '.') {
				j += 1;
			}
			(Kind::Number, j, true)
		} else if is_word_start(c) {
			let mut j = i + 1;
			while j < n && is_word_char(chars[j]) {
				j += 1;
			}
			if j == i + 1 && (c == 'x' || c == 'X') && chars.get(j) == Some(&'\'') {
				let (k, closed) = quoted(chars, j, '\'', false);
				(Kind::Str, k, closed)
			} else {
				(Kind::Word, j, true)
			}
		} else {
			(Kind::Punct, i + 1, true)
		};
		out.push(Token { kind, start, end, closed });
		i = end;
	}
	out
}

/// The end of a `[bracketed identifier]` starting at `open`: `(end, closed)`. `]]` is a literal `]`.
fn bracketed(chars: &[char], open: usize) -> (usize, bool) {
	let n = chars.len();
	let mut j = open + 1;
	while j < n {
		if chars[j] == ']' {
			if chars.get(j + 1) == Some(&']') {
				j += 2;
				continue;
			}
			return (j + 1, true);
		}
		j += 1;
	}
	(n, false)
}

/// After a `GO` word that starts its line: where the separator ends (past an optional count) when nothing but a
/// comment follows on the line, else `None` (it is an ordinary word, a column called `go`).
fn go_end(chars: &[char], after_go: usize) -> Option<usize> {
	let n = chars.len();
	let blank = |c: char| c.is_whitespace() && c != '\n';
	let mut j = after_go;
	while j < n && blank(chars[j]) {
		j += 1;
	}
	let mut end = after_go;
	let digits = j;
	while j < n && chars[j].is_ascii_digit() {
		j += 1;
	}
	if j > digits {
		end = j;
	}
	while j < n && blank(chars[j]) {
		j += 1;
	}
	let rest_ok = j >= n || chars[j] == '\n' || (chars[j] == '-' && chars.get(j + 1) == Some(&'-'));
	rest_ok.then_some(end)
}

/// How many times a [`Kind::Go`] token asks for its batch to run (`GO 3`); 1 without a count.
pub fn go_count(chars: &[char], t: &Token) -> u32 {
	let digits: String = chars[t.start + 2..t.end].iter().filter(|c| c.is_ascii_digit()).collect();
	digits.parse().ok().filter(|n| *n > 0).unwrap_or(1)
}

/// One statement: where its text is and how far its terminator reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stmt {
	/// First character of the statement's first significant token.
	pub start: usize,
	/// One past its last significant token, not counting the `;`.
	pub end: usize,
	/// One past the `;` (or `GO`) that ends it, or `end` when there is none.
	pub reach: usize,
}

/// Splits `chars` into statements at top-level `;` (and, in T-SQL, at `GO` lines). Statements with nothing but
/// comments are dropped.
pub fn statements(dialect: Dialect, chars: &[char]) -> Vec<Stmt> {
	split(dialect, chars, true).into_iter().map(|(s, _)| s).collect()
}

/// A batch: what is sent to the server as one request. In T-SQL it ends at a `GO` line, not at `;`, so
/// `DECLARE @x int; SELECT @x` is one batch; `repeat` is the `n` of `GO n`. PostgreSQL has no batches: each
/// statement is its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Batch {
	/// Where its text is.
	pub span: Stmt,
	/// How many times to run it (1, or the count of the `GO` that ended it).
	pub repeat: u32,
}

/// Splits `chars` into batches: at `GO` lines in T-SQL, at `;` in PostgreSQL.
pub fn batches(dialect: Dialect, chars: &[char]) -> Vec<Batch> {
	split(dialect, chars, false).into_iter().map(|(span, repeat)| Batch { span, repeat }).collect()
}

/// The batches inside the character range `from..to` (a selection).
pub fn batches_in(dialect: Dialect, chars: &[char], from: usize, to: usize) -> Vec<Batch> {
	let to = to.min(chars.len());
	let from = from.min(to);
	batches(dialect, &chars[from..to])
		.into_iter()
		.map(|b| Batch { span: shift(b.span, from), repeat: b.repeat })
		.collect()
}

fn shift(s: Stmt, by: usize) -> Stmt {
	Stmt { start: s.start + by, end: s.end + by, reach: s.reach + by }
}

/// The one splitter: `;` ends a statement unless `batches` is asked for in a dialect whose batches ignore it.
fn split(dialect: Dialect, chars: &[char], semicolons: bool) -> Vec<(Stmt, u32)> {
	let semicolons = semicolons || dialect == Dialect::Postgres;
	let mut out = Vec::new();
	let mut current: Option<(usize, usize)> = None;
	for t in lex(dialect, chars) {
		match t.kind {
			Kind::Semicolon if semicolons => {
				if let Some((start, end)) = current.take() {
					out.push((Stmt { start, end, reach: t.end }, 1));
				}
			}
			Kind::Go => {
				if let Some((start, end)) = current.take() {
					out.push((Stmt { start, end, reach: t.end }, go_count(chars, &t)));
				}
			}
			_ if t.significant() => {
				current = Some(current.map_or((t.start, t.end), |(s, _)| (s, t.end)));
			}
			_ => {}
		}
	}
	if let Some((start, end)) = current {
		out.push((Stmt { start, end, reach: end }, 1));
	}
	out
}

/// The statement the caret belongs to: the one it is inside or right after the `;` of; on blank space or a
/// comment between statements, the one above; before the first statement, the first.
pub fn at_caret(stmts: &[Stmt], caret: usize) -> Option<Stmt> {
	if let Some(s) = stmts.iter().find(|s| s.start <= caret && caret <= s.reach) {
		return Some(*s);
	}
	stmts.iter().rev().find(|s| s.reach < caret).or_else(|| stmts.first()).copied()
}

/// The upper-cased words a statement starts with, skipping comments and `(`: `["CREATE", "UNIQUE", "INDEX"]`.
pub fn leading_words(dialect: Dialect, sql: &str, max: usize) -> Vec<String> {
	let chars: Vec<char> = sql.chars().collect();
	let mut words = Vec::new();
	for t in lex(dialect, &chars) {
		match t.kind {
			Kind::Word => {
				words.push(chars[t.start..t.end].iter().collect::<String>().to_uppercase());
				if words.len() == max {
					break;
				}
			}
			Kind::Space | Kind::LineComment | Kind::BlockComment => {}
			Kind::Punct if chars[t.start] == '(' && words.is_empty() => {}
			_ => break,
		}
	}
	words
}

/// Replaces the string after `PASSWORD` with `'***'`, so a typed `ALTER ROLE … PASSWORD 'secret'` or
/// `CREATE LOGIN … WITH PASSWORD = N'secret'` never reaches the history file. (`ENCRYPTED PASSWORD`, `WITH PASSWORD`
/// and `CREATE USER … PASSWORD` all end in the same word; an `=` between is skipped.)
pub fn redact_passwords(dialect: Dialect, sql: &str) -> String {
	let chars: Vec<char> = sql.chars().collect();
	let toks = lex(dialect, &chars);
	let mut out = String::with_capacity(sql.len());
	let mut after_password = false;
	for t in &toks {
		let text: String = chars[t.start..t.end].iter().collect();
		match t.kind {
			Kind::Space | Kind::LineComment | Kind::BlockComment => out.push_str(&text),
			Kind::Str | Kind::Dollar if after_password => {
				out.push_str("'***'");
				after_password = false;
			}
			Kind::Word => {
				after_password = text.eq_ignore_ascii_case("password");
				out.push_str(&text);
			}
			Kind::Punct if after_password && text == "=" => out.push_str(&text),
			_ => {
				after_password = false;
				out.push_str(&text);
			}
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	const PG: Dialect = Dialect::Postgres;
	const TS: Dialect = Dialect::TSql;

	fn statements(c: &[char]) -> Vec<Stmt> {
		super::statements(PG, c)
	}

	fn statements_in(c: &[char], from: usize, to: usize) -> Vec<Stmt> {
		batches_in(PG, c, from, to).into_iter().map(|b| b.span).collect()
	}

	fn leading_words(sql: &str, max: usize) -> Vec<String> {
		super::leading_words(PG, sql, max)
	}

	fn redact_passwords(sql: &str) -> String {
		super::redact_passwords(PG, sql)
	}

	fn text_of(chars: &[char], s: Stmt) -> String {
		chars[s.start..s.end].iter().collect()
	}

	#[test]
	fn a_selection_is_split_into_the_statements_it_holds() {
		let chars: Vec<char> = "select 1;\nselect 'a;b';\n-- c;\nselect 3".chars().collect();
		// From the middle of the first statement to the end of the second.
		let sel = statements_in(&chars, 7, 23);
		assert_eq!(sel.iter().map(|s| text_of(&chars, *s)).collect::<Vec<_>>(), ["1", "select 'a;b'"]);
		// The middle statement alone, with its `;` and spaces around it.
		let sel = statements_in(&chars, 9, 24);
		assert_eq!(sel.iter().map(|s| text_of(&chars, *s)).collect::<Vec<_>>(), ["select 'a;b'"]);
		// A selection can end inside a literal: it is read as selected.
		let sel = statements_in(&chars, 10, 20);
		assert_eq!(sel.iter().map(|s| text_of(&chars, *s)).collect::<Vec<_>>(), ["select 'a;"]);
		assert_eq!(statements_in(&chars, 5, 5), []);
		assert_eq!(statements_in(&chars, 0, 99).len(), 3, "a range past the end is clamped");
		assert_eq!(statements_in(&chars, 30, 12), [], "an empty or backwards range holds nothing");
	}

	fn chars(s: &str) -> Vec<char> {
		s.chars().collect()
	}

	fn texts(sql: &str) -> Vec<String> {
		let c = chars(sql);
		statements(&c).iter().map(|s| c[s.start..s.end].iter().collect()).collect()
	}

	#[test]
	fn plain_statements_split_at_semicolons() {
		assert_eq!(texts("select 1; select 2;\nselect 3"), ["select 1", "select 2", "select 3"]);
		assert!(texts("   \n ").is_empty());
		assert!(texts(";;;").is_empty());
	}

	#[test]
	fn single_quoted_strings_hide_semicolons_and_doubled_quotes_do_not_end_them() {
		assert_eq!(texts("select 'a;b'; select 2"), ["select 'a;b'", "select 2"]);
		assert_eq!(texts("select 'it''s; fine'; select 2"), ["select 'it''s; fine'", "select 2"]);
		// A backslash is an ordinary character in a standard string.
		assert_eq!(texts(r"select 'a\'; select 2"), [r"select 'a\'", "select 2"]);
	}

	#[test]
	fn e_strings_honour_backslash_escapes() {
		assert_eq!(texts(r"select E'a\';b'; select 2"), [r"select E'a\';b'", "select 2"]);
		assert_eq!(texts(r"select e'x\\'; select 2"), [r"select e'x\\'", "select 2"]);
		// `name'..'` is a word followed by a string, not an E-string.
		assert_eq!(texts(r"select ee'a\'; select 2"), [r"select ee'a\'", "select 2"]);
	}

	#[test]
	fn double_quoted_identifiers_hide_semicolons() {
		assert_eq!(texts(r#"select "a;b" from t; select 2"#), [r#"select "a;b" from t"#, "select 2"]);
		assert_eq!(texts(r#"select "a""b;" ; select 2"#), [r#"select "a""b;""#, "select 2"]);
	}

	#[test]
	fn dollar_quoted_bodies_hide_semicolons_and_match_their_tag() {
		let f = "create function f() returns int as $$ begin select 1; return 2; end $$ language plpgsql; select 9";
		assert_eq!(texts(f).len(), 2);
		assert_eq!(texts(f)[1], "select 9");
		let tagged = "do $body$ begin perform $$x;$$; end $body$; select 2";
		assert_eq!(texts(tagged), ["do $body$ begin perform $$x;$$; end $body$", "select 2"]);
		// A different tag inside does not close the quote.
		assert_eq!(texts("select $a$ $b$ ; $b$ $a$; select 2"), ["select $a$ $b$ ; $b$ $a$", "select 2"]);
	}

	#[test]
	fn parameters_and_dollar_in_words_are_not_dollar_quotes() {
		assert_eq!(texts("select $1; select $2"), ["select $1", "select $2"]);
		assert_eq!(texts("select a$b; select c$$d; select 3"), ["select a$b", "select c$$d", "select 3"]);
	}

	#[test]
	fn line_comments_hide_semicolons_to_the_end_of_the_line() {
		assert_eq!(texts("select 1 -- a; b\n; select 2"), ["select 1", "select 2"]);
		assert_eq!(texts("-- only a comment; really\nselect 1"), ["select 1"]);
		assert!(texts("-- just; a comment").is_empty());
	}

	#[test]
	fn block_comments_nest() {
		assert_eq!(texts("select /* ; /* ; */ ; */ 1; select 2"), ["select /* ; /* ; */ ; */ 1", "select 2"]);
		assert!(texts("/* a; b */").is_empty());
		// Unterminated: swallows the rest.
		assert_eq!(texts("select 1; /* open; select 2"), ["select 1"]);
	}

	#[test]
	fn unterminated_literals_run_to_the_end() {
		assert_eq!(texts("select 'open; select 2"), ["select 'open; select 2"]);
		assert_eq!(texts("select $$ open; select 2"), ["select $$ open; select 2"]);
	}

	#[test]
	fn the_statement_text_excludes_the_semicolon_and_surrounding_trivia() {
		let c = chars("  /* x */ select 1 ;  -- done\n");
		let s = statements(&c);
		assert_eq!(s.len(), 1);
		assert_eq!(c[s[0].start..s[0].end].iter().collect::<String>(), "select 1");
		assert_eq!(c[s[0].reach - 1], ';');
	}

	#[test]
	fn unicode_offsets_count_characters() {
		let c = chars("select 'é;😀'; select 2");
		let s = statements(&c);
		assert_eq!(s.len(), 2);
		assert_eq!(c[s[1].start..s[1].end].iter().collect::<String>(), "select 2");
	}

	#[test]
	fn the_caret_picks_the_statement_it_is_in() {
		let sql = "select 1;\n\nselect 'a;b',\n  2;\n\n-- note\nselect 3";
		let c = chars(sql);
		let s = statements(&c);
		let at = |caret: usize| {
			c[at_caret(&s, caret).unwrap().start..at_caret(&s, caret).unwrap().end].iter().collect::<String>()
		};
		assert_eq!(at(0), "select 1");
		assert_eq!(at(9), "select 1", "right after the semicolon");
		assert_eq!(at(10), "select 1", "a blank line runs the statement above");
		assert_eq!(at(11), "select 'a;b',\n  2", "the start of the next statement");
		assert_eq!(at(20), "select 'a;b',\n  2", "inside the string");
		assert_eq!(at(30), "select 'a;b',\n  2", "on its second line");
		let note = sql.find("-- note").unwrap();
		assert_eq!(at(note + 3), "select 'a;b',\n  2", "a comment between statements runs the one above");
		assert_eq!(at(sql.chars().count()), "select 3", "the end of the text");
	}

	#[test]
	fn before_the_first_statement_the_first_runs() {
		let c = chars("\n\n  select 1; select 2");
		let s = statements(&c);
		assert_eq!(at_caret(&s, 0).unwrap(), s[0]);
		assert!(at_caret(&[], 0).is_none());
	}

	#[test]
	fn leading_words_skip_comments_and_parentheses() {
		assert_eq!(leading_words("  -- c\n /* d */ (select 1)", 2), ["SELECT"]);
		assert_eq!(leading_words("create unique index i on t(a)", 3), ["CREATE", "UNIQUE", "INDEX"]);
		assert!(leading_words("'x'", 2).is_empty());
	}

	#[test]
	fn passwords_are_redacted_from_history_text() {
		assert_eq!(
			redact_passwords("ALTER ROLE bob WITH PASSWORD 's3cret' VALID UNTIL 'x'"),
			"ALTER ROLE bob WITH PASSWORD '***' VALID UNTIL 'x'"
		);
		assert_eq!(
			redact_passwords("create user a encrypted password $$p;w$$"),
			"create user a encrypted password '***'"
		);
		assert_eq!(redact_passwords("select 'password' , 'x'"), "select 'password' , 'x'");
		assert_eq!(redact_passwords("select password from t -- 'q'"), "select password from t -- 'q'");
	}

	fn ts_texts(sql: &str) -> Vec<String> {
		let c = chars(sql);
		super::statements(TS, &c).iter().map(|s| c[s.start..s.end].iter().collect()).collect()
	}

	fn batch_texts(sql: &str) -> Vec<(String, u32)> {
		let c = chars(sql);
		batches(TS, &c).iter().map(|b| (c[b.span.start..b.span.end].iter().collect(), b.repeat)).collect()
	}

	#[test]
	fn tsql_brackets_unicode_strings_and_nested_comments_hide_separators() {
		assert_eq!(ts_texts("select [a;b] from [x]]y;z]; select 2"), ["select [a;b] from [x]]y;z]", "select 2"]);
		assert_eq!(ts_texts("select N'it''s; fine'; select 2"), ["select N'it''s; fine'", "select 2"]);
		assert_eq!(ts_texts("select \"a;b\"; select 2"), ["select \"a;b\"", "select 2"]);
		assert_eq!(ts_texts("select /* ; /* ; */ ; */ 1; select 2"), ["select /* ; /* ; */ ; */ 1", "select 2"]);
		assert_eq!(ts_texts("select 1 -- a; b\n; select 2"), ["select 1", "select 2"]);
		// A backslash is nothing special, and `$` is not a dollar quote.
		assert_eq!(ts_texts("select 'a\\'; select $x; select 3"), ["select 'a\\'", "select $x", "select 3"]);
		let toks = lex(TS, &chars("select @v, #t, @@rowcount"));
		assert_eq!(toks.iter().filter(|t| t.kind == Kind::Word).count(), 4, "variables and temp names are words");
	}

	#[test]
	fn go_ends_a_batch_only_on_a_line_of_its_own_and_may_repeat() {
		assert_eq!(
			batch_texts("select 1\nGO\nselect 2\ngo 3\n"),
			[("select 1".to_owned(), 1), ("select 2".to_owned(), 3)]
		);
		// `;` does not end a batch, so a variable lives to the batch's end.
		assert_eq!(batch_texts("declare @x int; select @x"), [("declare @x int; select @x".to_owned(), 1)]);
		assert_eq!(ts_texts("declare @x int; select @x\nGO\nselect 2"), ["declare @x int", "select @x", "select 2"]);
		// Not separators: GO in a string, a comment, a bracketed name, after code, or before more on its line.
		assert_eq!(batch_texts("select 'a\nGO\nb'").len(), 1);
		assert_eq!(batch_texts("/*\nGO\n*/ select 1").len(), 1);
		assert_eq!(batch_texts("select 1 GO\nselect 2").len(), 1);
		assert_eq!(batch_texts("GO select 1").len(), 1);
		assert_eq!(batch_texts("select [GO]\nfrom t").len(), 1);
		assert_eq!(batch_texts("select 1\nGO -- done\nselect 2").len(), 2);
		assert!(batch_texts("GO\nGO\n").is_empty());
		// PostgreSQL has no batches: each statement is its own.
		assert_eq!(batches(PG, &chars("select 1; select 2")).len(), 2);
	}

	#[test]
	fn a_selection_in_tsql_is_one_batch_per_go() {
		let c = chars("select 1;\nselect 2\nGO\nselect 3");
		let b = batches_in(TS, &c, 0, c.len());
		assert_eq!(b.len(), 2);
		let b = batches_in(TS, &c, 0, 18);
		assert_eq!(b.len(), 1);
		assert_eq!(c[b[0].span.start..b[0].span.end].iter().collect::<String>(), "select 1;\nselect 2");
	}

	#[test]
	fn tsql_passwords_are_redacted_with_their_equals_sign() {
		assert_eq!(
			super::redact_passwords(TS, "CREATE LOGIN bob WITH PASSWORD = N'hunter2', CHECK_POLICY = OFF"),
			"CREATE LOGIN bob WITH PASSWORD = '***', CHECK_POLICY = OFF"
		);
	}

	const LITE: Dialect = Dialect::Sqlite;

	#[test]
	fn sqlite_names_strings_and_comments_hide_separators() {
		let sql = "select \"a;b\", `c;d`, [e;f], 'g;h', x'0a;' from t; -- ; here\n/* a ; /* not nested */ select 2";
		let chars: Vec<char> = sql.chars().collect();
		let stmts = super::statements(LITE, &chars);
		assert_eq!(stmts.len(), 2, "{stmts:?}");
		assert_eq!(text_of(&chars, stmts[1]), "select 2");
		// `]` ends a bracketed name even after `]`, and a block comment ends at the first `*/`.
		let sql = "select [a]]; select 1 /* x /* y */ ; select 2";
		let chars: Vec<char> = sql.chars().collect();
		let stmts = super::statements(LITE, &chars);
		assert_eq!(stmts.len(), 3, "{stmts:?}");
	}

	#[test]
	fn sqlite_parameters_are_one_token_and_a_leading_word_is_found() {
		let chars: Vec<char> = "select ?, ?12, :name, @v, $w from t".chars().collect();
		let params = lex(LITE, &chars).iter().filter(|t| t.kind == Kind::Param).count();
		assert_eq!(params, 5);
		assert_eq!(
			super::leading_words(LITE, "  /* c */ create unique index i on t(a)", 3),
			["CREATE", "UNIQUE", "INDEX"]
		);
	}
}
