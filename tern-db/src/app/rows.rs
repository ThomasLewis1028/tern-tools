//! Editing rows from the results table: which row is selected, the card beside the table, and what saving,
//! inserting and deleting do with the answers of the editing connection ([`crate::rowedit`]).

use std::sync::Arc;

use tern_sdk::Key;

use super::{App, Field, FocusReq, Phase as Conn, Zone, edit_keys, row_index};
use crate::driver::{DbError, ErrorKind};
use crate::edit::{self, FieldKind, FieldState, Form, Plan, RowData, TableInfo};
use crate::history;
use crate::rowedit::{EditCommand, EditDone, EditOutput};
use crate::worker::Command;

/// Where a card is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
	/// Waiting for the table description or the fresh row.
	Loading,
	/// Showing the row (editable or not).
	Ready,
	/// A save or delete is in flight.
	Saving,
	/// Nothing matched: someone else changed or deleted the row.
	Conflict,
	/// Asking whether to delete.
	ConfirmDelete,
	/// Asking whether to allow writes for this session.
	ConfirmUnlock,
	/// The row no longer exists.
	Gone,
}

/// The card beside the table.
pub(super) struct Card {
	/// The grid row it shows; `None` for a row not inserted yet.
	pub row: Option<usize>,
	/// A new row.
	pub new_row: bool,
	/// The request in flight; answers to others are stale.
	pub req: u64,
	pub phase: Phase,
	/// Set when the result can be edited.
	pub plan: Option<Plan>,
	/// Why it can't be edited, in one line.
	pub reason: Option<String>,
	pub form: Option<Form>,
	/// The row as last read, as text.
	pub fresh: Vec<Option<String>>,
	/// The row version that was read.
	pub xmin: String,
	/// Columns whose values differed from the grid when the card opened.
	pub changed: Vec<String>,
	pub notice: Option<String>,
	pub error: Option<DbError>,
	/// The field with the keys.
	pub focus: Option<usize>,
	/// The read in flight is "Reload row": keep what was typed.
	pub keep_edits: bool,
	/// A save was tried: required fields now show as errors.
	pub attempted: bool,
}

impl Card {
	fn new(row: Option<usize>, new_row: bool, req: u64) -> Self {
		Self {
			row,
			new_row,
			req,
			phase: Phase::Loading,
			plan: None,
			reason: None,
			form: None,
			fresh: Vec::new(),
			xmin: String::new(),
			changed: Vec::new(),
			notice: None,
			error: None,
			focus: None,
			keep_edits: false,
			attempted: false,
		}
	}

	fn read_only(&mut self, reason: impl Into<String>) {
		self.reason = Some(reason.into());
		self.phase = Phase::Ready;
	}
}

/// The editing state of the current result.
#[derive(Default)]
pub(super) struct RowEdit {
	/// Why the statement's text rules editing out.
	pub statement: Option<&'static str>,
	/// The one table every column comes from.
	pub oid: Option<u32>,
	/// The selected grid row.
	pub sel: Option<usize>,
	pub card: Option<Card>,
}

impl App {
	/// Whether writes may be sent: the connection is read-write, or was unlocked for this session.
	pub(super) fn write_ok(&self) -> bool {
		!self.link.conn.read_only || self.link.unlocked
	}

	fn next_req(&mut self) -> u64 {
		self.req += 1;
		self.req
	}

	fn send_edit(&self, command: EditCommand) {
		if let Some(tx) = &self.link.edit_tx {
			let _ = tx.send(command);
		}
	}

	/// A statement starts or a result arrives: forget the old selection and card.
	pub(super) fn reset_rows(&mut self, sql: Option<&str>, oid: Option<u32>) {
		let dialect = self.link.conn.kind.dialect();
		self.rows =
			RowEdit { statement: sql.and_then(|s| edit::statement_problem(dialect, s)), oid, sel: None, card: None };
		if matches!(self.zone, Zone::Table | Zone::Card) {
			self.zone = Zone::Editor;
			self.focus = Some(FocusReq::Field(Field::Editor));
		}
	}

	/// Whether the current result is a table's rows that a card can open on.
	pub(super) fn can_edit_here(&self) -> bool {
		self.rows.statement.is_none() && self.rows.oid.is_some() && !self.results.shape.columns.is_empty()
	}

	// ---- opening ------------------------------------------------------------------------------------------

	/// Selects grid row `i` and opens its card.
	pub(super) fn row_select(&mut self, i: usize) {
		if i >= self.results.rows.len() {
			return;
		}
		self.rows.sel = Some(i);
		self.zone = Zone::Table;
		self.focus = Some(FocusReq::Blur);
		self.open_card(Some(i), false);
		self.rebuild_table();
	}

	/// Opens an empty card for a new row.
	pub(super) fn card_new(&mut self) {
		if self.link.phase != Conn::Ready || !self.can_edit_here() {
			return;
		}
		self.rows.sel = None;
		self.zone = Zone::Table;
		self.open_card(None, true);
		self.rebuild_table();
	}

	fn open_card(&mut self, row: Option<usize>, new_row: bool) {
		let req = self.next_req();
		let mut card = Card::new(row, new_row, req);
		if let Some(why) = self.rows.statement {
			card.read_only(why);
			self.rows.card = Some(card);
			return;
		}
		let Some(oid) = self.rows.oid else {
			card.read_only("this result isn't one table's columns");
			self.rows.card = Some(card);
			return;
		};
		self.rows.card = Some(card);
		// The OID is the one of the database the console's statement ran in.
		let database = self.link.database_of(self.consoles.list[self.consoles.active].database.as_deref());
		match self.link.table_cache.get(&(database.clone().unwrap_or_default(), oid)).cloned() {
			Some(info) => self.continue_card(&info),
			None => self.send_edit(EditCommand::Describe { id: req, database, oid }),
		}
	}

	/// The table is known: decide whether the result can be edited and ask for the fresh row.
	fn continue_card(&mut self, info: &Arc<TableInfo>) {
		let plan = edit::plan(&self.results.shape, Arc::clone(info));
		let req = self.next_req();
		let Some(card) = &mut self.rows.card else { return };
		let plan = match plan {
			Ok(p) => p,
			Err(why) => {
				card.read_only(why);
				return;
			}
		};
		card.plan = Some(plan.clone());
		if card.new_row {
			card.form = Some(Form::blank(&plan));
			card.phase = Phase::Ready;
			return;
		}
		let Some(row) = card.row.and_then(|i| self.results.rows.get(i)) else {
			card.read_only("the row is no longer in the grid");
			return;
		};
		let key: Option<Vec<String>> = plan.key_at.iter().map(|&at| edit::key_text(&row[at])).collect();
		let Some(key) = key else {
			card.read_only("a key column's type can't be matched by value");
			return;
		};
		card.req = req;
		card.phase = Phase::Loading;
		let cmd = EditCommand::Read { id: req, table: Arc::clone(&plan.table), cols: plan.cols.clone(), key };
		self.send_edit(cmd);
	}

	// ---- the editing connection answers ---------------------------------------------------------------------

	pub(super) fn on_edit_done(&mut self, d: EditDone) {
		if let Some(sql) = &d.sql {
			let ms = u64::try_from(d.took.as_millis()).unwrap_or(u64::MAX);
			let at = history::now_ms().saturating_sub(ms);
			let (rows, error) = match &d.result {
				Ok(EditOutput::Updated(Some(_)) | EditOutput::Inserted(_) | EditOutput::Deleted(true)) => (1, None),
				Ok(_) => (0, None),
				Err(e) => (0, Some(e.message.clone())),
			};
			let dialect = self.link.conn.kind.dialect();
			let _ = self.link.history.record(history::Entry::new(dialect, sql, at, ms, rows, error));
			self.hist_sel = 0;
		}
		if let Ok(EditOutput::Described(t)) = &d.result {
			self.link.table_cache.insert((t.database.clone().unwrap_or_default(), t.oid), Arc::clone(t));
		}
		// The answer belongs to whichever tab of whichever console asked, showing or not.
		let Some((console, tab)) = self.owner_of_req(d.id) else { return };
		self.with_console(console, |a| {
			a.with_tab(tab, |a| a.apply_edit_done(d.result));
		});
	}

	/// The console and tab whose card is waiting for request `req`.
	fn owner_of_req(&self, req: u64) -> Option<(u64, u64)> {
		if let Some(tab) = self.tab_for_req(req) {
			return Some((self.console_id(), tab));
		}
		let waiting = |r: &RowEdit| r.card.as_ref().is_some_and(|c| c.req == req);
		self.consoles.list.iter().find_map(|c| {
			let tabs = &c.state.as_ref()?.tabs;
			tabs.items.iter().find(|t| waiting(&t.data.rows)).map(|t| (c.id, t.meta.id))
		})
	}

	/// The id of the tab whose card is waiting for request `req`.
	fn tab_for_req(&self, req: u64) -> Option<u64> {
		let waiting = |r: &RowEdit| r.card.as_ref().is_some_and(|c| c.req == req);
		let active = self.tabs.active;
		self.tabs
			.items
			.iter()
			.enumerate()
			.find(|(i, t)| if *i == active { waiting(&self.rows) } else { waiting(&t.data.rows) })
			.map(|(_, t)| t.meta.id)
	}

	fn apply_edit_done(&mut self, result: Result<EditOutput, DbError>) {
		match result {
			Err(e) => {
				if e.kind == ErrorKind::Connection {
					self.notice =
						Some("the editing connection was lost; reload the row to be sure of its state".to_owned());
				}
				if let Some(card) = &mut self.rows.card {
					card.error = Some(e);
					card.phase = Phase::Ready;
					if card.form.is_none() && card.reason.is_none() {
						card.reason = Some("the row could not be read".to_owned());
					}
				}
			}
			Ok(EditOutput::Described(t)) => self.continue_card(&t),
			Ok(EditOutput::Row(row)) => self.on_row(row),
			Ok(EditOutput::Updated(Some(row))) => self.on_saved(row, "Saved"),
			Ok(EditOutput::Updated(None) | EditOutput::Deleted(false)) => {
				if let Some(card) = &mut self.rows.card {
					card.phase = Phase::Conflict;
					card.error = None;
				}
			}
			Ok(EditOutput::Inserted(row)) => self.on_inserted(row),
			Ok(EditOutput::Deleted(true)) => {
				if let Some(i) = self.rows.card.as_ref().and_then(|c| c.row) {
					self.results.rows.remove(i);
				}
				self.rows.sel = None;
				self.rows.card = None;
				self.notice = Some("row deleted".to_owned());
				self.rebuild_table();
			}
		}
	}

	/// The fresh row: show it, and say what differed from the grid.
	fn on_row(&mut self, row: Option<RowData>) {
		let Some(card) = &mut self.rows.card else { return };
		let Some(row) = row else {
			card.phase = Phase::Gone;
			card.form = None;
			return;
		};
		let Some(plan) = card.plan.clone() else { return };
		let mut changed = Vec::new();
		if let Some(grid) = card.row.and_then(|i| self.results.rows.get_mut(i)) {
			for (c, (old, new)) in grid.iter().zip(&row.values).enumerate() {
				if old.display() != new.display() {
					changed.push(plan.table.columns[plan.cols[c]].name.clone());
				}
			}
			if !changed.is_empty() {
				grid.clone_from(&row.values);
			}
		}
		card.changed = changed;
		card.xmin.clone_from(&row.xmin);
		card.fresh.clone_from(&row.texts);
		match (&mut card.form, card.keep_edits) {
			(Some(form), true) => form.rebase(&row.texts),
			(slot, _) => *slot = Some(Form::of_row(&plan, &row.texts)),
		}
		card.keep_edits = false;
		card.error = None;
		card.phase = Phase::Ready;
		self.rebuild_table();
	}

	fn on_saved(&mut self, row: RowData, notice: &str) {
		let Some(card) = &mut self.rows.card else { return };
		let Some(plan) = card.plan.clone() else { return };
		if let Some(grid) = card.row.and_then(|i| self.results.rows.get_mut(i)) {
			grid.clone_from(&row.values);
		}
		card.xmin.clone_from(&row.xmin);
		card.fresh.clone_from(&row.texts);
		card.form = Some(Form::of_row(&plan, &row.texts));
		card.changed.clear();
		card.error = None;
		card.notice = Some(notice.to_owned());
		card.phase = Phase::Ready;
		self.rebuild_table();
	}

	fn on_inserted(&mut self, row: RowData) {
		self.results.rows.push(row.values.clone());
		let at = self.results.rows.len() - 1;
		self.rows.sel = Some(at);
		if let Some(card) = &mut self.rows.card {
			card.row = Some(at);
			card.new_row = false;
		}
		self.on_saved(row, "Inserted");
	}

	// ---- what the person does ---------------------------------------------------------------------------------

	fn field_mut(&mut self, i: usize) -> Option<&mut FieldState> {
		self.rows.card.as_mut()?.form.as_mut()?.fields.get_mut(i)
	}

	/// Whether the person can change field `i` of the open card.
	pub(super) fn field_editable(&self, i: usize) -> bool {
		let Some(card) = &self.rows.card else { return false };
		let (Some(form), Some(plan)) = (&card.form, &card.plan) else { return false };
		let Some(f) = form.fields.get(i) else { return false };
		let c = &plan.table.columns[f.col];
		self.write_ok()
			&& card.phase == Phase::Ready
			&& c.insertable()
			&& (card.new_row || !plan.table.key.contains(&f.col))
	}

	/// A new row's field that has a default and has not been touched: Tab passes it by.
	fn defaulted_and_untouched(&self, i: usize) -> bool {
		let Some(card) = &self.rows.card else { return false };
		let (Some(form), Some(plan)) = (&card.form, &card.plan) else { return false };
		let Some(f) = form.fields.get(i) else { return false };
		let c = &plan.table.columns[f.col];
		card.new_row && !f.touched && (c.default.is_some() || c.generated == crate::edit::Generated::IdentityDefault)
	}

	/// Why field `i` can't be changed, for its hint.
	pub(super) fn field_why_not(&self, i: usize) -> Option<&'static str> {
		let card = self.rows.card.as_ref()?;
		let (form, plan) = (card.form.as_ref()?, card.plan.as_ref()?);
		let f = form.fields.get(i)?;
		let c = &plan.table.columns[f.col];
		if !c.insertable() {
			Some("generated")
		} else if !card.new_row && plan.table.key.contains(&f.col) {
			Some("key")
		} else {
			None
		}
	}

	pub(super) fn card_edit(&mut self, i: usize, from: usize, to: usize, text: &str, cursor: usize, len: usize) {
		if !self.field_editable(i) {
			return;
		}
		if let Some(f) = self.field_mut(i) {
			let before = f.buf.text();
			f.buf.apply_edit(from, to, text, cursor, len);
			if f.buf.text() != before {
				f.touched = true;
				f.null = false;
			}
		}
	}

	pub(super) fn card_undo(&mut self, i: usize) {
		if !self.field_editable(i) {
			return;
		}
		if let Some(f) = self.field_mut(i) {
			f.buf.undo();
		}
	}

	pub(super) fn card_set(&mut self, i: usize, text: &str) {
		if !self.field_editable(i) {
			return;
		}
		if let Some(f) = self.field_mut(i) {
			f.buf.set_text(text);
			f.null = false;
			f.touched = true;
		}
	}

	pub(super) fn card_null(&mut self, i: usize, on: bool) {
		if !self.field_editable(i) {
			return;
		}
		if let Some(f) = self.field_mut(i) {
			f.null = on;
			f.touched = true;
		}
	}

	pub(super) fn card_focus(&mut self, i: usize) {
		self.zone = Zone::Card;
		if let Some(card) = &mut self.rows.card {
			card.focus = Some(i);
		}
		self.focus_card_field(i);
	}

	/// Asks Tern to put the caret in field `i` when it is a text field.
	fn focus_card_field(&mut self, i: usize) {
		let text = self.rows.card.as_ref().and_then(|c| {
			let f = c.form.as_ref()?.fields.get(i)?;
			let kind = &c.plan.as_ref()?.table.columns[f.col].kind;
			Some(!matches!(kind, FieldKind::Bool | FieldKind::Enum(_) | FieldKind::Date))
		});
		self.focus = Some(if text == Some(true) { FocusReq::Field(Field::Col(i)) } else { FocusReq::Blur });
	}

	pub(super) fn card_save(&mut self) {
		if self.link.phase != Conn::Ready {
			return;
		}
		let write = self.write_ok();
		let req = self.next_req();
		let Some(card) = &mut self.rows.card else { return };
		if card.phase != Phase::Ready {
			return;
		}
		let (Some(form), Some(plan)) = (&card.form, &card.plan) else { return };
		if !write {
			self.notice = Some("writes are off for this connection: allow them for the session first".to_owned());
			return;
		}
		if !form.dirty() {
			return;
		}
		card.attempted = true;
		if let Some((i, msg)) = form.first_error(&plan.table) {
			let name = plan.table.columns[form.fields[i].col].name.clone();
			card.focus = Some(i);
			self.notice = Some(format!("{name}: {msg}"));
			return;
		}
		let changes = form.changes(&plan.table);
		if changes.is_empty() {
			return;
		}
		let (table, cols) = (Arc::clone(&plan.table), plan.cols.clone());
		let cmd = if card.new_row {
			EditCommand::Insert { id: req, table, cols, values: changes, write }
		} else {
			let Some(key) = key_of(plan, &card.fresh) else { return };
			EditCommand::Update { id: req, table, cols, key, xmin: card.xmin.clone(), changes, write }
		};
		card.req = req;
		card.phase = Phase::Saving;
		card.error = None;
		card.notice = None;
		self.send_edit(cmd);
	}

	pub(super) fn card_revert(&mut self) {
		let Some(card) = &mut self.rows.card else { return };
		let Some(plan) = &card.plan else { return };
		card.form = Some(if card.new_row { Form::blank(plan) } else { Form::of_row(plan, &card.fresh) });
		card.error = None;
		card.notice = None;
	}

	pub(super) fn card_close(&mut self) {
		self.rows.card = None;
		self.rows.sel = None;
		if matches!(self.zone, Zone::Card | Zone::Table) {
			self.zone = Zone::Editor;
			self.focus = Some(FocusReq::Field(Field::Editor));
		}
		self.rebuild_table();
	}

	pub(super) fn card_delete_ask(&mut self) {
		let write = self.write_ok();
		let Some(card) = &mut self.rows.card else { return };
		if card.phase != Phase::Ready || card.new_row || card.plan.is_none() {
			return;
		}
		if !write {
			self.notice = Some("writes are off for this connection: allow them for the session first".to_owned());
			return;
		}
		card.phase = Phase::ConfirmDelete;
	}

	pub(super) fn card_delete_go(&mut self) {
		let req = self.next_req();
		let write = self.write_ok();
		let Some(card) = &mut self.rows.card else { return };
		let Some(plan) = &card.plan else { return };
		let Some(key) = key_of(plan, &card.fresh) else { return };
		let cmd = EditCommand::Delete { id: req, table: Arc::clone(&plan.table), key, xmin: card.xmin.clone(), write };
		card.req = req;
		card.phase = Phase::Saving;
		self.send_edit(cmd);
	}

	/// Escape or Cancel on a confirm strip.
	pub(super) fn card_confirm_cancel(&mut self) {
		if let Some(card) = &mut self.rows.card
			&& matches!(card.phase, Phase::ConfirmDelete | Phase::ConfirmUnlock)
		{
			card.phase = Phase::Ready;
		}
	}

	pub(super) fn card_unlock_ask(&mut self) {
		if let Some(card) = &mut self.rows.card
			&& card.phase == Phase::Ready
		{
			card.phase = Phase::ConfirmUnlock;
		}
	}

	pub(super) fn card_unlock_go(&mut self) {
		self.link.unlocked = true;
		self.send(Command::AllowWrites);
		self.notice = Some("writes allowed for this session".to_owned());
		if let Some(card) = &mut self.rows.card {
			card.phase = Phase::Ready;
		}
	}

	/// "Reload row" (keep what was typed) or "Discard" (take the database's row).
	pub(super) fn card_reread(&mut self, keep_edits: bool) {
		let req = self.next_req();
		let Some(card) = &mut self.rows.card else { return };
		let Some(plan) = &card.plan else { return };
		let Some(key) = key_of(plan, &card.fresh) else { return };
		let cmd = EditCommand::Read { id: req, table: Arc::clone(&plan.table), cols: plan.cols.clone(), key };
		card.req = req;
		card.keep_edits = keep_edits;
		card.phase = Phase::Loading;
		self.send_edit(cmd);
	}

	/// The card's confirm strip, if one is open.
	pub(super) fn confirming(&self) -> Option<Phase> {
		self.rows.card.as_ref().map(|c| c.phase).filter(|p| matches!(p, Phase::ConfirmDelete | Phase::ConfirmUnlock))
	}

	// ---- keys ---------------------------------------------------------------------------------------------

	/// The fields Tab visits: those the person can change.
	fn tab_stops(&self) -> Vec<usize> {
		let n = self.rows.card.as_ref().and_then(|c| c.form.as_ref()).map_or(0, |f| f.fields.len());
		(0..n).filter(|&i| self.field_editable(i) && !self.defaulted_and_untouched(i)).collect()
	}

	/// Moves the keys to the next (or previous) editable field.
	pub(super) fn card_tab(&mut self, back: bool) {
		let stops = self.tab_stops();
		if stops.is_empty() {
			return;
		}
		let cur = self.rows.card.as_ref().and_then(|c| c.focus);
		let next = match cur.and_then(|c| stops.iter().position(|&s| s == c)) {
			Some(p) if back => stops[(p + stops.len() - 1) % stops.len()],
			Some(p) => stops[(p + 1) % stops.len()],
			None if back => stops[stops.len() - 1],
			None => stops[0],
		};
		self.card_focus(next);
	}

	/// Keys while the table has them: ↑/↓ choose a row, Enter goes into the card.
	pub(super) fn table_key(&mut self, key: &Key) {
		let n = self.results.rows.len();
		let cur = self.rows.sel;
		match key.name.as_str() {
			"down" | "j" if n > 0 => self.row_select(cur.map_or(0, |i| (i + 1).min(n - 1))),
			"up" | "k" if n > 0 => self.row_select(cur.map_or(0, |i| i.saturating_sub(1))),
			"home" if n > 0 => self.row_select(0),
			"end" if n > 0 => self.row_select(n - 1),
			"enter" | "tab" => {
				if self.rows.card.is_some() {
					self.card_tab(false);
				} else if let Some(i) = cur {
					self.row_select(i);
				}
			}
			_ => {}
		}
	}

	/// Keys while the card has them.
	pub(super) fn card_key(&mut self, key: &Key) {
		if key.name == "tab" {
			self.card_tab(key.shift);
			return;
		}
		let Some(i) = self.rows.card.as_ref().and_then(|c| c.focus) else { return };
		if !self.field_editable(i) {
			return;
		}
		let kind = self.rows.card.as_ref().and_then(|c| {
			let f = c.form.as_ref()?.fields.get(i)?;
			Some(c.plan.as_ref()?.table.columns[f.col].kind.clone())
		});
		let Some(kind) = kind else { return };
		match (&kind, key.name.as_str()) {
			(FieldKind::Bool, "space" | "enter") => {
				let on = self.field_mut(i).is_some_and(|f| !f.null && f.buf.text() == "true");
				self.card_set(i, if on { "false" } else { "true" });
			}
			(FieldKind::Bool, _) => {}
			(FieldKind::Enum(labels), "up" | "down") => {
				let cur = self.field_mut(i).and_then(|f| labels.iter().position(|l| *l == f.buf.text()));
				let n = labels.len();
				let next = match (cur, key.name.as_str()) {
					(None, _) => 0,
					(Some(p), "down") => (p + 1) % n,
					(Some(p), _) => (p + n - 1) % n,
				};
				if let Some(l) = labels.get(next) {
					self.card_set(i, l);
				}
			}
			(FieldKind::Enum(_), _) => {}
			_ => {
				if let Some(f) = self.field_mut(i) {
					let before = f.buf.text();
					let multiline = f.buf.is_multiline();
					edit_keys(&mut f.buf, key, multiline);
					if f.buf.text() != before {
						f.touched = true;
						f.null = false;
					}
				}
			}
		}
	}

	/// Escape in the table or card: revert what was typed, else close the card, else leave the table.
	pub(super) fn escape_rows(&mut self) -> bool {
		if self.confirming().is_some() {
			self.card_confirm_cancel();
			return true;
		}
		match self.zone {
			Zone::Card => {
				let dirty = self.rows.card.as_ref().and_then(|c| c.form.as_ref()).is_some_and(Form::dirty);
				if dirty {
					self.card_revert();
				} else {
					self.zone = Zone::Table;
					self.focus = Some(FocusReq::Blur);
				}
				true
			}
			Zone::Table => {
				self.card_close();
				true
			}
			_ => false,
		}
	}

	/// A click on a grid row (`r12`).
	pub(super) fn on_row_message(&mut self, id: &str) {
		if let Some(i) = row_index(id) {
			self.row_select(i);
		}
	}
}

/// The key values of a row as text, from the last read.
fn key_of(plan: &Plan, fresh: &[Option<String>]) -> Option<Vec<String>> {
	plan.key_at.iter().map(|&at| fresh.get(at).cloned().flatten()).collect()
}
