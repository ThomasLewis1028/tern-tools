//! Scratch consoles in the app: a strip of them above the editor, each a file ([`crate::consoles`]) with an editor,
//! result tabs and a history position of its own, and each bound to one connection (DEC-027).
//!
//! The window has one list of consoles across all connections. The active console's editor, tabs and run state live
//! in [`App`]'s own fields, as the live result tab's data does (see `park`); the others are parked in their
//! [`Console`]. Switching swaps them together, so the editor and the results below it always belong to each other,
//! and it swaps the active connection's link in with them (`swap_to`). A statement that is still running when the
//! person switches reports into its own console (`Link::run_console`).
use std::mem;
use std::path::Path;

use tern_sdk::ui::{Bound, Extent};

use super::*;
use crate::consoles::{Change, FIRST, NameError, RenameError, Snapshot, Store, Workspace};
use crate::linediff;
use crate::registry::ConnId;
use crate::window;

/// How long the editor must be still before it is saved.
const AUTOSAVE: Duration = Duration::from_millis(800);
/// How often the files are looked at for outside changes.
const CHECK_EVERY: Duration = Duration::from_millis(1000);
/// The id of the picker's list.
pub(super) const PICKER_ID: &str = "main.body.work.top.files";

/// What a console holds besides its file; parked in [`Console::state`] while another console is active.
pub(super) struct ConsoleState {
	pub editor: TextBuf,
	pub tabs: Tabs<TabData>,
	pub run: Option<Run>,
	pub run_tab: Option<u64>,
	pub cursor_tab: Option<u64>,
	pub flash: Option<Flash>,
	pub comp_sel: usize,
	pub comp_dismissed: Option<(String, usize)>,
	pub hist_sel: usize,
	pub caret_sure: bool,
}

impl ConsoleState {
	fn with_editor(editor: TextBuf) -> Self {
		Self {
			editor,
			tabs: Tabs::default(),
			run: None,
			run_tab: None,
			cursor_tab: None,
			flash: None,
			comp_sel: 0,
			comp_dismissed: None,
			hist_sel: 0,
			caret_sure: true,
		}
	}
}

/// What changed behind a console's back.
pub(super) enum External {
	/// The file holds this text now.
	Changed(String),
	/// The file is gone.
	Gone,
}

/// One console: its connection, its file and what is known of it.
pub(super) struct Console {
	pub id: u64,
	/// The connection its statements run on; its file is in that connection's directory.
	pub conn: ConnId,
	/// The database its statements run in (SQL Server); `None` is the connection's own.
	pub database: Option<String>,
	pub store: Store,
	pub name: String,
	/// The text the editor was last in step with the file on (read or written): the editor differs from it by
	/// the person's unsaved edits.
	pub base: String,
	/// The file as last seen.
	pub disk: Snapshot,
	/// The editor's characters at the last look, to see that it changed.
	seen: Vec<char>,
	/// When the editor last changed and has not been saved since.
	pub edited: Option<Instant>,
	/// The file changed on disk and the person has not decided what to do.
	pub external: Option<External>,
	/// What changing the editor to the file's text would do, as a unified diff (kept for the notice).
	pub diff: String,
	/// When it last had the keys (a tick of `Consoles::next_use`): the largest one of a connection is the console
	/// a table peek goes to.
	pub used: u64,
	/// Its editor and results while it is not the active console.
	pub state: Option<ConsoleState>,
}

/// What is open under the strip besides the editor.
pub(super) enum Panel {
	None,
	/// Typing a new name in `Consoles::name`.
	Rename,
	/// "Delete this console?"
	Delete,
	/// Choosing a console on disk that is not open.
	Open {
		names: Vec<String>,
		sel: usize,
	},
}

/// All of the window's open consoles, across connections.
pub(super) struct Consoles {
	pub list: Vec<Console>,
	pub active: usize,
	/// The directory the connections' console directories are in.
	root: PathBuf,
	next_id: u64,
	next_use: u64,
	pub panel: Panel,
	/// The name being typed.
	pub name: TextBuf,
	checked: Instant,
}

/// What the window needs to know of its connections to open their consoles.
pub(super) struct Known<'a> {
	/// Each connection's configured name and id, in configuration order.
	pub conns: &'a [(String, ConnId)],
	/// Where the per-connection workspaces of before the window state are (DEC-028).
	pub legacy: &'a Path,
}

impl Consoles {
	/// Opens what the window state says was open (and still exists), then makes sure `focus` (or, with no console at
	/// all, the first connection) has one: from the connection's old workspace file, else a fresh `console`. The
	/// active one is the state's, or `focus`'s last. Returns the consoles and the active one's editor.
	pub(super) fn restore(
		root: PathBuf,
		known: &Known<'_>,
		state: &window::State,
		focus: Option<&ConnId>,
	) -> (Self, TextBuf) {
		let id_of = |name: &str| known.conns.iter().find(|(n, _)| n == name).map(|(_, id)| id.clone());
		let db_of = |conn: &ConnId, name: &str| {
			state
				.consoles
				.iter()
				.find(|o| id_of(&o.conn).as_ref() == Some(conn) && o.name == name)
				.and_then(|o| o.database.clone())
		};
		let add = |names: &mut Vec<(ConnId, String)>, conn: &ConnId, name: &str| {
			if Store::under(&root, conn).exists(name) && !names.iter().any(|(c, n)| c == conn && n == name) {
				names.push((conn.clone(), name.to_owned()));
			}
		};
		let mut names: Vec<(ConnId, String)> = Vec::new();
		for o in &state.consoles {
			if let Some(id) = id_of(&o.conn) {
				add(&mut names, &id, &o.name);
			}
		}
		let first = known.conns.first().map(|(_, id)| id.clone());
		let need = focus.cloned().or(if names.is_empty() { first } else { None });
		if let Some(conn) = need
			&& !names.iter().any(|(c, _)| *c == conn)
		{
			let old = Workspace::load_from(&known.legacy.join(format!("{conn}.json")));
			for n in &old.open {
				add(&mut names, &conn, n);
			}
			if !names.iter().any(|(c, _)| *c == conn) {
				names.push((conn, FIRST.to_owned()));
			}
		}
		let last_of = |conn: &ConnId| {
			known.conns.iter().find(|(_, id)| id == conn).and_then(|(n, _)| state.last.get(n)).map(String::as_str)
		};
		let active = match focus {
			Some(f) => names
				.iter()
				.position(|(c, n)| c == f && Some(n.as_str()) == last_of(c))
				.or_else(|| names.iter().position(|(c, _)| c == f)),
			None => state
				.active
				.as_ref()
				.and_then(|a| id_of(&a.conn).map(|id| (id, &a.name)))
				.and_then(|(id, n)| names.iter().position(|(c, name)| *c == id && name == n)),
		}
		.unwrap_or(0);
		let mut list = Vec::new();
		let mut active_editor = TextBuf::multiline();
		for (i, (conn, name)) in names.into_iter().enumerate() {
			let store = Store::under(&root, &conn);
			let disk = store.read(&name).or_else(|_| store.write(&name, "")).unwrap_or_else(|_| Snapshot::unsaved());
			let editor = TextBuf::loaded(&disk.text);
			let seen = editor.chars().to_vec();
			let used = if i == active { 2 } else { u64::from(last_of(&conn) == Some(name.as_str())) };
			let parked = if i == active {
				active_editor = editor;
				None
			} else {
				Some(ConsoleState::with_editor(editor))
			};
			let database = db_of(&conn, &name);
			list.push(Console {
				id: i as u64 + 1,
				conn,
				database,
				store,
				name,
				base: disk.text.clone(),
				disk,
				seen,
				edited: None,
				external: None,
				diff: String::new(),
				used,
				state: parked,
			});
		}
		let next_id = list.len() as u64 + 1;
		let c = Self {
			list,
			active,
			root,
			next_id,
			next_use: 3,
			panel: Panel::None,
			name: TextBuf::single_line(),
			checked: Instant::now(),
		};
		(c, active_editor)
	}

	/// The files of connection `conn`.
	pub(super) fn store_for(&self, conn: &ConnId) -> Store {
		Store::under(&self.root, conn)
	}

	/// Adds a console of `conn` for `name` (its file must exist) at the end, and returns its index.
	fn push(&mut self, conn: ConnId, name: String, disk: Snapshot, database: Option<String>) -> usize {
		let editor = TextBuf::loaded(&disk.text);
		let id = self.next_id;
		self.next_id += 1;
		self.list.push(Console {
			id,
			store: self.store_for(&conn),
			conn,
			database,
			name,
			base: disk.text.clone(),
			disk,
			seen: editor.chars().to_vec(),
			edited: None,
			external: None,
			diff: String::new(),
			used: 0,
			state: Some(ConsoleState::with_editor(editor)),
		});
		self.list.len() - 1
	}

	/// Marks console `i` as the one that has the keys now.
	pub(super) fn touch(&mut self, i: usize) {
		self.list[i].used = self.next_use;
		self.next_use += 1;
	}

	/// The index of the console with this id.
	pub(super) fn index_of(&self, id: u64) -> Option<usize> {
		self.list.iter().position(|c| c.id == id)
	}

	/// The console of `conn` that had the keys most recently.
	pub(super) fn latest_of(&self, conn: &ConnId) -> Option<usize> {
		self.list.iter().enumerate().filter(|(_, c)| c.conn == *conn).max_by_key(|(i, c)| (c.used, *i)).map(|(i, _)| i)
	}

	/// Names of the consoles on disk that are not open, for the picker.
	fn closed(&self, conn: &ConnId) -> Vec<String> {
		self.store_for(conn)
			.list()
			.into_iter()
			.filter(|n| !self.list.iter().any(|c| c.conn == *conn && &c.name == n))
			.collect()
	}
}

impl App {
	/// The active console's id.
	pub(super) fn console_id(&self) -> u64 {
		self.consoles.list[self.consoles.active].id
	}

	/// Moves the active console's editor, tabs and run state out of the app's fields.
	fn take_state(&mut self) -> ConsoleState {
		self.park();
		ConsoleState {
			editor: mem::replace(&mut self.editor, TextBuf::multiline()),
			tabs: mem::take(&mut self.tabs),
			run: self.run.take(),
			run_tab: self.run_tab.take(),
			cursor_tab: self.cursor_tab.take(),
			flash: self.flash.take(),
			comp_sel: mem::take(&mut self.comp_sel),
			comp_dismissed: self.comp_dismissed.take(),
			hist_sel: mem::take(&mut self.hist_sel),
			caret_sure: mem::replace(&mut self.caret_sure, true),
		}
	}

	/// Makes `s` the active console's state.
	fn put_state(&mut self, s: ConsoleState) {
		self.editor = s.editor;
		self.tabs = s.tabs;
		self.run = s.run;
		self.run_tab = s.run_tab;
		self.cursor_tab = s.cursor_tab;
		self.flash = s.flash;
		self.comp_sel = s.comp_sel;
		self.comp_dismissed = s.comp_dismissed;
		self.hist_sel = s.hist_sel;
		self.caret_sure = s.caret_sure;
		self.unpark();
	}

	/// Swaps console `i` in, without saving the one leaving. The connection's link comes with it: `App::link` is
	/// always the active console's, unless a `with_link` is looking at another one for a moment.
	fn swap_to(&mut self, i: usize) {
		let from = self.consoles.active;
		if i >= self.consoles.list.len() {
			return;
		}
		if i != from {
			let leaving = self.take_state();
			self.consoles.list[from].state = Some(leaving);
			let arriving = self.consoles.list[i].state.take().expect("a console that is not active is parked");
			self.put_state(arriving);
			self.consoles.active = i;
		}
		let conn = self.consoles.list[i].conn.clone();
		self.use_link(&conn);
	}

	/// The person goes to console `i`: the one they leave is saved, the editor and results change together, and its
	/// connection is brought up when it is not (a console is the intent to use it).
	pub(super) fn switch_console(&mut self, i: usize) {
		if i >= self.consoles.list.len() {
			return;
		}
		if i != self.consoles.active {
			self.pending_write = None;
			self.flush_console(self.consoles.active, false);
			self.swap_to(i);
			self.consoles.panel = Panel::None;
		}
		self.consoles.touch(i);
		self.pw_focus = None;
		self.screen = Screen::Query;
		self.zone = Zone::Editor;
		self.focus = Some(FocusReq::Field(Field::Editor));
		if self.link.phase == Phase::Disconnected {
			self.start_link_here();
		}
		self.save_window();
	}

	/// Runs `f` with console `id` active, then puts the previous one back (as `with_tab` does for tabs). The link
	/// that was current is current again afterwards, whichever it was.
	pub(super) fn with_console(&mut self, id: u64, f: impl FnOnce(&mut Self)) -> bool {
		let Some(i) = self.consoles.index_of(id) else { return false };
		let before = self.consoles.active;
		let link_before = self.link.id.clone();
		self.swap_to(i);
		f(self);
		// `f` must not have closed it.
		self.swap_to(before);
		self.use_link(&link_before);
		true
	}

	/// The text of console `i`.
	fn console_text(&self, i: usize) -> String {
		if i == self.consoles.active {
			self.editor.text()
		} else {
			self.consoles.list[i].state.as_ref().map(|s| s.editor.text()).unwrap_or_default()
		}
	}

	/// Saves console `i` when it differs from its file. While the file changed behind our back nothing is
	/// written over it; at the end (`last`) the edits go to a file of their own instead of being lost.
	pub(super) fn flush_console(&mut self, i: usize, last: bool) {
		let text = self.console_text(i);
		let store = self.consoles.list[i].store.clone();
		let c = &mut self.consoles.list[i];
		if text == c.base {
			c.edited = None;
			return;
		}
		if c.external.is_some() {
			if last {
				let copy = store.unique(&format!("{} (unsaved edits)", c.name));
				let _ = store.write(&copy, &text);
			}
			return;
		}
		match store.write(&c.name, &text) {
			Ok(snap) => {
				c.base = text;
				c.disk = snap;
				c.edited = None;
			}
			Err(e) => {
				c.edited = None;
				self.notice = Some(format!("Cannot save console {}: {e}", c.name));
			}
		}
	}

	/// Saves every console that has unsaved edits: at quit.
	pub(super) fn flush_all_consoles(&mut self) {
		for i in 0..self.consoles.list.len() {
			self.flush_console(i, true);
		}
		self.save_window();
	}

	/// Looked at on every tick: notices edits (to save them a moment after the last one) and files that changed on
	/// disk.
	pub(super) fn tick_consoles(&mut self) {
		let now = Instant::now();
		let i = self.consoles.active;
		let mut changed = false;
		if self.editor.chars() != self.consoles.list[i].seen.as_slice() {
			let chars = self.editor.chars().to_vec();
			let c = &mut self.consoles.list[i];
			c.seen = chars;
			c.edited = Some(now);
			changed = true;
		}
		if self.consoles.list[i].edited.is_some_and(|t| now.duration_since(t) >= AUTOSAVE) {
			self.flush_console(i, false);
		}
		if now.duration_since(self.consoles.checked) >= CHECK_EVERY {
			self.consoles.checked = now;
			for c in &mut self.consoles.list {
				let store = c.store.clone();
				match store.check(&c.name, &mut c.disk) {
					Change::Same => {
						// A file that came back as it was needs nothing from the person.
						if matches!(c.external, Some(External::Gone)) {
							c.external = None;
						}
					}
					Change::Modified(snap) => {
						c.external = Some(External::Changed(snap.text.clone()));
						c.disk = snap;
						changed = true;
					}
					Change::Gone => {
						if !matches!(c.external, Some(External::Gone)) {
							c.external = Some(External::Gone);
						}
					}
				}
			}
		}
		// The difference the notice shows follows the editor while it is showing.
		let theirs = match &self.consoles.list[i].external {
			Some(External::Changed(t)) if changed => Some(t.clone()),
			_ => None,
		};
		if let Some(theirs) = theirs {
			self.consoles.list[i].diff = linediff::unified(&self.editor.text(), &theirs);
		}
	}

	/// Loads the file's text over the editor (no unsaved edits to keep, or the person chose it).
	pub(super) fn console_reload(&mut self) {
		let i = self.consoles.active;
		let Some(External::Changed(theirs)) = self.consoles.list[i].external.take() else { return };
		self.editor.reload(&theirs);
		let c = &mut self.consoles.list[i];
		c.base = theirs;
		c.seen = self.editor.chars().to_vec();
		c.edited = None;
		c.diff.clear();
		self.caret_sure = true;
		self.focus = Some(FocusReq::Field(Field::Editor));
	}

	/// Keeps what is in the editor: the file on disk is overwritten by the next save, which comes at once.
	pub(super) fn console_keep(&mut self) {
		let i = self.consoles.active;
		let c = &mut self.consoles.list[i];
		match c.external.take() {
			Some(External::Changed(theirs)) => c.base = theirs,
			Some(External::Gone) => c.base = String::new(),
			None => return,
		}
		c.diff.clear();
		self.flush_console(i, false);
		self.focus = Some(FocusReq::Field(Field::Editor));
	}

	// ---- the strip's actions ------------------------------------------------------------------------------

	/// A new, empty console named `console`, `console 2`…, and the keys in it. It belongs to the connection selected
	/// in the sidebar, else to the active console's; with a database row selected (SQL Server) it works in that
	/// database, else in the active console's.
	pub(super) fn console_new(&mut self) {
		let in_sidebar = self.zone == Zone::Sidebar;
		let conn = match &self.side_conn {
			Some(id) if in_sidebar => id.clone(),
			_ => self.link.id.clone(),
		};
		let selected = if in_sidebar {
			self.link_of(&conn).and_then(|l| {
				let row =
					l.side_rows.get(l.side_sel.as_ref().and_then(|s| l.side_rows.iter().position(|r| &r.id == s))?)?;
				row.target.database().filter(|d| !d.is_empty()).map(str::to_owned)
			})
		} else {
			None
		};
		let database = selected.or_else(|| {
			let c = &self.consoles.list[self.consoles.active];
			(c.conn == conn).then(|| c.database.clone()).flatten()
		});
		self.console_new_for(&conn, database);
	}

	/// A new console of `conn` working in `database`, with the keys in it. Returns whether it was made.
	pub(super) fn console_new_for(&mut self, conn: &ConnId, database: Option<String>) -> bool {
		let store = self.consoles.store_for(conn);
		let name = store.unique(FIRST);
		match store.write(&name, "") {
			Ok(snap) => {
				let i = self.consoles.push(conn.clone(), name, snap, database);
				self.switch_console(i);
				true
			}
			Err(e) => {
				self.notice = Some(format!("Cannot create a console: {e}"));
				false
			}
		}
	}

	pub(super) fn console_rename_start(&mut self) {
		let name = self.consoles.list[self.consoles.active].name.clone();
		self.consoles.name.clear();
		self.consoles.name.insert(&name);
		self.consoles.panel = Panel::Rename;
		self.focus = Some(FocusReq::Field(Field::ConsoleName));
	}

	pub(super) fn console_rename_go(&mut self) {
		let i = self.consoles.active;
		// What was typed is saved under the old name first, so the file that moves is the current one.
		self.flush_console(i, false);
		let (from, to) = (self.consoles.list[i].name.clone(), self.consoles.name.text());
		let store = self.consoles.list[i].store.clone();
		match store.rename(&from, &to) {
			Ok(new) => {
				self.consoles.list[i].name = new;
				self.consoles.panel = Panel::None;
				self.save_window();
				self.focus = Some(FocusReq::Field(Field::Editor));
			}
			Err(RenameError::Name(NameError::Taken(n))) => {
				self.notice = Some(format!("There is already a console named {n}"))
			}
			Err(e) => self.notice = Some(e.to_string()),
		}
	}

	/// Closes console `i`; its file stays. The last console cannot be closed.
	pub(super) fn console_close(&mut self) {
		if self.consoles.list.len() < 2 {
			self.notice = Some("The last console stays open".to_owned());
			return;
		}
		self.remove_active_console(false);
	}

	pub(super) fn console_delete_ask(&mut self) {
		self.consoles.panel = Panel::Delete;
	}

	/// Deletes the active console's file and closes it. With none left, a fresh one opens.
	pub(super) fn console_delete_yes(&mut self) {
		self.remove_active_console(true);
	}

	fn remove_active_console(&mut self, delete: bool) {
		let i = self.consoles.active;
		if !delete {
			self.flush_console(i, false);
		}
		// The statement or cursor of the console that goes is let go of; its tabs go with it.
		if self.link.run_console == Some(self.console_id()) && self.busy() {
			self.cancel();
		}
		if self.link.cursor_console == Some(self.console_id()) {
			self.link.cursor_console = None;
		}
		self.park();
		for t in &self.tabs.items {
			if let Some(ExportState::Running { cancel, .. }) = &t.data.export {
				cancel.store(true, Ordering::Relaxed);
			}
		}
		let (conn, name, store) = {
			let c = &self.consoles.list[i];
			(c.conn.clone(), c.name.clone(), c.store.clone())
		};
		if delete && let Err(e) = store.delete(&name) {
			self.notice = Some(format!("Cannot delete console {name}: {e}"));
		}
		let fresh = self.consoles.list.len() < 2;
		if fresh {
			// Deleting the only console: a new empty one takes its place.
			let new = store.unique(FIRST);
			let snap = store.write(&new, "").unwrap_or_else(|_| Snapshot::unsaved());
			self.consoles.push(conn.clone(), new, snap, None);
		}
		// The neighbour that has the same connection, to the right first, else whatever is next to it.
		let len = self.consoles.list.len();
		let same = |k: &usize| *k != i && self.consoles.list[*k].conn == conn;
		let next = (i + 1..len).find(same).or_else(|| (0..i).rev().find(same)).unwrap_or(if i + 1 < len {
			i + 1
		} else {
			i.saturating_sub(1)
		});
		let next = if fresh { len - 1 } else { next };
		let arriving = self.consoles.list[next].state.take().expect("parked");
		// The leaving console's state is dropped.
		let _ = self.take_state();
		self.put_state(arriving);
		self.consoles.list.remove(i);
		self.consoles.active = if next > i { next - 1 } else { next };
		let arrived = self.consoles.list[self.consoles.active].conn.clone();
		self.use_link(&arrived);
		self.consoles.touch(self.consoles.active);
		self.consoles.panel = Panel::None;
		self.zone = Zone::Editor;
		self.focus = Some(FocusReq::Field(Field::Editor));
		self.save_window();
	}

	pub(super) fn console_open_picker(&mut self) {
		let names = self.consoles.closed(&self.link.id);
		if names.is_empty() {
			self.notice = Some("Every console of this connection is already open".to_owned());
			return;
		}
		self.consoles.panel = Panel::Open { names, sel: 0 };
	}

	/// Opens closed console `name` of the active connection from the picker.
	pub(super) fn console_open_named(&mut self, name: &str) {
		let conn = self.link.id.clone();
		match self.consoles.store_for(&conn).read(name) {
			Ok(snap) => {
				let i = self.consoles.push(conn, name.to_owned(), snap, None);
				self.switch_console(i);
			}
			Err(e) => self.notice = Some(format!("Cannot open console {name}: {e}")),
		}
	}

	pub(super) fn console_panel_cancel(&mut self) {
		self.consoles.panel = Panel::None;
		self.focus = Some(FocusReq::Field(Field::Editor));
	}

	/// Keys while a panel under the strip is open. True when it took the key.
	pub(super) fn console_panel_key(&mut self, key: &Key) -> bool {
		match &mut self.consoles.panel {
			Panel::None => false,
			Panel::Rename => {
				if key.is("enter") {
					self.console_rename_go();
				} else if key.is("escape") {
					self.console_panel_cancel();
				} else {
					edit_keys(&mut self.consoles.name, key, false);
				}
				true
			}
			Panel::Delete => {
				if key.is("enter") {
					self.console_delete_yes();
				} else if key.is("escape") {
					self.console_panel_cancel();
				}
				true
			}
			Panel::Open { names, sel } => {
				let n = names.len();
				match key.name.as_str() {
					"down" | "j" => *sel = (*sel + 1).min(n.saturating_sub(1)),
					"up" | "k" => *sel = sel.saturating_sub(1),
					"enter" => {
						let name = names[(*sel).min(n.saturating_sub(1))].clone();
						self.console_open_named(&name);
					}
					"escape" => self.console_panel_cancel(),
					_ => {}
				}
				true
			}
		}
	}

	/// Alt-chords of the console strip. True when it was one.
	pub(super) fn console_key(&mut self, key: &Key) -> bool {
		if key.alt && key.shift && !key.ctrl && !key.meta && key.name == "w" {
			self.console_close();
		} else if alt(key, "t") {
			self.console_new();
		} else if alt(key, "o") {
			self.console_open_picker();
		} else if key.is("f2") {
			self.console_rename_start();
		} else {
			return false;
		}
		true
	}

	// ---- the strip and its panels ---------------------------------------------------------------------------

	/// The consoles of every connection as tabs, each labelled `<console> · <connection>` and tinted by its
	/// connection (the tab's id starts with the connection's hue slot, which the stylesheet colours), with what to do
	/// with them.
	pub(super) fn console_strip(&self) -> Node<Msg> {
		let active = &self.consoles.list[self.consoles.active];
		let mut tabs = ui::tabs().key("consoles").variant("segmented").active(console_tab_id(active));
		for c in &self.consoles.list {
			let mut tail = format!(" · {}", self.conn_name(&c.conn));
			if let Some(db) =
				c.database.clone().or_else(|| self.link_of(&c.conn).and_then(|l| l.default_database.clone()))
			{
				tail.push_str(&format!(" › {db}"));
			}
			let mut label = vec![ui::span(c.name.clone()), ui::span(tail).style("muted")];
			if self.link_of(&c.conn).is_some_and(|l| l.busy_since.is_some() && l.run_console == Some(c.id)) {
				label.push(ui::span(" ▸ running").style("accent"));
			}
			if self.link_of(&c.conn).is_some_and(|l| l.phase == Phase::Disconnected) {
				label.push(ui::span(" · not connected").style("muted"));
			}
			if c.external.is_some() {
				label.push(ui::span(" ●").style("warn"));
			}
			tabs = tabs.tab(console_tab_id(c), label);
		}
		let quiet =
			|label: &str, key: &str| ui::button(label.to_owned()).key(key.to_owned()).variant("quiet").size("sm");
		let actions = ui::row()
			.key("actions")
			.gap("xs")
			.align("center")
			.child(quiet("New", "new").icon("plus").keys(["alt", "t"]).on_click(Msg::ConsoleNew))
			.child(quiet("Rename", "rename").keys(["f2"]).on_click(Msg::ConsoleRename))
			.child(quiet("Close", "close").keys(["alt", "shift", "w"]).on_click(Msg::ConsoleClose))
			.child(quiet("Delete", "delete").icon("trash").on_click(Msg::ConsoleDeleteAsk))
			.child(quiet("Open…", "open").icon("folder-open").keys(["alt", "o"]).on_click(Msg::ConsoleOpen));
		ui::row()
			.key("strip")
			.gap("sm")
			.align("center")
			.justify("between")
			.child(tabs.on_select(|id| Msg::ConsoleSelect(id.to_owned())))
			.child(actions)
			.into()
	}

	/// The notice or prompt under the strip, if one is showing.
	pub(super) fn console_panel(&self) -> Option<Node<Msg>> {
		let c = &self.consoles.list[self.consoles.active];
		match &self.consoles.panel {
			Panel::Rename => Some(
				ui::card()
					.key("rename")
					.head(format!("Rename console {}", c.name))
					.meta("the file is renamed too")
					.end(
						ui::row()
							.key("end")
							.gap("sm")
							.child(
								ui::button("Cancel")
									.key("cancel")
									.variant("quiet")
									.keys(["esc"])
									.on_click(Msg::ConsoleCancel),
							)
							.child(
								ui::button("Rename")
									.key("go")
									.variant("primary")
									.keys(["enter"])
									.on_click(Msg::ConsoleRenameGo),
							),
					)
					.child(
						ui::input()
							.key("cname")
							.text(self.consoles.name.text())
							.cursor(self.consoles.name.cursor_utf16())
							.aria("Console name")
							.on_focus(Msg::Focus(Field::ConsoleName))
							.on_edit(|e| Msg::Edit(Field::ConsoleName, e.from, e.to, e.text.clone(), e.cursor, e.len))
							.on_undo(Msg::Undo(Field::ConsoleName)),
					)
					.into(),
			),
			Panel::Delete => Some(
				ui::card()
					.key("delete")
					.icon("trash")
					.tone("danger")
					.head(format!("Delete console {}?", c.name))
					.meta("its file is removed from disk")
					.end(
						ui::row()
							.key("end")
							.gap("sm")
							.child(
								ui::button("Cancel")
									.key("cancel")
									.variant("quiet")
									.keys(["esc"])
									.on_click(Msg::ConsoleCancel),
							)
							.child(
								ui::button("Delete")
									.key("yes")
									.variant("danger")
									.keys(["enter"])
									.on_click(Msg::ConsoleDeleteYes),
							),
					)
					.into(),
			),
			Panel::Open { names, sel } => {
				let mut list = ui::list()
					.key("files")
					.max_fraction(0.5)
					.on_select(|i| Msg::ConsolePick(i.to_owned()))
					.on_activate(|i| Msg::ConsolePick(i.to_owned()));
				for (i, n) in names.iter().enumerate() {
					list = list.child(ui::item(n.clone()).key(i).icon("file"));
				}
				if *sel < names.len() {
					list = list.selected(format!("{PICKER_ID}.{sel}"));
				}
				Some(
					ui::card()
						.key("open")
						.icon("folder-open")
						.head("Open a console")
						.meta(crate::export::shorten_home(self.consoles.list[self.consoles.active].store.dir()))
						.end(
							ui::button("Cancel")
								.key("cancel")
								.variant("quiet")
								.keys(["esc"])
								.on_click(Msg::ConsoleCancel),
						)
						.child(list)
						.into(),
				)
			}
			Panel::None => self.external_notice(c),
		}
	}

	/// "The file changed on disk": what changed, and what to do about it.
	fn external_notice(&self, c: &Console) -> Option<Node<Msg>> {
		let ext = c.external.as_ref()?;
		match ext {
			External::Gone => Some(
				ui::card()
					.key("external")
					.icon("warn")
					.tone("warning")
					.head(format!("{}.sql was deleted or moved on disk", c.name))
					.meta("the editor still has the text")
					.end(
						ui::row()
							.key("end")
							.gap("sm")
							.child(
								ui::button("Close console").key("close").variant("quiet").on_click(Msg::ConsoleClose),
							)
							.child(
								ui::button("Save it again").key("keep").variant("primary").on_click(Msg::ConsoleKeep),
							),
					)
					.into(),
			),
			External::Changed(theirs) => {
				let local = self.editor.text() != c.base;
				let (added, removed) = linediff::counts(&self.editor.text(), theirs);
				let head = if local {
					format!("{}.sql changed on disk, and you have unsaved edits", c.name)
				} else {
					format!("{}.sql changed on disk", c.name)
				};
				let meta = format!(
					"loading it would add {added} and remove {removed} line{}",
					if added + removed == 1 { "" } else { "s" }
				);
				let mut buttons = ui::row().key("end").gap("sm");
				if local {
					buttons =
						buttons.child(ui::button("Keep mine").key("keep").variant("quiet").on_click(Msg::ConsoleKeep));
				}
				buttons = buttons.child(
					ui::button(if local { "Load theirs" } else { "Reload" })
						.key("reload")
						.variant("primary")
						.on_click(Msg::ConsoleReload),
				);
				let mut card =
					ui::card().key("external").icon("warn").tone("warning").head(head).meta(meta).end(buttons);
				if !c.diff.is_empty() {
					card = card.child(
						ui::diff()
							.key("diff")
							.text(c.diff.clone())
							.path(format!("{}.sql", c.name))
							.max(Bound::h(Extent::Lines(10.0))),
					);
				}
				Some(card.into())
			}
		}
	}
}

/// A console's tab id: its connection's hue slot (which the stylesheet colours), then its id.
pub(super) fn console_tab_id(c: &Console) -> String {
	format!("h{}_{}", crate::registry::hue(&c.conn), c.id)
}

/// The console id in a tab id.
pub(super) fn console_of_tab(tab: &str) -> Option<u64> {
	tab.split_once('_')?.1.parse().ok()
}

#[cfg(test)]
mod tests {
	use super::super::tests::app;
	use super::*;
	use crate::driver::Shape;

	/// The files of the active console's connection.
	fn store(a: &App) -> Store {
		a.consoles.list[a.consoles.active].store.clone()
	}

	fn names(a: &App) -> Vec<String> {
		a.consoles.list.iter().map(|c| c.name.clone()).collect()
	}

	/// Gives the active console something of everything a console holds.
	fn fill(a: &mut App, text: &str, marker: &str, hist: usize, sure: bool) {
		a.editor.set_text(text);
		a.park();
		let i = a.tabs.push(crate::dialect::Dialect::Postgres, 1, text, TabData::default());
		a.tabs.active = i;
		a.unpark();
		a.error_sql = marker.to_owned();
		a.hist_sel = hist;
		a.caret_sure = sure;
		a.comp_sel = hist + 1;
	}

	#[test]
	fn each_console_keeps_its_own_editor_results_history_position_and_caret() {
		let mut a = app();
		assert_eq!(names(&a), ["console"]);
		fill(&mut a, "select 'one';", "result of one", 3, false);
		a.console_new();
		assert_eq!(names(&a), ["console", "console 2"]);
		assert!(
			a.editor.text().is_empty() && a.tabs.items.is_empty() && a.error_sql.is_empty(),
			"a new console starts empty"
		);
		assert_eq!((a.hist_sel, a.comp_sel, a.caret_sure), (0, 0, true));
		fill(&mut a, "select 'two';", "result of two", 5, true);
		a.switch_console(0);
		assert_eq!(a.editor.text(), "select 'one';");
		assert_eq!(
			(a.tabs.items.len(), a.error_sql.as_str(), a.hist_sel, a.comp_sel, a.caret_sure),
			(1, "result of one", 3, 4, false)
		);
		a.switch_console(1);
		assert_eq!(a.editor.text(), "select 'two';");
		assert_eq!((a.error_sql.as_str(), a.hist_sel, a.caret_sure), ("result of two", 5, true));
		// What one console does to its tabs is not seen by the other.
		a.tabs.toggle_pin(0);
		a.switch_console(0);
		assert!(!a.tabs.items[0].meta.pinned);
	}

	#[test]
	fn a_statement_reports_into_the_console_that_ran_it_even_after_a_switch() {
		let mut a = app();
		a.link.phase = Phase::Ready;
		a.editor.set_text("select 1;");
		a.start_run(vec![("select 1".to_owned(), Some(0))]);
		assert_eq!((a.link.run_console, a.tabs.items.len()), (Some(a.console_id()), 1));
		a.console_new();
		assert!(a.tabs.items.is_empty());
		a.route_run_event(Event::Shape(Shape::default()));
		assert!(!a.results.have, "the console being shown saw nothing");
		a.switch_console(0);
		assert!(a.results.have, "the one that ran it did");
		assert_eq!(a.editor.text(), "select 1;");
	}

	#[test]
	fn closing_keeps_the_file_deleting_removes_it_and_the_last_console_cannot_go() {
		let mut a = app();
		a.console_close();
		assert_eq!(names(&a), ["console"], "the last console stays");
		a.console_new();
		a.editor.set_text("keep me");
		a.console_close();
		assert_eq!(names(&a), ["console"]);
		assert_eq!(store(&a).read("console 2").unwrap().text, "keep me", "closing saved it and kept the file");
		a.console_open_named("console 2");
		assert_eq!((a.editor.text().as_str(), a.consoles.active), ("keep me", 1));
		a.console_delete_yes();
		assert!(!store(&a).exists("console 2"));
		assert_eq!(names(&a), ["console"]);
		// Deleting the only console leaves a fresh one.
		a.console_delete_yes();
		assert_eq!(names(&a), ["console"]);
		assert!(store(&a).exists("console") && a.editor.text().is_empty());
	}

	#[test]
	fn the_window_state_remembers_open_consoles_and_their_order() {
		let mut a = app();
		a.console_new();
		a.console_new();
		a.switch_console(1);
		let state = window::State::load_from(&a.roots.window);
		assert_eq!(
			state.consoles.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(),
			["console", "console 2", "console 3"]
		);
		assert_eq!(state.active.map(|o| o.name), Some("console 2".to_owned()));
		// A new window opens what was open, in order, with the files' text.
		store(&a).write("console 3", "third").unwrap();
		let known = [("tern-db unit test".to_owned(), ConnId::of_name("tern-db unit test"))];
		let state = window::State::load_from(&a.roots.window);
		let (reopened, editor) = Consoles::restore(
			a.roots.consoles.clone(),
			&Known { conns: &known, legacy: &a.roots.legacy },
			&state,
			None,
		);
		assert_eq!(
			reopened.list.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
			["console", "console 2", "console 3"]
		);
		assert_eq!((reopened.active, editor.text().as_str()), (1, ""));
		assert_eq!(reopened.list[2].state.as_ref().unwrap().editor.text(), "third");
	}

	fn after(a: &mut App, secs: u64) {
		a.consoles.checked = Instant::now() - Duration::from_secs(secs);
		a.tick_consoles();
	}

	#[test]
	fn edits_are_saved_after_a_pause_and_not_before() {
		let mut a = app();
		a.editor.set_text("select 1;");
		a.tick_consoles();
		assert_eq!(store(&a).read("console").unwrap().text, "", "not yet");
		a.consoles.list[0].edited = Some(Instant::now() - Duration::from_secs(5));
		a.tick_consoles();
		assert_eq!(store(&a).read("console").unwrap().text, "select 1;");
		assert!(a.consoles.list[0].edited.is_none());
		// Quitting saves what the debounce had not yet.
		a.editor.set_text("select 2;");
		a.flush_all_consoles();
		assert_eq!(store(&a).read("console").unwrap().text, "select 2;");
	}

	#[test]
	fn a_file_changed_on_disk_is_offered_for_reload_when_nothing_is_edited_here() {
		let mut a = app();
		a.editor.set_text("mine");
		a.flush_console(0, false);
		store(&a).write("console", "theirs\nsecond line").unwrap();
		after(&mut a, 5);
		assert!(matches!(a.consoles.list[0].external, Some(External::Changed(_))));
		assert_eq!(a.editor.text(), "mine", "nothing is replaced until the person says so");
		assert!(a.console_panel().is_some());
		a.console_reload();
		assert_eq!(a.editor.text(), "theirs\nsecond line");
		assert!(a.consoles.list[0].external.is_none());
		after(&mut a, 5);
		assert!(a.consoles.list[0].external.is_none(), "reloading is not a new change");
	}

	#[test]
	fn a_conflict_never_overwrites_the_file_until_the_person_chooses() {
		let mut a = app();
		a.editor.set_text("base");
		a.flush_console(0, false);
		a.editor.set_text("base\nmy edit");
		store(&a).write("console", "base\ntheir edit").unwrap();
		after(&mut a, 5);
		assert!(!a.consoles.list[0].diff.is_empty(), "the difference is kept for the notice");
		a.consoles.list[0].edited = Some(Instant::now() - Duration::from_secs(9));
		a.tick_consoles();
		assert_eq!(store(&a).read("console").unwrap().text, "base\ntheir edit", "autosave waits");
		a.console_keep();
		assert_eq!(store(&a).read("console").unwrap().text, "base\nmy edit");
		assert!(a.consoles.list[0].external.is_none());
		// At quit with the conflict unresolved the edits are not lost: they go to a file of their own.
		a.editor.set_text("later edit");
		store(&a).write("console", "other").unwrap();
		after(&mut a, 5);
		a.flush_all_consoles();
		assert_eq!(store(&a).read("console").unwrap().text, "other");
		assert_eq!(store(&a).read("console (unsaved edits)").unwrap().text, "later edit");
	}

	#[test]
	fn a_file_that_vanishes_is_noticed_and_comes_back_by_saving() {
		let mut a = app();
		a.editor.set_text("x");
		a.flush_console(0, false);
		store(&a).delete("console").unwrap();
		after(&mut a, 5);
		assert!(matches!(a.consoles.list[0].external, Some(External::Gone)));
		a.console_keep();
		assert_eq!(store(&a).read("console").unwrap().text, "x");
	}
}
