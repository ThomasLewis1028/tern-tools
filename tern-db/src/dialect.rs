//! The SQL an engine speaks: how a name is quoted, which words cannot be names bare, and which lexer reads it.
//!
//! The shared code (completion, the sidebar, row editing, the write guard, statement splitting) asks the connection's
//! [`Dialect`] instead of assuming PostgreSQL (DEC-031).

/// The flavour of SQL a connection speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Dialect {
	/// PostgreSQL.
	#[default]
	Postgres,
	/// Transact-SQL (SQL Server, Azure SQL).
	TSql,
	/// SQLite.
	Sqlite,
}

impl Dialect {
	/// `"name"` or `[name]`: quoted whatever the name holds.
	pub fn quote_ident(self, name: &str) -> String {
		match self {
			Self::Postgres | Self::Sqlite => format!("\"{}\"", name.replace('"', "\"\"")),
			Self::TSql => format!("[{}]", name.replace(']', "]]")),
		}
	}

	/// `schema.name`, each part quoted.
	pub fn qualified(self, schema: &str, name: &str) -> String {
		format!("{}.{}", self.quote_ident(schema), self.quote_ident(name))
	}

	/// A name as it would be typed: bare when that reads back as the same name, else quoted.
	///
	/// PostgreSQL folds bare names to lower case, so only all-lowercase names are bare. SQL Server compares names with
	/// the database's collation (case-insensitive by default), so `Sets` needs no brackets; only a name that is not a
	/// plain identifier or is a reserved word does.
	pub fn render_ident(self, name: &str) -> String {
		let mut chars = name.chars();
		let bare = match self {
			Self::Postgres => {
				chars.next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
					&& chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '$')
					&& !self.is_reserved(name)
			}
			Self::TSql | Self::Sqlite => {
				chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
					&& chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || (c == '$' && self == Self::TSql))
					&& !self.is_reserved(name)
			}
		};
		if bare { name.to_owned() } else { self.quote_ident(name) }
	}

	/// Whether `word` cannot be a bare table or column name.
	pub fn is_reserved(self, word: &str) -> bool {
		match self {
			Self::Postgres => crate::catalog::is_reserved_pg(word),
			Self::TSql => {
				let upper = word.to_ascii_uppercase();
				TSQL_RESERVED.contains(&upper.as_str())
			}
			Self::Sqlite => {
				let upper = word.to_ascii_uppercase();
				SQLITE_KEYWORDS.contains(&upper.as_str())
			}
		}
	}

	/// The first characters that make a quoted name: `"` or `[`.
	pub const fn ident_open(self) -> char {
		match self {
			Self::Postgres | Self::Sqlite => '"',
			Self::TSql => '[',
		}
	}

	/// Whether a statement can be sent only after the client has looked at it: the engine has no server-side
	/// read-only transaction, so tern-db classifies and wraps (DEC-032).
	pub const fn guards_client_side(self) -> bool {
		matches!(self, Self::TSql)
	}

	/// The query that opens a table: `SELECT * FROM <name> LIMIT 500` or `SELECT TOP 500 * FROM <name>`.
	pub fn peek_statement(self, name: &str, limit: usize) -> String {
		match self {
			Self::Postgres | Self::Sqlite => format!("SELECT * FROM {name} LIMIT {limit}"),
			Self::TSql => format!("SELECT TOP {limit} * FROM {name}"),
		}
	}
}

/// SQLite's keywords (<https://www.sqlite.org/lang_keywords.html>), upper case. Some may be used as names in some places;
/// all of them are quoted here, which is always right.
const SQLITE_KEYWORDS: &[&str] = &[
	"ABORT",
	"ACTION",
	"ADD",
	"AFTER",
	"ALL",
	"ALTER",
	"ALWAYS",
	"ANALYZE",
	"AND",
	"AS",
	"ASC",
	"ATTACH",
	"AUTOINCREMENT",
	"BEFORE",
	"BEGIN",
	"BETWEEN",
	"BY",
	"CASCADE",
	"CASE",
	"CAST",
	"CHECK",
	"COLLATE",
	"COLUMN",
	"COMMIT",
	"CONFLICT",
	"CONSTRAINT",
	"CREATE",
	"CROSS",
	"CURRENT",
	"CURRENT_DATE",
	"CURRENT_TIME",
	"CURRENT_TIMESTAMP",
	"DATABASE",
	"DEFAULT",
	"DEFERRABLE",
	"DEFERRED",
	"DELETE",
	"DESC",
	"DETACH",
	"DISTINCT",
	"DO",
	"DROP",
	"EACH",
	"ELSE",
	"END",
	"ESCAPE",
	"EXCEPT",
	"EXCLUDE",
	"EXCLUSIVE",
	"EXISTS",
	"EXPLAIN",
	"FAIL",
	"FILTER",
	"FIRST",
	"FOLLOWING",
	"FOR",
	"FOREIGN",
	"FROM",
	"FULL",
	"GENERATED",
	"GLOB",
	"GROUP",
	"GROUPS",
	"HAVING",
	"IF",
	"IGNORE",
	"IMMEDIATE",
	"IN",
	"INDEX",
	"INDEXED",
	"INITIALLY",
	"INNER",
	"INSERT",
	"INSTEAD",
	"INTERSECT",
	"INTO",
	"IS",
	"ISNULL",
	"JOIN",
	"KEY",
	"LAST",
	"LEFT",
	"LIKE",
	"LIMIT",
	"MATCH",
	"MATERIALIZED",
	"NATURAL",
	"NO",
	"NOT",
	"NOTHING",
	"NOTNULL",
	"NULL",
	"NULLS",
	"OF",
	"OFFSET",
	"ON",
	"OR",
	"ORDER",
	"OTHERS",
	"OUTER",
	"OVER",
	"PARTITION",
	"PLAN",
	"PRAGMA",
	"PRECEDING",
	"PRIMARY",
	"QUERY",
	"RAISE",
	"RANGE",
	"RECURSIVE",
	"REFERENCES",
	"REGEXP",
	"REINDEX",
	"RELEASE",
	"RENAME",
	"REPLACE",
	"RESTRICT",
	"RETURNING",
	"RIGHT",
	"ROLLBACK",
	"ROW",
	"ROWS",
	"SAVEPOINT",
	"SELECT",
	"SET",
	"TABLE",
	"TEMP",
	"TEMPORARY",
	"THEN",
	"TIES",
	"TO",
	"TRANSACTION",
	"TRIGGER",
	"UNBOUNDED",
	"UNION",
	"UNIQUE",
	"UPDATE",
	"USING",
	"VACUUM",
	"VALUES",
	"VIEW",
	"VIRTUAL",
	"WHEN",
	"WHERE",
	"WINDOW",
	"WITH",
	"WITHOUT",
];

/// The reserved keywords of T-SQL (they cannot be bare identifiers), upper case upper case.
const TSQL_RESERVED: &[&str] = &[
	"ADD",
	"ALL",
	"ALTER",
	"AND",
	"ANY",
	"AS",
	"ASC",
	"AUTHORIZATION",
	"BACKUP",
	"BEGIN",
	"BETWEEN",
	"BREAK",
	"BROWSE",
	"BULK",
	"BY",
	"CASCADE",
	"CASE",
	"CHECK",
	"CHECKPOINT",
	"CLOSE",
	"CLUSTERED",
	"COALESCE",
	"COLLATE",
	"COLUMN",
	"COMMIT",
	"COMPUTE",
	"CONSTRAINT",
	"CONTAINS",
	"CONTAINSTABLE",
	"CONTINUE",
	"CONVERT",
	"CREATE",
	"CROSS",
	"CURRENT",
	"CURRENT_DATE",
	"CURRENT_TIME",
	"CURRENT_TIMESTAMP",
	"CURRENT_USER",
	"CURSOR",
	"DATABASE",
	"DBCC",
	"DEALLOCATE",
	"DECLARE",
	"DEFAULT",
	"DELETE",
	"DENY",
	"DESC",
	"DISK",
	"DISTINCT",
	"DISTRIBUTED",
	"DOUBLE",
	"DROP",
	"DUMP",
	"ELSE",
	"END",
	"ERRLVL",
	"ESCAPE",
	"EXCEPT",
	"EXEC",
	"EXECUTE",
	"EXISTS",
	"EXIT",
	"EXTERNAL",
	"FETCH",
	"FILE",
	"FILLFACTOR",
	"FOR",
	"FOREIGN",
	"FREETEXT",
	"FREETEXTTABLE",
	"FROM",
	"FULL",
	"FUNCTION",
	"GOTO",
	"GRANT",
	"GROUP",
	"HAVING",
	"HOLDLOCK",
	"IDENTITY",
	"IDENTITY_INSERT",
	"IDENTITYCOL",
	"IF",
	"IN",
	"INDEX",
	"INNER",
	"INSERT",
	"INTERSECT",
	"INTO",
	"IS",
	"JOIN",
	"KEY",
	"KILL",
	"LEFT",
	"LIKE",
	"LINENO",
	"LOAD",
	"MERGE",
	"NATIONAL",
	"NOCHECK",
	"NONCLUSTERED",
	"NOT",
	"NULL",
	"NULLIF",
	"OF",
	"OFF",
	"OFFSETS",
	"ON",
	"OPEN",
	"OPENDATASOURCE",
	"OPENQUERY",
	"OPENROWSET",
	"OPENXML",
	"OPTION",
	"OR",
	"ORDER",
	"OUTER",
	"OVER",
	"PERCENT",
	"PIVOT",
	"PLAN",
	"PRECISION",
	"PRIMARY",
	"PRINT",
	"PROC",
	"PROCEDURE",
	"PUBLIC",
	"RAISERROR",
	"READ",
	"READTEXT",
	"RECONFIGURE",
	"REFERENCES",
	"REPLICATION",
	"RESTORE",
	"RESTRICT",
	"RETURN",
	"REVERT",
	"REVOKE",
	"RIGHT",
	"ROLLBACK",
	"ROWCOUNT",
	"ROWGUIDCOL",
	"RULE",
	"SAVE",
	"SCHEMA",
	"SECURITYAUDIT",
	"SELECT",
	"SEMANTICKEYPHRASETABLE",
	"SEMANTICSIMILARITYDETAILSTABLE",
	"SEMANTICSIMILARITYTABLE",
	"SESSION_USER",
	"SET",
	"SETUSER",
	"SHUTDOWN",
	"SOME",
	"STATISTICS",
	"SYSTEM_USER",
	"TABLE",
	"TABLESAMPLE",
	"TEXTSIZE",
	"THEN",
	"TO",
	"TOP",
	"TRAN",
	"TRANSACTION",
	"TRIGGER",
	"TRUNCATE",
	"TRY_CONVERT",
	"TSEQUAL",
	"UNION",
	"UNIQUE",
	"UNPIVOT",
	"UPDATE",
	"UPDATETEXT",
	"USE",
	"USER",
	"VALUES",
	"VARYING",
	"VIEW",
	"WAITFOR",
	"WHEN",
	"WHERE",
	"WHILE",
	"WITH",
	"WITHIN",
	"WRITETEXT",
];

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn brackets_double_the_closing_bracket() {
		assert_eq!(Dialect::TSql.quote_ident("a]b"), "[a]]b]");
		assert_eq!(Dialect::TSql.qualified("dbo", "My Table"), "[dbo].[My Table]");
		assert_eq!(Dialect::Postgres.qualified("public", "Sets"), "\"public\".\"Sets\"");
	}

	#[test]
	fn sql_server_quotes_only_when_it_must() {
		let d = Dialect::TSql;
		assert_eq!(d.render_ident("Sets"), "Sets", "names are case-insensitive: PascalCase needs no brackets");
		assert_eq!(d.render_ident("SetNum"), "SetNum");
		assert_eq!(d.render_ident("My Table"), "[My Table]");
		assert_eq!(d.render_ident("order"), "[order]");
		assert_eq!(d.render_ident("Order"), "[Order]");
		assert_eq!(d.render_ident("1abc"), "[1abc]");
		assert_eq!(d.render_ident("a-b"), "[a-b]");
		assert_eq!(d.render_ident("ünï"), "[ünï]");
		assert_eq!(Dialect::Postgres.render_ident("Sets"), "\"Sets\"");
	}

	#[test]
	fn sqlite_quotes_with_double_quotes_and_ignores_case() {
		let d = Dialect::Sqlite;
		assert_eq!(d.quote_ident("a\"b"), "\"a\"\"b\"");
		assert_eq!(d.qualified("main", "My Table"), "\"main\".\"My Table\"");
		assert_eq!(d.render_ident("Sets"), "Sets", "names are case-insensitive");
		assert_eq!(d.render_ident("order"), "\"order\"");
		assert_eq!(d.render_ident("Group"), "\"Group\"");
		assert_eq!(d.render_ident("a$b"), "\"a$b\"", "`$` cannot be in a bare SQLite name");
		assert_eq!(d.render_ident("my table"), "\"my table\"");
		assert_eq!(d.peek_statement("t", 500), "SELECT * FROM t LIMIT 500");
		assert!(!d.guards_client_side());
	}

	#[test]
	fn peeks_use_top_on_sql_server() {
		assert_eq!(Dialect::TSql.peek_statement("dbo.Sets", 500), "SELECT TOP 500 * FROM dbo.Sets");
		assert_eq!(Dialect::Postgres.peek_statement("\"Sets\"", 500), "SELECT * FROM \"Sets\" LIMIT 500");
	}
}
