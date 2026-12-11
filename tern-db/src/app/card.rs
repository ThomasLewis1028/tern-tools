//! The row card beside the results table, and the strip in the dock that asks before deleting a row or allowing
//! writes. One field per column, each matched to its type; changed fields are marked.

use tern_sdk::spans;
use tern_sdk::ui::{self, Bound, Extent, Node, SwitchVariant};

use super::rows::{Card, Phase};
use super::{App, Field, Msg};
use crate::edit::{FieldKind, FieldState, Generated, TableColumn};
use crate::value::Value;

/// The card's node id: `main` › `body` › `work` › `bottom` › `output` › `master` › `card`.
pub(super) const CARD_ID: &str = "main.body.work.bottom.output.master.card";

impl App {
	/// The card for the selected row (or a new one), when there is one.
	pub(super) fn card_node(&self) -> Option<Node<Msg>> {
		let card = self.rows.card.as_ref()?;
		let mut node = ui::card().key("card").min(Bound::w(Extent::Ch(44.0))).max(Bound::w(Extent::Ch(56.0)));
		let editable_card = card.plan.is_some() && card.reason.is_none();
		let locked = editable_card && !self.write_ok();
		node = node
			.icon(if card.reason.is_some() || locked {
				"lock"
			} else if card.new_row {
				"plus"
			} else {
				"columns"
			})
			.head(self.card_title(card))
			.meta(self.card_meta(card))
			.end(self.card_buttons(card, locked));
		let mut body: Vec<Node<Msg>> = Vec::new();
		if locked {
			body.push(
				ui::row()
					.key("locked")
					.gap("sm")
					.align("center")
					.justify("between")
					.child(
						ui::text(spans![ui::span("Read-only connection: the fields are locked.").style("muted")])
							.key("why"),
					)
					.child(
						ui::button("Allow writes this session")
							.key("unlock")
							.size("sm")
							.icon("lock")
							.on_click(Msg::CardUnlock),
					)
					.into(),
			);
		}
		if let Some(why) = &card.reason {
			body.push(ui::text(spans![ui::span(format!("Read-only: {why}.")).style("muted")]).key("reason").into());
			body.push(self.grid_row_facts(card));
		}
		match card.phase {
			Phase::Loading if card.form.is_none() && card.reason.is_none() => {
				body.push(ui::shimmer("Reading the row…").key("loading").into());
			}
			Phase::Gone => body.push(
				ui::card()
					.key("gone")
					.tone("error")
					.icon("warn")
					.head("This row no longer exists")
					.meta("someone deleted it")
					.into(),
			),
			Phase::Conflict => body.push(self.conflict_card(card)),
			_ => {}
		}
		if let Some(n) = &card.notice {
			body.push(ui::text(spans![ui::span(n.clone()).style("success")]).key("notice").into());
		}
		if !card.changed.is_empty() {
			body.push(
				ui::text(spans![
					ui::span(format!(
						"Changed since the grid read it: {}. Showing the current values.",
						card.changed.join(", ")
					))
					.style("warning")
				])
				.key("changed")
				.into(),
			);
		}
		if let Some(p) = &card.plan
			&& let crate::edit::RowCheck::Values { unchecked } = &p.table.check
			&& !unchecked.is_empty()
		{
			body.push(
				ui::text(spans![
					ui::span(format!("Not checked for conflicts: {}.", unchecked.join(", "))).style("muted")
				])
				.key("unchecked")
				.into(),
			);
		}
		if let Some(e) = &card.error {
			body.push(self.edit_error(e));
		}
		if let (Some(form), Some(_)) = (&card.form, &card.plan) {
			let errors = form.errors(&card.plan.as_ref().expect("plan").table);
			for (i, f) in form.fields.iter().enumerate() {
				body.push(self.field_node(i, f, errors.iter().find(|e| e.0 == i).map(|e| e.1.as_str())));
			}
		}
		Some(node.children(body).into())
	}

	fn card_title(&self, card: &Card) -> String {
		match (&card.plan, card.new_row) {
			(Some(p), true) => format!("New row in {}", p.table.name),
			(Some(p), false) => p.table.name.clone(),
			(None, _) => {
				self.rows.card.as_ref().and_then(|c| c.row).map_or("Row".to_owned(), |i| format!("Row {}", i + 1))
			}
		}
	}

	fn card_meta(&self, card: &Card) -> String {
		let Some(p) = &card.plan else { return String::new() };
		let key: Vec<String> = p
			.key_at
			.iter()
			.zip(&p.table.key)
			.map(|(at, k)| {
				let name = &p.table.columns[*k].name;
				match card.fresh.get(*at) {
					Some(Some(v)) if !card.new_row => format!("{name} = {v}"),
					_ => name.clone(),
				}
			})
			.collect();
		if card.new_row { format!("{}.{}", p.table.schema, p.table.name) } else { key.join(", ") }
	}

	fn card_buttons(&self, card: &Card, locked: bool) -> Node<Msg> {
		let dirty = card.form.as_ref().is_some_and(crate::edit::Form::dirty);
		let ready = card.phase == Phase::Ready;
		let mut row = ui::row().key("end").gap("sm").align("center");
		if card.plan.is_some() && card.reason.is_none() {
			if dirty && ready {
				row = row.child(
					ui::button("Revert")
						.key("revert")
						.variant("quiet")
						.size("sm")
						.icon("undo")
						.on_click(Msg::CardRevert),
				);
			}
			if !card.new_row && ready && !locked {
				row = row.child(
					ui::button("")
						.key("delete")
						.variant("quiet")
						.size("sm")
						.icon("trash")
						.keys(["alt", "d"])
						.on_click(Msg::CardDelete),
				);
			}
			let mut save = ui::button(if card.new_row { "Insert" } else { "Save" })
				.key("save")
				.variant("primary")
				.size("sm")
				.icon("save")
				.keys(["ctrl", "s"])
				.busy(card.phase == Phase::Saving)
				.on_click(Msg::CardSave);
			if locked {
				save = save.disabled("This connection is read-only: allow writes for the session first");
			} else if !ready {
				save = save.disabled("Resolve the conflict first");
			} else if !dirty {
				save = save.disabled("Nothing changed");
			}
			row = row.child(save);
		}
		row = row.child(ui::button("").key("close").variant("quiet").size("sm").icon("x").on_click(Msg::CardClose));
		row.into()
	}

	/// The grid row's values as facts, for a row that can't be edited.
	fn grid_row_facts(&self, card: &Card) -> Node<Msg> {
		let mut kv = ui::kv().key("facts");
		if let Some(row) = card.row.and_then(|i| self.results.rows.get(i)) {
			for (c, v) in self.results.shape.columns.iter().zip(row) {
				let cell = v.cell();
				kv = kv.item(
					c.name.clone(),
					if matches!(v, Value::Null) {
						ui::span("NULL").style("muted")
					} else {
						ui::span(cell.text).style("mono")
					},
				);
			}
		}
		kv.into()
	}

	fn conflict_card(&self, card: &Card) -> Node<Msg> {
		ui::card()
			.key("conflict")
			.tone("error")
			.icon("warn")
			.head("Changed by someone else since you opened it")
			.meta(if card.new_row { "" } else { "nothing was saved" })
			.end(
				ui::row()
					.key("end")
					.gap("sm")
					.child(ui::button("Discard").key("discard").variant("quiet").size("sm").on_click(Msg::CardDiscard))
					.child(ui::button("Reload row").key("reload").size("sm").icon("repeat").on_click(Msg::CardReload)),
			)
			.child(
				ui::text(spans![
					ui::span(
						"Reload row keeps what you typed beside the database's new values. Discard takes the database's row."
					)
					.style("muted")
				])
				.key("what"),
			)
			.into()
	}

	fn edit_error(&self, e: &crate::driver::DbError) -> Node<Msg> {
		let mut meta = Vec::new();
		if !e.code.is_empty() {
			meta.push(format!("SQLSTATE {}", e.code));
		}
		meta.push(e.severity.clone());
		let mut c = ui::card().key("error").tone("error").icon("warn").head(e.message.clone()).meta(meta.join(" · "));
		let mut facts = ui::kv();
		let mut any = false;
		for (k, v) in [("Detail", &e.detail), ("Hint", &e.hint)] {
			if let Some(v) = v {
				facts = facts.item(k, v.clone());
				any = true;
			}
		}
		if any {
			c = c.child(facts.key("facts"));
		}
		c.into()
	}

	fn field_node(&self, i: usize, f: &FieldState, error: Option<&str>) -> Node<Msg> {
		let plan = self.rows.card.as_ref().and_then(|c| c.plan.as_ref()).expect("a form has a plan");
		let c = &plan.table.columns[f.col];
		let editable = self.field_editable(i);
		let changed = if self.rows.card.as_ref().is_some_and(|c| c.new_row) { f.touched } else { f.changed() };
		let mut label =
			vec![ui::span(c.name.clone()).style("strong"), ui::span(format!("  {}", c.type_label)).style("muted")];
		if changed {
			label.push(ui::span("  edited").style("accent"));
		}
		let mut field = ui::field(label).key(format!("f{i}"));
		let attempted = self.rows.card.as_ref().is_some_and(|c| c.attempted);
		let mut hint = self.field_hint(i, f, c);
		let error = match error {
			Some("required") if !attempted => {
				hint = Some("required".to_owned());
				None
			}
			e => e,
		};
		match error {
			Some(e) if changed || e == "required" => field = field.error(e.to_owned()),
			_ if f.theirs.is_some() => field = field.warning(hint.clone().unwrap_or_default()),
			_ if changed => field = field.warning(true),
			_ => {}
		}
		if let Some(h) = hint {
			field = field.hint(h);
		}
		let control = self.control(i, f, c, editable);
		let mut line = ui::row()
			.key("line")
			.gap("sm")
			.align("center")
			.min(Bound::w(Extent::Fraction(1.0)))
			.child(ui::col().key("c").grow(1.0).min(Bound::w(Extent::Ch(1.0))).child(control));
		if c.nullable && c.insertable() {
			line = line.child(
				ui::switch("NULL")
					.key("null")
					.variant(SwitchVariant::Compact)
					.on(f.null)
					.disabled(!editable)
					.on_change(move |ch| Msg::CardNull(i, ch.value.as_bool().unwrap_or(false))),
			);
		}
		field.child(line).into()
	}

	fn field_hint(&self, i: usize, f: &FieldState, c: &TableColumn) -> Option<String> {
		if let Some(Some(t)) = &f.theirs {
			return Some(format!("in the database now: {t}"));
		}
		if f.theirs == Some(None) {
			return Some("in the database now: NULL".to_owned());
		}
		match self.field_why_not(i) {
			Some("key") => return Some("part of the key: not editable".to_owned()),
			Some(_) => {
				return Some(match c.generated {
					Generated::Stored => "generated: not editable".to_owned(),
					_ => "always generated: not editable".to_owned(),
				});
			}
			None => {}
		}
		if self.rows.card.as_ref().is_some_and(|c| c.new_row) && !f.touched {
			return c.default.as_ref().map(|d| format!("default: {d}"));
		}
		None
	}

	fn control(&self, i: usize, f: &FieldState, c: &TableColumn, editable: bool) -> Node<Msg> {
		let text = if f.null { String::new() } else { f.buf.text() };
		let placeholder = if f.null {
			"NULL".to_owned()
		} else {
			match &c.default {
				Some(d) if self.rows.card.as_ref().is_some_and(|c| c.new_row) && !f.touched => d.clone(),
				_ => String::new(),
			}
		};
		let enabled = editable && !f.null;
		let new_untouched = !f.touched && self.rows.card.as_ref().is_some_and(|c| c.new_row);
		match &c.kind {
			FieldKind::Bool => ui::switch("")
				.key("in")
				.variant(SwitchVariant::Segment)
				.labels("false", "true")
				.on(!f.null && if new_untouched { c.default.as_deref() == Some("true") } else { text == "true" })
				.disabled(!enabled)
				.on_change(move |ch| {
					Msg::CardSet(i, if ch.value.as_bool() == Some(true) { "true" } else { "false" }.to_owned())
				})
				.into(),
			FieldKind::Enum(labels) => {
				let mut s = ui::select()
					.key("in")
					.size("sm")
					.placeholder(if f.null { "NULL" } else { "Select…" })
					.disabled(!enabled);
				if !text.is_empty() {
					s = s.value(text);
				}
				for l in labels {
					s = s.option(l.clone());
				}
				s.on_change(move |ch| Msg::CardSet(i, ch.value.as_str().unwrap_or_default().to_owned())).into()
			}
			FieldKind::Date => {
				let mut d = ui::date().key("in").placeholder(if f.null { "NULL" } else { "YYYY-MM-DD" });
				if crate::edit::validate(&FieldKind::Date, &text).is_ok() && text.len() == 10 {
					d = d.value(text);
				}
				d.on_change(move |ch| Msg::CardSet(i, ch.value.as_str().unwrap_or_default().to_owned())).into()
			}
			kind => {
				let multiline = f.buf.is_multiline();
				let cursor = if f.null { 0 } else { f.buf.cursor_utf16() };
				let mono = !matches!(kind, FieldKind::Text);
				if multiline || matches!(kind, FieldKind::Json) {
					let mut e = ui::editor()
						.key("in")
						.text(text)
						.cursor(cursor)
						.placeholder(placeholder)
						.max_lines(10u32)
						.readonly(!enabled)
						.aria(c.name.clone());
					if matches!(kind, FieldKind::Json) {
						e = e.lang("json");
					}
					e.on_focus(Msg::Focus(Field::Col(i)))
						.on_edit(move |ed| Msg::Edit(Field::Col(i), ed.from, ed.to, ed.text.clone(), ed.cursor, ed.len))
						.on_undo(Msg::Undo(Field::Col(i)))
						.into()
				} else {
					ui::input()
						.key("in")
						.text(text)
						.cursor(cursor)
						.mono(mono)
						.placeholder(placeholder)
						.readonly(!enabled)
						.aria(c.name.clone())
						.on_focus(Msg::Focus(Field::Col(i)))
						.on_edit(move |ed| Msg::Edit(Field::Col(i), ed.from, ed.to, ed.text.clone(), ed.cursor, ed.len))
						.on_undo(Msg::Undo(Field::Col(i)))
						.into()
				}
			}
		}
	}

	/// The strip above the key legend that asks before deleting a row or allowing writes.
	pub(super) fn confirm_strip(&self) -> Option<Node<Msg>> {
		let card = self.rows.card.as_ref()?;
		let cancel = ui::button("Cancel").key("no").variant("quiet").keys(["esc"]).on_click(Msg::CardNo);
		match card.phase {
			Phase::ConfirmDelete => {
				let plan = card.plan.as_ref()?;
				Some(
					ui::card()
						.key("confirm")
						.tone("error")
						.icon("trash")
						.head("Delete this row?")
						.meta(format!("{} · {}", plan.table.name, self.card_meta(card)))
						.end(
							ui::row()
								.key("end")
								.gap("sm")
								.child(cancel)
								.child(ui::button("Delete").key("yes").variant("danger").keys(["enter"]).on_click(Msg::CardYes)),
						)
						.child(
							ui::text(spans![ui::span(format!(
								"This deletes the row from {} now. It can't be undone.",
								self.link.conn.database
							))
							.style("muted")])
							.key("what"),
						)
						.into(),
				)
			},
			Phase::ConfirmUnlock => Some(
				ui::card()
					.key("confirm")
					.tone("error")
					.icon("lock")
					.head("Allow writes this session?")
					.meta(format!("{} · database {}", self.link.conn.name, self.link.conn.database))
					.end(
						ui::row()
							.key("end")
							.gap("sm")
							.child(cancel)
							.child(ui::button("Allow writes").key("yes").variant("danger").keys(["enter"]).on_click(Msg::CardYes)),
					)
					.child(
						ui::text(spans![ui::span(format!(
							"{} is read-only in connections.toml. This lifts READ ONLY for this tern-db session only: nothing is saved, and the setting comes back next time.",
							self.link.conn.name
						))
						.style("muted")])
						.key("what"),
					)
					.into(),
			),
			_ => None,
		}
	}
}
