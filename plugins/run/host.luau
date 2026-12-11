--!nonstrict
-- run, host half: the `run.configs` block, an "Edit Configurations" page for
-- `<project>/.tern/run.json`.
--
-- Left: the saved configurations and, under them, the ones the project
-- suggests (Add saves one). Right: a form for the selected one. Edits are kept
-- per row until Save, survive a plugin reload, and the file is read again when
-- it changes on disk. The Run button asks the window half to run the
-- configuration through a `tern-run://` link (a block's `cx:open` goes through
-- the window's link routes).

local ui = tern.ui
local util = require("./lib/util")
local config = require("./lib/config")
local detect = require("./lib/detect")
local textlib = require("./lib/text")

local FIELDS = { "name", "program", "args", "cwd", "env", "before" }
local LABELS: { [string]: string } = {
	name = "Name",
	program = "Program",
	args = "Arguments",
	cwd = "Working directory",
	env = "Environment",
	before = "Before launch",
}
local HINTS: { [string]: string } = {
	name = "Shown in the picker; unique in this project",
	program = "A command on PATH or a path; relative paths start in the working directory",
	args = "Passed to the shell as written: quotes and $VARS work",
	cwd = "Relative to the project root; absolute and ~/ paths work (default: the root)",
	env = "One KEY=VALUE per line; # starts a comment",
	before = "Runs first; the program starts only if it succeeds. ${root} is the project root",
}
local PLACEHOLDERS: { [string]: string } = {
	name = "Player",
	program = "dotnet",
	args = "run --project src/App",
	cwd = ".",
	env = "KEY=VALUE",
	before = "dotnet build App.sln",
}
local MULTILINE: { [string]: boolean } = { env = true }
local WATCH_MS = 1500
local NEW = "n"

type Draft = { name: string, program: string, args: string, cwd: string, env: string, before: string }

type State = {
	root: string?,
	configs: { any },
	exists: boolean,
	raw: string?,
	load_error: string?,
	detected: { any },
	-- Row id: "s:<name>" saved, "d:<name>" detected, "n" a new, unsaved one.
	selected: string?,
	drafts: { [string]: Draft },
	attempted: { [string]: boolean },
	focus: string?,
	cursor: { [string]: number },
	confirm: boolean,
	notice: { tone: string, text: string }?,
	alive: boolean,
}

-- --------------------------------------------------------------- drafts

local function blank(): Draft
	return { name = "", program = "", args = "", cwd = "", env = "", before = "" }
end

local function draft_from(c: any): Draft
	return {
		name = c.name,
		program = c.program,
		args = c.args,
		cwd = c.cwd,
		env = config.env_text(c.env),
		before = c.before,
	}
end

local function copy_draft(d: Draft): Draft
	return { name = d.name, program = d.program, args = d.args, cwd = d.cwd, env = d.env, before = d.before }
end

local function saved_id(name: string): string
	return "s:" .. name
end

local function detected_id(name: string): string
	return "d:" .. name
end

local function find_detected(state: State, name: string): any
	for _, s in state.detected do
		if s.name == name then
			return s
		end
	end
	return nil
end

-- The values a row has on disk (or as detected); nil for an unknown row.
local function base_of(state: State, id: string): Draft?
	if id == NEW then
		return blank()
	end
	local name = string.sub(id, 3)
	if string.sub(id, 1, 2) == "s:" then
		local c = config.find(state.configs, name)
		return if c then draft_from(c) else nil
	end
	local s = find_detected(state, name)
	return if s then draft_from(s) else nil
end

local function same(a: Draft, b: Draft): boolean
	for _, f in FIELDS do
		if a[f] ~= b[f] then
			return false
		end
	end
	return true
end

local function is_dirty(state: State, id: string): boolean
	local d = state.drafts[id]
	if d == nil then
		return false
	end
	local base = base_of(state, id)
	return base == nil or not same(d, base)
end

-- What the form shows for `id`.
local function draft_of(state: State, id: string): Draft
	return state.drafts[id] or base_of(state, id) or blank()
end

-- The draft of `id`, made editable.
local function edit_draft(state: State, id: string): Draft
	local d = state.drafts[id]
	if d == nil then
		d = copy_draft(base_of(state, id) or blank())
		state.drafts[id] = d
	end
	return d
end

-- Row ids in display order.
local function rows_of(state: State): { string }
	local out: { string } = {}
	if state.drafts[NEW] then
		table.insert(out, NEW)
	end
	for _, c in state.configs do
		table.insert(out, saved_id(c.name))
	end
	for _, s in state.detected do
		table.insert(out, detected_id(s.name))
	end
	return out
end

local function has_row(state: State, id: string?): boolean
	if id == nil then
		return false
	end
	return table.find(rows_of(state), id) ~= nil
end

local function ensure_selected(state: State)
	if not has_row(state, state.selected) then
		state.selected = rows_of(state)[1]
	end
end

local function problems(state: State, id: string, d: Draft): { [string]: string }
	local errs: { [string]: string } = {}
	if util.trim(d.name) == "" then
		errs.name = "Required"
	else
		for _, c in state.configs do
			if c.name == util.trim(d.name) and saved_id(c.name) ~= id then
				errs.name = "Another configuration already has this name"
			end
		end
	end
	if util.trim(d.program) == "" then
		errs.program = "Required"
	end
	local _, env_error = config.parse_env(d.env)
	if env_error then
		errs.env = env_error
	end
	return errs
end

local function config_of(d: Draft): any
	local env = config.parse_env(d.env) or {}
	return {
		name = util.trim(d.name),
		program = util.trim(d.program),
		args = util.trim(d.args),
		cwd = util.trim(d.cwd),
		env = env,
		before = util.trim(d.before),
	}
end

-- -------------------------------------------------------------- loading

local function rescan(state: State)
	if state.root == nil then
		state.detected = {}
		return
	end
	local saved: { [string]: boolean } = {}
	for _, c in state.configs do
		saved[c.name] = true
	end
	local ok, found = pcall(detect.suggestions, state.root, saved)
	state.detected = if ok then found else {}
end

-- Reads the file into `state`. A broken file keeps the last good list.
local function reload(state: State)
	local loaded = config.load(state.root)
	state.exists = loaded.exists
	state.raw = loaded.raw
	state.load_error = loaded.error
	if loaded.error == nil then
		state.configs = loaded.configs
	end
	rescan(state)
end

-- The file changed under us (an editor, git, a script).
local function on_disk_change(state: State)
	local before_id = state.selected
	local before_base = if before_id then base_of(state, before_id) else nil
	reload(state)
	if state.load_error then
		return
	end
	if before_id and string.sub(before_id, 1, 2) == "s:" and not has_row(state, before_id) then
		local name = string.sub(before_id, 3)
		local keep = state.drafts[before_id]
		state.drafts[before_id] = nil
		state.attempted[before_id] = nil
		if keep and before_base and not same(keep, before_base) then
			state.drafts[NEW] = keep
			state.selected = NEW
			state.notice = {
				tone = "warning",
				text = string.format('"%s" was removed from run.json. Your edits are kept as a new configuration.', name),
			}
		else
			state.selected = nil
			state.notice = { tone = "warning", text = string.format('"%s" was removed from run.json.', name) }
		end
	elseif before_id and before_base and has_row(state, before_id) and is_dirty(state, before_id) then
		local now = base_of(state, before_id)
		if now and not same(now, before_base) then
			state.notice = { tone = "info", text = "run.json changed on disk. Your unsaved edits are kept; Save overwrites the file's version." }
		end
	end
	ensure_selected(state)
end

local function pane_alive(pane: number): boolean
	for _, p in tern.pane.list() do
		if p.pane == pane then
			return true
		end
	end
	return false
end

local function watch(cx, state: State)
	tern.timer(WATCH_MS, function()
		if not state.alive then
			return
		end
		if not pane_alive(cx.pane) then
			state.alive = false
			return
		end
		if state.root then
			local path = config.path(state.root)
			local raw = if tern.fs.exists(path) then util.read_small(path) else nil
			if raw ~= state.raw then
				on_disk_change(state)
				cx:render()
			end
		end
		watch(cx, state)
	end)
end

-- --------------------------------------------------------------- actions

local function field_id(field: string): string
	return "main.body.detail.f_" .. field .. ".input"
end

local function set_focus(state: State, cx, field: string?)
	state.focus = field
	if field then
		local d = draft_of(state, state.selected or NEW)
		state.cursor[field] = math.min(state.cursor[field] or #d[field], #d[field])
		cx:frame({ { "focus", field_id(field) } })
	else
		cx:frame({ { "focus", tern.json.null } })
	end
end

local function select_row(state: State, cx, id: string)
	if state.selected == id then
		return
	end
	-- A blank new draft is not worth keeping.
	local new = state.drafts[NEW]
	if new and id ~= NEW and same(new, blank()) then
		state.drafts[NEW] = nil
	end
	state.selected = id
	state.confirm = false
	state.notice = nil
	state.cursor = {}
	if state.focus then
		set_focus(state, cx, nil)
	end
end

local function fail_notice(state: State, text: string)
	state.notice = { tone = "error", text = text }
end

-- Saves row `id`'s draft: replaces the saved configuration it edits, or adds
-- a new one at the end. Returns true when written.
local function commit(state: State, cx, id: string): boolean
	if state.load_error then
		fail_notice(state, "run.json has errors, so saving is off: it would overwrite them. Fix the file first.")
		return false
	end
	local d = draft_of(state, id)
	local errs = problems(state, id, d)
	if next(errs) then
		state.attempted[id] = true
		for _, f in FIELDS do
			if errs[f] then
				if id == state.selected then
					set_focus(state, cx, f)
				end
				break
			end
		end
		return false
	end
	local cfg = config_of(d)
	local list: { any } = {}
	local replaced = false
	for _, c in state.configs do
		if string.sub(id, 1, 2) == "s:" and saved_id(c.name) == id then
			table.insert(list, cfg)
			replaced = true
		else
			table.insert(list, c)
		end
	end
	if not replaced then
		table.insert(list, cfg)
	end
	local ok, written = pcall(config.save, state.root, list)
	if not ok then
		fail_notice(state, "Couldn't write run.json: " .. util.message(written))
		return false
	end
	state.configs = list
	state.raw = written
	state.exists = true
	state.drafts[id] = nil
	state.attempted[id] = nil
	state.notice = nil
	state.selected = saved_id(cfg.name)
	state.cursor = {}
	rescan(state)
	cx:toast("success", "Saved " .. cfg.name, util.tilde(config.path(state.root)))
	return true
end

local function unique_copy_name(state: State, name: string): string
	local taken: { [string]: boolean } = {}
	for _, c in state.configs do
		taken[c.name] = true
	end
	local base = name .. " copy"
	local candidate = base
	local n = 2
	while taken[candidate] do
		candidate = base .. " " .. n
		n += 1
	end
	return candidate
end

local function new_draft(state: State, cx, values: Draft?)
	if values == nil and state.drafts[NEW] then
		select_row(state, cx, NEW)
		return
	end
	state.drafts[NEW] = values or blank()
	state.selected = NEW
	state.confirm = false
	state.notice = nil
	state.cursor = {}
	set_focus(state, cx, "name")
end

local function delete_selected(state: State, cx)
	local id = state.selected
	if id == nil or string.sub(id, 1, 2) ~= "s:" then
		return
	end
	if state.load_error then
		fail_notice(state, "run.json has errors, so saving is off: it would overwrite them. Fix the file first.")
		state.confirm = false
		return
	end
	local order = rows_of(state)
	local at = table.find(order, id) or 1
	local name = string.sub(id, 3)
	local list: { any } = {}
	for _, c in state.configs do
		if c.name ~= name then
			table.insert(list, c)
		end
	end
	local ok, written = pcall(config.save, state.root, list)
	state.confirm = false
	if not ok then
		fail_notice(state, "Couldn't write run.json: " .. util.message(written))
		return
	end
	state.configs = list
	state.raw = written
	state.drafts[id] = nil
	state.attempted[id] = nil
	rescan(state)
	local after = rows_of(state)
	state.selected = after[math.min(at, #after)]
	state.cursor = {}
	cx:toast("info", "Deleted " .. name, util.tilde(config.path(state.root)))
end

local function run_url(state: State, id: string): string
	return "tern-run://run?root=" .. util.url_encode(state.root) .. "&name=" .. util.url_encode(string.sub(id, 3))
end

local function open_file(state: State, cx)
	local ok, path = pcall(config.ensure, state.root)
	if not ok then
		fail_notice(state, "Couldn't create run.json: " .. util.message(path))
		return
	end
	if not state.exists then
		reload(state)
	end
	cx:open(path)
end

-- Runs row `id` through the window half. Only rows without unsaved edits run:
-- the window half reads the file (or the detector), not this form.
local function run_row(state: State, cx, id: string)
	if id == NEW or (string.sub(id, 1, 2) == "s:" and is_dirty(state, id)) or (string.sub(id, 1, 2) == "d:" and is_dirty(state, id)) then
		state.notice = { tone = "info", text = "Save your changes to run this configuration." }
		return
	end
	cx:open(run_url(state, id))
end

local function revert(state: State, id: string)
	state.drafts[id] = nil
	state.attempted[id] = nil
	state.cursor = {}
end

-- ------------------------------------------------------------ text input

local function field_value(state: State, field: string): string
	return draft_of(state, state.selected or NEW)[field]
end

local function set_value(state: State, field: string, value: string, cursor: number)
	local d = edit_draft(state, state.selected or NEW)
	d[field] = value
	state.cursor[field] = cursor
	state.notice = nil
end

local function one_line(s: string): string
	local trimmed = string.gsub(s, "[\r\n]+$", "")
	local joined = string.gsub(trimmed, "[\r\n]+", " ")
	return joined
end

local function insert_text(state: State, field: string, insert: string)
	local value = field_value(state, field)
	local cursor = math.min(state.cursor[field] or #value, #value)
	if not MULTILINE[field] then
		insert = one_line(insert)
	else
		insert = string.gsub(insert, "\r\n?", "\n")
	end
	local nv, nc = textlib.insert(value, cursor, insert)
	set_value(state, field, nv, nc)
end

local function next_field(field: string, step: number): string?
	local i = table.find(FIELDS, field)
	if i == nil then
		return FIELDS[1]
	end
	return FIELDS[i + step]
end

-- Moves the caret up or down a line in a multi-line field; false at its edge.
local function move_line(state: State, field: string, down: boolean): boolean
	local value = field_value(state, field)
	local cursor = math.min(state.cursor[field] or #value, #value)
	local start = textlib.line_start(value, cursor)
	local column = textlib.chars_between(value, start, cursor)
	if down then
		local stop = textlib.line_end(value, cursor)
		if stop >= #value then
			return false
		end
		local nstart = stop + 1
		local nstop = textlib.line_end(value, nstart)
		state.cursor[field] = textlib.advance(value, nstart, column, nstop)
	else
		if start == 0 then
			return false
		end
		local pstart = textlib.line_start(value, start - 1)
		state.cursor[field] = textlib.advance(value, pstart, column, start - 1)
	end
	return true
end

local function typed_text(key): string?
	if key.ctrl or key.alt or key.meta then
		return nil
	end
	local t = key.text
	if type(t) == "string" and t ~= "" and string.byte(t, 1) >= 32 and string.byte(t, 1) ~= 127 then
		return t
	end
	if key.name == "space" then
		return " "
	end
	return nil
end

-- Keys while a form field has the focus. Returns false for a key it ignores.
local function field_key(state: State, key, cx): boolean?
	local field = state.focus
	local name = key.name
	local value = field_value(state, field)
	local cursor = math.min(state.cursor[field] or #value, #value)
	-- Ctrl+S, or Cmd+S on a Mac keyboard.
	if (key.ctrl or key.meta) and not key.alt and name == "s" then
		commit(state, cx, state.selected or NEW)
		return true
	end
	if name == "paste" then
		insert_text(state, field, key.text or "")
		return true
	end
	if key.ctrl or key.alt or key.meta then
		return false
	end
	if name == "escape" then
		set_focus(state, cx, nil)
		return true
	elseif name == "tab" then
		local target = next_field(field, if key.shift then -1 else 1)
		if target then
			set_focus(state, cx, target)
		end
		return true
	elseif name == "enter" then
		if MULTILINE[field] then
			insert_text(state, field, "\n")
		else
			local target = next_field(field, 1)
			if target then
				set_focus(state, cx, target)
			end
		end
		return true
	elseif name == "backspace" then
		if cursor > 0 then
			local from = textlib.prev(value, cursor)
			local nv, nc = textlib.splice(value, from, cursor, "")
			set_value(state, field, nv, nc)
		end
		return true
	elseif name == "delete" then
		if cursor < #value then
			local nv, nc = textlib.splice(value, cursor, textlib.next(value, cursor), "")
			set_value(state, field, nv, nc)
		end
		return true
	elseif name == "left" then
		state.cursor[field] = textlib.prev(value, cursor)
		return true
	elseif name == "right" then
		state.cursor[field] = textlib.next(value, cursor)
		return true
	elseif name == "home" then
		state.cursor[field] = if MULTILINE[field] then textlib.line_start(value, cursor) else 0
		return true
	elseif name == "end" then
		state.cursor[field] = if MULTILINE[field] then textlib.line_end(value, cursor) else #value
		return true
	elseif name == "up" or name == "down" then
		local down = name == "down"
		if not (MULTILINE[field] and move_line(state, field, down)) then
			local target = next_field(field, if down then 1 else -1)
			if target then
				set_focus(state, cx, target)
			end
		end
		return true
	end
	local t = typed_text(key)
	if t then
		insert_text(state, field, t)
		return true
	end
	return false
end

-- Native editing: the surface sends caret moves, selections and replacements
-- as UTF-16 `edit` events.
local function apply_edit(state: State, ev)
	local field = string.match(ev.id or "", "%.f_(%w+)%.input$")
	if field == nil or table.find(FIELDS, field) == nil then
		return
	end
	local value = field_value(state, field)
	if ev.len ~= textlib.u16len(value) then
		return -- computed against text we no longer have
	end
	local from = textlib.from_u16(value, ev.from or 0)
	local to = textlib.from_u16(value, ev.to or ev.from or 0)
	if from > to then
		from, to = to, from
	end
	local insert = ev.text or ""
	if not MULTILINE[field] then
		insert = one_line(insert)
	end
	local nv = textlib.splice(value, from, to, insert)
	local nc = textlib.from_u16(nv, ev.cursor or textlib.u16len(nv))
	if nv ~= value then
		set_value(state, field, nv, nc)
	else
		state.cursor[field] = nc
	end
end

-- -------------------------------------------------------------------- UI

local function with(node, props: { [string]: any })
	local p: { [string]: any } = node.p or {}
	for k, v in props do
		p[k] = v
	end
	node.p = p
	return node
end

local function button(label: string, act: string, props: { [string]: any }?)
	local p: { [string]: any } = props or {}
	p.actions = { click = act }
	return ui.button(label, p)
end

local function head_row(state: State)
	local meta = if state.root then "   " .. util.tilde(state.root) else ""
	return ui.node("row", { key = "head", justify = "between", align = "center" }, {
		ui.text({ ui.span("Run configurations", "title"), ui.span(meta, "muted") }),
		ui.node("row", { key = "end", gap = "sm", align = "center" }, {
			button("New", "new", { key = "new", icon = "plus", keys = { "n" }, variant = "quiet" }),
			button("Edit as file", "file", { key = "file", icon = "file-code", keys = { "e" }, variant = "quiet" }),
		}),
	})
end

local function saved_table(state: State)
	local rows: { any } = {}
	for _, id in rows_of(state) do
		local kind = string.sub(id, 1, 2)
		if id == NEW then
			local d = draft_of(state, NEW)
			rows[#rows + 1] = {
				id = id,
				cells = { name = { text = if util.trim(d.name) == "" then "New configuration" else d.name, dot = "warning" } },
				title = "Not saved yet",
			}
		elseif kind == "s:" then
			local c = config.find(state.configs, string.sub(id, 3))
			rows[#rows + 1] = {
				id = id,
				menu = { "run", "duplicate", "delete" },
				title = config.display(c),
				cells = { name = { text = c.name, dot = if is_dirty(state, id) then "warning" else nil } },
			}
		end
	end
	return ui.node("table", {
		key = "saved",
		selectable = true,
		selected = state.selected,
		empty = { ui.span("Nothing saved yet", "muted") },
		cols = { { id = "name", head = "Saved", grow = 1, truncate = "middle", priority = 9 } },
		rows = rows,
	})
end

local function detected_table(state: State)
	local rows: { any } = {}
	for _, s in state.detected do
		local id = detected_id(s.name)
		local label = s.name
		if s.missing then
			label ..= " (godot not found)"
		end
		rows[#rows + 1] = {
			id = id,
			title = config.display(s) .. " · detected, not saved",
			cells = {
				name = { text = label, dot = if is_dirty(state, id) then "warning" else nil },
				act = { button = { text = "Add", act = "add", icon = "plus" } },
			},
		}
	end
	return ui.node("table", {
		key = "detected",
		selectable = true,
		selected = state.selected,
		empty = { ui.span("The project suggests nothing", "muted") },
		cols = {
			{ id = "name", head = "Detected", grow = 1, truncate = "middle", priority = 9 },
			{ id = "act", head = "", align = "end", priority = 8 },
		},
		rows = rows,
	})
end

local function field_node(state: State, field: string, d: Draft, errs: { [string]: string })
	local value = d[field]
	local props: { [string]: any } = { key = "input", text = value, placeholder = PLACEHOLDERS[field] }
	if state.focus == field then
		props.cursor = textlib.to_u16(value, math.min(state.cursor[field] or #value, #value))
	end
	if MULTILINE[field] then
		props.maxLines = 6
	end
	local control = ui.node(if MULTILINE[field] then "editor" else "input", props)
	return ui.node("field", {
		key = "f_" .. field,
		label = LABELS[field],
		hint = HINTS[field],
		error = errs[field],
		required = field == "name" or field == "program",
	}, { control })
end

-- The line a run types, without the `clear` it opens with. The preview is in POSIX syntax; the window half writes the
-- real line for the pane's own shell.
local function preview_line(state: State, d: Draft): string?
	local ok, line = pcall(config.line, state.root, config_of(d))
	if not ok then
		return nil
	end
	local plain = string.gsub(line, " && clear && ", " && ", 1)
	return plain
end

local function detail_card(state: State)
	local id = state.selected
	if id == nil then
		return ui.node("card", { key = "detail", head = "No configuration selected", min = { w = "44ch" } }, {
			ui.text({ ui.span("Pick one on the left, or press New.", "muted") }),
		})
	end
	local kind = if id == NEW then "n" else string.sub(id, 1, 2)
	local d = draft_of(state, id)
	local dirty = is_dirty(state, id)
	local errs: { [string]: string } = {}
	if dirty or state.attempted[id] then
		errs = problems(state, id, d)
	end
	local status = if kind == "s:"
		then (if dirty then "unsaved changes" else "saved")
		elseif kind == "d:" then "detected, not saved"
		else "new, not saved"
	local save_disabled: any = false
	if kind == "s:" and not dirty then
		save_disabled = "No changes to save"
	elseif state.load_error then
		save_disabled = "Fix run.json first"
	end
	local run_disabled: any = false
	if id == NEW or dirty then
		run_disabled = "Save your changes to run this configuration"
	end
	local children: { any } = {
		ui.node("row", { key = "end", gap = "sm" }, {
			button("Run", "run", { key = "run", size = "sm", icon = "play", disabled = run_disabled }),
			button("Save", "save", { key = "save", size = "sm", variant = "primary", disabled = save_disabled, keys = { "ctrl", "s" } }),
		}),
	}
	for _, f in FIELDS do
		children[#children + 1] = field_node(state, f, d, errs)
	end
	local line = preview_line(state, d)
	if line then
		children[#children + 1] = ui.node("field", { key = "f_preview", label = "Command line" }, { ui.code(line, "bash") })
	end
	children[#children + 1] = ui.node("row", { key = "actions", gap = "sm" }, {
		button("Duplicate", "duplicate", { key = "dup", size = "sm", icon = "copy" }),
		button("Revert", "revert", { key = "revert", size = "sm", icon = "undo", disabled = if dirty then false else "Nothing to revert" }),
		button("Delete", "delete", {
			key = "delete",
			size = "sm",
			variant = "danger",
			icon = "trash",
			disabled = if kind == "s:" then false else "Only saved configurations can be deleted",
		}),
	})
	local head = if util.trim(d.name) ~= "" then d.name else "New configuration"
	return ui.node("card", {
		key = "detail",
		head = head,
		meta = status,
		icon = "play",
		grow = 2,
		basis = 0.6,
		min = { w = "46ch" },
		["end"] = "main.body.detail.end",
	}, children)
end

local function notices(state: State)
	local out: { any } = {}
	if state.load_error then
		out[#out + 1] = ui.node("card", { key = "error", tone = "error", icon = "warn", head = "run.json has errors" }, {
			ui.code(state.load_error),
			ui.text({ ui.span("Showing the last valid version. Saving is off until the file is fixed.", "muted") }),
		})
	end
	if state.notice then
		out[#out + 1] = ui.node("card", {
			key = "notice",
			tone = if state.notice.tone == "error" then "error" elseif state.notice.tone == "warning" then "warning" else "info",
			head = state.notice.text,
			["end"] = "main.notice.end",
		}, {
			ui.node("row", { key = "end" }, { button("Dismiss", "dismiss", { key = "dismiss", size = "sm", variant = "quiet" }) }),
		})
	end
	return out
end

local LEGEND = {
	{ { "j", "k" }, "select" },
	{ { "enter" }, "edit" },
	{ { "tab" }, "next field" },
	{ { "ctrl+s" }, "save" },
	{ { "n" }, "new" },
	{ { "r" }, "run" },
	{ { "d" }, "delete" },
	{ { "esc" }, "back" },
}

local function legend()
	local spans: { any } = {}
	for _, entry in LEGEND do
		for _, k in entry[1] do
			spans[#spans + 1] = ui.span(k, "key")
		end
		spans[#spans + 1] = ui.span(" " .. entry[2] .. "   ", "muted")
	end
	return ui.node("text", { key = "keys", spans = spans })
end

local function view(state: State, _cx)
	if state.root == nil then
		return {
			main = ui.col({
				ui.node("card", { key = "none", head = "No project here", icon = "folder" }, {
					ui.text({
						ui.span(
							"Open this block from a directory with .tern/run.json or a project file (csproj, sln, project.godot, Cargo.toml, Gradle, pom.xml).",
							"muted"
						),
					}),
				}),
			}),
		}
	end
	local main: { any } = { head_row(state) }
	for _, n in notices(state) do
		main[#main + 1] = n
	end
	-- Wraps under the list when the pane is too narrow for both.
	main[#main + 1] = ui.node("row", { key = "body", gap = "lg", align = "start", wrap = true }, {
		ui.node("col", { key = "list", grow = 1, basis = 0.3, min = { w = "28ch" }, gap = "md" }, {
			saved_table(state),
			detected_table(state),
		}),
		detail_card(state),
	})
	local dock: { any } = {}
	if state.confirm and state.selected then
		dock[#dock + 1] = ui.node("card", {
			key = "confirm",
			tone = "error",
			icon = "trash",
			head = "Delete " .. string.sub(state.selected, 3) .. "?",
			["end"] = "dock.confirm.end",
		}, {
			ui.node("row", { key = "end", gap = "sm" }, {
				button("Cancel", "delete-cancel", { key = "cancel", variant = "quiet", keys = { "esc" } }),
				button("Delete", "delete-confirm", { key = "go", variant = "danger", keys = { "enter" } }),
			}),
			ui.text({ ui.span("It is removed from .tern/run.json; the file is rewritten at once.", "muted") }),
		})
	end
	dock[#dock + 1] = legend()
	return { main = ui.col(main), dock = ui.col(dock) }
end

-- ---------------------------------------------------------------- events

local function do_action(state: State, act: string, item: string?, cx)
	if item and has_row(state, item) then
		select_row(state, cx, item)
	end
	local id = state.selected
	if act == "new" then
		new_draft(state, cx, nil)
	elseif act == "file" then
		open_file(state, cx)
	elseif act == "dismiss" then
		state.notice = nil
	elseif act == "add" and id then
		commit(state, cx, id)
	elseif act == "save" and id then
		commit(state, cx, id)
	elseif act == "run" and id then
		run_row(state, cx, id)
	elseif act == "duplicate" and id then
		local d = copy_draft(draft_of(state, id))
		d.name = unique_copy_name(state, if util.trim(d.name) == "" then "configuration" else util.trim(d.name))
		new_draft(state, cx, d)
	elseif act == "revert" and id then
		revert(state, id)
	elseif act == "delete" and id then
		if string.sub(id, 1, 2) == "s:" then
			state.confirm = true
		end
	elseif act == "delete-cancel" then
		state.confirm = false
	elseif act == "delete-confirm" then
		delete_selected(state, cx)
	end
end

local function event(state: State, ev, cx)
	if state.root == nil then
		return
	end
	if ev.ev == "select" and ev.item then
		select_row(state, cx, ev.item)
	elseif ev.ev == "activate" and ev.item then
		select_row(state, cx, ev.item)
		set_focus(state, cx, "name")
	elseif ev.ev == "focus" then
		local field = string.match(ev.id or "", "%.f_(%w+)%.input$")
		if field and table.find(FIELDS, field) then
			set_focus(state, cx, field)
		end
	elseif ev.ev == "edit" then
		apply_edit(state, ev)
	elseif ev.ev == "action" and ev.act then
		do_action(state, ev.act, ev.item, cx)
	end
end

local function key(state: State, k, cx): boolean?
	if state.root == nil then
		return false
	end
	if state.confirm then
		if k.name == "escape" then
			state.confirm = false
			return true
		elseif k.name == "enter" then
			delete_selected(state, cx)
			return true
		end
		return true
	end
	if state.focus then
		return field_key(state, k, cx)
	end
	if (k.ctrl or k.meta) and not k.alt and k.name == "s" and state.selected then
		commit(state, cx, state.selected)
		return true
	end
	if k.ctrl or k.alt or k.meta then
		return false
	end
	local order = rows_of(state)
	local at = if state.selected then table.find(order, state.selected) or 0 else 0
	local name = k.name
	if name == "j" or name == "down" then
		if #order > 0 then
			select_row(state, cx, order[math.min(at + 1, #order)])
		end
	elseif name == "k" or name == "up" then
		if #order > 0 then
			select_row(state, cx, order[math.max(at - 1, 1)])
		end
	elseif name == "enter" then
		if state.selected then
			set_focus(state, cx, "name")
		end
	elseif name == "n" then
		new_draft(state, cx, nil)
	elseif name == "e" then
		open_file(state, cx)
	elseif name == "r" and state.selected then
		run_row(state, cx, state.selected)
	elseif name == "d" and state.selected then
		do_action(state, "delete", nil, cx)
	elseif name == "escape" and state.notice then
		state.notice = nil
	else
		return false
	end
	return true
end

tern.block.define("configs", {
	font = "sans",
	features = { "edit" },

	init = function(cx, args, saved)
		local root: string? = nil
		if type(args[1]) == "string" and args[1] ~= "" then
			root = args[1]
		elseif saved and type(saved.root) == "string" then
			root = saved.root
		elseif cx.cwd then
			root = detect.root(cx.cwd)
		end
		local state: State = {
			root = root,
			configs = {},
			exists = false,
			raw = nil,
			load_error = nil,
			detected = {},
			selected = nil,
			drafts = {},
			attempted = {},
			focus = nil,
			cursor = {},
			confirm = false,
			notice = nil,
			alive = true,
		}
		if root then
			reload(state)
			if saved and type(saved.drafts) == "table" then
				for id, d in saved.drafts do
					if type(d) == "table" then
						local restored = blank()
						for _, f in FIELDS do
							if type(d[f]) == "string" then
								restored[f] = d[f]
							end
						end
						if id == NEW or base_of(state, id) then
							state.drafts[id] = restored
						end
					end
				end
			end
			if saved and type(saved.selected) == "string" then
				state.selected = saved.selected
			end
			ensure_selected(state)
			watch(cx, state)
		end
		return state
	end,

	title = function(state)
		if state.root then
			return "Run · " .. util.basename(state.root)
		end
		return nil
	end,

	view = view,
	key = key,
	event = event,

	save = function(state)
		local drafts: { [string]: Draft } = {}
		for id, d in state.drafts do
			if id == NEW or is_dirty(state, id) then
				drafts[id] = d
			end
		end
		return { root = state.root, selected = state.selected, drafts = drafts }
	end,
})
