//! Result tabs: one per statement of a run, in order. A new run replaces the previous run's tabs except the ones
//! the person pinned. The strip is generic over what a tab holds, so the rules are testable without a UI.

use crate::dialect::Dialect;
use crate::sqlsplit::{Kind, Token, lex};

/// What the strip shows of a tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
	/// Never reused: events and exports name tabs by it.
	pub id: u64,
	/// The statement's number in its run, from 1.
	pub n: usize,
	/// `1 · Users`.
	pub label: String,
	/// The statement.
	pub sql: String,
	/// Survives the next run.
	pub pinned: bool,
	/// The statement failed: the tab holds its error.
	pub failed: bool,
	/// The tab holds the server's messages (`PRINT`, row counts), not a result.
	pub messages: bool,
}

/// A tab and what it holds.
#[derive(Debug)]
pub struct Tab<D> {
	/// What the strip shows.
	pub meta: Meta,
	/// What the tab holds while it is not the live one.
	pub data: D,
}

/// The tabs and which one is active.
#[derive(Debug)]
pub struct Tabs<D> {
	/// In strip order.
	pub items: Vec<Tab<D>>,
	/// Index of the active tab; meaningless when there are none.
	pub active: usize,
	next_id: u64,
}

impl<D> Default for Tabs<D> {
	fn default() -> Self {
		Self { items: Vec::new(), active: 0, next_id: 1 }
	}
}

impl<D> Tabs<D> {
	/// A new run starts: tabs that are not pinned go. The active tab stays active if it survives, else the first.
	/// Returns the tabs that went.
	pub fn begin_run(&mut self) -> Vec<Tab<D>> {
		let active_id = self.items.get(self.active).map(|t| t.meta.id);
		let (keep, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.items).into_iter().partition(|t| t.meta.pinned);
		self.items = keep;
		self.active = active_id.and_then(|id| self.index_of(id)).unwrap_or(0);
		gone
	}

	/// Adds a tab at the end for statement `n` and returns its index.
	pub fn push(&mut self, dialect: Dialect, n: usize, sql: &str, data: D) -> usize {
		self.push_meta(label(dialect, n, sql), n, sql, data)
	}

	/// Adds a tab at the end with a label of the caller's: a table opened from the schema is named for the table.
	pub fn push_labeled(&mut self, label: &str, sql: &str, data: D) -> usize {
		self.push_meta(label.to_owned(), 0, sql, data)
	}

	fn push_meta(&mut self, label: String, n: usize, sql: &str, data: D) -> usize {
		let id = self.next_id;
		self.next_id += 1;
		let meta = Meta { id, n, label, sql: sql.to_owned(), pinned: false, failed: false, messages: false };
		self.items.push(Tab { meta, data });
		self.items.len() - 1
	}

	/// Puts a new tab at `at`; the tab that was active stays the active one.
	fn insert_at(&mut self, at: usize, meta: Meta, data: D) -> usize {
		let at = at.min(self.items.len());
		self.items.insert(at, Tab { meta, data });
		if self.items.len() > 1 && self.active >= at {
			self.active += 1;
		}
		at
	}

	/// Adds a tab for a batch's next result set right after the tab at `after` (the one that read the set before it),
	/// labelled `1.2 · …` after statement `n`'s own label, and returns its index.
	pub fn insert_set_after(
		&mut self,
		after: usize,
		dialect: Dialect,
		n: usize,
		set: usize,
		sql: &str,
		data: D,
	) -> usize {
		let label = label(dialect, n, sql).replacen(&n.to_string(), &format!("{n}.{set}"), 1);
		let id = self.next_id;
		self.next_id += 1;
		let meta = Meta { id, n, label, sql: sql.to_owned(), pinned: false, failed: false, messages: false };
		self.insert_at(after + 1, meta, data)
	}

	/// Numbers tab `i` as set `set` of statement `n`: `1 · Proc` becomes `1.1 · Proc`.
	pub fn number_set(&mut self, i: usize, n: usize, set: usize) {
		let Some(t) = self.items.get_mut(i) else { return };
		let lead = n.to_string();
		if let Some(rest) = t.meta.label.strip_prefix(&lead) {
			t.meta.label = format!("{n}.{set}{rest}");
		}
	}

	/// Adds the tab of the server's messages for statement `n` right after the tab at `after`.
	pub fn insert_messages_after(&mut self, after: usize, n: usize, sql: &str, data: D) -> usize {
		let id = self.next_id;
		self.next_id += 1;
		let label = if n > 1 { format!("{n} · Messages") } else { "Messages".to_owned() };
		let meta = Meta { id, n, label, sql: sql.to_owned(), pinned: false, failed: false, messages: true };
		self.insert_at(after + 1, meta, data)
	}

	/// The index of the tab with this id.
	pub fn index_of(&self, id: u64) -> Option<usize> {
		self.items.iter().position(|t| t.meta.id == id)
	}

	/// Pins or unpins tab `i`.
	pub fn toggle_pin(&mut self, i: usize) {
		if let Some(t) = self.items.get_mut(i) {
			t.meta.pinned = !t.meta.pinned;
		}
	}

	/// Closes tab `i` and returns it. The active tab stays the same tab, or the neighbour when it was closed.
	pub fn close(&mut self, i: usize) -> Option<Tab<D>> {
		if i >= self.items.len() {
			return None;
		}
		let t = self.items.remove(i);
		if i < self.active || (i == self.active && self.active == self.items.len()) {
			self.active = self.active.saturating_sub(1);
		}
		Some(t)
	}

	/// The tab `by` places from the active one, wrapping.
	pub fn neighbour(&self, by: isize) -> Option<usize> {
		let n = isize::try_from(self.items.len()).ok()?;
		if n == 0 {
			return None;
		}
		let at = isize::try_from(self.active).ok()?;
		usize::try_from((at + by).rem_euclid(n)).ok()
	}
}

/// The words and names of `sql` that a tab label is made of: `(verb, table)`.
fn verb_and_table(dialect: Dialect, sql: &str) -> (String, Option<String>) {
	let chars: Vec<char> = sql.chars().collect();
	let tokens: Vec<Token> = lex(dialect, &chars).into_iter().filter(Token::significant).collect();
	let text = |t: &Token| chars[t.start..t.end].iter().collect::<String>();
	let word = |t: &Token| (t.kind == Kind::Word).then(|| text(t).to_uppercase());
	let verb = tokens.iter().find_map(word).unwrap_or_default();
	// The name after the first of these keywords, skipping `ONLY`, `IF [NOT] EXISTS` and `(`-less noise.
	let after: &[&str] = match verb.as_str() {
		"SELECT" | "WITH" | "TABLE" | "VALUES" | "DELETE" => &["FROM"],
		"INSERT" => &["INTO"],
		"UPDATE" => &["UPDATE"],
		"TRUNCATE" => &["TRUNCATE"],
		"EXEC" => &["EXEC"],
		"EXECUTE" => &["EXECUTE"],
		"CREATE" | "ALTER" | "DROP" => &["TABLE", "VIEW", "INDEX", "SEQUENCE", "TYPE", "SCHEMA"],
		_ => &[],
	};
	let kw = if verb == "TABLE" {
		0
	} else {
		tokens.iter().position(|t| word(t).is_some_and(|w| after.contains(&w.as_str()))).unwrap_or(usize::MAX)
	};
	let mut i = if verb == "TABLE" {
		1
	} else if kw == usize::MAX {
		return (verb, None);
	} else {
		kw + 1
	};
	while tokens.get(i).and_then(word).is_some_and(|w| matches!(w.as_str(), "ONLY" | "IF" | "NOT" | "EXISTS" | "TABLE"))
	{
		i += 1;
	}
	// `schema.name`: the last part.
	let mut name = None;
	while let Some(t) = tokens.get(i) {
		match t.kind {
			Kind::Word => name = Some(text(t)),
			Kind::QuotedIdent => {
				let raw = text(t);
				name = Some(if raw.starts_with('[') {
					raw.trim_start_matches('[').trim_end_matches(']').replace("]]", "]")
				} else {
					raw.trim_matches('"').replace("\"\"", "\"")
				});
			}
			_ => break,
		}
		if tokens.get(i + 1).is_some_and(|d| d.kind == Kind::Punct && chars[d.start] == '.') {
			i += 2;
		} else {
			break;
		}
	}
	(verb, name)
}

/// `1 · Users` for a `SELECT`; `2 · INSERT Bricks` for other statements; the verb alone when there is no table.
pub fn label(dialect: Dialect, n: usize, sql: &str) -> String {
	let (verb, table) = verb_and_table(dialect, sql);
	let short =
		|s: String| if s.chars().count() > 18 { format!("{}…", s.chars().take(17).collect::<String>()) } else { s };
	match (verb.as_str(), table) {
		("SELECT" | "WITH" | "TABLE" | "VALUES", Some(t)) => format!("{n} · {}", short(t)),
		(_, Some(t)) => format!("{n} · {verb} {}", short(t)),
		("", None) => format!("{n}"),
		(_, None) => format!("{n} · {verb}"),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn label(n: usize, sql: &str) -> String {
		super::label(Dialect::Postgres, n, sql)
	}

	#[test]
	fn labels_name_the_table_or_the_verb() {
		assert_eq!(label(1, "select * from \"Users\""), "1 · Users");
		assert_eq!(label(2, "SELECT a, b FROM public.\"Bricks\" b WHERE x"), "2 · Bricks");
		assert_eq!(label(3, "select 1"), "3 · SELECT");
		assert_eq!(label(4, "insert into \"Users\" (\"Name\") values ('x')"), "4 · INSERT Users");
		assert_eq!(label(5, "update only sales.orders set a = 1"), "5 · UPDATE orders");
		assert_eq!(label(6, "delete from \"Bricks\" where true"), "6 · DELETE Bricks");
		assert_eq!(label(7, "create table if not exists \"Sets\" (a int)"), "7 · CREATE Sets");
		assert_eq!(label(8, "drop table \"Sets\""), "8 · DROP Sets");
		assert_eq!(label(9, "set search_path to x"), "9 · SET");
		assert_eq!(label(10, "-- note\n  select * from  users"), "10 · users");
		assert_eq!(label(11, "with x as (select 1) select * from x"), "11 · x");
		assert_eq!(label(12, "table \"Sets\""), "12 · Sets");
		assert_eq!(label(13, "select * from (select 1) s"), "13 · SELECT");
		assert_eq!(label(14, "select * from \"A very long table name indeed\""), "14 · A very long table…");
		assert_eq!(label(15, ""), "15");
		assert_eq!(label(16, "select * from \"we\"\"ird\""), "16 · we\"ird");
	}

	fn tabs(pins: &[bool]) -> Tabs<u32> {
		let mut t = Tabs::default();
		for (i, p) in pins.iter().enumerate() {
			let ix = t.push(Dialect::Postgres, i + 1, "select * from t", i as u32);
			t.items[ix].meta.pinned = *p;
		}
		t
	}

	fn ids(t: &Tabs<u32>) -> Vec<u64> {
		t.items.iter().map(|t| t.meta.id).collect()
	}

	#[test]
	fn a_peek_adds_a_tab_named_for_the_table_and_a_run_still_replaces_it() {
		let mut t = tabs(&[false, true]);
		let i = t.push_labeled("Sets", "SELECT * FROM \"Sets\" LIMIT 500;", 9);
		assert_eq!((t.items.len(), t.items[i].meta.label.as_str()), (3, "Sets"));
		assert_eq!(ids(&t), [1, 2, 3], "nothing was removed to make room");
		t.begin_run();
		assert_eq!(ids(&t), [2], "the next run drops the peek like any unpinned tab");
	}

	#[test]
	fn a_new_run_replaces_everything_but_pinned_tabs() {
		let mut t = tabs(&[false, true, false, true]);
		let gone: Vec<u64> = t.begin_run().iter().map(|t| t.meta.id).collect();
		assert_eq!(gone, [1, 3]);
		assert_eq!(ids(&t), [2, 4]);
		assert_eq!(t.items.iter().map(|t| t.data).collect::<Vec<_>>(), [1, 3], "a surviving tab keeps what it held");
		// The next run's tabs come after the pinned ones, with fresh ids.
		let ix = t.push(Dialect::Postgres, 1, "select 1", 9);
		assert_eq!((ix, t.items[ix].meta.id), (2, 5));
	}

	#[test]
	fn the_active_tab_follows_its_tab_through_a_run() {
		let mut t = tabs(&[false, true, false]);
		t.active = 1;
		t.begin_run();
		assert_eq!((t.active, t.items[t.active].meta.id), (0, 2), "the pinned active tab is still active");
		let mut t = tabs(&[false, true, false]);
		t.active = 2;
		t.begin_run();
		assert_eq!(t.active, 0, "an active tab that went falls back to the first");
		let mut t = tabs(&[false, false]);
		t.begin_run();
		assert!(t.items.is_empty());
	}

	#[test]
	fn pinning_toggles_and_a_pinned_tab_survives_repeated_runs() {
		let mut t = tabs(&[false, false]);
		t.toggle_pin(1);
		assert!(t.items[1].meta.pinned);
		t.begin_run();
		t.push(Dialect::Postgres, 1, "select 2", 7);
		t.begin_run();
		assert_eq!(ids(&t), [2]);
		t.toggle_pin(0);
		t.begin_run();
		assert!(t.items.is_empty(), "unpinned, it goes with the next run");
		t.toggle_pin(5);
	}

	#[test]
	fn closing_keeps_the_active_tab_or_picks_its_neighbour() {
		let mut t = tabs(&[false, false, false, false]);
		t.active = 2;
		t.close(0);
		assert_eq!((t.active, t.items[t.active].meta.id), (1, 3), "closing before it keeps the same tab active");
		t.close(2);
		assert_eq!((t.active, t.items[t.active].meta.id), (1, 3), "closing after it changes nothing");
		let mut t = tabs(&[false, false, false, false]);
		t.active = 1;
		t.close(1);
		assert_eq!((t.active, t.items[t.active].meta.id), (1, 3), "the active one closed: its right neighbour");
		t.active = 2;
		t.close(2);
		assert_eq!((t.active, t.items[t.active].meta.id), (1, 3), "the last one closed: its left neighbour");
		t.close(1);
		t.close(0);
		assert!(t.items.is_empty());
		assert!(t.close(0).is_none());
	}

	#[test]
	fn neighbours_wrap_around() {
		let mut t = tabs(&[false, false, false]);
		assert_eq!(t.neighbour(1), Some(1));
		assert_eq!(t.neighbour(-1), Some(2));
		t.active = 2;
		assert_eq!(t.neighbour(1), Some(0));
		assert_eq!(Tabs::<u32>::default().neighbour(1), None);
	}

	#[test]
	fn ids_are_never_reused() {
		let mut t = tabs(&[false, false]);
		t.close(1);
		let ix = t.push(Dialect::Postgres, 2, "select 1", 0);
		assert_eq!(t.items[ix].meta.id, 3);
	}
}
