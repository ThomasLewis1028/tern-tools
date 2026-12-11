//! `tern-db add` and `tern-db connections`: adding and managing connections without editing TOML.
//!
//! One screen program with two pages. The **form** picks where the database is (an ssh alias from `~/.ssh/config`,
//! this machine, or a host typed in), can ask the host which PostgreSQL servers it has (read-only, secrets never
//! leave the host: [`crate::discover`]), fills the fields from the one picked, tests the connection the way a real
//! connect does ([`crate::probe`]) and saves with `toml_edit` ([`crate::connedit`]). The **list** is the manage view:
//! Edit, Duplicate, Delete, Test and Open.
//!
//! The slow things (discovery, a test) run on their own threads and report through a channel; the screen stays
//! alive and a result that arrives after the fields changed is dropped (`generation`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use tern_sdk::ui::{self, Bound, Column, Extent, Node, SelectOption, TableRow, View};
use tern_sdk::wire::feature;
use tern_sdk::{Font, Input, Key, Options, Surface, SurfaceOptions, Waker, spans};

use crate::app::{Msg as Wire, alt, chord, edit_keys};
use crate::config::{self, Auth, Connection, Encrypt, Kind, SslMode};
use crate::connedit;
use crate::discover::{self, Discovery, Exec};
use crate::discover_mssql;
use crate::probe::{self, Failure, Report};
use crate::secrets;
use crate::sshconfig;
use crate::textbuf::TextBuf;

/// Where the program starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
	/// The add form, empty.
	Add,
	/// The list of connections.
	Manage,
	/// The form for the connection of this name, which opens from the list too.
	Edit(String),
}

/// The "Where" select's values that are not an ssh alias.
const WHERE_LOCAL: &str = "@local";
const WHERE_DIRECT: &str = "@direct";

/// A text field of the form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormField {
	/// The database host (as the ssh host, or this machine, sees it).
	Host,
	/// The connection's name.
	Name,
	/// The port.
	Port,
	/// The database.
	Database,
	/// The role.
	User,
	/// The container to look up at connect time.
	Container,
	/// The password for the test.
	Password,
	/// The SQL Server instance name.
	Instance,
	/// The command that prints an Entra access token.
	TokenCommand,
}

impl FormField {
	const ALL: [Self; 9] = [
		Self::Host,
		Self::Name,
		Self::Port,
		Self::Database,
		Self::User,
		Self::Container,
		Self::Password,
		Self::Instance,
		Self::TokenCommand,
	];

	const fn key(self) -> &'static str {
		match self {
			Self::Host => "host",
			Self::Name => "name",
			Self::Port => "port",
			Self::Database => "database",
			Self::User => "user",
			Self::Container => "container",
			Self::Password => "password",
			Self::Instance => "instance",
			Self::TokenCommand => "token_command",
		}
	}

	/// The id of the input in the page: `main` › `body` › `left` › `f_<key>` › `in`; the password is in the test card.
	fn id(self) -> String {
		if self == Self::Password {
			"main.body.right.test.f_password.in".to_owned()
		} else {
			format!("main.body.left.f_{}.in", self.key())
		}
	}
}

/// What the page's handlers send. The window's own messages wrap them (`Wire::Conn`), which is what the page's nodes
/// carry.
#[derive(Clone, Debug)]
pub enum Msg {
	/// A click gave the keys to a field.
	Focus(FormField),
	/// Native editing in a field.
	Edit(FormField, usize, usize, String, usize, usize),
	/// Undo in a field.
	Undo(FormField),
	/// The Where select changed.
	WhereChange(String),
	/// The Where select opened or closed.
	WhereToggle(bool),
	/// The TLS select changed.
	SslChange(String),
	/// The server type select changed (`postgres`, `mssql`).
	KindChange(String),
	/// The SQL Server login method select changed.
	AuthChange(String),
	/// The SQL Server encryption select changed.
	EncryptChange(String),
	/// The "trust the server certificate" switch.
	Trust(bool),
	/// The read-only switch.
	ReadOnly(bool),
	/// Remember the password in the keyring.
	Remember(bool),
	/// Ask the host what it has.
	Discover,
	/// A click on a found server (`….3`).
	Pick(String),
	/// Test the connection.
	Test,
	/// Save the connection.
	Save,
	/// Leave the form (back to the list, or quit).
	Cancel,
	/// Replace this screen with `tern-db open` for the connection just saved or selected.
	OpenNow,
	/// Start another add after a save.
	AddAnother,
	/// List: a click on a row (`r3`).
	Select(String),
	/// List: Add.
	Add,
	/// List: Edit the selected one.
	EditSel,
	/// List: Duplicate the selected one.
	Duplicate,
	/// List: ask to delete.
	DeleteAsk,
	/// List: delete.
	DeleteYes,
	/// List: do not delete.
	DeleteNo,
	/// List: Test the selected one.
	TestSel,
	/// Leave the program.
	Quit,
}

impl From<Msg> for Wire {
	fn from(m: Msg) -> Self {
		Self::Conn(m)
	}
}

/// What a slow thread reports.
#[derive(Debug)]
enum UiEvent {
	Discovered(u64, Result<Discovery, String>),
	MsDiscovered(u64, discover_mssql::Discovery),
	TestStep(u64, String),
	TestDone(u64, Result<(Report, Option<String>), Failure>),
	ListTest(String, Result<Report, Failure>),
}

/// Discovery on the form.
#[derive(Debug, Default)]
enum Found {
	#[default]
	Idle,
	Running,
	Done(Discovery),
	/// SQL Server: Azure SQL (`az`) and the instances SQL Browser announced.
	Mssql(discover_mssql::Discovery),
	Failed(String),
}

/// The test on the form.
#[derive(Debug, Default)]
enum TestState {
	#[default]
	Idle,
	Running(String),
	NeedPassword {
		rejected: bool,
	},
	Ok(Report),
	Failed(String),
}

/// A test started from the list.
#[derive(Debug)]
enum ListTest {
	Running,
	Ok(Report),
	NeedPassword,
	Failed(String),
}

/// Which page is showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
	List,
	Form,
}

/// Where the keys go on the form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Zone {
	Fields,
	/// The list of found servers: arrows choose, Enter fills the form.
	Found,
}

/// What to do with the keys after the next render.
#[derive(Clone, Copy)]
enum FocusReq {
	Field(FormField),
	Blur,
}

/// The values of the form.
struct Form {
	/// The name of the connection being edited; `None` for a new one.
	editing: Option<String>,
	kind: Kind,
	instance: TextBuf,
	auth: Auth,
	encrypt: Encrypt,
	trust: bool,
	token_command: TextBuf,
	where_: String,
	where_open: bool,
	where_active: usize,
	host: TextBuf,
	name: TextBuf,
	port: TextBuf,
	database: TextBuf,
	user: TextBuf,
	container: TextBuf,
	password: TextBuf,
	read_only: bool,
	sslmode: SslMode,
	remember: bool,
	found: Found,
	found_sel: usize,
	zone: Zone,
	test: TestState,
	/// Which field has the keys.
	focus: FormField,
	/// A save or a test was tried: show what is wrong.
	attempted: bool,
	/// The save's own failure ("there is already a connection named…").
	error: Option<String>,
	/// A field the validation named, with its message.
	bad: Option<(Option<String>, String)>,
	/// Counts changes to what a result is about; a result for an older count is dropped.
	generation: u64,
}

impl Form {
	fn new() -> Self {
		let line = TextBuf::single_line;
		Self {
			editing: None,
			kind: Kind::Postgres,
			instance: line(),
			auth: Auth::Sql,
			encrypt: Encrypt::Required,
			trust: false,
			token_command: line(),
			where_: WHERE_LOCAL.to_owned(),
			where_open: false,
			where_active: 0,
			host: with(line(), "localhost"),
			name: line(),
			port: with(line(), "5432"),
			database: line(),
			user: line(),
			container: line(),
			password: line(),
			read_only: true,
			sslmode: SslMode::Prefer,
			remember: false,
			found: Found::Idle,
			found_sel: 0,
			zone: Zone::Fields,
			test: TestState::Idle,
			focus: FormField::Name,
			attempted: false,
			error: None,
			bad: None,
			generation: 0,
		}
	}

	/// The form for an existing connection.
	fn of(c: &Connection) -> Self {
		let mut f = Self::new();
		f.editing = Some(c.name.clone());
		f.where_ = match (&c.ssh, c.host.as_str()) {
			(Some(alias), _) => alias.clone(),
			(None, "localhost") => WHERE_LOCAL.to_owned(),
			(None, _) => WHERE_DIRECT.to_owned(),
		};
		f.host = with(TextBuf::single_line(), &c.host);
		f.name = with(TextBuf::single_line(), &c.name);
		f.port = with(TextBuf::single_line(), &c.port.to_string());
		f.database = with(TextBuf::single_line(), &c.database);
		f.user = with(TextBuf::single_line(), &c.user);
		f.container = with(TextBuf::single_line(), c.container.as_deref().unwrap_or_default());
		f.read_only = c.read_only;
		f.sslmode = c.sslmode;
		f.kind = c.kind;
		f.instance = with(TextBuf::single_line(), c.instance.as_deref().unwrap_or_default());
		f.auth = c.auth.unwrap_or(Auth::Sql);
		f.encrypt = c.encrypt.unwrap_or(Encrypt::Required);
		f.trust = c.trust_server_certificate.unwrap_or(false);
		f.token_command = with(TextBuf::single_line(), c.token_command.as_deref().unwrap_or_default());
		f
	}

	/// Switches the server type: the port follows when it was still the other type's default.
	fn set_kind(&mut self, kind: Kind) {
		if self.kind == kind {
			return;
		}
		if self.port.text().trim() == self.kind.default_port().to_string() {
			self.port = with(TextBuf::single_line(), &kind.default_port().to_string());
		}
		self.kind = kind;
		self.container.clear();
		self.found = Found::Idle;
		self.zone = Zone::Fields;
		self.touched();
	}

	fn mssql(&self) -> bool {
		self.kind == Kind::Mssql
	}

	/// The user field is part of the form: not for Entra, which logs in with a token.
	fn shows_user(&self) -> bool {
		!(self.mssql() && self.auth == Auth::Entra)
	}

	fn buf(&mut self, field: FormField) -> &mut TextBuf {
		match field {
			FormField::Host => &mut self.host,
			FormField::Name => &mut self.name,
			FormField::Port => &mut self.port,
			FormField::Database => &mut self.database,
			FormField::User => &mut self.user,
			FormField::Container => &mut self.container,
			FormField::Password => &mut self.password,
			FormField::Instance => &mut self.instance,
			FormField::TokenCommand => &mut self.token_command,
		}
	}

	fn text(&self, field: FormField) -> String {
		match field {
			FormField::Host => self.host.text(),
			FormField::Name => self.name.text(),
			FormField::Port => self.port.text(),
			FormField::Database => self.database.text(),
			FormField::User => self.user.text(),
			FormField::Container => self.container.text(),
			FormField::Password => self.password.text(),
			FormField::Instance => self.instance.text(),
			FormField::TokenCommand => self.token_command.text(),
		}
	}

	/// The ssh alias chosen, if the Where select is on one.
	fn ssh(&self) -> Option<String> {
		(self.where_ != WHERE_LOCAL && self.where_ != WHERE_DIRECT).then(|| self.where_.clone())
	}

	/// Whether the host field is part of the form: not when a container's own address is used.
	fn shows_host(&self) -> bool {
		self.container.text().trim().is_empty()
	}

	/// The fields the keys visit with Tab, in order.
	fn tab_stops(&self) -> Vec<FormField> {
		let mut v = Vec::new();
		if self.shows_host() {
			v.push(FormField::Host);
		}
		v.extend([FormField::Name, FormField::Port]);
		if self.mssql() {
			v.push(FormField::Instance);
		}
		v.push(FormField::Database);
		if self.shows_user() {
			v.push(FormField::User);
		}
		if self.mssql() {
			if self.auth == Auth::Entra {
				v.push(FormField::TokenCommand);
			}
		} else {
			v.push(FormField::Container);
		}
		if matches!(self.test, TestState::NeedPassword { .. }) {
			v.push(FormField::Password);
		}
		v
	}

	/// The connection the form describes, or what is wrong with it.
	fn to_connection(&self) -> Result<Connection, (Option<String>, String)> {
		let container = Some(self.container.text().trim().to_owned()).filter(|c| !c.is_empty() && !self.mssql());
		let host = if container.is_some() {
			"localhost".to_owned()
		} else {
			Some(self.host.text().trim().to_owned()).filter(|h| !h.is_empty()).unwrap_or_else(|| "localhost".to_owned())
		};
		let port_text = self.port.text();
		let port: u16 = port_text
			.trim()
			.parse::<u16>()
			.ok()
			.filter(|p| *p != 0)
			.ok_or_else(|| (Some("port".to_owned()), "port must be a number from 1 to 65535".to_owned()))?;
		let mssql = self.mssql();
		let some = |b: &TextBuf| Some(b.text().trim().to_owned()).filter(|t| !t.is_empty());
		let c = Connection {
			name: self.name.text().trim().to_owned(),
			kind: self.kind,
			ssh: self.ssh(),
			host,
			port,
			database: self.database.text().trim().to_owned(),
			user: if self.shows_user() { self.user.text().trim().to_owned() } else { String::new() },
			read_only: self.read_only,
			sslmode: if mssql { SslMode::Prefer } else { self.sslmode },
			container,
			instance: if mssql { some(&self.instance) } else { None },
			auth: mssql.then_some(self.auth),
			encrypt: mssql.then_some(self.encrypt),
			trust_server_certificate: mssql.then_some(self.trust),
			token_command: if mssql && self.auth == Auth::Entra { some(&self.token_command) } else { None },
		};
		connedit::check(&c)?;
		Ok(c)
	}

	/// What changed under a result: it no longer says anything about the form.
	fn touched(&mut self) {
		self.generation += 1;
		self.test = TestState::Idle;
		self.bad = None;
		self.error = None;
	}
}

fn with(mut b: TextBuf, text: &str) -> TextBuf {
	b.insert(text);
	b
}

/// The Where select's options: the aliases, then this machine and a typed host.
fn where_options(hosts: &[String]) -> Vec<(String, String)> {
	let mut v: Vec<(String, String)> = hosts.iter().map(|h| (h.clone(), h.clone())).collect();
	v.push((WHERE_LOCAL.to_owned(), "This machine (no ssh)".to_owned()));
	v.push((WHERE_DIRECT.to_owned(), "Direct host…".to_owned()));
	v
}

/// The state of the add and manage screens. Standalone (`tern-db add`) it is the whole program; embedded it is shown
/// by the window in place of itself (DEC-029): the window gives it its keys and messages and asks it for its page.
pub struct Ui {
	path: PathBuf,
	conns: Vec<Connection>,
	load_error: Option<String>,
	hosts: Vec<String>,
	screen: Screen,
	/// The program started on the form: leaving it leaves the program.
	form_only: bool,
	// The list.
	sel: Option<String>,
	confirm_delete: Option<String>,
	tests: HashMap<String, ListTest>,
	notice: Option<String>,
	// The form.
	form: Form,
	/// A connection was just saved: the card offers to open it.
	saved: Option<String>,
	events: Sender<UiEvent>,
	inbox: Receiver<UiEvent>,
	waker: Option<Waker>,
	focus: Option<FocusReq>,
	/// The person is done: leave the screen.
	pub quit: bool,
	/// The person chose Open: show this connection next.
	pub open_after: Option<String>,
}

impl Ui {
	/// The screen for `start`, reading and writing the connections file `path`; `hosts` are the ssh aliases to offer.
	pub fn new(path: PathBuf, waker: Option<Waker>, start: &Start, hosts: Vec<String>) -> Self {
		let (events, inbox) = channel();
		let mut ui = Self {
			path,
			conns: Vec::new(),
			load_error: None,
			hosts,
			screen: Screen::List,
			form_only: !matches!(start, Start::Manage),
			sel: None,
			confirm_delete: None,
			tests: HashMap::new(),
			notice: None,
			form: Form::new(),
			saved: None,
			events,
			inbox,
			waker,
			focus: None,
			quit: false,
			open_after: None,
		};
		ui.reload();
		match start {
			Start::Add => ui.open_form(None),
			Start::Edit(name) => ui.open_form(Some(name.clone())),
			Start::Manage => {}
		}
		ui
	}

	/// Acts on what the screen's threads (discovery, tests) have reported.
	pub fn drain(&mut self) {
		while let Ok(e) = self.inbox.try_recv() {
			self.on_event(e);
		}
	}

	/// Where the keys go after the next render, as a node id (`None` inside: nowhere); asked once.
	pub fn take_focus(&mut self) -> Option<Option<String>> {
		self.focus.take().map(|f| match f {
			FocusReq::Field(f) => Some(f.id()),
			FocusReq::Blur => None,
		})
	}

	/// Reads the file again.
	fn reload(&mut self) {
		match config::load(&self.path) {
			Ok(c) => {
				self.conns = c;
				self.load_error = None;
			}
			Err(e) => {
				self.conns.clear();
				self.load_error = Some(e.to_string());
			}
		}
		if self.sel.as_ref().is_none_or(|s| !self.conns.iter().any(|c| &c.name == s)) {
			self.sel = self.conns.first().map(|c| c.name.clone());
		}
	}

	fn open_form(&mut self, editing: Option<String>) {
		self.form = match editing.as_deref().and_then(|n| self.conns.iter().find(|c| c.name == n)) {
			Some(c) => Form::of(c),
			None => Form::new(),
		};
		// An alias that is not in `~/.ssh/config` itself (an `Include`d file we could not read) is still a choice.
		if let Some(alias) = self.form.ssh()
			&& !self.hosts.contains(&alias)
		{
			self.hosts.insert(0, alias);
		}
		if self.hosts.is_empty() && self.form.editing.is_none() {
			self.form.where_ = WHERE_LOCAL.to_owned();
		}
		self.form.focus = FormField::Name;
		self.saved = None;
		self.screen = Screen::Form;
		self.focus = Some(FocusReq::Field(self.form.focus));
	}

	// ---- messages -----------------------------------------------------------------------------------------

	/// Acts on a message of the page.
	pub fn update(&mut self, msg: Msg) {
		match msg {
			Msg::Focus(f) => {
				self.form.focus = f;
				self.form.zone = Zone::Fields;
				self.focus = Some(FocusReq::Field(f));
			}
			Msg::Edit(f, from, to, text, cursor, len) => {
				let changed = self.form.buf(f).apply_edit(from, to, &text, cursor, len);
				if changed && f != FormField::Password && (from != to || !text.is_empty()) {
					self.form.touched();
				}
			}
			Msg::Undo(f) => {
				self.form.buf(f).undo();
				if f != FormField::Password {
					self.form.touched();
				}
			}
			Msg::KindChange(v) => {
				self.form.set_kind(if v == "mssql" { Kind::Mssql } else { Kind::Postgres });
			}
			Msg::AuthChange(v) => {
				self.form.auth = match v.as_str() {
					"windows" => Auth::Windows,
					"entra" => Auth::Entra,
					_ => Auth::Sql,
				};
				self.form.touched();
			}
			Msg::EncryptChange(v) => {
				self.form.encrypt = match v.as_str() {
					"on" => Encrypt::On,
					"off" => Encrypt::Off,
					_ => Encrypt::Required,
				};
				self.form.touched();
			}
			Msg::Trust(on) => {
				self.form.trust = on;
				self.form.touched();
			}
			Msg::WhereChange(v) => self.set_where(v),
			Msg::WhereToggle(open) => self.form.where_open = open,
			Msg::SslChange(v) => {
				self.form.sslmode = match v.as_str() {
					"disable" => SslMode::Disable,
					"require" => SslMode::Require,
					_ => SslMode::Prefer,
				};
				self.form.touched();
			}
			Msg::ReadOnly(on) => self.form.read_only = on,
			Msg::Remember(on) => self.form.remember = on,
			Msg::Discover => self.discover(),
			Msg::Pick(item) => {
				if let Some(i) = item.rsplit('.').next().and_then(|n| n.parse::<usize>().ok()) {
					self.form.found_sel = i;
					self.pick();
				}
			}
			Msg::Test => self.test(),
			Msg::Save => self.save(),
			Msg::Cancel => self.cancel(),
			Msg::OpenNow => {
				let name = self.saved.clone().or_else(|| self.sel.clone());
				if let Some(n) = name {
					self.open_after = Some(n);
					self.quit = true;
				}
			}
			Msg::AddAnother => self.open_form(None),
			Msg::Select(id) => {
				if let Some(i) = id.strip_prefix('r').and_then(|n| n.parse::<usize>().ok()) {
					self.sel = self.conns.get(i).map(|c| c.name.clone());
				}
			}
			Msg::Add => self.open_form(None),
			Msg::EditSel => {
				if let Some(n) = self.sel.clone() {
					self.open_form(Some(n));
				}
			}
			Msg::Duplicate => self.duplicate(),
			Msg::DeleteAsk => self.confirm_delete = self.sel.clone(),
			Msg::DeleteYes => self.delete(),
			Msg::DeleteNo => self.confirm_delete = None,
			Msg::TestSel => self.test_selected(),
			Msg::Quit => self.quit = true,
		}
	}

	fn set_where(&mut self, v: String) {
		if self.form.where_ != v {
			self.form.where_ = v;
			self.form.found = Found::Idle;
			self.form.touched();
		}
		self.form.where_open = false;
		if self.form.where_ == WHERE_DIRECT {
			self.form.focus = FormField::Host;
			self.focus = Some(FocusReq::Field(FormField::Host));
		}
	}

	fn cancel(&mut self) {
		if self.saved.take().is_some() || self.screen == Screen::List || self.form_only {
			if self.screen == Screen::Form && !self.form_only {
				self.screen = Screen::List;
			} else {
				self.quit = true;
			}
			return;
		}
		self.screen = Screen::List;
		self.focus = Some(FocusReq::Blur);
	}

	/// Asks the host what PostgreSQL servers it has.
	fn discover(&mut self) {
		if (self.form.where_ == WHERE_DIRECT && !self.form.mssql()) || matches!(self.form.found, Found::Running) {
			return;
		}
		self.form.found = Found::Running;
		self.form.generation += 1;
		let generation = self.form.generation;
		if self.form.mssql() {
			// Azure through `az`, and the host's instances through SQL Browser (not through an ssh tunnel: UDP).
			let host = self.form.ssh().is_none().then(|| self.form.host.text().trim().to_owned());
			let (tx, waker) = (self.events.clone(), self.waker.clone());
			std::thread::spawn(move || {
				let result = discover_mssql::search(host.as_deref());
				let _ = tx.send(UiEvent::MsDiscovered(generation, result));
				if let Some(w) = waker {
					w.wake();
				}
			});
			return;
		}
		let exec = Exec::new(self.form.ssh());
		let (tx, waker) = (self.events.clone(), self.waker.clone());
		std::thread::spawn(move || {
			let result =
				exec.run(&discover::discovery_script()).map(|out| discover::parse(&out)).map_err(|e| e.to_string());
			let _ = tx.send(UiEvent::Discovered(generation, result));
			if let Some(w) = waker {
				w.wake();
			}
		});
	}

	/// Fills the form from the server picked in the found list.
	fn pick(&mut self) {
		if let Found::Mssql(d) = &self.form.found {
			let Some(found) = d.found.get(self.form.found_sel) else { return };
			let p = found.prefill.clone();
			let taken: Vec<String> =
				self.conns.iter().map(|c| c.name.clone()).filter(|n| Some(n) != self.form.editing.as_ref()).collect();
			let f = &mut self.form;
			f.name = with(TextBuf::single_line(), &discover::unique_name(&p.name, &taken));
			f.host = with(TextBuf::single_line(), &p.host);
			f.port = with(TextBuf::single_line(), &p.port.to_string());
			f.instance = with(TextBuf::single_line(), p.instance.as_deref().unwrap_or_default());
			f.database = with(TextBuf::single_line(), &p.database);
			f.auth = p.auth;
			f.user.clear();
			f.read_only = true;
			f.touched();
			f.zone = Zone::Fields;
			f.focus = FormField::Name;
			self.focus = Some(FocusReq::Field(FormField::Name));
			return;
		}
		let Found::Done(d) = &self.form.found else { return };
		let Some(server) = d.servers.get(self.form.found_sel) else { return };
		let p = server.prefill(self.form.ssh().as_deref());
		let taken: Vec<String> =
			self.conns.iter().map(|c| c.name.clone()).filter(|n| Some(n) != self.form.editing.as_ref()).collect();
		let f = &mut self.form;
		f.name = with(TextBuf::single_line(), &discover::unique_name(&p.name, &taken));
		f.host = with(TextBuf::single_line(), &p.host);
		f.port = with(TextBuf::single_line(), &p.port.to_string());
		f.database = with(TextBuf::single_line(), &p.database);
		f.user = with(TextBuf::single_line(), &p.user);
		f.container = with(TextBuf::single_line(), p.container.as_deref().unwrap_or_default());
		f.read_only = true;
		f.touched();
		f.zone = Zone::Fields;
		f.focus = FormField::Name;
		self.focus = Some(FocusReq::Field(FormField::Name));
	}

	/// Tests the connection as the form describes it.
	fn test(&mut self) {
		if matches!(self.form.test, TestState::Running(_)) {
			return;
		}
		self.form.attempted = true;
		let conn = match self.form.to_connection() {
			Ok(c) => c,
			Err(e) => {
				self.form.bad = Some(e);
				return;
			}
		};
		let typed = matches!(self.form.test, TestState::NeedPassword { .. }).then(|| self.form.password.text());
		self.form.test = TestState::Running("Starting…".to_owned());
		self.form.bad = None;
		let generation = self.form.generation;
		let (tx, waker) = (self.events.clone(), self.waker.clone());
		std::thread::spawn(move || {
			let wake = |w: &Option<Waker>| {
				if let Some(w) = w {
					w.wake();
				}
			};
			let mut step = |s: &str| {
				let _ = tx.send(UiEvent::TestStep(generation, s.to_owned()));
				wake(&waker);
			};
			let result = probe::test(&conn, typed.as_deref(), &mut step);
			let _ = tx.send(UiEvent::TestDone(generation, result));
			wake(&waker);
		});
	}

	fn save(&mut self) {
		self.form.attempted = true;
		self.form.error = None;
		let conn = match self.form.to_connection() {
			Ok(c) => c,
			Err(e) => {
				self.form.bad = Some(e);
				return;
			}
		};
		let result = match self.form.editing.clone() {
			Some(old) => connedit::replace(&self.path, &old, &conn),
			None => connedit::append(&self.path, &conn),
		};
		match result {
			Ok(()) => {
				self.reload();
				self.sel = Some(conn.name.clone());
				self.saved = Some(conn.name);
				self.focus = Some(FocusReq::Blur);
			}
			Err(e) => self.form.error = Some(e.to_string()),
		}
	}

	fn duplicate(&mut self) {
		let Some(name) = self.sel.clone() else { return };
		match connedit::duplicate(&self.path, &name) {
			Ok(new) => {
				self.reload();
				self.sel = Some(new.clone());
				self.notice = Some(format!("Copied {name} as {new}"));
			}
			Err(e) => self.notice = Some(e.to_string()),
		}
	}

	fn delete(&mut self) {
		let Some(name) = self.confirm_delete.take() else { return };
		match connedit::delete(&self.path, &name) {
			Ok(()) => {
				self.tests.remove(&name);
				self.reload();
				self.notice = Some(format!("Deleted {name}"));
			}
			Err(e) => self.notice = Some(e.to_string()),
		}
	}

	fn test_selected(&mut self) {
		let Some(c) = self.sel.as_ref().and_then(|n| self.conns.iter().find(|c| &c.name == n)).cloned() else { return };
		if matches!(self.tests.get(&c.name), Some(ListTest::Running)) {
			return;
		}
		self.tests.insert(c.name.clone(), ListTest::Running);
		let (tx, waker) = (self.events.clone(), self.waker.clone());
		std::thread::spawn(move || {
			let result = probe::test(&c, None, &mut |_| {}).map(|(r, _)| r);
			let _ = tx.send(UiEvent::ListTest(c.name.clone(), result));
			if let Some(w) = waker {
				w.wake();
			}
		});
	}

	// ---- results ------------------------------------------------------------------------------------------

	fn on_event(&mut self, e: UiEvent) {
		match e {
			UiEvent::Discovered(g, result) if g == self.form.generation => {
				self.form.found = match result {
					Ok(d) => Found::Done(d),
					Err(why) => Found::Failed(why),
				};
				self.form.found_sel = 0;
				if matches!(&self.form.found, Found::Done(d) if !d.servers.is_empty()) {
					self.form.zone = Zone::Found;
					self.focus = Some(FocusReq::Blur);
				}
			}
			UiEvent::MsDiscovered(g, d) if g == self.form.generation => {
				self.form.found_sel = 0;
				if d.found.is_empty() {
					self.form.found = Found::Mssql(d);
				} else {
					self.form.found = Found::Mssql(d);
					self.form.zone = Zone::Found;
					self.focus = Some(FocusReq::Blur);
				}
			}
			UiEvent::TestStep(g, s) if g == self.form.generation => {
				if matches!(self.form.test, TestState::Running(_)) {
					self.form.test = TestState::Running(s);
				}
			}
			UiEvent::TestDone(g, result) if g == self.form.generation => match result {
				Ok((report, password)) => {
					if self.form.remember
						&& let (Some(pw), Ok(conn)) = (password, self.form.to_connection())
					{
						let note = match secrets::keyring_set(&conn, &pw) {
							Ok(()) => "password stored in the keyring".to_owned(),
							Err(e) => format!("could not store the password in the keyring: {e}"),
						};
						self.notice = Some(note);
					}
					self.form.password.clear();
					self.form.test = TestState::Ok(report);
				}
				Err(Failure::NeedPassword { rejected }) => {
					self.form.password.clear();
					self.form.test = TestState::NeedPassword { rejected };
					self.form.focus = FormField::Password;
					self.focus = Some(FocusReq::Field(FormField::Password));
				}
				Err(Failure::Other(why)) => self.form.test = TestState::Failed(why),
			},
			UiEvent::ListTest(name, result) => {
				self.tests.insert(
					name,
					match result {
						Ok(r) => ListTest::Ok(r),
						Err(Failure::NeedPassword { .. }) => ListTest::NeedPassword,
						Err(Failure::Other(why)) => ListTest::Failed(why),
					},
				);
			}
			// A result for fields that have changed since.
			UiEvent::Discovered(..) | UiEvent::MsDiscovered(..) | UiEvent::TestStep(..) | UiEvent::TestDone(..) => {}
		}
	}

	// ---- keys ---------------------------------------------------------------------------------------------

	/// Acts on a key.
	pub fn on_key(&mut self, key: &Key) {
		if self.screen == Screen::List {
			self.list_key(key);
		} else {
			self.form_key(key);
		}
	}

	fn list_key(&mut self, key: &Key) {
		if self.confirm_delete.is_some() {
			if key.is("enter") {
				self.update(Msg::DeleteYes);
			} else if key.is("escape") {
				self.update(Msg::DeleteNo);
			}
			return;
		}
		let idx = self.sel.as_ref().and_then(|n| self.conns.iter().position(|c| &c.name == n));
		match key.name.as_str() {
			"down" | "j" if !key.alt => {
				let i = idx.map_or(0, |i| (i + 1).min(self.conns.len().saturating_sub(1)));
				self.sel = self.conns.get(i).map(|c| c.name.clone());
			}
			"up" | "k" if !key.alt => {
				let i = idx.map_or(0, |i| i.saturating_sub(1));
				self.sel = self.conns.get(i).map(|c| c.name.clone());
			}
			"enter" | "e" => self.update(Msg::EditSel),
			"a" | "n" => self.update(Msg::Add),
			"d" => self.update(Msg::Duplicate),
			"x" | "delete" => self.update(Msg::DeleteAsk),
			"t" => self.update(Msg::TestSel),
			"o" => self.update(Msg::OpenNow),
			"escape" | "q" => self.quit = true,
			_ => {}
		}
		if chord(key, "q") {
			self.quit = true;
		}
	}

	fn form_key(&mut self, key: &Key) {
		if self.saved.is_some() {
			if key.is("enter") {
				self.update(Msg::OpenNow);
			} else if key.is("escape") {
				self.update(Msg::Cancel);
			}
			return;
		}
		if self.form.where_open {
			self.where_key(key);
			return;
		}
		if chord(key, "s") {
			self.update(Msg::Save);
		} else if alt(key, "t") {
			self.update(Msg::Test);
		} else if alt(key, "d") {
			self.update(Msg::Discover);
		} else if alt(key, "w") {
			let opts = where_options(&self.hosts);
			self.form.where_active = opts.iter().position(|(v, _)| *v == self.form.where_).unwrap_or(0);
			self.form.where_open = true;
		} else if chord(key, "q") {
			self.quit = true;
		} else if self.form.zone == Zone::Found {
			self.found_key(key);
		} else if key.is("escape") {
			self.update(Msg::Cancel);
		} else if key.is("tab") || key.is("shift+tab") {
			let stops = self.form.tab_stops();
			let at = stops.iter().position(|f| *f == self.form.focus).unwrap_or(0);
			let next = if key.shift { (at + stops.len() - 1) % stops.len() } else { (at + 1) % stops.len() };
			self.form.focus = stops[next];
			self.focus = Some(FocusReq::Field(stops[next]));
		} else if key.is("enter") {
			match self.form.focus {
				FormField::Password => self.update(Msg::Test),
				_ => self.update(Msg::Save),
			}
		} else {
			let field = self.form.focus;
			let before = self.form.text(field);
			edit_keys(self.form.buf(field), key, false);
			if field != FormField::Password && self.form.text(field) != before {
				self.form.touched();
			}
		}
	}

	fn found_key(&mut self, key: &Key) {
		let n = match &self.form.found {
			Found::Done(d) => d.servers.len(),
			Found::Mssql(d) => d.found.len(),
			_ => 0,
		};
		match key.name.as_str() {
			"down" | "j" => self.form.found_sel = (self.form.found_sel + 1).min(n.saturating_sub(1)),
			"up" | "k" => self.form.found_sel = self.form.found_sel.saturating_sub(1),
			"enter" => self.pick(),
			"escape" | "tab" => {
				self.form.zone = Zone::Fields;
				self.focus = Some(FocusReq::Field(self.form.focus));
			}
			_ => {}
		}
	}

	fn where_key(&mut self, key: &Key) {
		let opts = where_options(&self.hosts);
		match key.name.as_str() {
			"down" => self.form.where_active = (self.form.where_active + 1).min(opts.len() - 1),
			"up" => self.form.where_active = self.form.where_active.saturating_sub(1),
			"enter" => {
				let v = opts[self.form.where_active.min(opts.len() - 1)].0.clone();
				self.set_where(v);
			}
			"escape" => self.form.where_open = false,
			_ => {}
		}
	}

	// ---- the page -----------------------------------------------------------------------------------------

	/// The page.
	pub fn view(&self) -> View<Wire> {
		let main: Vec<Node<Wire>> = match self.screen {
			Screen::List => vec![self.list_head().into(), self.list_body()],
			Screen::Form => vec![self.form_head().into(), self.form_body()],
		};
		let mut dock: Vec<Node<Wire>> = Vec::new();
		if let Some(name) = &self.confirm_delete {
			dock.push(
				ui::card()
					.key("confirm")
					.tone("error")
					.icon("trash")
					.head(format!("Delete {name}?"))
					.meta("its block is removed from connections.toml; your comments elsewhere stay")
					.end(
						ui::row()
							.key("end")
							.gap("sm")
							.child(
								ui::button("Cancel")
									.key("no")
									.variant("quiet")
									.keys(["esc"])
									.on_click(Msg::DeleteNo.into()),
							)
							.child(
								ui::button("Delete")
									.key("yes")
									.variant("danger")
									.keys(["enter"])
									.on_click(Msg::DeleteYes.into()),
							),
					)
					.into(),
			);
		}
		dock.push(self.legend().into());
		View::new().main(main).dock(ui::col().key("dock").children(dock))
	}

	fn legend(&self) -> ui::Row<Wire> {
		let key = |k: &str| ui::span(k.to_owned()).style("key");
		let muted = |t: &str| ui::span(t.to_owned()).style("muted");
		let keys = match self.screen {
			Screen::List => spans![
				key("↑↓"),
				muted(" choose  "),
				key("enter"),
				muted(" edit  "),
				key("a"),
				muted(" add  "),
				key("d"),
				muted(" duplicate  "),
				key("x"),
				muted(" delete  "),
				key("t"),
				muted(" test  "),
				key("o"),
				muted(" open  "),
				key("esc"),
				muted(" quit")
			],
			Screen::Form if self.saved.is_some() => {
				spans![key("enter"), muted(" open now  "), key("esc"), muted(" done")]
			}
			Screen::Form if self.form.zone == Zone::Found => {
				spans![
					key("↑↓"),
					muted(" choose  "),
					key("enter"),
					muted(" fill the form  "),
					key("esc"),
					muted(" fields")
				]
			}
			Screen::Form => spans![
				key("tab"),
				muted(" next field  "),
				key("alt+w"),
				muted(" where  "),
				key("alt+d"),
				muted(" discover  "),
				key("alt+t"),
				muted(" test  "),
				key("ctrl+s"),
				muted(" save  "),
				key("esc"),
				muted(" cancel")
			],
		};
		let note = match (&self.screen, &self.form.test) {
			(Screen::Form, TestState::Failed(_)) => "the last test failed",
			_ => "",
		};
		ui::row().key("legend").justify("between").align("center").child(ui::text(keys).key("keys")).child(
			ui::text(spans![ui::span(self.notice.clone().unwrap_or_else(|| note.to_owned())).style("muted")])
				.key("note"),
		)
	}

	// ---- the list -----------------------------------------------------------------------------------------

	fn list_head(&self) -> ui::Row<Wire> {
		let have = self.sel.is_some();
		let gate = |b: ui::Button<Wire>| if have { b } else { b.disabled("Choose a connection") };
		let mut actions = ui::row().key("actions").gap("sm").align("center");
		actions = actions
			.child(gate(ui::button("Edit").key("edit").keys(["enter"]).on_click(Msg::EditSel.into())))
			.child(gate(ui::button("Duplicate").key("dup").keys(["d"]).on_click(Msg::Duplicate.into())))
			.child(gate(ui::button("Delete").key("del").icon("trash").keys(["x"]).on_click(Msg::DeleteAsk.into())))
			.child(gate(ui::button("Test").key("test").keys(["t"]).on_click(Msg::TestSel.into())))
			.child(gate(ui::button("Open").key("open").keys(["o"]).on_click(Msg::OpenNow.into())))
			.child(
				ui::button("Add connection")
					.key("add")
					.icon("plus")
					.variant("primary")
					.keys(["a"])
					.on_click(Msg::Add.into()),
			);
		ui::row()
			.key("head")
			.justify("between")
			.align("center")
			.child(ui::text(spans![
				ui::span("Database connections").style("title"),
				ui::span(format!("   {}", crate::export::shorten_home(&self.path))).style("muted")
			]))
			.child(actions)
	}

	fn list_body(&self) -> Node<Wire> {
		let mut body = ui::col().key("body").gap("md");
		if let Some(e) = &self.load_error {
			body = body.child(
				ui::card()
					.key("bad")
					.tone("error")
					.icon("warn")
					.head("The configuration cannot be read")
					.meta(e.clone()),
			);
		}
		if self.conns.is_empty() && self.load_error.is_none() {
			body = body.child(ui::empty("No connections yet").key("none").icon("database").text(spans![
				"Press ",
				ui::span("a").style("key"),
				" to add one: tern-db can look for PostgreSQL servers on your ssh hosts."
			]));
		}
		if !self.conns.is_empty() {
			let mut table = ui::table()
				.key("table")
				.selectable(true)
				.on_select(|i| Msg::Select(i.to_owned()).into())
				.on_activate(|_| Msg::EditSel.into());
			if let Some(i) = self.sel.as_ref().and_then(|n| self.conns.iter().position(|c| &c.name == n)) {
				table = table.selected(format!("r{i}"));
			}
			table = table
				.col(Column::new("name", "Name").grow(1.0))
				.col(Column::new("where", "Where").grow(1.0))
				.col(Column::new("db", "Database · user").mono(true))
				.col(Column::new("mode", "Mode"))
				.col(Column::new("test", "Test").grow(1.0));
			for (i, c) in self.conns.iter().enumerate() {
				let (test, tone) = match self.tests.get(&c.name) {
					None => (String::new(), "muted"),
					Some(ListTest::Running) => ("testing…".to_owned(), "muted"),
					Some(ListTest::Ok(r)) => {
						(format!("{} · {} databases", probe::short_version(&r.version), r.databases.len()), "accent")
					}
					Some(ListTest::NeedPassword) => ("needs a password: Edit, then Test".to_owned(), "warn"),
					Some(ListTest::Failed(why)) => (first_line(why), "error"),
				};
				table = table.row(
					TableRow::new(format!("r{i}"))
						.cell("name", spans![ui::span(c.name.clone()).style("strong")])
						.cell("where", spans![where_text(c)])
						.cell("db", spans![format!("{} · {}", c.database, c.user)])
						.cell("mode", spans![if c.read_only { "read-only" } else { "read-write" }])
						.cell("test", spans![ui::span(test).style(tone)]),
				);
			}
			body = body.child(table);
		}
		body.into()
	}

	// ---- the form -----------------------------------------------------------------------------------------

	fn form_head(&self) -> ui::Row<Wire> {
		let title = match &self.form.editing {
			Some(n) => format!("Edit {n}"),
			None => "Add a database connection".to_owned(),
		};
		let mut actions = ui::row().key("actions").gap("sm").align("center");
		if self.saved.is_none() {
			actions = actions
				.child(ui::button("Cancel").key("cancel").variant("quiet").keys(["esc"]).on_click(Msg::Cancel.into()))
				.child(
					ui::button("Save").key("save").variant("primary").keys(["ctrl", "s"]).on_click(Msg::Save.into()),
				);
		}
		ui::row()
			.key("head")
			.justify("between")
			.align("center")
			.child(ui::text(spans![
				ui::span(title).style("title"),
				ui::span(format!("   {}", crate::export::shorten_home(&self.path))).style("muted")
			]))
			.child(actions)
	}

	fn form_body(&self) -> Node<Wire> {
		let f = &self.form;
		let mut body = ui::col().key("left").gap("md").grow(1.4).min(Bound::w(Extent::Ch(40.0)));
		if let Some(name) = &self.saved {
			return ui::col()
				.key("body")
				.gap("md")
				.child(
					ui::card()
						.key("saved")
						.tone("success")
						.icon("check")
						.head(format!("Saved {name}"))
						.meta(crate::export::shorten_home(&self.path))
						.end(
							ui::row()
								.key("end")
								.gap("sm")
								.child(
									ui::button("Done")
										.key("done")
										.variant("quiet")
										.keys(["esc"])
										.on_click(Msg::Cancel.into()),
								)
								.child(ui::button("Add another").key("another").on_click(Msg::AddAnother.into()))
								.child(
									ui::button("Open now")
										.key("open")
										.variant("primary")
										.keys(["enter"])
										.on_click(Msg::OpenNow.into()),
								),
						)
						.child(
							ui::text(spans![
								ui::span("Open now replaces this screen with the connection.").style("muted")
							])
							.key("what"),
						),
				)
				.into();
		}
		// Server type.
		body = body.child(
			ui::field("Server type").key("f_kind").child(
				ui::select()
					.key("in")
					.value(f.kind.key())
					.option(SelectOption::new("postgres", Kind::Postgres.label()))
					.option(SelectOption::new("mssql", Kind::Mssql.label()))
					.on_change(|c| Msg::KindChange(c.value.as_str().unwrap_or("postgres").to_owned()).into()),
			),
		);
		// Where.
		let mut select = ui::select()
			.key("in")
			.value(f.where_.clone())
			.open(f.where_open)
			.active(where_options(&self.hosts).get(f.where_active).map_or_else(String::new, |(v, _)| v.clone()));
		for (i, (value, label)) in where_options(&self.hosts).into_iter().enumerate() {
			let mut o = SelectOption::new(value, label);
			o.group = Some(if i < self.hosts.len() { "ssh hosts" } else { "other" }.to_owned());
			select = select.option(o);
		}
		select = select
			.on_change(|c| Msg::WhereChange(c.value.as_str().unwrap_or_default().to_owned()).into())
			.on_toggle(|o| Msg::WhereToggle(o).into());
		body = body.child(
			ui::field("Where")
				.key("f_where")
				.hint(if self.hosts.is_empty() {
					"No Host aliases found in ~/.ssh/config".to_owned()
				} else {
					"The ssh host the database is reached through (from ~/.ssh/config), or this machine".to_owned()
				})
				.child(select),
		);
		// Discovery.
		if f.where_ != WHERE_DIRECT || f.mssql() {
			body = body.child(self.discovery());
		}
		// The fields.
		if f.shows_host() {
			body = body.child(self.field("host", "Host", self.field_hint(FormField::Host), None));
		}
		if f.mssql() {
			return self.mssql_fields(body);
		}
		body = body
			.child(self.field("name", "Name", Some("how it is listed and opened".to_owned()), Some("name")))
			.child(self.field("port", "Port", None, Some("port")))
			.child(self.field("database", "Database", None, Some("database")))
			.child(self.field("user", "User", None, Some("user")))
			.child(self.field(
				"container",
				"Container",
				Some("only for a server with no published port: its address is looked up on the host at every connect".to_owned()),
				Some("container"),
			))
			.child(
				ui::switch("Read-only")
					.key("readonly")
					.hint("Every statement runs in a READ ONLY transaction. Writes can be allowed per session later.")
					.on(f.read_only)
					.on_change(|c| Msg::ReadOnly(c.value.as_bool().unwrap_or(true)).into()),
			)
			.child(
				ui::field("TLS").key("f_ssl").child(
					ui::select()
						.key("in")
						.value(match f.sslmode {
							SslMode::Prefer => "prefer",
							SslMode::Disable => "disable",
							SslMode::Require => "require",
						})
						.option(SelectOption::new("prefer", "prefer"))
						.option(SelectOption::new("disable", "disable"))
						.option(SelectOption::new("require", "require"))
						.on_change(|c| Msg::SslChange(c.value.as_str().unwrap_or("prefer").to_owned()).into()),
				),
			);
		if let Some(e) = &f.error {
			body = body.child(ui::card().key("error").tone("error").icon("warn").head("Not saved").meta(e.clone()));
		}
		let right = ui::col().key("right").gap("md").grow(1.0).min(Bound::w(Extent::Ch(40.0))).child(self.test_card());
		ui::row().key("body").gap("lg").align("start").child(body).child(right).into()
	}

	/// The rest of the form for SQL Server: instance, login method, encryption.
	fn mssql_fields(&self, mut body: ui::Col<Wire>) -> Node<Wire> {
		let f = &self.form;
		body = body
			.child(self.field("name", "Name", Some("how it is listed and opened".to_owned()), Some("name")))
			.child(self.field("port", "Port", Some("1433 unless the instance listens elsewhere".to_owned()), Some("port")))
			.child(self.field(
				"instance",
				"Instance",
				Some("a named instance (SQLEXPRESS): its port is looked up through SQL Browser, so the port stays 1433".to_owned()),
				Some("instance"),
			))
			.child(self.field(
				"database",
				"Database",
				Some("empty: the login's default database; the sidebar lists every database anyway".to_owned()),
				Some("database"),
			))
			.child(
				ui::field("Login").key("f_auth").child(
					ui::select()
						.key("in")
						.value(f.auth.key())
						.option(SelectOption::new("sql", "SQL login (user and password)"))
						.option(SelectOption::new("windows", "Windows (SSPI, on Windows)"))
						.option(SelectOption::new("entra", "Microsoft Entra (token from az)"))
						.on_change(|c| Msg::AuthChange(c.value.as_str().unwrap_or("sql").to_owned()).into()),
				),
			);
		if f.shows_user() {
			let hint = if f.auth == Auth::Windows {
				"DOMAIN\\user with a password; empty for the current Windows user"
			} else {
				"the SQL login"
			};
			body = body.child(self.field("user", "User", Some(hint.to_owned()), Some("user")));
		}
		if f.auth == Auth::Entra {
			body = body.child(self.field(
				"token_command",
				"Token command",
				Some(format!("prints an access token; empty: {}", config::default_token_command())),
				Some("token_command"),
			));
		}
		body = body
			.child(
				ui::field("Encryption").key("f_encrypt").child(
					ui::select()
						.key("in")
						.value(f.encrypt.key())
						.option(SelectOption::new("required", "required"))
						.option(SelectOption::new("on", "on (when the server offers it)"))
						.option(SelectOption::new("off", "off (login only; Azure refuses)"))
						.on_change(|c| Msg::EncryptChange(c.value.as_str().unwrap_or("required").to_owned()).into()),
				),
			)
			.child(
				ui::switch("Trust the server certificate")
					.key("trust")
					.hint("Skips checking the certificate: for a server with a self-signed one")
					.on(f.trust)
					.on_change(|c| Msg::Trust(c.value.as_bool().unwrap_or(false)).into()),
			)
			.child(
				ui::switch("Read-only")
					.key("readonly")
					.hint("SQL Server cannot enforce this: statements are read first and run in BEGIN TRAN … ROLLBACK. For real protection log in as a read-only user.")
					.on(f.read_only)
					.on_change(|c| Msg::ReadOnly(c.value.as_bool().unwrap_or(true)).into()),
			);
		if let Some(e) = &f.error {
			body = body.child(ui::card().key("error").tone("error").icon("warn").head("Not saved").meta(e.clone()));
		}
		let right = ui::col().key("right").gap("md").grow(1.0).min(Bound::w(Extent::Ch(40.0))).child(self.test_card());
		ui::row().key("body").gap("lg").align("start").child(body).child(right).into()
	}

	fn field_hint(&self, f: FormField) -> Option<String> {
		match f {
			FormField::Host => Some(
				if self.form.where_ == WHERE_DIRECT {
					"the database host, from this machine"
				} else {
					"as the ssh host (or this machine) sees it"
				}
				.to_owned(),
			),
			_ => None,
		}
	}

	/// One labelled text field. `name` is the configuration field its error would name.
	fn field(&self, key: &str, label: &str, hint: Option<String>, config_field: Option<&str>) -> Node<Wire> {
		let ff = FormField::ALL.iter().copied().find(|f| f.key() == key).unwrap_or(FormField::Name);
		let buf = match ff {
			FormField::Host => &self.form.host,
			FormField::Name => &self.form.name,
			FormField::Port => &self.form.port,
			FormField::Database => &self.form.database,
			FormField::User => &self.form.user,
			FormField::Container => &self.form.container,
			FormField::Password => &self.form.password,
			FormField::Instance => &self.form.instance,
			FormField::TokenCommand => &self.form.token_command,
		};
		let mut field = ui::field(label.to_owned()).key(format!("f_{key}"));
		if let Some(h) = hint {
			field = field.hint(h);
		}
		let mssql = self.form.mssql();
		let required = match ff {
			FormField::Name => true,
			FormField::Database => !mssql,
			FormField::User => !mssql || self.form.auth == Auth::Sql,
			_ => false,
		};
		if let Some((at, message)) = &self.form.bad
			&& (at.as_deref() == config_field || (at.is_none() && ff == FormField::Name && false))
			&& self.form.attempted
		{
			field = field.error(message.clone());
		} else if required && self.form.attempted && buf.text().trim().is_empty() {
			field = field.error("required".to_owned());
		}
		field
			.child(
				ui::input()
					.key("in")
					.text(buf.text())
					.cursor(buf.cursor_utf16())
					.mono(matches!(
						ff,
						FormField::Host
							| FormField::Port
							| FormField::Container
							| FormField::Instance
							| FormField::TokenCommand
					))
					.aria(label.to_owned())
					.on_focus(Msg::Focus(ff).into())
					.on_edit(move |e| Msg::Edit(ff, e.from, e.to, e.text.clone(), e.cursor, e.len).into())
					.on_undo(Msg::Undo(ff).into()),
			)
			.into()
	}

	fn discovery(&self) -> Node<Wire> {
		let f = &self.form;
		let mut col = ui::col().key("found").gap("sm");
		let label = if f.mssql() {
			"Look for Azure SQL and SQL Server instances"
		} else if f.ssh().is_some() {
			"Look for PostgreSQL on this host"
		} else {
			"Look for PostgreSQL on this machine"
		};
		let mut button =
			ui::button(label).key("discover").icon("search").keys(["alt", "d"]).on_click(Msg::Discover.into());
		let status = match &f.found {
			Found::Idle => String::new(),
			Found::Running => {
				button = button.busy(true);
				"asking the host…".to_owned()
			}
			Found::Done(d) => format!(
				"{} server{} found{}",
				d.servers.len(),
				if d.servers.len() == 1 { "" } else { "s" },
				d.runtime.as_ref().map_or_else(String::new, |r| format!(" ({r})"))
			),
			Found::Mssql(d) => format!(
				"{} found",
				if d.found.len() == 1 { "1 server".to_owned() } else { format!("{} servers", d.found.len()) }
			),
			Found::Failed(_) => "could not ask the host".to_owned(),
		};
		col = col.child(
			ui::row()
				.key("ask")
				.gap("sm")
				.align("center")
				.child(button)
				.child(ui::text(spans![ui::span(status).style("muted")]).key("status")),
		);
		match &f.found {
			Found::Mssql(d) => {
				for (i, note) in d.notes.iter().enumerate() {
					col = col.child(ui::text(spans![ui::span(note.clone()).style("muted")]).key(format!("note{i}")));
				}
				if d.found.is_empty() {
					col = col.child(ui::empty("No SQL Server found").key("none").icon("database"));
				} else {
					let mut list = ui::list()
						.key("servers")
						.on_select(|i| Msg::Pick(i.to_owned()).into())
						.on_activate(|i| Msg::Pick(i.to_owned()).into());
					if f.zone == Zone::Found {
						list = list.selected(format!("main.body.left.found.servers.{}", f.found_sel));
					}
					for (i, s) in d.found.iter().enumerate() {
						list = list.child(
							ui::item(spans![ui::span(s.title.clone()).style("strong")])
								.key(i)
								.detail(spans![ui::span(s.detail.clone()).style("muted")])
								.icon("database"),
						);
					}
					col = col.child(list);
				}
			}
			Found::Failed(why) => {
				col = col.child(
					ui::card().key("failed").tone("error").icon("warn").head("Discovery failed").meta(why.clone()),
				);
			}
			Found::Done(d) => {
				for e in &d.errors {
					col = col.child(
						ui::card()
							.key(format!("err{}", e.len()))
							.tone("warning")
							.icon("warn")
							.head("The container engine said")
							.meta(e.clone()),
					);
				}
				if d.no_runtime {
					col = col.child(
						ui::text(spans![
							ui::span(
								"Neither docker nor podman is installed there; only PostgreSQL on the host itself is listed."
							)
							.style("muted")
						])
						.key("nort"),
					);
				}
				if d.servers.is_empty() {
					col = col.child(ui::empty("No PostgreSQL servers found").key("none").icon("database"));
				} else {
					let mut list = ui::list()
						.key("servers")
						.on_select(|i| Msg::Pick(i.to_owned()).into())
						.on_activate(|i| Msg::Pick(i.to_owned()).into());
					if f.zone == Zone::Found {
						list = list.selected(format!("main.body.left.found.servers.{}", f.found_sel));
					}
					for (i, s) in d.servers.iter().enumerate() {
						list = list.child(
							ui::item(spans![ui::span(s.title()).style("strong")])
								.key(i)
								.detail(spans![ui::span(format!("{} · {}", s.image(), s.where_())).style("muted")])
								.icon("database"),
						);
					}
					col = col.child(list);
				}
			}
			_ => {}
		}
		col.into()
	}

	fn test_card(&self) -> Node<Wire> {
		let f = &self.form;
		let run = ui::button("Test connection").key("test").keys(["alt", "t"]).on_click(Msg::Test.into());
		let mut card = ui::card().key("test").icon("plug").head("Test connection");
		match &f.test {
			TestState::Idle => {
				card = card.meta("opens the tunnel, logs in and asks the server who it is; nothing is saved").end(run);
				if let Some((_, message)) = &f.bad {
					card =
						card.tone("error").child(ui::text(spans![ui::span(message.clone()).style("error")]).key("bad"));
				}
			}
			TestState::Running(step) => {
				card = card.status("running").meta(step.clone()).end(run.busy(true));
			}
			TestState::NeedPassword { rejected } => {
				card = card
					.icon("lock")
					.head("Password for the test")
					.meta(match (*rejected, f.mssql(), secrets::keyring_unavailable().is_some()) {
						(true, _, _) => "The password was refused.",
						(false, true, true) => "There is no keyring here.",
						(false, false, true) => "Not in ~/.pgpass, and there is no keyring here.",
						(false, true, false) => "Not in the keyring.",
						(false, false, false) => "Not in ~/.pgpass or the keyring.",
					})
					.end(run)
					.child(
						ui::field("Password").key("f_password").child(
							ui::input()
								.key("in")
								.text(f.password.text())
								.cursor(f.password.cursor_utf16())
								.secret(true)
								.placeholder("Password")
								.aria("Password")
								.on_focus(Msg::Focus(FormField::Password).into())
								.on_edit(|e| {
									Msg::Edit(FormField::Password, e.from, e.to, e.text.clone(), e.cursor, e.len).into()
								})
								.on_undo(Msg::Undo(FormField::Password).into()),
						),
					);
				if secrets::keyring_unavailable().is_none() {
					card = card.child(
						ui::switch("Remember in keyring")
							.key("remember")
							.hint("Stored in the Secret Service, never in a file.")
							.on(f.remember)
							.on_change(|c| Msg::Remember(c.value.as_bool().unwrap_or(false)).into()),
					);
				}
				if *rejected {
					card = card.tone("error");
				}
			}
			TestState::Ok(r) => {
				card = card
					.tone("success")
					.icon("check")
					.head(format!("Connected: {}", probe::short_version(&r.version)))
					.meta(format!("{} {}", r.user, r.route))
					.end(run)
					.child({
						let mut kv = ui::kv()
							.key("facts")
							.item("Logged in as", r.user.clone())
							.item("Database", r.database.clone())
							.item("Databases", r.databases.join(", "))
							.item("Server", r.version.lines().next().unwrap_or_default().to_owned());
						if let Some(w) = r.can_write {
							kv = kv.item(
								"Can write",
								if w {
									format!("yes: this login can change data in {}", r.database)
								} else {
									format!("no: this login cannot change data in {}", r.database)
								},
							);
						}
						kv
					});
			}
			TestState::Failed(why) => {
				card = card
					.tone("error")
					.icon("warn")
					.head("The test failed")
					.meta("Saving is still allowed, but this connection did not work when tested.")
					.end(run)
					.child(ui::code(why.clone()).key("why"));
			}
		}
		card.into()
	}
}

/// "via ds1 · localhost:5105", "container wiki-js-db-1 via ds1".
fn where_text(c: &Connection) -> String {
	let route = c.ssh.as_ref().map_or_else(|| "this machine".to_owned(), |a| format!("via {a}"));
	match &c.container {
		Some(name) => format!("container {name} {route}"),
		None => format!("{}:{} {route}", c.host, c.port),
	}
}

fn first_line(text: &str) -> String {
	text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("failed").to_owned()
}

/// Runs the screen until it ends. When the person chose Open, this process is replaced by `tern-db open NAME`.
pub fn run(path: &Path, start: &Start) -> Result<(), tern_sdk::Error> {
	let options =
		Options::new().app("tern-db").version(env!("CARGO_PKG_VERSION")).feature(feature::EDIT).feature(feature::UNDO);
	let mut session = crate::stdio::connect::<Wire>(
		options,
		"tern-db add and connections draw through the Tern Surface Protocol: run them in a Tern pane.",
	)?;
	let title = match start {
		Start::Manage => "Database connections",
		Start::Add => "Add database connection",
		Start::Edit(_) => "Edit database connection",
	};
	let sf: Surface = session.open(SurfaceOptions::screen().title(title.to_owned()).font(Font::Sans))?;
	let mut ui = Ui::new(path.to_owned(), session.waker(), start, sshconfig::hosts(&sshconfig::default_path()));
	session.render(sf, ui.view())?;
	if let Some(Some(f)) = ui.take_focus() {
		session.focus(sf, Some(&f))?;
	}
	while !ui.quit {
		match session.next(Some(Duration::from_millis(500)))? {
			Some(Input::Key(key)) => ui.on_key(&key),
			Some(Input::Msg(Wire::Conn(msg), _)) => ui.update(msg),
			Some(Input::Msg(..) | Input::Event(_) | Input::Clipboard(_)) | None => {}
		}
		ui.drain();
		session.render(sf, ui.view())?;
		match ui.take_focus() {
			Some(Some(f)) => session.focus(sf, Some(&f))?,
			Some(None) => session.focus(sf, None)?,
			None => {}
		}
	}
	session.close()?;
	if let Some(name) = ui.open_after {
		exec_open(path, &name);
	}
	Ok(())
}

/// Replaces this process with `tern-db --config PATH open NAME`: the pane keeps running, now with the database.
fn exec_open(path: &Path, name: &str) {
	let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("tern-db"));
	let mut command = std::process::Command::new(exe);
	command.arg("--config").arg(path);
	if crate::stdio::enabled() {
		command.arg("--tsp-stdio");
	}
	command.arg("open").arg(name);
	#[cfg(unix)]
	{
		use std::os::unix::process::CommandExt;
		let err = command.exec();
		eprintln!("tern-db: cannot start `tern-db open`: {err}");
	}
	// Windows cannot replace a process: run the window as a child of this one, in the same console, and leave with
	// its exit code.
	#[cfg(not(unix))]
	match command.status() {
		Ok(status) => std::process::exit(status.code().unwrap_or(1)),
		Err(err) => eprintln!("tern-db: cannot start `tern-db open`: {err}"),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn form_with(name: &str, port: &str, database: &str, user: &str) -> Form {
		let mut f = Form::new();
		f.name = with(TextBuf::single_line(), name);
		f.port = with(TextBuf::single_line(), port);
		f.database = with(TextBuf::single_line(), database);
		f.user = with(TextBuf::single_line(), user);
		f
	}

	#[test]
	fn the_form_builds_a_connection_from_where_and_the_fields() {
		let mut f = form_with("quartermaster (ds1)", "5115", "quartermaster", "qm");
		f.where_ = "ds1.portainer".to_owned();
		let c = f.to_connection().unwrap();
		assert_eq!(c.ssh.as_deref(), Some("ds1.portainer"));
		assert_eq!((c.host.as_str(), c.port, c.read_only, c.container.clone()), ("localhost", 5115, true, None));
		// A container hides the host and is saved with the default one.
		f.container = with(TextBuf::single_line(), "wiki-js-db-1");
		f.host = with(TextBuf::single_line(), "10.0.0.1");
		let c = f.to_connection().unwrap();
		assert_eq!((c.container.as_deref(), c.host.as_str()), (Some("wiki-js-db-1"), "localhost"));
		// This machine and a typed host have no ssh.
		f.container = TextBuf::single_line();
		f.where_ = WHERE_LOCAL.to_owned();
		assert_eq!(f.to_connection().unwrap().ssh, None);
		f.where_ = WHERE_DIRECT.to_owned();
		f.host = with(TextBuf::single_line(), "db.example.com");
		let c = f.to_connection().unwrap();
		assert_eq!((c.ssh, c.host.as_str()), (None, "db.example.com"));
	}

	#[test]
	fn what_is_wrong_names_the_field() {
		let mut f = form_with("a", "70000", "d", "u");
		assert_eq!(f.to_connection().unwrap_err().0.as_deref(), Some("port"));
		f.port = with(TextBuf::single_line(), "");
		f.port.clear();
		f.port.insert("abc");
		assert_eq!(f.to_connection().unwrap_err().0.as_deref(), Some("port"));
		let f = form_with("", "5432", "d", "u");
		assert_eq!(f.to_connection().unwrap_err().0.as_deref(), Some("name"));
		let f = form_with("a", "5432", "", "u");
		assert_eq!(f.to_connection().unwrap_err().0.as_deref(), Some("database"));
		let mut f = form_with("a", "5432", "d", "u");
		f.container = with(TextBuf::single_line(), "bad name");
		assert_eq!(f.to_connection().unwrap_err().0.as_deref(), Some("container"));
	}

	#[test]
	fn an_existing_connection_fills_the_form_and_comes_back_the_same() {
		let c = Connection {
			name: "wiki (ds1)".to_owned(),
			kind: Kind::Postgres,
			ssh: Some("ds1".to_owned()),
			host: "localhost".to_owned(),
			port: 5432,
			database: "wiki".to_owned(),
			user: "wiki".to_owned(),
			read_only: false,
			sslmode: SslMode::Require,
			container: Some("wiki-js-db-1".to_owned()),
			instance: None,
			auth: None,
			encrypt: None,
			trust_server_certificate: None,
			token_command: None,
		};
		let f = Form::of(&c);
		assert_eq!((f.where_.as_str(), f.editing.as_deref(), f.shows_host()), ("ds1", Some("wiki (ds1)"), false));
		assert_eq!(f.to_connection().unwrap(), c);
		let local = Connection { ssh: None, container: None, ..c.clone() };
		assert_eq!(Form::of(&local).where_, WHERE_LOCAL);
		let direct = Connection { ssh: None, container: None, host: "db.lan".to_owned(), ..c };
		assert_eq!(Form::of(&direct).where_, WHERE_DIRECT);
	}

	#[test]
	fn the_where_select_lists_aliases_then_this_machine_and_a_typed_host() {
		let opts = where_options(&["ds1.portainer".to_owned(), "web".to_owned()]);
		assert_eq!(
			opts.iter().map(|(v, _)| v.as_str()).collect::<Vec<_>>(),
			["ds1.portainer", "web", "@local", "@direct"]
		);
		assert_eq!(opts[2].1, "This machine (no ssh)");
	}

	#[test]
	fn tab_visits_the_visible_fields_in_order() {
		let mut f = Form::new();
		assert_eq!(f.tab_stops().first(), Some(&FormField::Host));
		f.container = with(TextBuf::single_line(), "pg");
		assert!(!f.tab_stops().contains(&FormField::Host), "a container replaces the host");
		assert!(!f.tab_stops().contains(&FormField::Password));
		f.test = TestState::NeedPassword { rejected: false };
		assert_eq!(f.tab_stops().last(), Some(&FormField::Password));
	}

	#[test]
	fn a_result_for_fields_that_changed_is_dropped() {
		let mut ui = Ui::new(std::env::temp_dir().join("tern-db-connui-nothing.toml"), None, &Start::Add, vec![]);
		let g = ui.form.generation;
		ui.form.found = Found::Running;
		ui.form.touched();
		ui.on_event(UiEvent::Discovered(g, Ok(Discovery::default())));
		assert!(matches!(ui.form.found, Found::Running), "the old answer is ignored");
		let g = ui.form.generation;
		ui.on_event(UiEvent::Discovered(g, Ok(Discovery::default())));
		assert!(matches!(ui.form.found, Found::Done(_)));
	}

	#[test]
	fn a_sql_server_form_builds_its_own_fields_and_round_trips() {
		let mut f = form_with("work", "1433", "", "");
		f.set_kind(Kind::Mssql);
		f.host = with(TextBuf::single_line(), "sql.corp");
		f.user = with(TextBuf::single_line(), "sa");
		f.trust = true;
		f.encrypt = Encrypt::On;
		let c = f.to_connection().unwrap();
		assert_eq!((c.kind, c.port, c.host.as_str(), c.user.as_str()), (Kind::Mssql, 1433, "sql.corp", "sa"));
		assert_eq!((c.auth, c.encrypt, c.trust_server_certificate), (Some(Auth::Sql), Some(Encrypt::On), Some(true)));
		assert_eq!(Form::of(&c).to_connection().unwrap(), c);
		// Entra: no user, a token command.
		f.auth = Auth::Entra;
		f.token_command = with(TextBuf::single_line(), "echo t");
		f.user = with(TextBuf::single_line(), "ignored");
		let c = f.to_connection().unwrap();
		assert_eq!((c.user.as_str(), c.token_command.as_deref()), ("", Some("echo t")));
		assert!(!f.tab_stops().contains(&FormField::User) && f.tab_stops().contains(&FormField::TokenCommand));
		// Windows auth keeps the optional user; SQL needs one.
		f.auth = Auth::Sql;
		f.user.clear();
		assert_eq!(f.to_connection().unwrap_err().0.as_deref(), Some("user"));
		// A named instance keeps the default port.
		f.user = with(TextBuf::single_line(), "sa");
		f.instance = with(TextBuf::single_line(), "SQLEXPRESS");
		assert_eq!(f.to_connection().unwrap().instance.as_deref(), Some("SQLEXPRESS"));
		f.port = with(TextBuf::single_line(), "");
		f.port.clear();
		f.port.insert("1500");
		assert_eq!(f.to_connection().unwrap_err().0.as_deref(), Some("instance"));
	}

	#[test]
	fn switching_the_server_type_moves_the_default_port_only() {
		let mut f = Form::new();
		f.set_kind(Kind::Mssql);
		assert_eq!(f.port.text(), "1433");
		f.set_kind(Kind::Postgres);
		assert_eq!(f.port.text(), "5432");
		f.port = with(TextBuf::single_line(), "");
		f.port.clear();
		f.port.insert("5115");
		f.set_kind(Kind::Mssql);
		assert_eq!(f.port.text(), "5115", "a port the person chose stays");
	}
}
