//! `tern-db`: a database client for Tern.
//!
//! `tern-db` (or `tern-db open`) opens the window with every configured connection in a sidebar in the current Tern
//! pane, drawn through the Tern Surface Protocol; `tern-db open NAME` opens it with that connection expanded,
//! connected and focused. `tern-db list` prints the configured connections.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tern_db::connui::{self, Start};
use tern_db::{app, config, keystore};

/// A database client for Tern.
#[derive(Parser)]
#[command(version, about, long_about = None)]
struct Cli {
	/// The connections file (default: $XDG_CONFIG_HOME/tern-db/connections.toml).
	#[arg(long, global = true, value_name = "FILE")]
	config: Option<PathBuf>,
	/// Speak the Tern Surface Protocol over plain stdin and stdout, without a console: for a Windows program started from
	/// WSL, whose interop gives it pipes. The caller puts the other end's terminal in raw mode (`stty raw -echo`).
	#[arg(long, global = true, env = "TERN_DB_TSP_STDIO", action = clap::ArgAction::SetTrue, value_parser = clap::builder::BoolishValueParser::new())]
	tsp_stdio: bool,
	#[command(subcommand)]
	command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
	/// List the configured connections.
	List {
		/// Print JSON: an array of connections, for scripts and the Tern plugin.
		#[arg(long)]
		json: bool,
	},
	/// Open the window: every connection in a sidebar. With a name, that connection is expanded, connected and
	/// focused, with its last console active.
	Open {
		/// The connection's name, as in connections.toml.
		name: Option<String>,
	},
	/// Open one SQLite file without saving a connection for it: the window shows it alone, read-only unless `--write`.
	OpenFile {
		/// The database file.
		path: PathBuf,
		/// Allow writes (the file must exist).
		#[arg(long)]
		write: bool,
	},
	/// Add a connection: a form that can look for PostgreSQL servers on an ssh host, then tests and saves it.
	Add {
		/// For a pane that closes when the form is done (the plugin floats one): no "Open now".
		#[arg(long)]
		popup: bool,
	},
	/// Manage the connections: edit, duplicate, delete, test, open.
	Connections {
		/// For a pane that closes when the screen is done: no "Open".
		#[arg(long)]
		popup: bool,
	},
	/// Keep a password in this machine's password store (Windows Credential Manager on Windows). The WSL build of
	/// tern-db runs the Windows `tern-db.exe secret …` for this. `set` reads `{"password":"…"}` from stdin; `get`
	/// prints it. Exit codes: 0 ok, 3 no entry, 1 an error (the reason on stderr).
	Secret {
		#[command(subcommand)]
		op: SecretCommand,
	},
	/// Edit one connection in the form.
	Edit {
		/// The connection's name.
		name: String,
		/// For a pane that closes when the form is done: no "Open now".
		#[arg(long)]
		popup: bool,
	},
}

/// What `tern-db secret` does.
#[derive(Subcommand)]
enum SecretCommand {
	/// Print the password under the user key as `{"password":"…"}`; exit 3 when there is none.
	Get {
		/// The store's user key: `user@host:port/database`.
		#[arg(long)]
		user: String,
	},
	/// Store the password given on stdin as `{"password":"…"}`.
	Set {
		/// The store's user key: `user@host:port/database`.
		#[arg(long)]
		user: String,
	},
	/// Forget the password under the user key.
	Delete {
		/// The store's user key: `user@host:port/database`.
		#[arg(long)]
		user: String,
	},
}

fn main() -> ExitCode {
	let cli = Cli::parse();
	// A plain program: no terminal, no Surface Protocol, no configuration.
	if let Some(Command::Secret { op }) = &cli.command {
		let (op, user) = match op {
			SecretCommand::Get { user } => (keystore::Op::Get, user),
			SecretCommand::Set { user } => (keystore::Op::Set, user),
			SecretCommand::Delete { user } => (keystore::Op::Delete, user),
		};
		let native = keystore::Native { service: tern_db::secrets::service() };
		let code = keystore::run_secret(
			op,
			user,
			&native,
			&mut std::io::stdin().lock(),
			&mut std::io::stdout().lock(),
			&mut std::io::stderr().lock(),
		);
		return ExitCode::from(code);
	}
	if cli.tsp_stdio {
		tern_db::stdio::enable();
	}
	let path = cli.config.unwrap_or_else(config::config_path);
	let command = cli.command.unwrap_or(Command::Open { name: None });
	match run(&command, &path) {
		Ok(()) => ExitCode::SUCCESS,
		Err(message) => {
			eprintln!("tern-db: {message}");
			ExitCode::FAILURE
		}
	}
}

fn run(command: &Command, path: &std::path::Path) -> Result<(), String> {
	// These show a broken configuration themselves, or do not read it, so they do not need a valid one.
	match command {
		Command::Add { popup } => return connui::run(path, &Start::Add, *popup).map_err(|e| e.to_string()),
		Command::Connections { popup } => return connui::run(path, &Start::Manage, *popup).map_err(|e| e.to_string()),
		Command::Edit { name, popup } => {
			return connui::run(path, &Start::Edit(name.clone()), *popup).map_err(|e| e.to_string());
		}
		Command::OpenFile { path: file, write } => {
			// `~/data.db` as typed into the plugin's prompt, which is quoted on its way here.
			let typed = tern_db::export::expand_home(&file.to_string_lossy());
			let full = std::fs::canonicalize(&typed).map_err(|e| format!("{}: {e}", typed.display()))?;
			// The Windows extended-length prefix canonicalize adds is not a path SQLite or a person wants.
			let text = full.to_string_lossy();
			let text = text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned();
			let name = full.file_name().map_or_else(|| text.clone(), |n| n.to_string_lossy().into_owned());
			let conn = config::Connection::file(name.clone(), text, !*write, false);
			return app::run_with(vec![conn], path.to_owned(), Some(name)).map_err(|e| e.to_string());
		}
		_ => {}
	}
	let connections = config::load(path).map_err(|e| e.to_string())?;
	match command {
		Command::List { json } => {
			if *json {
				let entries: Vec<ListEntry<'_>> =
					connections.iter().map(|connection| ListEntry { connection, config: path }).collect();
				println!("{}", serde_json::to_string(&entries).map_err(|e| e.to_string())?);
			} else if connections.is_empty() {
				println!("No connections in {}.", path.display());
				println!("Run `tern-db add` to add one, or copy connections.example.toml there and edit it.");
			} else {
				print_table(&connections);
			}
			Ok(())
		}
		Command::Open { name } => {
			if connections.is_empty() {
				// Nothing to show yet: the add form, which opens the window on the connection it saves.
				return connui::run(path, &Start::Add, false).map_err(|e| e.to_string());
			}
			if let Some(name) = name {
				config::find(connections, name).map_err(|e| e.to_string())?;
			}
			app::run(path.to_owned(), name.clone()).map_err(|e| e.to_string())
		}
		Command::Add { .. }
		| Command::Connections { .. }
		| Command::Edit { .. }
		| Command::OpenFile { .. }
		| Command::Secret { .. } => Ok(()),
	}
}

/// One connection in `list --json`: its fields, and the file it came from, so that `open` can be given
/// the same file whatever environment its shell has.
#[derive(serde::Serialize)]
struct ListEntry<'a> {
	#[serde(flatten)]
	connection: &'a config::Connection,
	config: &'a std::path::Path,
}

fn print_table(connections: &[config::Connection]) {
	let rows: Vec<[String; 5]> = connections
		.iter()
		.map(|c| {
			[
				c.name.clone(),
				c.ssh.clone().unwrap_or_else(|| "-".to_owned()),
				c.address(),
				if c.user.is_empty() { "-".to_owned() } else { c.user.clone() },
				if c.read_only { "read-only" } else { "read-write" }.to_owned(),
			]
		})
		.collect();
	let head = ["NAME", "SSH", "DATABASE", "USER", "MODE"];
	let width: Vec<usize> =
		(0..5).map(|i| rows.iter().map(|r| r[i].chars().count()).chain([head[i].len()]).max().unwrap_or(0)).collect();
	let line = |cells: &[String]| {
		let cells: Vec<String> = cells.iter().zip(&width).map(|(c, w)| format!("{c:<w$}")).collect();
		println!("{}", cells.join("  ").trim_end());
	};
	line(&head.map(str::to_owned));
	for r in &rows {
		line(r);
	}
}
