//! Is a statement read-only? Used to ask before a statement that may write runs on a writable session (DEC-023), and, for
//! SQL Server, to refuse a write before it is sent on a read-only one (DEC-032).
//!
//! The classifier is conservative: only what is certainly a read is read-only, and anything it does not recognise
//! counts as a write. It looks at tokens, so a `DELETE` inside a string, a quoted identifier or a comment is not a
//! `DELETE`. It cannot see inside functions: `SELECT some_function()` may write and is called a read.

use crate::dialect::Dialect;
use crate::sqlsplit::{Kind, lex};

/// What the guard shows of a statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Class {
	/// Nothing here writes.
	pub read_only: bool,
	/// The word to show: the statement's first word, or the one that makes it a write (`EXPLAIN ANALYZE`,
	/// `WITH … DELETE`).
	pub verb: String,
}

/// Words that start a statement which only reads.
const READS: [&str; 4] = ["SELECT", "TABLE", "VALUES", "SHOW"];
/// Words that make a statement write wherever they are (outside strings, quoted names and comments).
const WRITES: [&str; 5] = ["INSERT", "UPDATE", "DELETE", "MERGE", "INTO"];

/// Classifies one statement.
pub fn classify(dialect: Dialect, sql: &str) -> Class {
	match dialect {
		Dialect::Postgres => classify_pg(sql),
		Dialect::TSql => classify_tsql(sql),
		Dialect::Sqlite => classify_sqlite(sql),
	}
}

fn classify_pg(sql: &str) -> Class {
	let chars: Vec<char> = sql.chars().collect();
	// Words, with the parenthesis depth they sit at; everything else that is not a comment or space is a `Punct`-like
	// marker we only need for parentheses.
	let mut words: Vec<(String, usize)> = Vec::new();
	let mut depth = 0usize;
	let mut leading = true;
	for t in lex(Dialect::Postgres, &chars) {
		match t.kind {
			Kind::Space | Kind::LineComment | Kind::BlockComment => {}
			Kind::Word => {
				leading = false;
				words.push((chars[t.start..t.end].iter().collect::<String>().to_uppercase(), depth));
			}
			Kind::Punct if chars[t.start] == '(' => {
				// `(SELECT 1) UNION …`: leading parentheses do not change what it is.
				if !leading {
					depth += 1;
				}
			}
			Kind::Punct if chars[t.start] == ')' => depth = depth.saturating_sub(1),
			Kind::Semicolon => {}
			_ => leading = false,
		}
	}
	let Some((first, _)) = words.first() else {
		// Nothing but comments and spaces: nothing to write.
		return Class { read_only: true, verb: String::new() };
	};
	let has = |w: &str| words.iter().any(|(x, _)| x == w);
	let write = |verb: &str| Class { read_only: false, verb: verb.to_owned() };
	let first = first.as_str();
	if READS.contains(&first) {
		// `SELECT … INTO new_table` creates a table; `FOR UPDATE` and `FOR SHARE` lock rows.
		if has("INTO") {
			return write("SELECT INTO");
		}
		if words.windows(2).any(|w| w[0].0 == "FOR" && matches!(w[1].0.as_str(), "UPDATE" | "SHARE" | "NO" | "KEY")) {
			return write("SELECT FOR UPDATE");
		}
		return Class { read_only: true, verb: first.to_owned() };
	}
	match first {
		// Without ANALYZE the statement is planned, not run. With it (in any form of the options) it runs.
		"EXPLAIN" if has("ANALYZE") || has("ANALYSE") => write("EXPLAIN ANALYZE"),
		"EXPLAIN" => Class { read_only: true, verb: "EXPLAIN".to_owned() },
		"WITH" => {
			// A data-modifying word anywhere (a CTE or the main statement) makes it a write; so does a main
			// statement that is not a SELECT (the first of these words outside every parenthesis).
			if let Some((w, _)) = words.iter().find(|(w, _)| WRITES.contains(&w.as_str())) {
				return write(&format!("WITH … {w}"));
			}
			let main = words.iter().skip(1).find(|(w, d)| {
				*d == 0
					&& matches!(w.as_str(), "SELECT" | "TABLE" | "VALUES" | "INSERT" | "UPDATE" | "DELETE" | "MERGE")
			});
			match main {
				Some((w, _)) if READS.contains(&w.as_str()) => {
					if words
						.windows(2)
						.any(|p| p[0].0 == "FOR" && matches!(p[1].0.as_str(), "UPDATE" | "SHARE" | "NO" | "KEY"))
					{
						write("WITH … FOR UPDATE")
					} else {
						Class { read_only: true, verb: "WITH".to_owned() }
					}
				}
				_ => write("WITH"),
			}
		}
		other => write(other),
	}
}

/// PRAGMAs that only report when given no value, and then mean "what is it": `PRAGMA user_version`. With a value, either
/// as `= 3` or as `(3)`, they set it. Everything else (`wal_checkpoint`, `incremental_vacuum`, `optimize`…) may write
/// the file or its settings.
const SQLITE_READ_PRAGMAS: [&str; 26] = [
	"APPLICATION_ID",
	"COLLATION_LIST",
	"COMPILE_OPTIONS",
	"DATA_VERSION",
	"DATABASE_LIST",
	"ENCODING",
	"FOREIGN_KEYS",
	"FREELIST_COUNT",
	"FUNCTION_LIST",
	"JOURNAL_MODE",
	"MAX_PAGE_COUNT",
	"MODULE_LIST",
	"PAGE_COUNT",
	"PAGE_SIZE",
	"PRAGMA_LIST",
	"QUERY_ONLY",
	"READ_UNCOMMITTED",
	"RECURSIVE_TRIGGERS",
	"SCHEMA_VERSION",
	"SECURE_DELETE",
	"SYNCHRONOUS",
	"TEMP_STORE",
	"USER_VERSION",
	"WAL_AUTOCHECKPOINT",
	"BUSY_TIMEOUT",
	"CACHE_SIZE",
];

/// PRAGMAs that take a table, index or count as their argument, and report: `PRAGMA table_info(t)`.
const SQLITE_ARG_PRAGMAS: [&str; 10] = [
	"FOREIGN_KEY_CHECK",
	"FOREIGN_KEY_LIST",
	"INDEX_INFO",
	"INDEX_LIST",
	"INDEX_XINFO",
	"INTEGRITY_CHECK",
	"QUICK_CHECK",
	"TABLE_INFO",
	"TABLE_LIST",
	"TABLE_XINFO",
];

/// SQLite: a statement reads when it is a `SELECT`, `VALUES`, `EXPLAIN` (which plans and does not run), a `WITH` whose
/// main statement is a `SELECT`, or a [`SQLITE_READ_PRAGMAS`] pragma without a value. Everything else is a write,
/// including `ATTACH`, `VACUUM`, `BEGIN`, `COMMIT` and `REINDEX`. (`SELECT` cannot write in SQLite, `SELECT … INTO`
/// does not exist and the extension loader is off.)
fn classify_sqlite(sql: &str) -> Class {
	let chars: Vec<char> = sql.chars().collect();
	let mut words: Vec<(String, usize)> = Vec::new();
	let mut depth = 0usize;
	let mut leading = true;
	let mut assigns = false;
	let mut parens = false;
	for t in lex(Dialect::Sqlite, &chars) {
		match t.kind {
			Kind::Space | Kind::LineComment | Kind::BlockComment | Kind::Semicolon => {}
			Kind::Word => {
				leading = false;
				words.push((chars[t.start..t.end].iter().collect::<String>().to_uppercase(), depth));
			}
			Kind::Punct if chars[t.start] == '(' => {
				if !leading {
					depth += 1;
					parens = true;
				}
			}
			Kind::Punct if chars[t.start] == ')' => depth = depth.saturating_sub(1),
			Kind::Punct if chars[t.start] == '=' => {
				leading = false;
				assigns = true;
			}
			_ => leading = false,
		}
	}
	let Some((first, _)) = words.first() else { return Class { read_only: true, verb: String::new() } };
	let write = |verb: &str| Class { read_only: false, verb: verb.to_owned() };
	let read = |verb: &str| Class { read_only: true, verb: verb.to_owned() };
	match first.as_str() {
		"SELECT" | "VALUES" => read(first),
		"EXPLAIN" => read("EXPLAIN"),
		"PRAGMA" => {
			// `PRAGMA main.table_info(t)`: the name is the last word outside the parentheses.
			let name = words.iter().skip(1).rev().find(|(_, d)| *d == 0).map(|(w, _)| w.as_str());
			let reads = match name {
				Some(_) if assigns => false,
				Some(n) if parens => SQLITE_ARG_PRAGMAS.contains(&n),
				Some(n) => SQLITE_READ_PRAGMAS.contains(&n) || SQLITE_ARG_PRAGMAS.contains(&n),
				None => false,
			};
			if reads { read("PRAGMA") } else { write("PRAGMA") }
		}
		"WITH" => {
			if let Some((w, _)) =
				words.iter().find(|(w, _)| matches!(w.as_str(), "INSERT" | "UPDATE" | "DELETE" | "REPLACE"))
			{
				return write(&format!("WITH … {w}"));
			}
			let main = words.iter().skip(1).find(|(w, d)| {
				*d == 0 && matches!(w.as_str(), "SELECT" | "VALUES" | "INSERT" | "UPDATE" | "DELETE" | "REPLACE")
			});
			match main {
				Some((w, _)) if matches!(w.as_str(), "SELECT" | "VALUES") => read("WITH"),
				_ => write("WITH"),
			}
		}
		other => write(other),
	}
}

/// Whether `sql` is certainly read-only.
pub fn is_read_only(dialect: Dialect, sql: &str) -> bool {
	classify(dialect, sql).read_only
}

/// Words that start a T-SQL batch that only reads (or only declares, prints and steers).
const TSQL_READ_STARTS: [&str; 17] = [
	"SELECT",
	"WITH",
	"DECLARE",
	"SET",
	"PRINT",
	"WAITFOR",
	"IF",
	"ELSE",
	"WHILE",
	"BEGIN",
	"END",
	"USE",
	"RAISERROR",
	"THROW",
	"RETURN",
	"BREAK",
	"CONTINUE",
];
/// Words that make a T-SQL batch write wherever they appear (outside strings, names and comments).
const TSQL_WRITES: [&str; 31] = [
	"INSERT",
	"UPDATE",
	"DELETE",
	"MERGE",
	"TRUNCATE",
	"CREATE",
	"ALTER",
	"DROP",
	"EXEC",
	"EXECUTE",
	"GRANT",
	"REVOKE",
	"DENY",
	"INTO",
	"COMMIT",
	"ROLLBACK",
	"SAVE",
	"BACKUP",
	"RESTORE",
	"DBCC",
	"BULK",
	"KILL",
	"SHUTDOWN",
	"RECONFIGURE",
	"CHECKPOINT",
	"WRITETEXT",
	"UPDATETEXT",
	"OPENROWSET",
	"OPENQUERY",
	"OPENDATASOURCE",
	"IMPLICIT_TRANSACTIONS",
];

/// The words of a T-SQL batch, upper-cased, without variables (`@x`), temp names (`#t`), strings, names and comments.
fn tsql_words(sql: &str) -> Vec<String> {
	let chars: Vec<char> = sql.chars().collect();
	lex(Dialect::TSql, &chars)
		.iter()
		.filter(|t| t.kind == Kind::Word)
		.map(|t| chars[t.start..t.end].iter().collect::<String>())
		.filter(|w| !w.starts_with(['@', '#', '$']))
		.map(|w| w.to_uppercase())
		.collect()
}

/// A T-SQL batch is read-only when it starts with a word that reads, and none of the words that write appear in it:
/// `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `TRUNCATE`, `CREATE`, `ALTER`, `DROP`, `EXEC` and `EXECUTE` of anything,
/// `GRANT`, `REVOKE`, `DENY`, `SELECT … INTO`, `BEGIN TRAN`, `COMMIT`, `ROLLBACK`, `SAVE TRAN`, `SET IMPLICIT_TRANSACTIONS`,
/// `BACKUP`, `RESTORE`, `DBCC`, `NEXT VALUE FOR` and the rest of [`TSQL_WRITES`]. `USE` is allowed: the driver tracks it.
fn classify_tsql(sql: &str) -> Class {
	let words = tsql_words(sql);
	let Some(first) = words.first() else { return Class { read_only: true, verb: String::new() } };
	let write = |verb: &str| Class { read_only: false, verb: verb.to_owned() };
	for (i, w) in words.iter().enumerate() {
		let next = words.get(i + 1).map(String::as_str);
		match w.as_str() {
			"BEGIN" if matches!(next, Some("TRAN" | "TRANSACTION" | "DISTRIBUTED")) => return write("BEGIN TRAN"),
			"NEXT" if next == Some("VALUE") => return write("NEXT VALUE FOR"),
			"INTO" => return write(if words.iter().any(|x| x == "INSERT") { "INSERT" } else { "SELECT INTO" }),
			"IMPLICIT_TRANSACTIONS" => return write("SET IMPLICIT_TRANSACTIONS"),
			"SAVE" => return write("SAVE TRAN"),
			other if TSQL_WRITES.contains(&other) => return write(other),
			_ => {}
		}
	}
	if !TSQL_READ_STARTS.contains(&first.as_str()) {
		return write(first);
	}
	Class { read_only: true, verb: first.clone() }
}

/// Whether `sql` switches the connection's database (a T-SQL `USE` at the start of a statement).
pub fn changes_database(dialect: Dialect, sql: &str) -> bool {
	if dialect != Dialect::TSql {
		return false;
	}
	let chars: Vec<char> = sql.chars().collect();
	let mut at_start = true;
	for t in lex(dialect, &chars).iter().filter(|t| t.significant()) {
		match t.kind {
			Kind::Semicolon => at_start = true,
			Kind::Word if at_start && chars[t.start..t.end].iter().collect::<String>().eq_ignore_ascii_case("use") => {
				return true;
			}
			_ => at_start = false,
		}
	}
	false
}

/// The first line of a statement, trimmed and cut for a strip.
pub fn first_line(sql: &str) -> String {
	let line = sql.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
	let mut out: String = line.chars().take(120).collect();
	if line.chars().count() > 120 || sql.lines().filter(|l| !l.trim().is_empty()).count() > 1 {
		out.push_str(" …");
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	fn classify(sql: &str) -> Class {
		super::classify(Dialect::Postgres, sql)
	}

	fn ro(sql: &str) -> bool {
		is_read_only(Dialect::Postgres, sql)
	}

	#[test]
	fn plain_reads_are_read_only() {
		for sql in [
			"SELECT 1",
			"select * from \"Users\" where \"Id\" = 3;",
			"TABLE \"Sets\"",
			"VALUES (1), (2)",
			"SHOW search_path",
			"  -- note\n  select 1",
			"(SELECT 1) UNION (SELECT 2)",
			"EXPLAIN SELECT * FROM \"Sets\"",
			"EXPLAIN (COSTS off, FORMAT json) DELETE FROM \"Sets\"",
			"WITH x AS (SELECT 1 AS a) SELECT * FROM x",
			"WITH RECURSIVE t(n) AS (VALUES (1) UNION ALL SELECT n + 1 FROM t WHERE n < 5) SELECT * FROM t",
			"",
			"-- only a comment",
		] {
			assert!(ro(sql), "{sql:?} should be read-only");
		}
	}

	#[test]
	fn anything_that_may_write_or_is_unknown_is_a_write() {
		for sql in [
			"DELETE FROM \"Sets\"",
			"UPDATE \"Sets\" SET \"Year\" = 1",
			"INSERT INTO \"Sets\" VALUES ('x')",
			"MERGE INTO t USING s ON true WHEN MATCHED THEN DELETE",
			"CREATE TABLE x (a int)",
			"DROP TABLE x",
			"TRUNCATE x",
			"ALTER TABLE x ADD b int",
			"COPY x FROM stdin",
			"CALL p()",
			"DO $$ BEGIN DELETE FROM x; END $$",
			"SET search_path TO x",
			"BEGIN",
			"VACUUM",
			"GRANT ALL ON x TO y",
			"frobnicate",
		] {
			assert!(!ro(sql), "{sql:?} should count as a write");
		}
	}

	#[test]
	fn a_data_modifying_cte_makes_a_select_a_write() {
		let c = classify("WITH x AS (DELETE FROM \"Sets\" RETURNING *) SELECT * FROM x");
		assert!(!c.read_only);
		assert_eq!(c.verb, "WITH … DELETE");
		assert!(!ro("with moved as (update t set a = 1 returning *) select count(*) from moved"));
		assert!(!ro("WITH ins AS (INSERT INTO t VALUES (1) RETURNING id) SELECT id FROM ins"));
		// A WITH whose main statement is not a SELECT writes, even with read-only CTEs.
		assert!(!ro("WITH x AS (SELECT 1 AS a) DELETE FROM t USING x"));
		assert!(!ro("WITH x AS (SELECT 1 AS a) INSERT INTO t SELECT * FROM x"));
	}

	#[test]
	fn explain_analyze_runs_the_statement_so_it_is_a_write() {
		assert!(!ro("EXPLAIN ANALYZE DELETE FROM \"Sets\""));
		assert!(!ro("explain analyse select 1"));
		assert!(!ro("EXPLAIN (ANALYZE, BUFFERS) SELECT 1"));
		assert!(!ro("EXPLAIN (ANALYZE false) SELECT 1"), "conservative: any mention counts");
		assert_eq!(classify("EXPLAIN ANALYZE DELETE FROM t").verb, "EXPLAIN ANALYZE");
	}

	#[test]
	fn words_in_strings_names_and_comments_are_not_statements() {
		assert!(ro("SELECT 'DELETE FROM x' AS s"));
		assert!(ro("SELECT E'it\\'s an UPDATE' AS s"));
		assert!(ro("SELECT $$ INSERT INTO x $$ AS s"));
		assert!(ro("SELECT \"Delete\", \"Into\" FROM \"Update\""));
		assert!(ro("SELECT 1 -- DELETE FROM x"));
		assert!(ro("SELECT /* DROP TABLE x; DELETE FROM x */ 1"));
		assert!(ro("/* DELETE */ SELECT 1"));
		assert!(ro("WITH x AS (SELECT 'INSERT' AS w) SELECT * FROM x"));
		assert!(ro("EXPLAIN SELECT 'ANALYZE'"));
	}

	#[test]
	fn selects_that_create_or_lock_are_writes() {
		assert_eq!(classify("SELECT * INTO copy FROM t").verb, "SELECT INTO");
		assert!(!ro("select 1 for update"));
		assert!(!ro("SELECT * FROM t FOR NO KEY UPDATE"));
		assert!(!ro("WITH x AS (SELECT 1) SELECT * FROM x FOR SHARE"));
	}

	#[test]
	fn the_strip_shows_the_first_line() {
		assert_eq!(first_line("\n  DELETE FROM \"Sets\"\nWHERE a"), "DELETE FROM \"Sets\" …");
		assert_eq!(first_line("DELETE FROM x"), "DELETE FROM x");
		assert_eq!(first_line(&"x".repeat(200)).chars().count(), 122);
		assert_eq!(classify("delete from x").verb, "DELETE");
	}

	fn t(sql: &str) -> Class {
		super::classify(Dialect::TSql, sql)
	}

	#[test]
	fn tsql_reads_pass_including_declare_set_and_use() {
		for sql in [
			"SELECT * FROM dbo.Sets",
			"select [Update] from [Delete]",
			"WITH x AS (SELECT 1 a) SELECT * FROM x",
			"DECLARE @n int = 3; SELECT TOP (@n) * FROM t",
			"SET NOCOUNT ON; SELECT 1",
			"USE Lego",
			"PRINT 'insert delete drop'",
			"SELECT 'EXEC xp_cmdshell' AS s -- DROP TABLE t",
			"SELECT created, update_date FROM sys.tables",
			"IF 1 = 1 SELECT 1 ELSE SELECT 2",
			"WAITFOR DELAY '00:00:01'",
			"SELECT #t.a FROM #t",
			"",
		] {
			assert!(t(sql).read_only, "{sql}: {:?}", t(sql));
		}
	}

	#[test]
	fn tsql_writes_and_anything_unknown_are_refused_with_their_verb() {
		for (sql, verb) in [
			("INSERT INTO t VALUES (1)", "INSERT"),
			("UPDATE t SET a = 1", "UPDATE"),
			("delete from t", "DELETE"),
			("MERGE t USING s ON 1=1 WHEN MATCHED THEN DELETE;", "MERGE"),
			("TRUNCATE TABLE t", "TRUNCATE"),
			("CREATE TABLE t (a int)", "CREATE"),
			("ALTER TABLE t ADD b int", "ALTER"),
			("DROP TABLE t", "DROP"),
			("EXEC sp_who", "EXEC"),
			("execute dbo.AnythingAtAll", "EXECUTE"),
			("GRANT SELECT ON t TO u", "GRANT"),
			("REVOKE SELECT ON t FROM u", "REVOKE"),
			("DENY SELECT ON t TO u", "DENY"),
			("SELECT * INTO copy FROM t", "SELECT INTO"),
			("BEGIN TRAN", "BEGIN TRAN"),
			("begin transaction", "BEGIN TRAN"),
			("COMMIT", "COMMIT"),
			("ROLLBACK", "ROLLBACK"),
			("SAVE TRAN s", "SAVE TRAN"),
			("SET IMPLICIT_TRANSACTIONS ON", "SET IMPLICIT_TRANSACTIONS"),
			("BACKUP DATABASE d TO DISK = 'x'", "BACKUP"),
			("RESTORE DATABASE d FROM DISK = 'x'", "RESTORE"),
			("DBCC CHECKDB", "DBCC"),
			("SELECT NEXT VALUE FOR dbo.Seq", "NEXT VALUE FOR"),
			("SELECT * FROM OPENROWSET('x','y','z')", "OPENROWSET"),
			("WITH x AS (SELECT 1 a) UPDATE x SET a = 2", "UPDATE"),
			("DECLARE @s nvarchar(20) = 'x'; EXEC (@s)", "EXEC"),
			("FOO BAR", "FOO"),
			("OPEN cur", "OPEN"),
		] {
			let c = t(sql);
			assert!(!c.read_only && c.verb == verb, "{sql}: {c:?}");
		}
	}

	#[test]
	fn use_is_tracked_only_at_the_start_of_a_statement() {
		assert!(changes_database(Dialect::TSql, "USE [Lego]"));
		assert!(changes_database(Dialect::TSql, "select 1; use master"));
		assert!(!changes_database(Dialect::TSql, "select 'use x'"));
		assert!(!changes_database(Dialect::TSql, "select use_count from t"));
		assert!(!changes_database(Dialect::Postgres, "use x"));
	}

	fn lite(sql: &str) -> Class {
		super::classify(Dialect::Sqlite, sql)
	}

	#[test]
	fn sqlite_reads_are_selects_values_explains_and_reporting_pragmas() {
		for sql in [
			"SELECT 1",
			"select * from \"Sets\" where name = 'delete from x'",
			"VALUES (1), (2)",
			"EXPLAIN INSERT INTO t VALUES (1)",
			"EXPLAIN QUERY PLAN DELETE FROM t",
			"WITH n(i) AS (SELECT 1) SELECT * FROM n",
			"PRAGMA table_info(sets)",
			"PRAGMA main.table_xinfo(\"sets\")",
			"PRAGMA user_version",
			"PRAGMA foreign_key_check",
			"PRAGMA index_list('sets');",
			"-- note\nSELECT 1",
			"",
		] {
			assert!(lite(sql).read_only, "{sql}");
		}
	}

	#[test]
	fn sqlite_writes_are_everything_else_and_pragmas_that_set() {
		for (sql, verb) in [
			("INSERT INTO t VALUES (1)", "INSERT"),
			("REPLACE INTO t VALUES (1)", "REPLACE"),
			("UPDATE t SET a = 1", "UPDATE"),
			("DELETE FROM t", "DELETE"),
			("CREATE TABLE t (a)", "CREATE"),
			("DROP TABLE t", "DROP"),
			("ATTACH DATABASE 'x.db' AS x", "ATTACH"),
			("VACUUM", "VACUUM"),
			("BEGIN", "BEGIN"),
			("COMMIT", "COMMIT"),
			("PRAGMA user_version = 3", "PRAGMA"),
			("PRAGMA user_version(3)", "PRAGMA"),
			("PRAGMA journal_mode = WAL", "PRAGMA"),
			("PRAGMA wal_checkpoint(TRUNCATE)", "PRAGMA"),
			("PRAGMA optimize", "PRAGMA"),
			("WITH n AS (SELECT 1) INSERT INTO t SELECT * FROM n", "WITH … INSERT"),
			("WITH n AS (SELECT 1) DELETE FROM t", "WITH … DELETE"),
		] {
			let c = lite(sql);
			assert!(!c.read_only && c.verb == verb, "{sql}: {c:?}");
		}
	}
}
