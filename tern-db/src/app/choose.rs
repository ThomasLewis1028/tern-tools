//! Choosing which databases and schemas of a connection the sidebar shows (DEC-044): the checklists that open from the
//! right-click menus, the "Hide" commands, and what happens to the catalogs when the choice changes.
//!
//! The choice lives in `connections.toml` ([`crate::connedit::set_visibility`]). What is not chosen is never queried: its
//! catalog is dropped from memory when it is hidden, and not read when the window opens, so completion offers only what is
//! shown. A console bound to a hidden database keeps working; the sidebar lists that database greyed, marked "hidden",
//! for as long as such a console is open.

use std::collections::BTreeSet;

use tern_sdk::ui::{Actions, MenuItem};

use super::*;
use crate::catalog::SchemaName;
use crate::config::Visibility;
use crate::connedit;
use crate::meta::MetaCommand;

/// What the open checklist chooses among.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Kind {
	/// The databases of the connection.
	Databases,
	/// The schemas of this database.
	Schemas(String),
}

/// The open checklist: every name the server lists, which are ticked, and where the cursor is.
pub(super) struct Chooser {
	pub conn: ConnId,
	pub kind: Kind,
	/// Every name, with whether it is one of the engine's own, in the server's order.
	pub items: Vec<(String, bool)>,
	pub checked: BTreeSet<String>,
	/// The engine's own names are listed too ("Show system databases").
	pub system: bool,
	/// The row with the keys, as an index into [`Chooser::listed`].
	pub cursor: usize,
	/// The names have been asked for and have not come.
	pub loading: bool,
	pub error: Option<String>,
}

/// What the checklist's controls report.
#[derive(Clone, Debug)]
pub enum ChooserMsg {
	/// A click on a row (its list item).
	Click(String),
	/// Tick every name.
	All,
	/// Untick every name.
	None,
	/// The "Show system …" switch.
	System(bool),
	/// Save the choice.
	Apply,
	/// Close without saving.
	Cancel,
}

impl Chooser {
	/// The rows shown: system names only when asked for or already ticked.
	pub fn listed(&self) -> Vec<&(String, bool)> {
		self.items.iter().filter(|(n, sys)| !sys || self.system || self.checked.contains(n)).collect()
	}

	fn toggle(&mut self, i: usize) {
		let Some(name) = self.listed().get(i).map(|(n, _)| n.clone()) else { return };
		if !self.checked.remove(&name) {
			self.checked.insert(name);
		}
	}

	/// The choice as it is stored: `None` when it is every name that is not the engine's own, which is what an absent
	/// setting means (so a database created later shows up on its own).
	pub fn result(&self) -> Option<Vec<String>> {
		let chosen: Vec<String> =
			self.items.iter().filter(|(n, _)| self.checked.contains(n)).map(|(n, _)| n.clone()).collect();
		let default: Vec<&String> = self.items.iter().filter(|(_, sys)| !sys).map(|(n, _)| n).collect();
		(chosen.iter().ne(default)).then_some(chosen)
	}
}

/// The setting to store for `shown` of `all`: `None` (everything that is not the engine's own) when that is what it is.
pub(super) fn stored(all: &[(String, bool)], shown: &[String]) -> Option<Vec<String>> {
	let chosen: Vec<String> = all.iter().filter(|(n, _)| shown.contains(n)).map(|(n, _)| n.clone()).collect();
	let default: Vec<&String> = all.iter().filter(|(_, sys)| !sys).map(|(n, _)| n).collect();
	chosen.iter().ne(default).then_some(chosen)
}

impl App {
	// ---- opening ------------------------------------------------------------------------------------------

	/// "Choose databases…": a checklist of every database on the server. They are read again (a cheap listing, no
	/// catalog) so it is current.
	pub(super) fn open_database_chooser(&mut self, id: &ConnId) {
		let Some(l) = self.link_of(id) else { return };
		if l.phase != Phase::Ready {
			self.notice = Some("Connect first: the databases are listed by the server".to_owned());
			return;
		}
		let items: Vec<(String, bool)> = l.server_dbs.iter().map(|d| (d.name.clone(), d.system)).collect();
		let checked = l.shown_databases().into_iter().collect();
		let system = l.conn.visibility.databases.is_some() && items.iter().any(|(n, s)| *s && l.shows_database(n));
		if let Some(m) = &l.meta {
			let _ = m.send(MetaCommand::Databases);
		}
		self.chooser = Some(Chooser {
			conn: id.clone(),
			kind: Kind::Databases,
			items,
			checked,
			system: system || l.show_system,
			cursor: 0,
			loading: l.server_dbs.is_empty(),
			error: None,
		});
		self.focus = Some(FocusReq::Blur);
	}

	/// "Choose schemas…": a checklist of the schemas of one database, listed without reading what is in them.
	pub(super) fn open_schema_chooser(&mut self, id: &ConnId, database: &str) {
		let Some(l) = self.link_of(id) else { return };
		if l.phase != Phase::Ready {
			self.notice = Some("Connect first: the schemas are listed by the server".to_owned());
			return;
		}
		let Some(m) = &l.meta else { return };
		let _ = m.send(MetaCommand::Schemas { database: database.to_owned() });
		self.chooser = Some(Chooser {
			conn: id.clone(),
			kind: Kind::Schemas(database.to_owned()),
			items: Vec::new(),
			checked: BTreeSet::new(),
			system: l.show_system,
			cursor: 0,
			loading: true,
			error: None,
		});
		self.focus = Some(FocusReq::Blur);
	}

	/// The server answered the listing of databases while a checklist of them is open.
	pub(super) fn chooser_databases_in(&mut self) {
		let id = self.link.id.clone();
		let Some(ch) = self.chooser.as_mut().filter(|c| c.conn == id && c.kind == Kind::Databases) else { return };
		ch.items = self.link.server_dbs.iter().map(|d| (d.name.clone(), d.system)).collect();
		ch.loading = false;
		ch.cursor = ch.cursor.min(ch.listed().len().saturating_sub(1));
	}

	/// The server answered the listing of a database's schemas.
	pub(super) fn chooser_schemas_in(&mut self, database: &str, result: Result<Vec<SchemaName>, DbError>) {
		let id = self.link.id.clone();
		let chosen: Option<Vec<String>> = self.link.conn.visibility.schemas_of(database).map(<[String]>::to_vec);
		let Some(ch) = self.chooser.as_mut().filter(|c| c.conn == id && c.kind == Kind::Schemas(database.to_owned()))
		else {
			return;
		};
		ch.loading = false;
		match result {
			Ok(names) => {
				ch.items = names.into_iter().map(|s| (s.name, s.system)).collect();
				ch.checked = match chosen {
					Some(list) => list.into_iter().collect(),
					None => ch.items.iter().filter(|(_, sys)| !sys).map(|(n, _)| n.clone()).collect(),
				};
			}
			Err(e) => ch.error = Some(e.message.clone()),
		}
	}

	// ---- the checklist's messages and keys ----------------------------------------------------------------

	pub(super) fn chooser_update(&mut self, m: ChooserMsg) {
		let Some(ch) = &mut self.chooser else { return };
		match m {
			ChooserMsg::Click(item) => {
				if let Some(i) = item_index(&item) {
					ch.cursor = i;
					ch.toggle(i);
				}
			}
			ChooserMsg::All => {
				ch.checked = ch.listed().iter().map(|(n, _)| n.clone()).chain(ch.checked.clone()).collect()
			}
			ChooserMsg::None => ch.checked.clear(),
			ChooserMsg::System(on) => ch.system = on,
			ChooserMsg::Apply => self.chooser_apply(),
			ChooserMsg::Cancel => self.chooser = None,
		}
	}

	/// Keys while a checklist is open: ↑↓ move, space ticks, `a` all, `n` none, `s` the system names, Enter saves,
	/// Escape closes.
	pub(super) fn chooser_key(&mut self, key: &Key) {
		let Some(ch) = &mut self.chooser else { return };
		let n = ch.listed().len();
		match key.name.as_str() {
			"escape" => self.chooser = None,
			"enter" => self.chooser_apply(),
			"down" | "j" => ch.cursor = (ch.cursor + 1).min(n.saturating_sub(1)),
			"up" | "k" => ch.cursor = ch.cursor.saturating_sub(1),
			"space" => ch.toggle(ch.cursor),
			"a" if !key.ctrl && !key.alt => self.chooser_update(ChooserMsg::All),
			"n" if !key.ctrl && !key.alt => self.chooser_update(ChooserMsg::None),
			"s" if !key.ctrl && !key.alt => {
				let on = !ch.system;
				self.chooser_update(ChooserMsg::System(on));
			}
			_ => {}
		}
	}

	fn chooser_apply(&mut self) {
		let Some(ch) = self.chooser.take() else { return };
		if ch.loading || ch.error.is_some() {
			return;
		}
		let Some(l) = self.link_of(&ch.conn) else { return };
		let mut vis = l.conn.visibility.clone();
		let result = ch.result();
		match &ch.kind {
			Kind::Databases => vis.databases = result,
			Kind::Schemas(db) => match result {
				Some(list) => {
					vis.schemas.insert(db.clone(), list);
				}
				None => {
					vis.schemas.remove(db);
				}
			},
		}
		self.set_visibility(&ch.conn, vis);
	}

	// ---- the Hide commands --------------------------------------------------------------------------------

	/// "Hide this database": the shown ones, less this.
	pub(super) fn hide_database(&mut self, id: &ConnId, database: &str) {
		let Some(l) = self.link_of(id) else { return };
		let mut shown = l.shown_databases();
		shown.retain(|d| d != database);
		let all: Vec<(String, bool)> = l.server_dbs.iter().map(|d| (d.name.clone(), d.system)).collect();
		let mut vis = l.conn.visibility.clone();
		vis.databases = stored(&all, &shown);
		self.set_visibility(id, vis);
	}

	/// "Show this database" (on one that is listed only because a console works in it): the shown ones, plus this.
	pub(super) fn show_database(&mut self, id: &ConnId, database: &str) {
		let Some(l) = self.link_of(id) else { return };
		let mut shown = l.shown_databases();
		shown.push(database.to_owned());
		let all: Vec<(String, bool)> = l.server_dbs.iter().map(|d| (d.name.clone(), d.system)).collect();
		let mut vis = l.conn.visibility.clone();
		vis.databases = stored(&all, &shown);
		self.set_visibility(id, vis);
	}

	/// "Hide this schema": the schemas of the database that show now, less this one.
	pub(super) fn hide_schema(&mut self, id: &ConnId, database: &str, schema: &str) {
		let Some(l) = self.link_of(id) else { return };
		let mut shown: Vec<String> = match l.conn.visibility.schemas_of(database) {
			Some(list) => list.to_vec(),
			None => {
				l.catalogs.get(database).map(|c| c.schemas.iter().map(|s| s.name.clone()).collect()).unwrap_or_default()
			}
		};
		shown.retain(|s| s != schema);
		let mut vis = l.conn.visibility.clone();
		vis.schemas.insert(database.to_owned(), shown);
		self.set_visibility(id, vis);
	}

	// ---- storing and applying ------------------------------------------------------------------------------

	/// Writes the choice to `connections.toml` (so it survives and every window sees it) and applies it here.
	pub(super) fn set_visibility(&mut self, id: &ConnId, vis: Visibility) {
		let name = self.conn_name(id).to_owned();
		match connedit::set_visibility(&self.config, &name, &vis) {
			Ok(()) => self.config_seen(),
			Err(e) => {
				self.notice = Some(format!("Could not save the choice: {e}"));
				return;
			}
		}
		self.with_link(id, |a| {
			a.link.conn.visibility = vis;
			a.apply_visibility();
		});
	}

	/// The current link's choice changed: catalogs of what is hidden go, catalogs read with another set of schemas go,
	/// and what is shown, open and not read yet is read.
	pub(super) fn apply_visibility(&mut self) {
		let shown = self.link.shown_databases();
		let keep: Vec<String> = self
			.link
			.catalogs
			.keys()
			.filter(|db| shown.contains(db) && self.link.scopes.get(*db) == Some(&self.link.scope_of(db)))
			.cloned()
			.collect();
		self.link.catalogs.retain(|db, _| keep.contains(db));
		self.link.scopes.retain(|db, _| keep.contains(db));
		self.load_shown();
		self.rebuild_side();
	}

	// ---- the page -----------------------------------------------------------------------------------------

	/// The right-click menu of a connection's head.
	pub(super) fn conn_menu(l: &Link) -> Actions {
		let ready = l.phase == Phase::Ready;
		let gate = |item: MenuItem| if ready { item } else { item.disabled("Connect first") };
		// A file has one database: nothing to choose, and `databases` is not a field of its configuration.
		let choose = MenuItem::new("choose-databases", "Choose databases…").icon("database");
		let choose = if l.conn.kind.is_file() { choose.hidden(true) } else { gate(choose) };
		let mut a = Actions::new()
			.menu(MenuItem::new("copy", "").hidden(true))
			.menu(choose)
			.menu(gate(MenuItem::new("refresh", "Refresh").icon("repeat")))
			.menu("-");
		a = if l.phase == Phase::Disconnected {
			a.menu(MenuItem::new("connect", "Connect").icon("plug"))
		} else {
			a.menu(MenuItem::new("disconnect", "Disconnect").icon("x"))
		};
		a.menu(MenuItem::new("edit-connection", "Edit connection…").icon("settings"))
	}

	/// The checklist's overlay, when one is open.
	pub(super) fn chooser_overlay(&self) -> Option<Node<Msg>> {
		let ch = self.chooser.as_ref()?;
		let databases = ch.kind == Kind::Databases;
		let noun = if databases { "databases" } else { "schemas" };
		let head = match &ch.kind {
			Kind::Databases => "Choose databases".to_owned(),
			Kind::Schemas(db) => format!("Choose schemas · {db}"),
		};
		let listed = ch.listed();
		let mut body_nodes: Vec<Node<Msg>> = Vec::new();
		let msg = |m: ChooserMsg| Msg::Chooser(m);
		let mut tools = ui::row()
			.key("tools")
			.gap("sm")
			.align("center")
			.child(ui::button("All").key("all").size("sm").keys(["a"]).on_click(msg(ChooserMsg::All)))
			.child(ui::button("None").key("none").size("sm").keys(["n"]).on_click(msg(ChooserMsg::None)));
		// Only when the engine has names of its own to show (PostgreSQL has no system databases).
		if ch.items.iter().any(|(_, system)| *system) {
			tools = tools.child(
				ui::switch(format!("Show system {noun}"))
					.key("system")
					.on(ch.system)
					.on_change(|c| Msg::Chooser(ChooserMsg::System(c.value.as_bool().unwrap_or(false)))),
			);
		}
		body_nodes.push(tools.into());
		if ch.loading {
			body_nodes.push(ui::shimmer(format!("Listing the {noun}…")).key("loading").into());
		} else if let Some(e) = &ch.error {
			body_nodes.push(ui::code(e.clone()).key("error").into());
		} else {
			let mut list = ui::list()
				.key("items")
				.max_fraction(0.5)
				.empty(spans![ui::span(format!("No {noun}")).style("muted")])
				.on_select(|i| Msg::Chooser(ChooserMsg::Click(i.to_owned())))
				.on_activate(|i| Msg::Chooser(ChooserMsg::Click(i.to_owned())));
			if !listed.is_empty() {
				list = list.selected(format!("layer.chooser.items.{}", ch.cursor.min(listed.len() - 1)));
			}
			for (i, (name, system)) in listed.iter().enumerate() {
				let ticked = ch.checked.contains(name);
				let mut item = ui::item(spans![if ticked { "\u{2611} " } else { "\u{2610} " }, name.clone()]).key(i);
				if *system {
					item = item.detail(spans![ui::span("system").style("muted")]);
				}
				list = list.child(item);
			}
			body_nodes.push(list.into());
			body_nodes.push(
				ui::text(spans![
					ui::span(format!("Unticked {noun} are not read: nothing in them is loaded or completed."))
						.style("muted")
				])
				.key("note")
				.into(),
			);
		}
		let chosen = ch.checked.len();
		let foot = ui::row()
			.key("foot")
			.gap("sm")
			.align("center")
			.justify("end")
			.child(
				ui::text(spans![ui::span(format!("{chosen} of {} {noun} shown", ch.items.len())).style("muted")])
					.key("count")
					.grow(1.0),
			)
			.child(ui::button("Cancel").key("cancel").variant("quiet").keys(["esc"]).on_click(msg(ChooserMsg::Cancel)))
			.child({
				let apply = ui::button("Apply")
					.key("apply")
					.variant("primary")
					.keys(["enter"])
					.on_click(msg(ChooserMsg::Apply));
				if ch.loading || ch.error.is_some() { apply.disabled("Wait for the list") } else { apply }
			});
		Some(
			ui::overlay()
				.key("chooser")
				.modal(true)
				.size("md")
				.head(head)
				.meta(self.conn_name(&ch.conn).to_owned())
				.icon("database")
				.foot(foot)
				.actions(Actions::new().outside("chooser-cancel"))
				.on_action("chooser-cancel", msg(ChooserMsg::Cancel))
				.children(body_nodes)
				.into(),
		)
	}
}

#[cfg(test)]
mod tests {
	use super::super::tests::app;
	use super::*;
	use crate::catalog::fixture::catalog;

	fn db(name: &str, system: bool) -> DatabaseName {
		DatabaseName { name: name.to_owned(), system }
	}

	fn named(list: &[(&str, bool)]) -> Vec<(String, bool)> {
		list.iter().map(|(n, s)| ((*n).to_owned(), *s)).collect()
	}

	fn strings(list: &[&str]) -> Vec<String> {
		list.iter().map(|s| (*s).to_owned()).collect()
	}

	/// A connected-looking window of one connection: databases `master` (system), A, B and C, with A and B read.
	fn window() -> App {
		let mut a = app();
		a.link.server_dbs = vec![db("master", true), db("A", false), db("B", false), db("C", false)];
		a.link.default_database = Some("A".to_owned());
		for name in ["A", "B"] {
			let mut c = catalog();
			c.database = Some(name.to_owned());
			a.link.catalogs.insert(name.to_owned(), c);
			a.link.scopes.insert(name.to_owned(), Scope::user());
		}
		a.rebuild_side();
		a
	}

	fn labels(a: &App) -> Vec<(usize, String, String)> {
		a.link.side_rows.iter().filter(|r| r.depth == 0).map(|r| (r.depth, r.label.clone(), r.value.clone())).collect()
	}

	#[test]
	fn what_is_stored_is_nothing_when_everything_that_is_not_the_engines_own_shows() {
		let all = named(&[("master", true), ("A", false), ("B", false)]);
		assert_eq!(stored(&all, &strings(&["A", "B"])), None, "the default is not written down");
		assert_eq!(stored(&all, &strings(&["B", "A"])), None, "order is the server's");
		assert_eq!(stored(&all, &strings(&["A"])), Some(strings(&["A"])));
		assert_eq!(stored(&all, &strings(&["master", "A", "B"])), Some(strings(&["master", "A", "B"])));
		assert_eq!(stored(&all, &[]), Some(Vec::new()), "nothing chosen is a choice");
	}

	#[test]
	fn the_checklist_lists_the_engines_own_names_only_when_asked_or_ticked() {
		let mut ch = Chooser {
			conn: ConnId::of_name("x"),
			kind: Kind::Databases,
			items: named(&[("master", true), ("A", false), ("B", false)]),
			checked: ["A", "B"].iter().map(|s| (*s).to_owned()).collect(),
			system: false,
			cursor: 0,
			loading: false,
			error: None,
		};
		let names = |ch: &Chooser| ch.listed().iter().map(|(n, _)| n.clone()).collect::<Vec<_>>();
		assert_eq!(names(&ch), ["A", "B"]);
		assert_eq!(ch.result(), None, "A and B are every database that is not the engine's own");
		ch.system = true;
		assert_eq!(names(&ch), ["master", "A", "B"]);
		ch.checked.insert("master".to_owned());
		ch.system = false;
		assert_eq!(names(&ch), ["master", "A", "B"], "a ticked system name stays in view");
		assert_eq!(ch.result(), Some(strings(&["master", "A", "B"])));
		ch.toggle(1);
		assert_eq!(ch.result(), Some(strings(&["master", "B"])));
		ch.checked.clear();
		assert_eq!(ch.result(), Some(Vec::new()));
	}

	#[test]
	fn hiding_a_database_drops_its_catalog_and_a_console_in_it_keeps_it_listed_as_hidden() {
		let mut a = window();
		assert_eq!(labels(&a).iter().map(|(_, l, _)| l.as_str()).collect::<Vec<_>>(), ["A", "B", "C"]);
		a.link.conn.visibility.databases = Some(strings(&["A"]));
		a.apply_visibility();
		assert!(a.link.catalogs.contains_key("A") && !a.link.catalogs.contains_key("B"), "B was hidden: not kept");
		assert_eq!(labels(&a).iter().map(|(_, l, _)| l.as_str()).collect::<Vec<_>>(), ["A"]);
		// A console that works in B keeps B on the list, greyed and marked, and it does not open or load.
		a.consoles.list[0].database = Some("B".to_owned());
		a.rebuild_side();
		let rows = labels(&a);
		assert_eq!(
			rows.iter().map(|(_, l, v)| (l.as_str(), v.as_str())).collect::<Vec<_>>(),
			[("A", ""), ("B", "hidden")]
		);
		let b = a.link.side_rows.iter().find(|r| r.label == "B").unwrap();
		assert!(b.hidden && !b.expandable && !b.open);
		a.link.expanded.insert(sidebar::database_id("B"));
		a.rebuild_side();
		assert!(a.link.side_rows.iter().filter(|r| r.depth > 0).all(|r| matches!(&r.target, Target::Schema(d, _) | Target::Relation(d, ..) | Target::Column(d, ..) | Target::Index(d, ..) if d == "A")), "nothing of B is listed");
		// With no console in it, it is gone from the list.
		a.consoles.list[0].database = None;
		a.rebuild_side();
		assert_eq!(labels(&a).len(), 1);
	}

	#[test]
	fn a_changed_choice_of_schemas_reads_that_catalog_again_and_nothing_else() {
		let mut a = window();
		a.link.conn.visibility.schemas.insert("A".to_owned(), strings(&["public"]));
		a.apply_visibility();
		assert!(!a.link.catalogs.contains_key("A"), "A was read with another scope: it is read again");
		assert!(a.link.catalogs.contains_key("B"), "B is as it was");
		assert_eq!(a.link.scope_of("A"), Scope::only(strings(&["public"])));
		assert_eq!(a.link.scope_of("B"), Scope::user());
		a.link.show_system = true;
		assert_eq!(a.link.scope_of("B"), Scope::system(), "the System toggle reaches databases without a choice");
		assert_eq!(a.link.scope_of("A"), Scope::only(strings(&["public"])), "and not those with one");
	}

	#[test]
	fn the_hide_commands_write_the_file_and_apply_the_choice() {
		let mut a = window();
		crate::connedit::append(&a.config, &a.link.conn).unwrap();
		let id = a.link.id.clone();
		a.hide_database(&id, "B");
		let on_disk = crate::config::load(&a.config).unwrap();
		assert_eq!(on_disk[0].visibility.databases, Some(strings(&["A", "C"])));
		assert!(!a.link.catalogs.contains_key("B"));
		assert_eq!(a.link.shown_databases(), ["A", "C"]);
		// Hiding the rest makes it explicit; showing B again brings back the default and removes the key.
		a.show_database(&id, "B");
		assert_eq!(crate::config::load(&a.config).unwrap()[0].visibility.databases, None);
		// A schema: the ones the catalog shows now, less this one.
		a.hide_schema(&id, "A", "sales");
		let on_disk = crate::config::load(&a.config).unwrap();
		assert_eq!(on_disk[0].visibility.schemas.get("A"), Some(&strings(&["pg_catalog", "public"])));
		assert_eq!(a.link.scope_of("A"), Scope::only(strings(&["pg_catalog", "public"])));
	}
}
