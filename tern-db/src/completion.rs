//! Schema-aware completion for the SQL editor.
//!
//! [`suggest`] returns candidates for the word before the caret; accepting one *replaces* that word with the
//! correctly written identifier (quoted only when it has to be: upper case, special characters, reserved
//! words, a leading digit; qualified with its schema only when the schema is not on the search path). So
//! `sets`, `Sets` and `"se` all offer `"Sets"`. A candidate that merely continues what was typed can also be
//! shown as a ghost ([`ghost`]).
//!
//! No parser: the lexer from [`crate::sqlsplit`] gives tokens and a handful of rules say what the caret is
//! after. Tables: after `FROM`, `JOIN`, `UPDATE`, `INTO`, `TABLE` and after a comma in a `FROM` list. Columns:
//! after `alias.` or `table.`, and, when the statement names exactly one table, anywhere an expression can
//! start. Tables of a schema: after `schema.`.

use std::collections::HashSet;

use crate::catalog::{Catalog, RelKind};
use crate::dialect::Dialect;
use crate::sqlsplit::{Kind, Token, lex, statements};

/// How many candidates are offered at most.
pub const MAX_CANDIDATES: usize = 8;

/// Words after which a table name is expected.
const TABLE_WORDS: [&str; 5] = ["FROM", "JOIN", "UPDATE", "INTO", "TABLE"];

/// Words that end a `FROM` list, so a comma after them is not a table list.
const CLAUSE_WORDS: [&str; 16] = [
	"SELECT",
	"WHERE",
	"ON",
	"GROUP",
	"ORDER",
	"HAVING",
	"SET",
	"VALUES",
	"RETURNING",
	"LIMIT",
	"OFFSET",
	"UNION",
	"USING",
	"WINDOW",
	"FETCH",
	"FOR",
];

/// Words that cannot be a table alias.
const NOT_ALIASES: [&str; 31] = [
	"WHERE",
	"ON",
	"USING",
	"JOIN",
	"LEFT",
	"RIGHT",
	"INNER",
	"OUTER",
	"FULL",
	"CROSS",
	"NATURAL",
	"GROUP",
	"ORDER",
	"LIMIT",
	"OFFSET",
	"HAVING",
	"UNION",
	"INTERSECT",
	"EXCEPT",
	"WINDOW",
	"RETURNING",
	"SET",
	"VALUES",
	"SELECT",
	"FROM",
	"FOR",
	"FETCH",
	"LATERAL",
	"TABLESAMPLE",
	"ONLY",
	"AS",
];

/// Words after which an expression (so a column name) can start.
const EXPRESSION_WORDS: [&str; 20] = [
	"SELECT",
	"WHERE",
	"AND",
	"OR",
	"ON",
	"BY",
	"SET",
	"HAVING",
	"NOT",
	"DISTINCT",
	"WHEN",
	"THEN",
	"ELSE",
	"CASE",
	"IN",
	"LIKE",
	"ILIKE",
	"IS",
	"BETWEEN",
	"RETURNING",
];

/// What a candidate is, for its icon and detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cand {
	/// A relation.
	Relation(RelKind),
	/// A column.
	Column,
}

/// One suggestion: replace characters `from..to` of the text with `insert`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
	/// First character replaced (the start of the word being typed, its opening quote included).
	pub from: usize,
	/// One past the last: the caret.
	pub to: usize,
	/// The identifier as it should be written.
	pub insert: String,
	/// What to show beside it: a column's type, a relation's kind.
	pub detail: String,
	/// What it is.
	pub kind: Cand,
}

/// A table named in the statement: the alias (or name) it is known by and what it is.
struct Binding {
	name: String,
	schema: Option<String>,
	table: String,
}

struct Ctx<'a> {
	dialect: Dialect,
	chars: &'a [char],
	/// The statement's significant tokens.
	sig: Vec<Token>,
}

impl Ctx<'_> {
	fn text(&self, t: &Token) -> String {
		self.chars[t.start..t.end].iter().collect()
	}

	fn word_is(&self, t: &Token, any: &[&str]) -> bool {
		t.kind == Kind::Word && any.iter().any(|w| self.text(t).eq_ignore_ascii_case(w))
	}

	fn punct_is(&self, t: &Token, c: char) -> bool {
		t.kind == Kind::Punct && self.chars[t.start] == c
	}

	/// An identifier token as the server reads it: PostgreSQL folds bare words to lower case and keeps quoted ones
	/// as written; the names of SQL Server and SQLite are case-insensitive, so every name is lower-cased and compared that
	/// way.
	fn ident(&self, t: &Token) -> Option<String> {
		let fold = |s: String| if self.dialect == Dialect::Postgres { s } else { s.to_lowercase() };
		match t.kind {
			Kind::Word => Some(self.text(t).to_lowercase()),
			Kind::QuotedIdent if t.closed => {
				let inner: String = self.chars[t.start + 1..t.end - 1].iter().collect();
				Some(fold(if self.chars[t.start] == '[' {
					inner.replace("]]", "]")
				} else {
					inner.replace("\"\"", "\"")
				}))
			}
			_ => None,
		}
	}

	/// `ident` or `ident.ident` starting at `i`: `(schema, name, next index)`.
	fn table_ref(&self, i: usize) -> Option<(Option<String>, String, usize)> {
		let first = self.ident(self.sig.get(i)?)?;
		if self.sig.get(i + 1).is_some_and(|t| self.punct_is(t, '.'))
			&& let Some(second) = self.sig.get(i + 2).and_then(|t| self.ident(t))
		{
			return Some((Some(first), second, i + 3));
		}
		Some((None, first, i + 1))
	}

	/// Every table the statement names, with its alias.
	fn bindings(&self) -> Vec<Binding> {
		let mut out = Vec::new();
		let mut i = 0;
		while i < self.sig.len() {
			if !self.word_is(&self.sig[i], &["FROM", "JOIN", "UPDATE", "INTO"]) {
				i += 1;
				continue;
			}
			let in_from = self.word_is(&self.sig[i], &["FROM"]);
			i += 1;
			loop {
				if self.sig.get(i).is_some_and(|t| self.word_is(t, &["ONLY"])) {
					i += 1;
				}
				let Some((schema, table, mut next)) = self.table_ref(i) else { break };
				if self.sig.get(next).is_some_and(|t| self.word_is(t, &["AS"])) {
					next += 1;
				}
				let alias = self.sig.get(next).filter(|t| !self.word_is(t, &NOT_ALIASES)).and_then(|t| self.ident(t));
				if alias.is_some() {
					next += 1;
				}
				if let Some(a) = alias {
					out.push(Binding { name: a, schema: schema.clone(), table: table.clone() });
				}
				out.push(Binding { name: table.clone(), schema, table });
				i = next;
				if in_from && self.sig.get(i).is_some_and(|t| self.punct_is(t, ',')) {
					i += 1;
				} else {
					break;
				}
			}
		}
		out
	}

	/// Whether the token at `i` (a comma) sits in a `FROM` list at its own nesting level.
	fn comma_in_from_list(&self, i: usize) -> bool {
		let mut depth = 0i32;
		for t in self.sig[..i].iter().rev() {
			if self.punct_is(t, ')') {
				depth += 1;
			} else if self.punct_is(t, '(') {
				depth -= 1;
				if depth < 0 {
					return false;
				}
			} else if depth == 0 && self.word_is(t, &CLAUSE_WORDS) {
				return false;
			} else if depth == 0 && self.word_is(t, &["FROM"]) {
				return true;
			}
		}
		false
	}

	/// Whether an expression (a column name) can start after the token at `i`.
	fn expression_can_start_after(&self, i: usize) -> bool {
		let t = &self.sig[i];
		if self.punct_is(t, ',') {
			return !self.comma_in_from_list(i);
		}
		if t.kind == Kind::Punct {
			return !self.punct_is(t, ')') && !self.punct_is(t, ';');
		}
		self.word_is(t, &EXPRESSION_WORDS)
	}
}

/// Candidates for the word before `caret` (a character offset), best first, at most [`MAX_CANDIDATES`].
pub fn suggest(sql: &str, caret: usize, catalog: &Catalog) -> Vec<Candidate> {
	let chars: Vec<char> = sql.chars().collect();
	// Only at the end of a word.
	if chars.get(caret).is_some_and(|c| c.is_alphanumeric() || *c == '_' || *c == '$' || *c == '"' || *c == '[') {
		return Vec::new();
	}
	let dialect = catalog.dialect;
	let all = lex(dialect, &chars);
	// Not inside a string, a comment or a dollar body (an unfinished "quoted identifier" is the word being typed).
	if all.iter().any(|t| {
		matches!(t.kind, Kind::Str | Kind::Dollar | Kind::LineComment | Kind::BlockComment)
			&& t.start < caret
			&& (caret < t.end || !t.closed || (t.kind == Kind::LineComment && caret == t.end))
	}) {
		return Vec::new();
	}
	let Some(stmt) = statements(dialect, &chars).into_iter().find(|s| s.start <= caret && caret <= s.reach) else {
		return Vec::new();
	};
	let sig: Vec<Token> =
		all.iter().copied().filter(|t| t.significant() && t.start >= stmt.start && t.end <= stmt.reach).collect();
	let ctx = Ctx { dialect, chars: &chars, sig };

	// The word being typed: a token that ends at the caret.
	let at = ctx
		.sig
		.iter()
		.position(|t| t.end == caret && (t.kind == Kind::Word || (t.kind == Kind::QuotedIdent && !t.closed)));
	let (word, from, before) = match at {
		Some(i) => (ctx.text(&ctx.sig[i]), ctx.sig[i].start, i),
		None => (String::new(), caret, ctx.sig.iter().take_while(|t| t.end <= caret).count()),
	};
	let Some(pi) = before.checked_sub(1) else { return Vec::new() };
	let ptok = ctx.sig[pi];
	// What was typed, without an opening quote and without case.
	let key = word.trim_start_matches(['"', '[']).to_lowercase();

	let found = if ctx.punct_is(&ptok, '.') {
		after_dot(&ctx, pi, &key, catalog)
	} else if word.is_empty() {
		Vec::new()
	} else if ctx.word_is(&ptok, &TABLE_WORDS) || (ctx.punct_is(&ptok, ',') && ctx.comma_in_from_list(pi)) {
		tables(&key, catalog)
	} else if key.chars().count() >= 2 && ctx.expression_can_start_after(pi) {
		lone_table_columns(&ctx, &key, catalog)
	} else {
		Vec::new()
	};
	found
		.into_iter()
		// Already written exactly as it should be: nothing to offer.
		.filter(|c| c.insert != word)
		.take(MAX_CANDIDATES)
		.map(|mut c| {
			c.from = from;
			c.to = caret;
			c
		})
		.collect()
}

fn candidate(insert: String, detail: &str, kind: Cand) -> Candidate {
	Candidate { from: 0, to: 0, insert, detail: detail.to_owned(), kind }
}

/// Relations whose name (or, off the search path, whose schema) starts with `key`.
fn tables(key: &str, catalog: &Catalog) -> Vec<Candidate> {
	let mut ranked: Vec<(u8, bool, bool, String, String, Candidate)> = Vec::new();
	for s in &catalog.schemas {
		let on_path = catalog.on_path(&s.name);
		for r in &s.relations {
			let name_hit = r.name.to_lowercase().starts_with(key);
			let schema_hit = !on_path && s.name.to_lowercase().starts_with(key);
			if !(name_hit || schema_hit) {
				continue;
			}
			let rank = if name_hit { 0 } else { 1 };
			let c = candidate(catalog.name_for_sql(&s.name, &r.name), r.kind.label(), Cand::Relation(r.kind));
			ranked.push((rank, s.system, !on_path, r.name.clone(), s.name.clone(), c));
		}
	}
	// Name hits before schema hits, user schemas before system ones, the search path first, then by name.
	ranked.sort_by(|a, b| (a.0, a.1, a.2, &a.3, &a.4).cmp(&(b.0, b.1, b.2, &b.3, &b.4)));
	ranked.into_iter().map(|t| t.5).collect()
}

/// Completion after `qualifier.`: the columns of a table, or the tables of a schema.
fn after_dot(ctx: &Ctx<'_>, dot: usize, key: &str, catalog: &Catalog) -> Vec<Candidate> {
	let Some(q) = dot.checked_sub(1).and_then(|i| ctx.sig.get(i)).and_then(|t| ctx.ident(t)) else {
		return Vec::new();
	};
	// `schema.table.` names the table outright.
	let two = dot
		.checked_sub(3)
		.filter(|&i| ctx.sig.get(i + 1).is_some_and(|t| ctx.punct_is(t, '.')))
		.and_then(|i| ctx.ident(&ctx.sig[i]));
	let relation = if let Some(schema) = two {
		catalog.find(Some(&schema), &q)
	} else if let Some(b) = ctx.bindings().into_iter().find(|b| b.name == q) {
		catalog.find(b.schema.as_deref(), &b.table)
	} else {
		None
	};
	if let Some((_, rel)) = relation {
		return columns_of(rel, key, catalog.dialect);
	}
	let Some(schema) = catalog.schemas.iter().find(|s| catalog.same(&s.name, &q)) else { return Vec::new() };
	if key.is_empty() {
		return Vec::new();
	}
	schema
		.relations
		.iter()
		.filter(|r| r.name.to_lowercase().starts_with(key))
		.map(|r| candidate(catalog.dialect.render_ident(&r.name), r.kind.label(), Cand::Relation(r.kind)))
		.collect()
}

fn columns_of(rel: &crate::catalog::Relation, key: &str, dialect: Dialect) -> Vec<Candidate> {
	rel.columns
		.iter()
		.filter(|c| c.name.to_lowercase().starts_with(key))
		.map(|c| {
			let detail = if c.pk { format!("{} · primary key", c.type_name) } else { c.type_name.clone() };
			candidate(dialect.render_ident(&c.name), &detail, Cand::Column)
		})
		.collect()
}

/// Columns of the one table the statement names, for a bare word where an expression can start.
fn lone_table_columns(ctx: &Ctx<'_>, key: &str, catalog: &Catalog) -> Vec<Candidate> {
	let mut seen = HashSet::new();
	let tables: Vec<(Option<String>, String)> =
		ctx.bindings().into_iter().map(|b| (b.schema, b.table)).filter(|t| seen.insert(t.clone())).collect();
	let [(schema, table)] = tables.as_slice() else { return Vec::new() };
	catalog.find(schema.as_deref(), table).map_or_else(Vec::new, |(_, rel)| columns_of(rel, key, catalog.dialect))
}

/// What to draw dimly after the caret when `c` just continues the typed word, case included.
pub fn ghost(c: &Candidate, typed: &str) -> Option<String> {
	let n = typed.chars().count();
	(c.insert.starts_with(typed) && c.insert.chars().count() > n).then(|| c.insert.chars().skip(n).collect())
}

/// The statement the sidebar runs for a table or view: names quoted and qualified only as needed.
pub fn open_statement(catalog: &Catalog, schema: &str, name: &str) -> String {
	// SQL Server: the table's whole address, so the statement means the same whatever database the session is in.
	let target = match (&catalog.database, catalog.dialect == crate::dialect::Dialect::TSql) {
		(Some(db), true) => format!("{}.{}", catalog.dialect.quote_ident(db), catalog.dialect.qualified(schema, name)),
		_ => catalog.name_for_sql(schema, name),
	};
	format!("{};", catalog.dialect.peek_statement(&target, 500))
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::catalog::fixture::catalog;

	/// Suggests at the `|` in `sql`: the inserts, in order.
	fn at(sql: &str) -> Vec<String> {
		cands(sql).into_iter().map(|c| c.insert).collect()
	}

	fn cands(sql: &str) -> Vec<Candidate> {
		let caret = sql.chars().position(|c| c == '|').expect("a | marks the caret");
		let text: String = sql.chars().filter(|c| *c != '|').collect();
		suggest(&text, caret, &catalog())
	}

	/// The text after accepting the first candidate.
	fn accepted(sql: &str) -> String {
		let caret = sql.chars().position(|c| c == '|').unwrap();
		let text: Vec<char> = sql.chars().filter(|c| *c != '|').collect();
		let c = &cands(sql)[0];
		let mut out: String = text[..c.from].iter().collect();
		out.push_str(&c.insert);
		out.extend(&text[caret..]);
		out
	}

	#[test]
	fn pascal_case_tables_match_without_regard_to_case_or_a_leading_quote() {
		for typed in [
			"select * from se|",
			"select * from SE|",
			"select * from \"se|",
			"select * from \"SE|",
			"select * from Sets|",
		] {
			assert_eq!(at(typed).first().map(String::as_str), Some("\"Sets\""), "{typed}");
		}
		assert_eq!(at("select * from sets|"), ["\"Sets\""]);
		assert_eq!(at("select * from s|")[..2], ["\"Sets\"", "sales.invoices"]);
	}

	#[test]
	fn accepting_replaces_the_typed_word_with_the_quoted_identifier() {
		assert_eq!(accepted("select * from se| where 1"), "select * from \"Sets\" where 1");
		assert_eq!(accepted("select * from \"se|"), "select * from \"Sets\"");
		assert_eq!(accepted("select * from Sets|"), "select * from \"Sets\"");
		assert_eq!(accepted("select * from us|"), "select * from users");
	}

	#[test]
	fn plain_lowercase_names_stay_unquoted_and_complete_names_offer_nothing() {
		assert_eq!(at("select * from o|"), ["orders"]);
		assert_eq!(at("select * from users|"), ["sales.users_v"]);
		assert_eq!(at("select * from USERS|"), ["users", "sales.users_v"], "the case is wrong, the name is right");
	}

	#[test]
	fn quoting_follows_the_identifier_rules() {
		let mut c = catalog();
		for name in ["Upper", "has space", "ord", "weird-name", "1st", "ünï"] {
			c.schemas[1].relations.push(crate::catalog::Relation {
				name: name.into(),
				kind: RelKind::Table,
				columns: vec![],
				indexes: vec![],
			});
		}
		let text = "select * from ";
		let got = |typed: &str| {
			let sql = format!("{text}{typed}");
			suggest(&sql, sql.chars().count(), &c).first().map(|c| c.insert.clone())
		};
		assert_eq!(got("upp").as_deref(), Some("\"Upper\""));
		assert_eq!(got("has").as_deref(), Some("\"has space\""));
		assert_eq!(got("weird").as_deref(), Some("\"weird-name\""));
		assert_eq!(got("ün").as_deref(), Some("\"ünï\""));
		// "ord" is not reserved; "order" is (see catalog tests).
		assert_eq!(got("or").as_deref(), Some("ord"));
	}

	#[test]
	fn tables_off_the_search_path_are_schema_qualified() {
		assert_eq!(at("select * from inv|"), ["sales.invoices"]);
		assert_eq!(at("select * from sa|"), ["sales.invoices", "sales.users_v"]);
		assert_eq!(at("select * from sales.inv|"), ["invoices"]);
		assert_eq!(at("select * from public.us|"), ["users"]);
		let mut c = catalog();
		c.schemas.push(crate::catalog::Schema {
			name: "Sales Ops".into(),
			system: false,
			relations: vec![crate::catalog::Relation {
				name: "Totals".into(),
				kind: RelKind::View,
				columns: vec![],
				indexes: vec![],
			}],
		});
		let sql = "select * from tot";
		assert_eq!(suggest(sql, sql.len(), &c)[0].insert, "\"Sales Ops\".\"Totals\"");
	}

	#[test]
	fn the_search_path_decides_what_is_bare() {
		let mut c = catalog();
		c.search_path = vec!["sales".into(), "public".into()];
		let sql = "select * from inv";
		assert_eq!(suggest(sql, sql.len(), &c)[0].insert, "invoices");
	}

	#[test]
	fn relations_say_what_they_are() {
		let v = cands("select * from users_|");
		assert_eq!(v[0].detail, "view");
		assert_eq!(v[0].kind, Cand::Relation(RelKind::View));
		assert_eq!(cands("select * from us|")[0].detail, "table");
	}

	#[test]
	fn tables_after_from_join_update_and_into() {
		assert_eq!(at("select * from users join ord| on true"), ["orders"]);
		assert_eq!(at("select * from users left outer join ord|"), ["orders"]);
		assert_eq!(at("update us|"), ["users", "sales.users_v"]);
		assert_eq!(at("insert into ord|"), ["orders"]);
		assert_eq!(at("delete from us|"), ["users", "sales.users_v"]);
	}

	#[test]
	fn a_comma_in_a_from_list_expects_another_table() {
		assert_eq!(at("select * from users, ord|"), ["orders"]);
		assert!(at("select a, ord| from users").is_empty(), "a comma in the select list does not");
		assert!(at("select * from (select a, us|").is_empty());
	}

	#[test]
	fn columns_after_an_alias_even_when_the_alias_is_declared_later() {
		assert_eq!(at("select u.na| from users u"), ["name"]);
		assert_eq!(at("select u.na| from users as u"), ["name"]);
		assert_eq!(at("select * from users u join orders o on o.us| = u.id"), ["user_id"]);
		assert_eq!(at("select * from users u, orders o where o.to|"), ["total"]);
		assert_eq!(at("select * from sales.invoices i where i.am|"), ["amount"]);
	}

	#[test]
	fn pascal_case_columns_quote_and_carry_their_type() {
		let c = cands("select s.set| from \"Sets\" s");
		assert_eq!(c[0].insert, "\"SetNum\"");
		assert_eq!(c[0].detail, "int4 · primary key");
		assert_eq!(c[0].kind, Cand::Column);
		assert_eq!(accepted("select s.SETN| from \"Sets\" s"), "select s.\"SetNum\" from \"Sets\" s");
		assert_eq!(at("select \"Sets\".na| from \"Sets\""), ["\"Name\""]);
		assert_eq!(cands("select s.na| from \"Sets\" s")[0].detail, "text");
	}

	#[test]
	fn a_lone_table_offers_its_columns_in_select_and_where() {
		assert_eq!(at("select setn| from \"Sets\""), ["\"SetNum\""]);
		assert_eq!(at("select * from \"Sets\" where setn|"), ["\"SetNum\""]);
		assert_eq!(at("select id, na| from users"), ["name"]);
		assert_eq!(at("select * from users where id = 1 and em|"), ["email"]);
		assert_eq!(at("select * from users order by na|"), ["name"]);
		assert_eq!(at("update users set em|"), ["email"]);
	}

	#[test]
	fn a_lone_table_needs_exactly_one_table_and_two_characters_and_an_expression() {
		assert!(at("select na| from users, orders").is_empty());
		assert!(at("select na| from users u join orders o on true").is_empty());
		assert!(at("select n| from users").is_empty(), "one character is too few");
		assert!(at("select * from users u|").is_empty(), "an alias is not a column");
		assert!(at("select * from users where (id)| ").is_empty());
		assert!(at("select na| from nope").is_empty());
	}

	#[test]
	fn the_same_table_twice_is_still_one_table() {
		assert_eq!(at("select na| from users a join users b on true"), ["name"]);
	}

	#[test]
	fn an_empty_prefix_after_a_dot_offers_the_columns_in_order() {
		assert_eq!(at("select u.| from users u"), ["id", "name", "email"]);
		assert_eq!(at("select o.| from users u, orders o")[0], "id");
		assert!(at("select * from |").is_empty(), "no word, no guess");
	}

	#[test]
	fn nothing_where_a_name_is_not_expected() {
		assert!(at("select * from users u where x.na|").is_empty(), "unknown qualifier");
		assert!(at("select * from nope|").is_empty());
		assert!(at("select us|").is_empty());
	}

	#[test]
	fn nothing_inside_strings_and_comments_or_in_the_middle_of_a_word() {
		assert!(at("select * from 'us|").is_empty());
		assert!(at("select 'from us|'").is_empty());
		assert!(at("-- from us|").is_empty());
		assert!(at("select /* from us| */ 1").is_empty());
		assert!(at("select $$ from us|").is_empty());
		assert!(at("select * from u|sers").is_empty());
	}

	#[test]
	fn only_the_statement_at_the_caret_counts() {
		assert_eq!(at("select * from orders o; select u.na| from users u"), ["name"]);
		assert!(at("select * from orders o; select o.na| from users u").is_empty());
		assert_eq!(at("select 1;\nselect * from us|"), ["users", "sales.users_v"]);
	}

	#[test]
	fn system_relations_rank_after_user_ones_and_ghosts_only_extend() {
		let mut c = catalog();
		c.schemas[0].relations[0].name = "users_sys".into();
		let sql = "select * from users_";
		let got: Vec<String> = suggest(sql, sql.len(), &c).into_iter().map(|c| c.insert).collect();
		assert_eq!(got, ["sales.users_v", "pg_catalog.users_sys"]);
		let cs = cands("select * from us|");
		assert_eq!(ghost(&cs[0], "us").as_deref(), Some("ers"));
		let sets = cands("select * from se|");
		assert_eq!(ghost(&sets[0], "se"), None, "a quoted rewrite is not a suffix");
		let quoted = cands("select * from \"Se|");
		assert_eq!(ghost(&quoted[0], "\"Se").as_deref(), Some("ts\""));
	}

	#[test]
	fn the_open_statement_is_quoted_and_qualified_only_as_needed() {
		let c = catalog();
		assert_eq!(open_statement(&c, "public", "Sets"), "SELECT * FROM \"Sets\" LIMIT 500;");
		assert_eq!(open_statement(&c, "public", "users"), "SELECT * FROM users LIMIT 500;");
		assert_eq!(open_statement(&c, "sales", "invoices"), "SELECT * FROM sales.invoices LIMIT 500;");
	}
}
