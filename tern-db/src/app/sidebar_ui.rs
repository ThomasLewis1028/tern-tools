//! The sidebar: every configured connection, each a card with a status dot, a read-only or read-write badge and the
//! tunnel alias (or a container marker), and under an expanded one its schemas, tables, views, columns and indexes.
//! Expanding a connection connects it (lazily: nothing runs for a connection nobody opened), and the login prompt, the
//! progress and a failure appear inline in its card. Also the window's frame around it (DEC-027): the page, the
//! way back from the add and manage screens, and the keys of the sidebar.

use tern_sdk::ui::{ActButton, Actions, Bound, Extent, MenuItem, View};

use super::*;
use crate::registry;

/// The sidebar column's node id: `main` › `body` › `side`.
pub(super) const SIDE_ID: &str = "main.body.side";
/// The scrolling list of connection cards inside it.
const LIST_KEY: &str = "list";

/// A connection's login field: `…side.list.<connection>.login.pw`.
pub(super) fn password_id(key: &str) -> String {
	format!("{SIDE_ID}.{LIST_KEY}.{key}.login.pw")
}

/// A connection's schema list: its items are `….rows.<index>`.
fn rows_id(key: &str) -> String {
	format!("{SIDE_ID}.{LIST_KEY}.{key}.body.rows")
}

/// The stylesheet that tints what belongs to a connection: its console tabs and its sidebar card. The colour is the
/// connection's slot ([`registry::hue`]) turned into a hue; the tab's id starts with `h<slot>_`, the card's `role` is
/// `h<slot>`.
pub(super) fn tint_css() -> String {
	let mut css = String::new();
	for slot in 0..registry::HUES {
		let hue = slot * 360 / registry::HUES;
		css.push_str(&format!(
			".sf-tabs .sf-tab[data-tab^='h{slot}_']{{box-shadow:inset 0 -3px 0 hsl({hue} 62% 52%) !important}}\n\
			 .sf-tabs .sf-tab.on[data-tab^='h{slot}_']{{background:hsl({hue} 70% 52% / 0.22) !important}}\n\
			 .sf-card[data-role='h{slot}']{{box-shadow:inset 4px 0 0 hsl({hue} 62% 52%)}}\n"
		));
	}
	css.push_str(".sf-tabs.seg{max-width:100%;overflow-x:auto}\n");
	css
}

/// Where the sidebar's selection can be: a connection's row, or one of its schema rows.
#[derive(Clone, Debug, PartialEq, Eq)]
enum At {
	Conn(ConnId),
	Row(ConnId, usize),
}

impl App {
	// ---- the page -----------------------------------------------------------------------------------------

	/// What is drawn: the window, with the add, edit or manage screen over it when one is open (DEC-046).
	pub(super) fn window_view(&self) -> View<Msg> {
		self.view()
	}

	/// Where the keys go after the render, as a node id (`None` inside: nowhere).
	pub(super) fn take_focus(&mut self) -> Option<Option<String>> {
		if let Some(ui) = &mut self.conn_ui {
			return ui.take_focus();
		}
		self.focus.take().map(|f| match f {
			FocusReq::Field(f) => Some(f.id()),
			FocusReq::Password(id) => Some(password_id(id.as_str())),
			FocusReq::Blur => None,
		})
	}

	/// The sidebar: its head with the add and manage buttons, then one card per connection.
	pub(super) fn sidebar(&self) -> Node<Msg> {
		let tool = |key: &str, icon: &str, tip: &str, msg: Msg| {
			ui::button("")
				.key(key.to_owned())
				.variant("quiet")
				.size("sm")
				.icon(icon.to_owned())
				.title(tip)
				.on_click(msg)
		};
		let head = ui::row()
			.key("head")
			.justify("between")
			.align("center")
			.child(ui::text(spans![ui::span("Connections").style("strong")]).key("title"))
			.child(
				ui::row()
					.key("tools")
					.gap("xs")
					.align("center")
					.child(tool("add", "plus", "Add a connection", Msg::ConnAdd))
					.child(tool("manage", "settings", "Manage connections", Msg::ConnManage)),
			);
		let mut list = ui::scroll().key(LIST_KEY).gap("sm").grow(1.0).basis(0.0);
		for l in self.links() {
			list = list.child(self.conn_card(l));
		}
		ui::col().key("side").gap("sm").min(Bound::w(Extent::Ch(24.0))).child(head).child(list).into()
	}

	/// One connection: its head (status, name, mode, route, actions) and, when open, what it has to show.
	fn conn_card(&self, l: &Link) -> Node<Msg> {
		let key = l.id.as_str().to_owned();
		let (tone, word) = l.status();
		let dot = ui::span(if l.phase == Phase::Disconnected { "○ " } else { "● " }).style(tone);
		let mode = if l.conn.read_only && l.unlocked {
			ui::badge("read-write (session)").tone("warning")
		} else if l.conn.read_only {
			ui::badge("read-only")
		} else {
			ui::badge("read-write").tone("warning")
		};
		let head = ui::row()
			.key("name")
			.gap("sm")
			.align("center")
			.on_click(Msg::ConnToggle(key.clone()))
			.actions(Self::conn_menu(l))
			.on_action("choose-databases", Msg::ChooseDatabases(key.clone()))
			.on_action("refresh", Msg::SideRefresh(key.clone()))
			.on_action("connect", Msg::ConnReconnect(key.clone()))
			.on_action("disconnect", Msg::ConnDisconnect(key.clone()))
			.on_action("edit-connection", Msg::ConnEdit(key.clone()))
			.child(
				ui::button("")
					.key("chev")
					.variant("quiet")
					.size("sm")
					.icon(if l.open { "chev" } else { "chev-r" })
					.title(if l.open { "Collapse" } else { "Expand and connect" })
					.on_click(Msg::ConnFold(key.clone())),
			)
			.child(
				ui::text(spans![dot, ui::span(l.conn.name.clone()).style("strong")])
					.key("label")
					.wrap("none")
					.truncate("end")
					.title(word),
			)
			.child(mode.key("mode"))
			.children(l.busy_since.map(|_| ui::spinner().key("spin")))
			.child(
				ui::text(spans![ui::span(l.where_text()).style("muted")])
					.key("where")
					.wrap("none")
					.truncate("end")
					.shrink(6.0),
			);
		let act = |k: &str, icon: &str, tip: &str, msg: Msg| {
			ui::button("").key(k.to_owned()).variant("quiet").size("sm").icon(icon.to_owned()).title(tip).on_click(msg)
		};
		let mut buttons = ui::row().key("act").gap("xs").align("center");
		if l.phase == Phase::Disconnected {
			buttons = buttons.child(act("connect", "plug", "Connect", Msg::ConnReconnect(key.clone())));
		} else {
			buttons = buttons
				.child(act("reconnect", "repeat", "Reconnect", Msg::ConnReconnect(key.clone())))
				.child(act("disconnect", "x", "Disconnect", Msg::ConnDisconnect(key.clone())));
		}
		let selected = self.side_conn.as_ref() == Some(&l.id) && l.side_sel.is_none();
		let mut card = ui::card()
			.key(key.clone())
			.role(format!("h{}", registry::hue(&l.id)))
			.selected(selected)
			.head(head)
			.end(buttons);
		if l.open {
			card = card.child(self.conn_body(l, &key));
		} else if l.was_open {
			card = card.child(
				ui::text(spans![ui::span("was open · click to connect").style("muted")]).key("was-open").wrap("none"),
			);
		}
		card.into()
	}

	/// What an open connection shows: progress, the password prompt, the failure, or the schema.
	fn conn_body(&self, l: &Link, key: &str) -> Node<Msg> {
		let body = ui::col().key("body").gap("sm");
		match &l.phase {
			Phase::Disconnected => {
				body.child(ui::text(spans![ui::span("Not connected").style("muted")]).key("what")).into()
			}
			Phase::Connecting => {
				let what = match (&l.conn.ssh, l.tunnel.as_ref().map(|t| &t.state)) {
					(Some(alias), Some(TunnelState::Starting)) => format!("Opening the ssh tunnel through {alias}…"),
					_ => format!("Connecting to {}…", l.conn.name),
				};
				body.child(ui::shimmer(what).key("what"))
					.child(ui::skeleton().key("sk").shape("rows").rows(3u32))
					.into()
			}
			Phase::NeedPassword { rejected, source } => body.child(self.login(l, key, *rejected, *source)).into(),
			Phase::Failed(e) => body
				.child(ui::code(e.message.clone()).key("why"))
				.child(ui::button("Retry").key("retry").size("sm").icon("repeat").on_click(Msg::Retry(key.to_owned())))
				.into(),
			Phase::Ready => self.schema_body(l, key, body),
		}
	}

	/// The password prompt, inline: the field, "Remember password", Connect.
	fn login(&self, l: &Link, key: &str, rejected: bool, source: Option<Source>) -> Node<Msg> {
		let c = &l.conn;
		let why = if rejected {
			format!("The password from {} was refused.", source.map_or("the prompt", Source::label))
		} else if let Some(why) = crate::secrets::keyring_unavailable() {
			if c.kind == crate::config::Kind::Postgres {
				format!("Not in ~/.pgpass, and {why}.")
			} else {
				format!("There is nowhere to keep a password: {why}.")
			}
		} else if c.kind == crate::config::Kind::Postgres {
			format!("Not in ~/.pgpass or {}.", crate::secrets::store_name())
		} else {
			format!("Not in {}.", crate::secrets::store_name())
		};
		let (k1, k2, k3, k4) = (key.to_owned(), key.to_owned(), key.to_owned(), key.to_owned());
		let input = ui::input()
			.key("pw")
			.text(l.password.text())
			.cursor(l.password.cursor_utf16())
			.secret(true)
			.placeholder("Password")
			.aria("Password")
			.on_focus(Msg::PwFocus(k1))
			.on_edit(move |e| Msg::PwEdit(k2.clone(), e.from, e.to, e.text.clone(), e.cursor, e.len))
			.on_undo(Msg::PwUndo(k3));
		let mut card = ui::card()
			.key("login")
			.icon("lock")
			.head(format!("Password for {}@{}", c.user, c.host))
			.end(
				ui::button("Connect")
					.key("go")
					.variant("primary")
					.size("sm")
					.keys(["enter"])
					.on_click(Msg::Connect(key.to_owned())),
			)
			.child(ui::text(spans![ui::span(why).style("muted")]).key("why"))
			.child(input);
		// Without a keyring there is nothing to remember into: no switch, and the line above says why.
		if crate::secrets::keyring_unavailable().is_none() {
			card = card.child(
				ui::switch("Remember password")
					.key("remember")
					.hint(crate::secrets::store_hint())
					.on(l.remember)
					.on_change(move |c| Msg::Remember(k4.clone(), c.value.as_bool().unwrap_or(false))),
			);
		}
		if rejected {
			card = card.tone("error");
		}
		card.into()
	}

	/// The schema of a connected connection: a summary line with System and Refresh, the tree as a list, and the
	/// selected name with Insert.
	fn schema_body(&self, l: &Link, key: &str, body: ui::Col<Msg>) -> Node<Msg> {
		let summary = if let Some(e) = &l.catalog_err {
			spans![ui::span(format!("Could not read the schema: {e}")).style("error")]
		} else if l.catalog_loading && l.catalogs.is_empty() {
			spans![ui::span("Reading the schema…").style("muted")]
		} else if !l.server_dbs.is_empty() {
			let (shown, all) = (l.shown_databases().len(), l.server_dbs.len());
			let count = if shown == all { shown.to_string() } else { format!("{shown} of {all}") };
			spans![ui::span("Databases ").style("strong"), ui::span(count).style("muted")]
		} else if let Some(c) = l.catalogs.get("") {
			spans![
				ui::span("Schema ").style("strong"),
				ui::span(format!("{} relations", c.relation_count())).style("muted")
			]
		} else {
			spans![ui::span("Schema").style("strong")]
		};
		let tools = ui::row()
			.key("tools")
			.gap("sm")
			.align("center")
			.child(
				ui::button("System")
					.key("system")
					.variant("quiet")
					.size("sm")
					.on(l.show_system)
					.on_click(Msg::SideSystem(key.to_owned())),
			)
			.child(
				ui::button("")
					.key("refresh")
					.variant("quiet")
					.size("sm")
					.icon("repeat")
					.busy(l.catalog_loading)
					.on_click(Msg::SideRefresh(key.to_owned())),
			);
		let mut body = body.child(
			ui::row().key("head").justify("between").align("center").child(ui::text(summary).key("sum")).child(tools),
		);
		if let Some(why) = &l.keyring_failed {
			body = body.child(
				ui::text(spans![
					ui::span(format!("The password was not stored in {}: {why}", crate::secrets::store_name()))
						.style("warning")
				])
				.key("keyring"),
			);
		}
		if l.side_rows.is_empty() && !l.server_dbs.is_empty() && !l.catalog_loading {
			body = body.child(
				ui::text(spans![
					ui::span("No database is shown. Right-click the connection, then Choose databases…").style("muted")
				])
				.key("none"),
			);
		}
		if !l.side_rows.is_empty() {
			let (k1, k2) = (key.to_owned(), key.to_owned());
			let mut list = ui::list()
				.key("rows")
				.max_fraction(0.5)
				.on_select(move |i| Msg::SideSelect(k1.clone(), i.to_owned()))
				.on_activate(move |i| Msg::SideActivate(k2.clone(), i.to_owned()));
			let here = self.side_conn.as_ref() == Some(&l.id);
			let sel = l.side_sel.as_ref().and_then(|id| l.side_rows.iter().position(|r| &r.id == id));
			if let Some(i) = sel.filter(|_| here) {
				list = list.selected(format!("{}.{i}", rows_id(key)));
			}
			for (i, r) in l.side_rows.iter().enumerate() {
				list = list.child(side_item(i, r, key, l.conn.kind.is_file()));
			}
			body = body.child(list);
			if here
				&& let Some(i) = sel
				&& let Some(name) = sidebar::qualified_name(l.conn.kind.dialect(), &l.side_rows[i].target)
			{
				body = body.child(
					ui::input()
						.key("name")
						.readonly(true)
						.mono(true)
						.text(name)
						.aria("Qualified name")
						.buttons(vec![ActButton::icon_only("copy", "copy").title("Copy name")]),
				);
				if matches!(l.side_rows[i].target, Target::Relation(..)) {
					body = body.child(
						ui::button("Insert SELECT at caret")
							.key("insert")
							.size("sm")
							.icon("plus")
							.keys(["i"])
							.on_click(Msg::SideInsert),
					);
				}
			}
		}
		body.into()
	}

	// ---- connections --------------------------------------------------------------------------------------

	/// A click on a connection's head: select it; a closed card opens (and connects), an open one that was already
	/// selected closes. Clicking an open card that was not selected only selects it, so a connection can be chosen
	/// as the target of "New console" without folding it.
	pub(super) fn conn_click(&mut self, id: &ConnId) {
		let selected = self.zone == Zone::Sidebar
			&& self.side_conn.as_ref() == Some(id)
			&& self.link_of(id).is_some_and(|l| l.side_sel.is_none());
		let open = self.link_of(id).is_some_and(|l| l.open);
		self.select_side(id, None);
		if !open {
			self.set_open(id, true);
		} else if selected {
			self.set_open(id, false);
		}
	}

	/// The chevron, and Space or Enter on a connection: open or close its card (opening connects it).
	pub(super) fn conn_fold(&mut self, id: &ConnId) {
		self.select_side(id, None);
		let open = self.link_of(id).is_some_and(|l| l.open);
		self.set_open(id, !open);
	}

	/// The sidebar's selection moves to a connection (`None`) or one of its schema rows, and has the keys.
	pub(super) fn select_side(&mut self, id: &ConnId, row: Option<String>) {
		self.side_conn = Some(id.clone());
		if let Some(l) = self.link_of_mut(id) {
			l.side_sel = row;
		}
		self.zone = Zone::Sidebar;
		self.pw_focus = None;
		self.focus = Some(FocusReq::Blur);
	}

	/// Opens or closes a connection's card. Opening one that is not connected starts it.
	pub(super) fn set_open(&mut self, id: &ConnId, open: bool) {
		let waker = self.waker.clone();
		if let Some(l) = self.link_of_mut(id) {
			l.open = open;
			if open {
				l.start(waker);
			} else {
				l.was_open = false;
			}
		}
		self.save_window();
	}

	/// Closes connection `id`: its worker, tunnel and threads stop, a statement that is running is cancelled and its
	/// consoles let go of what they were waiting for. The consoles stay; the card closes.
	pub(super) fn disconnect(&mut self, id: &ConnId) {
		let consoles: Vec<u64> = self.consoles.list.iter().filter(|c| c.conn == *id).map(|c| c.id).collect();
		for c in consoles {
			self.with_console(c, |a| {
				a.run = None;
				a.run_tab = None;
				if let Some(t) = a.cursor_tab.take() {
					a.with_tab(t, |a| {
						a.results.open = false;
						a.results.detached = true;
					});
				}
				a.cancel_exports_here();
			});
		}
		let name = self.conn_name(id).to_owned();
		self.with_link(id, |a| {
			a.link.stop();
			a.link.open = false;
			a.link.was_open = false;
		});
		self.notice = Some(format!("Disconnected from {name}"));
		self.save_window();
	}

	/// Tells every export of the active console's tabs to stop.
	fn cancel_exports_here(&mut self) {
		self.park();
		for t in &self.tabs.items {
			if let Some(ExportState::Running { cancel, .. }) = &t.data.export {
				cancel.store(true, Ordering::Relaxed);
			}
		}
		self.unpark();
	}

	/// Makes the active console one of connection `id` working in `database` (`None`: any): the active one when it is,
	/// else the one of that connection that had the keys last, else a new one bound to the database. False when none
	/// could be made.
	pub(super) fn go_to_console_of(&mut self, id: &ConnId, database: Option<&str>) -> bool {
		let default = self.link_of(id).and_then(|l| l.default_database.clone());
		let fits = |c: &consoles::Console| {
			c.conn == *id && database.is_none_or(|db| c.database.as_deref().or(default.as_deref()) == Some(db))
		};
		if fits(&self.consoles.list[self.consoles.active]) {
			return true;
		}
		let latest = self
			.consoles
			.list
			.iter()
			.enumerate()
			.filter(|(_, c)| fits(c))
			.max_by_key(|(i, c)| (c.used, *i))
			.map(|(i, _)| i);
		match latest {
			Some(i) => {
				self.switch_console(i);
				true
			}
			None => self.console_new_for(id, database.map(str::to_owned)),
		}
	}

	// ---- schema rows --------------------------------------------------------------------------------------

	/// Folds or unfolds row `i` of the current link's schema. Opening a database whose catalog has not been read
	/// asks for it.
	fn toggle_row(&mut self, i: usize) {
		let Some(r) = self.link.side_rows.get(i) else { return };
		if !r.expandable {
			return;
		}
		let (id, target) = (r.id.clone(), r.target.clone());
		if !self.link.expanded.remove(&id) {
			self.link.expanded.insert(id);
			if let Target::Database(db) = &target
				&& !self.link.catalogs.contains_key(db)
				&& !self.link.db_loading.contains(db)
			{
				self.request_catalog(db);
			}
		}
		self.rebuild_side();
	}

	/// A click on a schema row of connection `id`: select, and fold or unfold what has children.
	pub(super) fn side_click(&mut self, id: &ConnId, i: usize) {
		let row = self.link_of(id).and_then(|l| l.side_rows.get(i)).map(|r| r.id.clone());
		let Some(row) = row else { return };
		self.select_side(id, Some(row));
		self.with_link(id, |a| a.toggle_row(i));
	}

	/// Enter or a double click: open a table or view, insert a column name.
	pub(super) fn side_activate(&mut self, id: &ConnId, i: usize) {
		let Some(row) = self.link_of(id).and_then(|l| l.side_rows.get(i)).cloned() else { return };
		self.select_side(id, Some(row.id.clone()));
		match &row.target {
			Target::Relation(db, schema, name, _) => {
				let sql = self
					.link_of(id)
					.and_then(|l| l.catalogs.get(db))
					.map(|cat| completion::open_statement(cat, schema, name));
				let Some(sql) = sql else { return };
				let on_path = self.link_of(id).and_then(|l| l.catalogs.get(db)).is_some_and(|c| c.on_path(schema));
				let label = if on_path { name.clone() } else { format!("{schema}.{name}") };
				self.peek_in(id, (!db.is_empty()).then_some(db.as_str()), label, sql);
			}
			Target::Column(db, _, _, col) => {
				if self.go_to_console_of(id, (!db.is_empty()).then_some(db.as_str())) {
					let dialect = self.link.conn.kind.dialect();
					self.editor.insert(&dialect.render_ident(col));
					self.zone = Zone::Editor;
					self.focus = Some(FocusReq::Field(Field::Editor));
				}
			}
			Target::Schema(..) | Target::Database(_) => {
				self.with_link(id, |a| a.toggle_row(i));
			}
			_ => {}
		}
	}

	/// Opens a table or view of connection `id` (in `database`, SQL Server) in a result tab of its own: in the active
	/// console when that belongs to the connection and the database, else in the one of them that had the keys last
	/// (a new one when it has none), which takes the view. Refused, with a notice, while the connection is busy or not
	/// connected.
	fn peek_in(&mut self, id: &ConnId, database: Option<&str>, label: String, sql: String) {
		let ok = self.link_of(id).is_some_and(|l| l.phase == Phase::Ready && l.busy_since.is_none());
		if !ok {
			self.notice = Some("A statement is running: wait for it, or cancel it, to open a table".to_owned());
			return;
		}
		if !self.go_to_console_of(id, database) {
			return;
		}
		self.peek(label, sql);
	}

	/// Opens a table or view in a tab of its own: the editor, its caret and the tabs of the last run stay as they are.
	fn peek(&mut self, label: String, sql: String) {
		if self.link.phase != Phase::Ready || self.busy() {
			self.notice = Some("A statement is running: wait for it, or cancel it, to open a table".to_owned());
			return;
		}
		self.screen = Screen::Query;
		self.notice = None;
		self.detach_cursor();
		self.run = Some(Run::new(VecDeque::from([(sql, None)]), 1, Some(label)));
		self.start_next();
	}

	/// "Insert SELECT at caret": the statement the peek would run, put in the script of a console of the selected
	/// connection instead.
	pub(super) fn side_insert(&mut self) {
		let Some(id) = self.side_conn.clone() else { return };
		let sql = self.link_of(&id).and_then(|l| {
			let row =
				l.side_rows.get(l.side_sel.as_ref().and_then(|s| l.side_rows.iter().position(|r| &r.id == s))?)?;
			let Target::Relation(db, schema, name, _) = &row.target else { return None };
			let cat = l.catalogs.get(db)?;
			Some((completion::open_statement(cat, schema, name), (!db.is_empty()).then(|| db.clone())))
		});
		let Some((sql, database)) = sql else { return };
		if !self.go_to_console_of(&id, database.as_deref()) {
			return;
		}
		self.editor.insert(&sql);
		self.zone = Zone::Editor;
		self.screen = Screen::Query;
		self.focus = Some(FocusReq::Field(Field::Editor));
	}

	// ---- keys ---------------------------------------------------------------------------------------------

	/// Every place the selection can be, top to bottom: each connection, then its schema rows when it shows them.
	fn side_flat(&self) -> Vec<At> {
		let mut all = Vec::new();
		for l in self.links() {
			all.push(At::Conn(l.id.clone()));
			if l.open && l.phase == Phase::Ready {
				all.extend((0..l.side_rows.len()).map(|i| At::Row(l.id.clone(), i)));
			}
		}
		all
	}

	/// Where the selection is now.
	fn side_at(&self) -> Option<At> {
		let id = self.side_conn.clone()?;
		let l = self.link_of(&id)?;
		match l.side_sel.as_ref().and_then(|s| l.side_rows.iter().position(|r| &r.id == s)) {
			Some(i) if l.open => Some(At::Row(id, i)),
			_ => Some(At::Conn(id)),
		}
	}

	fn go_to(&mut self, at: &At) {
		match at {
			At::Conn(id) => self.select_side(id, None),
			At::Row(id, i) => {
				let row = self.link_of(id).and_then(|l| l.side_rows.get(*i)).map(|r| r.id.clone());
				self.select_side(id, row);
			}
		}
		self.focus = Some(FocusReq::Blur);
	}

	/// Alt+B: the keys go to the sidebar, or back to the editor.
	pub(super) fn toggle_sidebar_zone(&mut self) {
		if self.zone == Zone::Sidebar {
			self.zone = Zone::Editor;
			self.focus = Some(FocusReq::Field(Field::Editor));
			return;
		}
		let id = self.side_conn.clone().unwrap_or_else(|| self.link.id.clone());
		let row = self.link_of(&id).and_then(|l| l.side_sel.clone());
		self.select_side(&id, row);
	}

	pub(super) fn side_key(&mut self, key: &Key) {
		let flat = self.side_flat();
		if flat.is_empty() {
			return;
		}
		let cur = self.side_at().and_then(|a| flat.iter().position(|f| *f == a));
		let n = flat.len();
		let go = |app: &mut Self, i: usize| app.go_to(&flat[i.min(n - 1)]);
		match key.name.as_str() {
			"down" | "j" => go(self, cur.map_or(0, |i| (i + 1).min(n - 1))),
			"up" | "k" => go(self, cur.map_or(0, |i| i.saturating_sub(1))),
			"home" => go(self, 0),
			"end" => go(self, n - 1),
			"right" | "l" => match cur.map(|i| flat[i].clone()) {
				Some(At::Conn(id)) => {
					if self.link_of(&id).is_some_and(|l| l.open) {
						go(self, cur.map_or(0, |i| i + 1));
					} else {
						self.set_open(&id, true);
					}
				}
				Some(At::Row(id, i)) => {
					let row = self.link_of(&id).and_then(|l| l.side_rows.get(i)).cloned();
					if let Some(r) = row {
						if r.expandable && !r.open {
							self.with_link(&id, |a| a.toggle_row(i));
						} else if r.open {
							go(self, cur.map_or(0, |i| i + 1));
						}
					}
				}
				None => go(self, 0),
			},
			"left" | "h" => match cur.map(|i| flat[i].clone()) {
				Some(At::Conn(id)) => {
					if self.link_of(&id).is_some_and(|l| l.open) {
						self.set_open(&id, false);
					}
				}
				Some(At::Row(id, i)) => {
					let (open, parent) = {
						let l = self.link_of(&id).expect("a row belongs to a connection");
						let depth = l.side_rows[i].depth;
						(l.side_rows[i].open, l.side_rows[..i].iter().rposition(|r| r.depth < depth))
					};
					if open {
						self.with_link(&id, |a| a.toggle_row(i));
					} else if let Some(p) = parent {
						self.go_to(&At::Row(id, p));
					} else {
						self.go_to(&At::Conn(id));
					}
				}
				None => {}
			},
			"space" | "enter" => match cur.map(|i| flat[i].clone()) {
				Some(At::Conn(id)) => self.conn_fold(&id),
				Some(At::Row(id, i)) => {
					if key.is("enter") {
						self.side_activate(&id, i);
					} else {
						self.with_link(&id, |a| a.toggle_row(i));
					}
				}
				None => {}
			},
			"i" => self.side_insert(),
			_ => {}
		}
	}

	// ---- the add and manage screens -----------------------------------------------------------------------

	/// Shows the add form or the connections list in place of the window.
	pub(super) fn open_conn_ui(&mut self, start: connui::Start) {
		let hosts = crate::sshconfig::hosts(&crate::sshconfig::default_path());
		self.conn_ui = Some(connui::Ui::new(self.config.clone(), self.waker.clone(), &start, hosts).embedded());
	}

	pub(super) fn conn_ui_update(&mut self, m: connui::Msg) {
		if let Some(ui) = &mut self.conn_ui {
			ui.update(m);
		}
		self.after_conn_ui();
	}

	/// Keys while the add or manage screen is showing.
	pub(super) fn conn_ui_key(&mut self, key: &Key) {
		if let Some(ui) = &mut self.conn_ui {
			ui.on_key(key);
		}
		self.after_conn_ui();
	}

	/// Looks at what the screen's threads have reported, and at whether the person is done with it.
	pub(super) fn after_conn_ui(&mut self) {
		let Some(ui) = &mut self.conn_ui else { return };
		ui.drain();
		// A save, a copy or a delete shows in the sidebar at once, behind the screen that is still open.
		if ui.take_changed() {
			self.reload_registry();
		}
		let Some(ui) = &mut self.conn_ui else { return };
		if !ui.quit {
			return;
		}
		let open = ui.open_after.take();
		self.conn_ui = None;
		if let Some(name) = open
			&& let Some(id) = self.links().into_iter().find(|l| l.conn.name == name).map(|l| l.id.clone())
		{
			self.set_open(&id, true);
			self.select_side(&id, None);
			if self.go_to_console_of(&id, None) {
				self.switch_console(self.consoles.active);
			}
		}
	}

	/// Reads the connections file again: new connections appear in the sidebar, deleted ones go (with their open
	/// consoles, whose files stay), and one whose settings changed is disconnected so that it logs in again with them.
	pub(super) fn reload_registry(&mut self) {
		self.reload_registry_of(false);
	}

	/// Looks at the connections file once a second and reads it again when anyone else changed it (another window's
	/// form, a text editor): the sidebar follows without a restart (DEC-047). A file that is unreadable, or has no
	/// connection in it, is said once and the window keeps what it has.
	pub(super) fn poll_config(&mut self) {
		if self.config_polled.elapsed() < Duration::from_secs(1) {
			return;
		}
		self.config_polled = Instant::now();
		let sig = file_sig(&self.config);
		if sig != self.config_sig {
			self.config_sig = sig;
			self.reload_registry_of(true);
		}
	}

	/// Remembers the file as it is now: this window wrote it, so reading it back is not news.
	pub(super) fn config_seen(&mut self) {
		self.config_sig = file_sig(&self.config);
	}

	/// [`Self::reload_registry`]; `watching`: an empty file is a notice, not the end of the window.
	fn reload_registry_of(&mut self, watching: bool) {
		self.config_seen();
		let conns = match config::load(&self.config) {
			Ok(c) => c,
			Err(e) => {
				self.notice = Some(e.to_string());
				return;
			}
		};
		if conns.is_empty() {
			if watching {
				self.notice = Some("connections.toml has no connections now: keeping the ones shown".to_owned());
			} else {
				self.notice = Some("No connections are left".to_owned());
				self.quit = true;
			}
			return;
		}
		let wanted: Vec<ConnId> = conns.iter().map(ConnId::of).collect();
		// The active console may belong to a connection that is gone: move to one that stays first.
		if !wanted.contains(&self.consoles.list[self.consoles.active].conn) {
			let stay = self.consoles.list.iter().position(|c| wanted.contains(&c.conn));
			match stay {
				Some(i) => self.switch_console(i),
				None => {
					self.console_new_for_unlinked(&wanted[0], &conns[0]);
				}
			}
		}
		let active_id = self.console_id();
		for gone in self.links().into_iter().map(|l| l.id.clone()).filter(|id| !wanted.contains(id)).collect::<Vec<_>>()
		{
			self.consoles.list.retain(|c| c.conn != gone);
			self.others.retain(|l| l.id != gone);
		}
		self.consoles.active = self.consoles.index_of(active_id).unwrap_or(0);
		let mut reshown: Vec<ConnId> = Vec::new();
		for (order, conn) in conns.into_iter().enumerate() {
			let id = ConnId::of(&conn);
			match self.link_of_mut(&id) {
				Some(l) => {
					l.order = order;
					// Which databases and schemas show is not a login setting: it applies to the open connection.
					let mut same_login = conn.clone();
					same_login.visibility = l.conn.visibility.clone();
					if same_login == l.conn {
						if l.conn.visibility != conn.visibility {
							l.conn.visibility = conn.visibility;
							reshown.push(id);
						}
					} else if l.conn != conn {
						l.stop();
						l.open = false;
						l.conn = conn;
						self.notice = Some("Connection settings changed: connect again to use them".to_owned());
					}
				}
				None => self.others.push(Link::idle(conn, order)),
			}
		}
		for id in reshown {
			self.with_link(&id, Self::apply_visibility);
		}
		self.save_window();
	}

	/// Opens a first console for a connection that has no link yet (the window's only one was deleted).
	fn console_new_for_unlinked(&mut self, id: &ConnId, conn: &Connection) {
		if self.link_of(id).is_none() {
			self.others.push(Link::idle(conn.clone(), usize::MAX));
		}
		self.console_new_for(id, None);
	}
}

/// One sidebar row as a list item: chevron or marker, indented name, muted detail, marker at the end.
///
/// A file has one database and one schema and nothing to choose from, so its rows have no menu of choices.
pub(super) fn side_item(i: usize, r: &sidebar::Row, conn: &str, file: bool) -> ui::Item<Msg> {
	let indent = "\u{2003}".repeat(r.depth * 2);
	let label = match &r.target {
		Target::Relation(..) => spans![indent, ui::span(r.label.clone()).style("strong")],
		Target::Schema(..) | Target::Database(_) => spans![indent, ui::span(r.label.clone()).style("strong")],
		_ => spans![indent, r.label.clone()],
	};
	let icon = if r.expandable {
		if r.open { "chev" } else { "chev-r" }
	} else {
		match &r.target {
			Target::Column(..) if r.value == "PK" => "key",
			Target::Column(..) => "columns",
			Target::Index(..) => "funnel",
			_ => "",
		}
	};
	let mut item = ui::item(label).key(i).detail(spans![ui::span(r.detail.clone()).style("muted")]).icon(icon);
	if !r.value.is_empty() {
		item = item.value(r.value.clone());
	}
	if r.value == "PK" {
		item = item.tone("accent");
	}
	if r.hidden {
		item = item.tone("muted");
	}
	if file { item } else { row_menu(item, r, conn) }
}

/// The right-click menu of a database or schema row (DEC-044): choose what to show, or hide this one.
fn row_menu(item: ui::Item<Msg>, r: &sidebar::Row, conn: &str) -> ui::Item<Msg> {
	let key = conn.to_owned();
	match &r.target {
		Target::Database(db) if !db.is_empty() && r.hidden => {
			let (k, d) = (key, db.clone());
			item.actions(Actions::new().menu(MenuItem::new("show-database", "Show this database").icon("eye")))
				.on_action("show-database", Msg::ShowDatabase(k, d))
		}
		Target::Database(db) if !db.is_empty() => {
			let (k1, k2, d1, d2) = (key.clone(), key, db.clone(), db.clone());
			item.actions(
				Actions::new()
					.menu(MenuItem::new("choose-schemas", "Choose schemas…").icon("list-checks"))
					.menu(MenuItem::new("hide-database", "Hide this database").icon("eye-off")),
			)
			.on_action("choose-schemas", Msg::ChooseSchemas(k1, d1))
			.on_action("hide-database", Msg::HideDatabase(k2, d2))
		}
		Target::Schema(db, schema) if !db.is_empty() => {
			let (k, d, s) = (key, db.clone(), schema.clone());
			item.actions(Actions::new().menu(MenuItem::new("hide-schema", "Hide this schema").icon("eye-off")))
				.on_action("hide-schema", Msg::HideSchema(k, d, s))
		}
		_ => item,
	}
}
