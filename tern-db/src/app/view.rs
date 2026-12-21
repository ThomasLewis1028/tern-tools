//! The page: head row (the active console's connection), stats strip, tabs, then the Query view (the sidebar of
//! every connection beside the console strip, the editor and its results) or the History view (the sidebar beside a
//! table and the selected statement's card). The key legend is in the dock and completion floats in the layer,
//! anchored at the editor's caret.

use std::time::Instant;

use tern_sdk::spans;
use tern_sdk::ui::{self, Bound, Column, Decor, Extent, Node, StatItem, TableRow, TextAlign, TextCell, View};

use super::{
	App, ExportState, Field, Msg, Phase, Screen, Zone, format_bytes, format_count, format_elapsed, position_snippet,
};
use crate::catalog::RelKind;
use crate::completion::{self, Cand};
use crate::driver::{DbError, ErrorKind};
use crate::export;
use crate::history::Entry;
use crate::layout;
use crate::value::civil_from_unix_ms;
use crate::worker::{DISPLAY_CAP, PAGE_SIZE, TunnelState};

/// The editor's node id: `main` › `body` › `work` › `top` › `ed` › `editor`.
pub(super) const EDITOR_ID: &str = "main.body.work.top.ed.editor";
/// The export path field's node id.
pub(super) const EXPORT_PATH_ID: &str = "main.body.work.bottom.output.export.path";
/// The console rename field.
pub(super) const CONSOLE_NAME_ID: &str = "main.body.work.top.rename.cname";

/// `2026-12-10 19:03:47`.
fn when(ms: u64) -> String {
	let (y, mo, d, h, mi, s) = civil_from_unix_ms(ms);
	format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

impl App {
	pub(super) fn view(&self) -> View<Msg> {
		let mut main: Vec<Node<Msg>> = vec![self.head().into()];
		let mut layer: Option<Node<Msg>> = None;
		let waiting = self.busy() && self.results.rows.is_empty();
		if self.link.phase == Phase::Ready
			&& self.screen == Screen::Query
			&& self.results.have
			&& self.error.is_none()
			&& !waiting
		{
			main.push(self.stats().into());
		}
		main.push(self.tabs().into());
		if self.screen == Screen::Query {
			main.push(self.body(self.work()));
			layer = self.completion_layer();
		} else {
			main.push(self.body(self.history_body()));
		}
		let mut dock: Vec<Node<Msg>> = Vec::new();
		if let Some(strip) = self.write_strip() {
			dock.push(strip);
		}
		if let Some(strip) = self.confirm_strip() {
			dock.push(strip);
		}
		dock.push(self.legend().into());
		let mut view = View::new().main(main).dock(ui::col().key("dock").children(dock));
		// Over everything: completion, then the checklist, then the add, edit or manage screen (all modal but the first).
		let mut over: Vec<Node<Msg>> = layer.into_iter().collect();
		over.extend(self.chooser_overlay());
		if let Some(ui) = &self.conn_ui {
			over.push(ui.overlay());
		}
		if !over.is_empty() {
			view = view.layer(ui::col().children(over));
		}
		view
	}

	fn title(&self) -> ui::TextNode<Msg> {
		let c = &self.link.conn;
		let mut meta = String::from("   ");
		if let Some(v) = &self.link.version {
			meta.push_str(v);
			meta.push_str(" · ");
		}
		if let Some(who) = &self.link.identity {
			meta.push_str(who);
			meta.push_str(" · ");
		}
		// An Entra login has no user: the account is the identity above.
		let user = if c.user.is_empty() { String::new() } else { format!("{}@", c.user) };
		if c.kind.is_file() {
			meta.push_str(&c.database);
		} else if let Some(container) = &c.container {
			meta.push_str(&format!("{user}{container}:{}/{} via container network", c.port, c.database));
		} else {
			meta.push_str(&format!("{user}{}:{}/{}", c.host, c.port, c.database));
		}
		if let Some(alias) = &c.ssh {
			meta.push_str(&format!(" via {alias}"));
		}
		ui::text(spans![ui::span(c.name.clone()).style("title"), ui::span(meta).style("muted")]).key("title")
	}

	fn head(&self) -> ui::Row<Msg> {
		let mut badges: Vec<Node<Msg>> = Vec::new();
		badges.push(
			match &self.link.phase {
				Phase::Ready => ui::badge("Connected").tone("success"),
				Phase::Disconnected => ui::badge("Disconnected"),
				Phase::Connecting => ui::badge("Connecting").tone("pending"),
				Phase::NeedPassword { .. } => ui::badge("Password needed").tone("pending"),
				Phase::Failed(_) => ui::badge("Not connected").tone("error"),
			}
			.key("status")
			.into(),
		);
		badges.push(
			if self.link.conn.read_only && self.link.unlocked {
				ui::badge("read-write (session)").tone("warning")
			} else if self.link.conn.read_only {
				ui::badge("read-only")
			} else {
				ui::badge("read-write").tone("warning")
			}
			.key("mode")
			.into(),
		);
		if let (Some(t), Some(alias)) = (&self.link.tunnel, &self.link.conn.ssh) {
			let badge = if t.died {
				ui::badge("tunnel down").tone("error")
			} else {
				match &t.state {
					TunnelState::Starting => ui::badge(format!("tunnel {alias} starting")).tone("pending"),
					TunnelState::Up => ui::badge(format!("tunnel {alias}")).tone("success"),
					TunnelState::Failed(_) => ui::badge("tunnel failed").tone("error"),
				}
			};
			badges.push(badge.key("tunnel").into());
		}
		if self.screen == Screen::Query {
			let key = self.link.id.to_string();
			match &self.link.phase {
				Phase::Ready => {
					if !self.busy() {
						let mut all = ui::button("Run all")
							.key("runall")
							.icon("list-checks")
							.keys(["alt", "a"])
							.on_click(Msg::RunAll);
						if self.editor.is_blank() {
							all = all.disabled("Type a statement first");
						}
						badges.push(all.into());
					}
					badges.push(self.run_button().into());
				}
				Phase::Disconnected => badges.push(
					ui::button("Connect")
						.key("connect")
						.icon("plug")
						.variant("primary")
						.on_click(Msg::ConnReconnect(key))
						.into(),
				),
				Phase::Failed(_) => badges.push(
					ui::button("Retry").key("retry").icon("repeat").variant("primary").on_click(Msg::Retry(key)).into(),
				),
				Phase::Connecting | Phase::NeedPassword { .. } => {}
			}
		}
		ui::row()
			.key("head")
			.justify("between")
			.align("center")
			.child(self.title())
			.child(ui::row().key("end").gap("sm").align("center").children(badges))
	}

	fn run_button(&self) -> ui::Button<Msg> {
		if self.busy() {
			return ui::button("Cancel")
				.key("run")
				.icon("stop")
				.keys(["esc"])
				.busy(self.link.cancelling)
				.on_click(Msg::Cancel);
		}
		let prompting = matches!(self.export, Some(ExportState::Prompt));
		let mut b = ui::button("Run").key("run").icon("play").keys(["ctrl", "enter"]).on_click(Msg::Run);
		// One primary on screen: the export prompt's Export has it while that is open.
		if !prompting && self.rows.card.is_none() {
			b = b.variant("primary");
		}
		if self.editor.is_blank() {
			b = b.disabled("Type a statement first");
		}
		b
	}

	fn tabs(&self) -> ui::Tabs<Msg> {
		let n = self.link.history.entries().len();
		ui::tabs()
			.key("tabs")
			.active(if self.screen == Screen::Query { "query" } else { "history" })
			.tab("query", "Query")
			.tab("history", spans!["History ", ui::span(format_count(n as u64)).style("muted")])
			.on_select(|id| Msg::Screen(id.to_owned()))
	}

	/// What says, above the editor, that the active console's connection is not connected, and what to do about it.
	fn link_banner(&self) -> Option<Node<Msg>> {
		let name = &self.link.conn.name;
		let key = self.link.id.to_string();
		let card = ui::card().key("banner");
		match &self.link.phase {
			Phase::Ready => None,
			Phase::Disconnected => Some(
				card.icon("plug")
					.head(format!("{name} is not connected"))
					.meta("expand it in the sidebar, press Connect, or run a statement; the console keeps its text")
					.end(
						ui::button("Connect").key("go").variant("primary").size("sm").on_click(Msg::ConnReconnect(key)),
					)
					.into(),
			),
			Phase::Connecting => {
				let what = match (&self.link.conn.ssh, self.link.tunnel.as_ref().map(|t| &t.state)) {
					(Some(alias), Some(TunnelState::Starting)) => format!("Opening the ssh tunnel through {alias}…"),
					_ => format!("Connecting to {name}…"),
				};
				Some(card.status("running").head(what).into())
			}
			Phase::NeedPassword { .. } => Some(
				card.icon("lock")
					.head(format!("{name} needs its password"))
					.meta("the prompt is in the sidebar, under the connection")
					.into(),
			),
			Phase::Failed(e) => Some(
				card.icon("plug")
					.tone("error")
					.head(format!("Could not connect to {name}"))
					.end(ui::button("Retry").key("retry").icon("repeat").size("sm").on_click(Msg::Retry(key)))
					.child(ui::code(e.message.clone()).key("why"))
					.into(),
			),
		}
	}

	fn stats(&self) -> ui::Stats<Msg> {
		let r = &self.results;
		if self.tabs.items.get(self.tabs.active).is_some_and(|t| t.meta.messages) {
			let n = r.lines.len() as u64;
			return ui::stats([StatItem::new("Messages", format_count(n)).sub(if n == 1 { "line" } else { "lines" })])
				.key("stats");
		}
		let has_rows = !r.shape.columns.is_empty();
		let count = if has_rows { r.rows.len() as u64 } else { r.affected };
		let rows_sub = if !has_rows {
			"affected"
		} else if r.capped {
			"capped · export for all"
		} else if r.open {
			"more available"
		} else {
			"complete"
		};
		let mut command =
			StatItem::new("Command", if r.command.is_empty() { "…".to_owned() } else { r.command.clone() });
		if let Some(src) = &r.shape.source {
			let key = if src.primary_key.is_empty() {
				"no primary key".to_owned()
			} else {
				format!("pk {}", src.primary_key.join(", "))
			};
			command = command.sub(format!("{}.{} · {key}", src.schema, src.name));
		}
		let mut rows = StatItem::new("Rows", format_count(count)).sub(rows_sub);
		if r.capped {
			rows = rows.tone("warning");
		}
		ui::stats([rows, StatItem::new("Elapsed", format_elapsed(r.elapsed)), command]).key("stats")
	}

	// ---- the Query view -----------------------------------------------------------------------------------

	/// The sidebar beside what the page shows, with a divider between them; its position is remembered.
	fn body(&self, right: Node<Msg>) -> Node<Msg> {
		ui::split()
			.key("body")
			.dir("row")
			.grow(1.0)
			.basis(0.0)
			.min(Extent::Ch(24.0))
			.sizes(vec![self.side_share, 1.0 - self.side_share])
			.on_change(|c| {
				Msg::SideSplit(
					c.value
						.as_array()
						.map(|a| a.iter().filter_map(serde_json::Value::as_f64).collect())
						.unwrap_or_default(),
				)
			})
			.child(self.sidebar())
			.child(right)
			.into()
	}

	/// The editor over its results.
	fn work(&self) -> Node<Msg> {
		let cands = self.completions();
		let mut editor = ui::editor()
			.key("editor")
			.text(self.editor.text())
			.cursor(self.editor.cursor_utf16())
			.lang("sql")
			.placeholder("SELECT …")
			.grow(1.0)
			.max_lines(10_000u32)
			.aria("SQL")
			.on_focus(Msg::Focus(Field::Editor))
			.on_edit(|e| Msg::Edit(Field::Editor, e.from, e.to, e.text.clone(), e.cursor, e.len))
			.on_undo(Msg::Undo(Field::Editor));
		if let Some(a) = self.editor.anchor_utf16() {
			editor = editor.anchor(a);
		}
		if !self.native {
			// A mode label turns the terminal's own editing off for this field: every key reaches the program, which
			// draws the selection from `anchor` (the terminal never tells a program what it selected).
			editor = editor.mode("SQL");
		}
		let decor = self.editor_decor();
		if !decor.is_empty() {
			editor = editor.decor(decor);
		}
		if let Some(c) = cands.get(self.comp_sel.min(cands.len().saturating_sub(1))) {
			let typed: String = self.editor.chars()[c.from..c.to].iter().collect();
			if let Some(g) = completion::ghost(c, &typed) {
				editor = editor.ghost(g);
			}
		}
		let mut top = ui::col()
			.key("top")
			.grow(1.0)
			.basis(0.0)
			.align("stretch")
			.min(Bound::w(Extent::Fraction(1.0)))
			.child(self.console_strip());
		if let Some(banner) = self.link_banner() {
			top = top.child(banner);
		}
		if let Some(panel) = self.console_panel() {
			top = top.child(panel);
		}
		// A press on the editor itself (not the strip above it) is what the caret tracking listens to.
		let top = top.child(
			ui::col()
				.key("ed")
				.grow(1.0)
				.basis(0.0)
				.align("stretch")
				.min(Bound::w(Extent::Fraction(1.0)))
				.on_click(Msg::Pointer)
				.child(editor),
		);
		if self.tabs.items.is_empty() {
			// Nothing has run: the editor has the whole area.
			return ui::col().key("work").grow(1.0).basis(0.0).child(top).into();
		}
		ui::split()
			.key("work")
			.dir("col")
			.grow(1.0)
			.basis(0.0)
			.min(Extent::Fraction(layout::MIN_SPLIT))
			.sizes(vec![self.link.split, 1.0 - self.link.split])
			.on_change(|c| {
				Msg::Split(
					c.value
						.as_array()
						.map(|a| a.iter().filter_map(serde_json::Value::as_f64).collect())
						.unwrap_or_default(),
				)
			})
			.child(top)
			.child(ui::col().key("bottom").child(self.output()))
			.into()
	}

	/// What the editor marks: the span that just ran, and where the last error points.
	fn editor_decor(&self) -> Vec<Decor> {
		let mut out = Vec::new();
		if let Some(f) = &self.flash
			&& f.text == self.editor.text()
		{
			out.push(Decor {
				from: f.from,
				to: f.to,
				s: "accent".to_owned(),
				fx: Some(ui::Fx::Pulse),
				..Decor::default()
			});
		}
		if let Some(d) = self.error_decor() {
			out.push(d);
		}
		out
	}

	/// Marks the error's position in the editor, while the text is still what ran.
	fn error_decor(&self) -> Option<Decor> {
		let e = self.error.as_ref()?;
		let (offset, text) = self.error_at.as_ref()?;
		if *text != self.editor.text() {
			return None;
		}
		let chars = self.editor.chars();
		let u16 = |n: usize| chars[..n].iter().map(|c| c.len_utf16()).sum::<usize>();
		let Some(pos) = e.position else {
			// SQL Server names a line of the batch (a line inside a procedure is not in the editor).
			let line = e.line?.checked_sub(1)?;
			if e.procedure.is_some() {
				return None;
			}
			let mut start = *offset;
			for _ in 0..line {
				start += chars.get(start..)?.iter().position(|c| *c == '\n')? + 1;
			}
			let mut end = start;
			while end < chars.len() && chars[end] != '\n' {
				end += 1;
			}
			while start < end && chars[start].is_whitespace() {
				start += 1;
			}
			while end > start && chars[end - 1].is_whitespace() {
				end -= 1;
			}
			return (end > start).then(|| Decor {
				from: u16(start),
				to: u16(end),
				s: "error typo".to_owned(),
				..Decor::default()
			});
		};
		let start = (offset + pos.checked_sub(1)?).min(chars.len().saturating_sub(1));
		let mut end = start;
		while end < chars.len() && (chars[end].is_alphanumeric() || chars[end] == '_') {
			end += 1;
		}
		let end = end.max(start + 1).min(chars.len());
		Some(Decor { from: u16(start), to: u16(end), s: "error typo".to_owned(), ..Decor::default() })
	}

	/// The result tabs of the run, with the active statement beside them and the pin and close buttons. Hidden for
	/// a lone unpinned tab, which would only say what is on screen anyway.
	fn tab_strip(&self) -> Option<Node<Msg>> {
		let items = &self.tabs.items;
		if items.is_empty() || (items.len() == 1 && !items[0].meta.pinned) {
			return None;
		}
		let mut tabs =
			ui::tabs().key("tabs").variant("segmented").active(format!("t{}", items[self.tabs.active].meta.id));
		for t in items {
			let mut label = Vec::new();
			if t.meta.pinned {
				label.push(ui::span("● ").style("accent"));
			}
			label.push(if t.meta.failed {
				ui::span(t.meta.label.clone()).style("error")
			} else {
				ui::span(t.meta.label.clone())
			});
			tabs = tabs.tab(format!("t{}", t.meta.id), label);
		}
		let active = &items[self.tabs.active].meta;
		let first_line = active.sql.lines().next().unwrap_or("").trim();
		let more = if active.sql.lines().nth(1).is_some() { " …" } else { "" };
		Some(
			ui::row()
				.key("tabbar")
				.gap("md")
				.align("center")
				.child(tabs.on_select(|id| Msg::TabSelect(id.to_owned())))
				.child(
					ui::text(spans![ui::span(format!("{first_line}{more}")).style("muted")])
						.key("sql")
						.title(active.sql.clone())
						.grow(1.0),
				)
				.child(
					ui::button(if active.pinned { "Unpin" } else { "Pin" })
						.key("pin")
						.variant("quiet")
						.size("sm")
						.icon("pin")
						.keys(["alt", "p"])
						.on(active.pinned)
						.on_click(Msg::TabPin),
				)
				.child(
					ui::button("")
						.key("close")
						.variant("quiet")
						.size("sm")
						.icon("x")
						.keys(["alt", "w"])
						.on_click(Msg::TabClose),
				)
				.into(),
		)
	}

	/// Everything under the editor: the export card, then the running state, an error, or the rows.
	fn output(&self) -> Node<Msg> {
		let mut col = ui::col().key("output");
		if let Some(strip) = self.tab_strip() {
			col = col.child(strip);
		}
		if let Some(card) = self.export_card() {
			col = col.child(card);
		}
		if self.tabs.items.get(self.tabs.active).is_some_and(|t| t.meta.messages) {
			return col.child(self.messages_view()).into();
		}
		if let Some(e) = &self.error {
			col = col.child(self.error_card(e));
		} else if self.busy() && self.results.rows.is_empty() {
			let since = self.link.busy_since.unwrap_or_else(Instant::now);
			col = col.child(
				ui::row()
					.key("running")
					.gap("sm")
					.align("center")
					.child(ui::spinner().key("spin"))
					.child(ui::shimmer("Running…").key("what"))
					.child(ui::elapsed().key("t").since(since)),
			);
		} else if !self.results.have {
			col = col.child(ui::empty("No results yet").key("empty").icon("database").text(spans![
				"Put the caret in a statement and press ",
				ui::span("ctrl+enter").style("key"),
				"."
			]));
		} else if self.results.shape.columns.is_empty() {
			col =
				col.child(
					ui::card().key("done").icon("check").tone("success").head(self.results.command.clone()).meta(
						format!("{} rows affected · {}", self.results.affected, format_elapsed(self.results.elapsed)),
					),
				);
		}
		if let Some(t) = &self.table {
			match self.card_node() {
				Some(card) => {
					let grid = ui::col().key("grid").grow(1.0).basis(0.0).child(self.toolbar()).child(t.clone());
					col = col.child(ui::row().key("master").gap("lg").align("stretch").child(grid).child(card));
				}
				None => col = col.child(self.toolbar()).child(t.clone()),
			}
		}
		col.into()
	}

	/// The Messages tab: what the server said while the batch ran, oldest first, with the time it arrived (UTC).
	fn messages_view(&self) -> Node<Msg> {
		let lines: Vec<Node<Msg>> = self
			.results
			.lines
			.iter()
			.enumerate()
			.map(|(i, l)| {
				let (_, _, _, h, mi, s) = civil_from_unix_ms(l.at);
				let stamp = format!("{h:02}:{mi:02}:{s:02}.{:03}", l.at % 1000);
				ui::text(spans![
					ui::span(format!("{stamp}  ")).style("muted"),
					if l.count { ui::span(l.text.clone()).style("muted") } else { ui::span(l.text.clone()) }
				])
				.key(format!("m{i}"))
				.into()
			})
			.collect();
		ui::col()
			.key("msgs")
			.child(ui::text(spans![ui::span("times are UTC").style("muted")]).key("hint"))
			.children(lines)
			.into()
	}

	/// Above the table: how much is loaded, Export, and the button for the rest.
	fn toolbar(&self) -> ui::Row<Msg> {
		let r = &self.results;
		let shown =
			format!("{} row{} loaded", format_count(r.rows.len() as u64), if r.rows.len() == 1 { "" } else { "s" });
		let note = if r.capped {
			if self.can_edit_here() {
				format!(
					"First {} rows shown; rows past them can't be edited here (narrow the query with WHERE). Export the CSV for the full result.",
					format_count(DISPLAY_CAP as u64)
				)
			} else {
				format!("First {} rows shown. Export the CSV for the full result.", format_count(DISPLAY_CAP as u64))
			}
		} else if r.open {
			format!("{shown}; more available")
		} else if r.detached {
			format!("{shown}; a later run closed this result's cursor, so no more rows load. Run it again for more.")
		} else {
			shown
		};
		let mut buttons = ui::row().key("buttons").gap("sm").align("center");
		if self.can_edit_here() {
			buttons = buttons.child(
				ui::button("New row").key("new").icon("plus").size("sm").keys(["alt", "n"]).on_click(Msg::CardNew),
			);
		}
		if self.rows_sql.as_deref().is_some_and(|s| export::is_exportable(self.link.conn.kind.dialect(), s)) {
			let running = matches!(self.export, Some(ExportState::Running { .. }));
			let mut b = ui::button("Export CSV…")
				.key("export")
				.icon("download")
				.size("sm")
				.keys(["alt", "e"])
				.on_click(Msg::Export);
			if running {
				b = b.disabled("An export is running");
			}
			buttons = buttons.child(b);
		}
		if r.open {
			buttons = buttons.child(
				ui::button(format!("Load {PAGE_SIZE} more"))
					.key("more")
					.size("sm")
					.keys(["ctrl", "l"])
					.busy(self.busy())
					.on_click(Msg::More),
			);
		}
		ui::row()
			.key("toolbar")
			.justify("between")
			.align("center")
			.child(ui::text(spans![ui::span(note).style("muted")]).key("note"))
			.child(buttons)
	}

	fn export_card(&self) -> Option<Node<Msg>> {
		let state = self.export.as_ref()?;
		Some(match state {
			ExportState::Prompt => ui::card()
				.key("export")
				.icon("download")
				.head("Export to CSV")
				.meta("the full result, every row")
				.end(
					ui::row()
						.key("end")
						.gap("sm")
						.child(
							ui::button("Cancel")
								.key("cancel")
								.variant("quiet")
								.keys(["esc"])
								.on_click(Msg::ExportCancel),
						)
						.child(
							ui::button("Export").key("go").variant("primary").keys(["enter"]).on_click(Msg::ExportGo),
						),
				)
				.child(
					ui::input()
						.key("path")
						.mono(true)
						.text(self.export_path.text())
						.cursor(self.export_path.cursor_utf16())
						.aria("File path")
						.on_focus(Msg::Focus(Field::ExportPath))
						.on_edit(|e| Msg::Edit(Field::ExportPath, e.from, e.to, e.text.clone(), e.cursor, e.len))
						.on_undo(Msg::Undo(Field::ExportPath)),
				)
				.child(
					ui::text(spans![
						ui::span(
							"The statement runs again on its own connection, read-only. An existing file is never overwritten."
						)
						.style("muted")
					])
					.key("note"),
				)
				.into(),
			ExportState::Running { path, since, progress, .. } => ui::card()
				.key("export")
				.icon("download")
				.status("running")
				.head("Exporting…")
				.meta(export::shorten_home(path))
				.end(ui::button("Cancel").key("cancel").size("sm").keys(["esc"]).on_click(Msg::ExportCancel))
				.child(
					ui::row()
						.key("progress")
						.gap("md")
						.align("center")
						.child(ui::text(spans![
							ui::span(format_count(progress.rows)).style("mono"),
							ui::span(" rows  ").style("muted"),
							ui::span(format_bytes(progress.bytes)).style("mono"),
						]))
						.child(ui::elapsed().key("t").since(*since)),
				)
				.into(),
			ExportState::Done { path, bytes, rows, took, cancelled } => {
				let dismiss = ui::button("Dismiss")
					.key("dismiss")
					.variant("quiet")
					.size("sm")
					.keys(["esc"])
					.on_click(Msg::ExportDismiss);
				if *cancelled {
					ui::card()
						.key("export")
						.icon("stop")
						.tone("muted")
						.head("Export cancelled")
						.meta("the partial file was removed")
						.end(dismiss)
						.into()
				} else {
					ui::card()
						.key("export")
						.icon("check")
						.tone("success")
						.head(format!("Exported {} rows", format_count(*rows)))
						.meta(format!("{} in {}", format_bytes(*bytes), format_elapsed(*took)))
						.end(dismiss)
						.child(ui::text(spans![ui::span(export::shorten_home(path)).style("mono")]).key("path"))
						.into()
				}
			}
			ExportState::Failed(message) => ui::card()
				.key("export")
				.icon("warn")
				.tone("error")
				.head("Export failed")
				.end(
					ui::button("Dismiss")
						.key("dismiss")
						.variant("quiet")
						.size("sm")
						.keys(["esc"])
						.on_click(Msg::ExportDismiss),
				)
				.child(ui::code(message.clone()).key("why"))
				.into(),
		})
	}

	fn error_card(&self, e: &DbError) -> Node<Msg> {
		if e.kind == ErrorKind::Cancelled {
			return ui::card()
				.key("error")
				.icon("stop")
				.tone("muted")
				.status("cancelled")
				.head("Query cancelled")
				.meta(format_elapsed(self.results.elapsed))
				.into();
		}
		let mut meta = Vec::new();
		if self.link.conn.kind == crate::config::Kind::Mssql {
			// SQL Server: `Msg 208 · Level 16 · State 1 · dbo.Proc · Line 3`.
			if !e.code.is_empty() {
				meta.push(format!("Msg {}", e.code));
			}
			if e.severity.parse::<u8>().is_ok() {
				meta.push(format!("Level {}", e.severity));
			} else {
				meta.push(e.severity.clone());
			}
			if let Some(st) = &e.state {
				meta.push(format!("State {st}"));
			}
			if let Some(p) = &e.procedure {
				meta.push(p.clone());
			}
			if let Some(l) = e.line {
				meta.push(format!("Line {l}"));
			}
		} else {
			if !e.code.is_empty() {
				meta.push(format!("SQLSTATE {}", e.code));
			}
			meta.push(e.severity.clone());
		}
		let mut card = ui::card()
			.key("error")
			.icon("warn")
			.tone("error")
			.head(e.message.clone())
			.meta(meta.join(" · "))
			.end(ui::button("Dismiss").key("dismiss").variant("quiet").size("sm").on_click(Msg::Dismiss));
		if let Some(snippet) = e.position.and_then(|p| position_snippet(&self.error_sql, p)) {
			card = card.child(ui::code(snippet).key("at"));
		} else if e.procedure.is_none()
			&& let Some(text) = e.line.and_then(|l| self.error_sql.lines().nth(l.saturating_sub(1)))
		{
			card = card.child(ui::code(format!("{}  {}", e.line.unwrap_or(0), text.trim())).key("at"));
		}
		let mut facts = ui::kv();
		let mut any = false;
		for (k, v) in [("Detail", &e.detail), ("Hint", &e.hint), ("Where", &e.context)] {
			if let Some(v) = v {
				facts = facts.item(k, v.clone());
				any = true;
			}
		}
		if any {
			card = card.child(facts.key("facts"));
		}
		let refused = e.severity == "REFUSED" || e.code == "25006";
		if refused && self.link.conn.read_only {
			card = card.child(
				ui::row()
					.key("ro")
					.gap("md")
					.align("center")
					.child(
						ui::text(spans![
							ui::span("This connection is read-only. Set read_only = false in connections.toml, or")
								.style("muted")
						])
						.key("why"),
					)
					.child(
						ui::button("Allow writes this session")
							.key("allow")
							.size("sm")
							.icon("lock")
							.on_click(Msg::AllowWrites),
					),
			);
		}
		card.into()
	}

	// ---- completion ---------------------------------------------------------------------------------------

	/// The popup at the caret: one row per candidate, with its type or kind beside it.
	fn completion_layer(&self) -> Option<Node<Msg>> {
		let cands = self.completions();
		if cands.is_empty() {
			return None;
		}
		let sel = self.comp_sel.min(cands.len() - 1);
		let mut list = ui::list()
			.key("items")
			.selected(format!("layer.complete.items.{sel}"))
			.on_select(|i| Msg::Complete(i.to_owned()));
		for (i, c) in cands.iter().enumerate() {
			let icon = match c.kind {
				Cand::Column => "columns",
				Cand::Relation(RelKind::View) => "eye",
				Cand::Relation(RelKind::Matview) => "layers",
				Cand::Relation(_) => "grid",
			};
			list = list.child(ui::item(c.insert.clone()).key(i).detail(c.detail.clone()).icon(icon));
		}
		Some(
			ui::node::<Msg>("overlay")
				.key("complete")
				.prop("anchor", serde_json::json!({ "caret": EDITOR_ID }))
				.child(list),
		)
	}

	// ---- the History view ---------------------------------------------------------------------------------

	fn history_body(&self) -> Node<Msg> {
		let n = self.link.history.entries().len();
		if n == 0 {
			return ui::empty("No history yet")
				.key("work")
				.icon("clock")
				.text("Statements you run on this connection are kept here, newest first (up to 1,000).")
				.into();
		}
		let sel = self.hist_sel.min(n - 1);
		let mut table = ui::table()
			.key("table")
			.selectable(true)
			.selected(format!("r{sel}"))
			.empty("Nothing matches")
			.on_select(|i| Msg::HistSelect(i.to_owned()))
			.on_activate(|i| Msg::HistActivate(i.to_owned()))
			.col(Column::new("when", "When (UTC)").mono(true).priority(2.0))
			.col(Column::new("sql", "Statement").grow(1.0).priority(9.0))
			.col(Column::new("rows", "Rows").align(TextAlign::End).mono(true).priority(5.0))
			.col(Column::new("ms", "Time").align(TextAlign::End).mono(true).priority(4.0));
		for (i, e) in self.link.history.entries().iter().rev().enumerate() {
			let first = e.sql.lines().next().unwrap_or("").trim();
			let more = if e.sql.lines().nth(1).is_some() { " …" } else { "" };
			table = table.row(
				TableRow::new(format!("r{i}"))
					.cell("when", when(e.at)[5..16].to_owned())
					.cell("sql", TextCell::new(format!("{first}{more}")).dot(if e.ok { "success" } else { "error" }))
					.cell("rows", format_count(e.rows))
					.cell("ms", format_elapsed(std::time::Duration::from_millis(e.ms))),
			);
		}
		let entry = self.hist_entry(sel).expect("selected entry exists");
		ui::row()
			.key("work")
			.gap("lg")
			.align("stretch")
			.grow(1.0)
			.child(ui::col().key("list").grow(1.0).basis(0.0).child(table))
			.child(history_card(entry))
			.into()
	}

	// ---- the dock -----------------------------------------------------------------------------------------

	/// The strip above the legend that asks before a statement that may write runs on a writable session.
	pub(super) fn write_strip(&self) -> Option<Node<Msg>> {
		let p = self.pending_write.as_ref()?;
		let many = p.stmts.len() > 1;
		let head = if many {
			format!("Run {} statements, {} of them may write?", p.stmts.len(), p.writes)
		} else {
			format!("Run this {}?", p.verb)
		};
		let meta = if many { p.verbs.join(", ") } else { p.first_line.clone() };
		let detail = if many {
			format!("The first is {}: {}", p.verb, p.first_line)
		} else {
			format!(
				"{} is writable ({}): this may change data in database {}.",
				self.link.conn.name,
				if self.link.conn.read_only { "writes allowed for this session" } else { "read_only = false" },
				self.link
					.database_of(self.consoles.list[self.consoles.active].database.as_deref())
					.unwrap_or_else(|| self.link.conn.database.clone())
			)
		};
		Some(
			ui::card()
				.key("writes")
				.tone("error")
				.icon("warn")
				.head(head)
				.meta(meta)
				.end(
					ui::row()
						.key("end")
						.gap("sm")
						.child(ui::button("Cancel").key("no").variant("quiet").keys(["esc"]).on_click(Msg::WriteNo))
						.child(ui::button("Run").key("yes").variant("danger").keys(["enter"]).on_click(Msg::WriteYes)),
				)
				.child(ui::text(spans![ui::span(detail).style("muted")]).key("what"))
				.into(),
		)
	}

	/// What ctrl+enter will run, in the words of the legend.
	fn run_hint(&self) -> &'static str {
		if self.native {
			if self.caret_sure { "run statement at caret" } else { "needs a caret: click or arrow" }
		} else if self.editor.selection().is_some() {
			"run selection"
		} else {
			"run statement at caret"
		}
	}

	fn legend(&self) -> ui::Row<Msg> {
		let key = |k: &str| ui::span(k).style("key");
		let muted = |t: &str| ui::span(t.to_owned()).style("muted");
		let keys = match self.screen {
			Screen::History => spans![
				key("up"),
				key("down"),
				muted(" select  "),
				key("enter"),
				muted(" run  "),
				key("i"),
				muted(" insert  "),
				key("alt+h"),
				muted(" back  "),
				key("ctrl+q"),
				muted(" quit")
			],
			_ if self.zone == Zone::Table => spans![
				key("up"),
				key("down"),
				muted(" row  "),
				key("enter"),
				muted(" edit  "),
				key("alt+n"),
				muted(" new row  "),
				key("esc"),
				muted(" close  "),
				key("ctrl+q"),
				muted(" quit")
			],
			_ if self.zone == Zone::Card => spans![
				key("tab"),
				muted(" next field  "),
				key("ctrl+s"),
				muted(" save  "),
				key("alt+d"),
				muted(" delete  "),
				key("esc"),
				muted(" revert, close  "),
				key("ctrl+q"),
				muted(" quit")
			],
			_ if self.zone == Zone::Sidebar => spans![
				key("up"),
				key("down"),
				muted(" move  "),
				key("left"),
				key("right"),
				muted(" fold  "),
				key("enter"),
				muted(" open  "),
				key("esc"),
				muted(" editor  "),
				key("ctrl+q"),
				muted(" quit")
			],
			_ => spans![
				key("ctrl+enter"),
				muted(&format!(" {}  ", self.run_hint())),
				key("alt+a"),
				muted(" run all  "),
				key("alt+m"),
				muted(if self.native { " select mode  " } else { " mouse mode  " }),
				key("alt+["),
				key("alt+]"),
				muted(" tabs  "),
				key("alt+b"),
				muted(" schema  "),
				key("alt+g"),
				muted(" rows  "),
				key("alt+h"),
				muted(" history  "),
				key("alt+e"),
				muted(" export  "),
				key("ctrl+q"),
				muted(" quit")
			],
		};
		let note = self.notice.clone().unwrap_or_default();
		ui::row()
			.key("legend")
			.justify("between")
			.align("center")
			.child(ui::text(keys).key("keys"))
			.child(ui::text(spans![ui::span(note).style("muted")]).key("note"))
	}
}

/// The selected statement: its text, how it went, and what to do with it.
fn history_card(e: &Entry) -> ui::Card<Msg> {
	let mut facts = ui::kv()
		.item("Result", if e.ok { ui::span("ok").style("success") } else { ui::span("failed").style("error") })
		.item("Rows", ui::span(format_count(e.rows)).style("mono"))
		.item("Duration", ui::span(format_elapsed(std::time::Duration::from_millis(e.ms))).style("mono"));
	if let Some(err) = &e.error {
		facts = facts.item("Error", err.clone());
	}
	ui::card()
		.key("detail")
		.icon("clock")
		.head("Statement")
		.meta(format!("{} UTC", when(e.at)))
		.min(Bound::w(Extent::Ch(44.0)))
		.max(Bound::w(Extent::Ch(56.0)))
		.end(
			ui::button("Run")
				.key("run")
				.variant("primary")
				.size("sm")
				.icon("play")
				.keys(["enter"])
				.on_click(Msg::HistRun),
		)
		.child(ui::code(e.sql.clone()).key("sql").lang("sql").wrap(true))
		.child(facts.key("facts"))
		.child(
			ui::row()
				.key("actions")
				.gap("sm")
				.child(ui::button("Insert into editor").key("insert").size("sm").keys(["i"]).on_click(Msg::HistInsert)),
		)
}
