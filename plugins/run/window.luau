--!nonstrict
-- run, window half: run configurations for the project the focused pane is in.
--
-- Commands, binds, the status segment and the `tern-run:` link the editor block
-- uses to run a configuration. A configuration runs in one shell pane per
-- (project, configuration name), opened below the pane you were in the first
-- time and reused after that.
--
-- Everything here reads the disk of the machine the window runs on, so a pane
-- on a remote host is not a project here (the host half's editor block works
-- wherever the plugin is installed).
--
-- Chords: Tern's own keymap already takes Shift+F10 and Ctrl+F2 (JetBrains' Run
-- and Stop), and a plugin chord it binds is left out with a `plugin bind left
-- out` warning. The defaults below are chords it leaves free; bind the
-- JetBrains ones in settings.json `keybinds` if you want them:
--   "shift+f10": "plugin.run.run", "ctrl+f2": "plugin.run.stop"

local util = require("./lib/util")
local config = require("./lib/config")
local detect = require("./lib/detect")
local updates = require("./lib/updates")
local shell = require("./lib/shell")

local PICK = "plugin.run.pick"
local STOP_WAIT_MS = 5000
local READY_POLL_MS = 100
local READY_GIVE_UP_MS = 3000
local MAX_ROOT_CACHE = 256

-- cwd → project root, or false when the directory is no project. Filled by
-- event handlers: the status formatter and `available` run under 4 ms and
-- read only this.
local roots: { [string]: any } = {}
local root_count = 0
local pending_touch: { [string]: boolean } = {}

-- root → selected configuration name (a mirror of the kv state, for the
-- status formatter).
local selected: { [string]: string } = {}
-- pane → { root, name } for the run panes this plugin knows.
local owned: { [number]: { root: string, name: string } } = {}
-- pane → true while a command runs in one of those panes.
local busy: { [number]: boolean } = {}
-- pane → { line, timer }: a rerun waiting for the running command to end.
local waiting: { [number]: any } = {}
-- root → the editor block's pane.
local editors: { [string]: number } = {}

-- ----------------------------------------------------------------- state

-- Private, per machine: { [root] = { selected = name, panes = { [name] = pane } } }.
local function read_state(): { [string]: any }
	local ok, value = pcall(tern.kv.get, "state")
	if ok and type(value) == "table" then
		return value
	end
	return {}
end

local function entry_of(st: { [string]: any }, root: string): any
	local e = st[root]
	if type(e) ~= "table" then
		e = {}
		st[root] = e
	end
	if type(e.panes) ~= "table" then
		e.panes = {}
	end
	return e
end

local function write_state(st: { [string]: any })
	pcall(tern.kv.set, "state", st)
end

local function sync_mem()
	selected = {}
	owned = {}
	for root, e in read_state() do
		if type(e) == "table" then
			if type(e.selected) == "string" then
				selected[root] = e.selected
			end
			if type(e.panes) == "table" then
				for name, pane in e.panes do
					if type(pane) == "number" then
						owned[pane] = { root = root, name = name }
					end
				end
			end
		end
	end
end

local function select_config(root: string, name: string)
	local st = read_state()
	entry_of(st, root).selected = name
	write_state(st)
	selected[root] = name
	tern.chrome.refresh()
end

local function remember_pane(root: string, name: string, pane: number)
	local st = read_state()
	entry_of(st, root).panes[name] = pane
	write_state(st)
	owned[pane] = { root = root, name = name }
end

-- The line this plugin last typed into the run pane of `name`. A busy pane
-- is only ours to interrupt while it still runs exactly that line.
local function line_of(root: string, name: string): string?
	local e = read_state()[root]
	if type(e) == "table" and type(e.lines) == "table" and type(e.lines[name]) == "string" then
		return e.lines[name]
	end
	return nil
end

local function remember_line(root: string, name: string, line: string)
	local st = read_state()
	local e = entry_of(st, root)
	if type(e.lines) ~= "table" then
		e.lines = {}
	end
	e.lines[name] = line
	write_state(st)
end

local function pane_of(root: string, name: string): number?
	local e = read_state()[root]
	if type(e) == "table" and type(e.panes) == "table" then
		local id = e.panes[name]
		if type(id) == "number" then
			return id
		end
	end
	return nil
end

-- ----------------------------------------------------------------- roots

-- Records `root` (or false) for `path`; true when the cache changed.
local function set_root(path: string, root: any): boolean
	if roots[path] == root then
		return false
	end
	if roots[path] == nil then
		root_count += 1
		if root_count > MAX_ROOT_CACHE then
			roots = {}
			root_count = 1
		end
	end
	roots[path] = root
	return true
end

local function touch(path: string?)
	if path == nil or path == "" then
		return
	end
	local ok, found = pcall(detect.root, path)
	if set_root(path, if ok and found then found else false) then
		tern.chrome.refresh()
	end
end

local function schedule_touch(path: string)
	if pending_touch[path] then
		return
	end
	pending_touch[path] = true
	tern.timer(0, function()
		pending_touch[path] = nil
		touch(path)
	end)
end

local function pane_info(cx, id: number?): any
	if id == nil then
		return nil
	end
	local ok, pane = pcall(function()
		return cx.session:pane(id)
	end)
	return if ok then pane else nil
end

-- The shell a pane runs, as { family, flavor, known, guess } (lib/shell.luau): Settings › Shell, else the pane's own
-- program, read once the shell is up (a pane that has only just been created reports no program, or its launcher). A run
-- pane that is busy reports the running program, not its shell, so what was seen at the prompt is remembered. Returns the
-- target and a description of what it was made from.
local shell_targets: { [number]: any } = {}

local function shell_target(cx, id: number, pane: any): (any, string)
	local program = if pane then pane.program else nil
	local setting_ok, setting = pcall(function()
		return cx.settings:get("shell")
	end)
	local setting_text = if setting_ok and type(setting) == "string" then setting else nil
	local cwd = if pane and type(pane.cwd) == "string" then pane.cwd else nil
	local target = shell.target(tern.runtime.os, program, setting_text, cwd)
	if not target.known and shell_targets[id] then
		target = shell_targets[id]
	elseif target.known then
		shell_targets[id] = target
	end
	return target, shell.describe(tern.runtime.os, program, setting_text, cwd, target)
end

local HINT_TITLE = "Couldn't tell which shell this is"
local HINT_SUB = "Set Settings › General › Shell. Use Show shell detection and send what it says."

local function focused_cwd(cx): string?
	local p = pane_info(cx, cx.session:focused())
	if p and type(p.cwd) == "string" and p.cwd ~= "" then
		return p.cwd
	end
	return nil
end

-- For `available`: the cached root of the focused pane's directory.
local function cached_root(cx): string?
	local cwd = focused_cwd(cx)
	if cwd == nil then
		return nil
	end
	local r = roots[cwd]
	if r == nil then
		schedule_touch(cwd)
		return nil
	end
	return if r then r else nil
end

-- For handlers: the focused pane's project, looked up now.
local function current_root(cx): string?
	local cwd = focused_cwd(cx)
	if cwd == nil then
		return nil
	end
	local ok, root = pcall(detect.root, cwd)
	if set_root(cwd, if ok and root then root else false) then
		tern.chrome.refresh()
	end
	return if ok and root then root else nil
end

local function no_project(cx)
	cx:toast("info", "No project here", "Run needs a directory with .tern/run.json or a project file (csproj, sln, project.godot, Cargo.toml, Gradle, pom.xml).")
end

-- ------------------------------------------------------------- configs

-- The saved configuration `name`, else the detected one. Toasts a broken file.
local function find_config(cx, root: string, name: string): any
	local loaded = config.load(root)
	if loaded.error then
		cx:toast("error", "run.json has errors", loaded.error)
	end
	local saved = config.find(loaded.configs, name)
	if saved then
		return saved
	end
	local ok, found = pcall(detect.suggestions, root)
	if ok then
		for _, s in found do
			if s.name == name then
				return s
			end
		end
	end
	return nil
end

-- ------------------------------------------------------------ launching

local function send_line(cx, pane: number, line: string, root: string, name: string)
	local ok, err = pcall(function()
		cx:run(pane, line .. "\r")
	end)
	if not ok then
		cx:toast("error", "Couldn't start the run", util.message(err))
		return
	end
	remember_line(root, name, line)
end

-- Types the line `build(cx, pane_info)` makes into a freshly split shell once it shows its prompt. The shell is detected
-- by `build` then, not when the pane was split.
local function when_ready(pane: number, build, root: string, name: string, waited: number)
	tern.timer(READY_POLL_MS, function(cx)
		if cx == nil then
			return
		end
		local p = pane_info(cx, pane)
		if p == nil or p.exited then
			return
		end
		local ready = p.at_prompt == true
			or (p.at_prompt == nil and not p.busy and waited >= 500)
			or waited >= READY_GIVE_UP_MS
		if ready then
			local line = build(cx, p)
			if line ~= nil then
				send_line(cx, pane, line, root, name)
			end
		else
			when_ready(pane, build, root, name, waited + READY_POLL_MS)
		end
	end)
end

-- Interrupts the running command in `pane`; `line` runs once it has ended.
local function rerun_after_stop(cx, pane: number, root: string, name: string, line: string)
	local pending = waiting[pane]
	if pending then
		pending.line = line
		return
	end
	pcall(function()
		cx:run(pane, "\3")
	end)
	local w: any = { line = line, root = root, name = name }
	w.timer = tern.timer(STOP_WAIT_MS, function(cx2)
		if waiting[pane] ~= w then
			return
		end
		waiting[pane] = nil
		if cx2 then
			cx2:toast("error", name .. " didn't stop", "Still running after 5 s. Press Ctrl+C in its pane.")
		end
	end)
	waiting[pane] = w
end

-- Runs `cfg` (a saved or detected configuration) for `root` in its pane.
local function launch(cx, root: string, cfg: any)
	local built, cwd = pcall(config.cwd, root, cfg)
	if not built then
		cx:toast("error", "Can't run " .. cfg.name, util.message(cwd))
		return
	end
	if not tern.fs.exists(cwd) then
		cx:toast("error", "Can't run " .. cfg.name, "Working directory " .. util.tilde(cwd) .. " doesn't exist")
		return
	end
	-- The line is written for the pane's shell, so it is built once that shell is known (a new pane: when it is ready).
	local function line_for(cx2, target: any, seen: string): string?
		tern.log.debug("shell detection for " .. cfg.name, seen)
		local ok, line, guessed = pcall(config.line, root, cfg, target)
		if not ok then
			cx2:toast("error", "Can't run " .. cfg.name, util.message(line))
			return nil
		end
		if guessed then
			cx2:toast("info", HINT_TITLE, HINT_SUB)
		end
		return line
	end
	local id = pane_of(root, cfg.name)
	local pane = pane_info(cx, id)
	if pane and pane.kind ~= nil and pane.kind ~= "terminal" then
		pane = nil
	end
	-- Reuse the remembered pane only while it is still the run pane: it is an
	-- ordinary shell, so it may since have been taken over (or its id reused).
	--  busy: it must still run the line we typed (else leave it alone);
	--  idle: it must still be in the project (or the configuration's directory).
	local reuse = false
	if pane and not pane.exited then
		if waiting[id] then
			reuse = true -- we are already interrupting it for a rerun
		elseif pane.busy then
			local running = pane.running and pane.running.line
			reuse = running ~= nil and running == line_of(root, cfg.name)
		else
			local at = pane.cwd
			reuse = type(at) == "string" and at ~= "" and (util.inside(at, root) or at == cwd)
		end
	end
	if reuse then
		local target, seen = shell_target(cx, id, pane)
		local line = line_for(cx, target, seen)
		if line == nil then
			return
		end
		owned[id] = { root = root, name = cfg.name }
		if pane.busy then
			rerun_after_stop(cx, id, root, cfg.name, line)
		else
			send_line(cx, id, line, root, cfg.name)
		end
		return
	end
	local anchor = cx.session:focused()
	if anchor == nil then
		cx:toast("error", "Can't run " .. cfg.name, "There is no pane to split")
		return
	end
	local ok, created = pcall(function()
		return cx.layout:split(anchor, "down", { cwd = cwd }, { focus = false })
	end)
	if not ok or created == nil then
		cx:toast("error", "Can't run " .. cfg.name, if ok then "The pane could not be split" else util.message(created))
		return
	end
	remember_pane(root, cfg.name, created)
	when_ready(created, function(cx2, p)
		local target, seen = shell_target(cx2, created, p)
		return line_for(cx2, target, seen)
	end, root, cfg.name, 0)
end

local function run_config(cx, root: string, cfg: any)
	select_config(root, cfg.name)
	launch(cx, root, cfg)
end

-- --------------------------------------------------------------- editor

local function edit(cx, root: string)
	local existing = editors[root]
	if existing and pane_info(cx, existing) then
		cx.layout:focus(existing)
		return
	end
	local ok, pane = pcall(function()
		return cx:new_block("run.configs", { root }, "beside")
	end)
	if ok and pane then
		editors[root] = pane
	else
		cx:toast("error", "Can't open the run editor", if ok then "The run plugin's host half isn't loaded on this host" else util.message(pane))
	end
end

local function edit_file(cx, root: string)
	local ok, path = pcall(config.ensure, root)
	if not ok then
		cx:toast("error", "Can't create run.json", util.message(path))
		return
	end
	cx:open(path, "beside")
end

-- --------------------------------------------------------------- picker

-- Asks which configuration (saved, then detected) and calls `on_pick(cx, cfg)`.
local function choose(cx, root: string, placeholder: string, action: string, on_pick)
	local loaded = config.load(root)
	if loaded.error then
		cx:toast("error", "run.json has errors", loaded.error)
	end
	local current = selected[root]
	local items: { any } = {}
	local saved: { [string]: boolean } = {}
	for _, c in loaded.configs do
		saved[c.name] = true
		table.insert(items, {
			label = c.name,
			detail = config.display(c),
			group = "Saved",
			icon = "play",
			current = c.name == current,
			cfg = c,
		})
	end
	local ok, found = pcall(detect.suggestions, root, saved)
	if ok then
		for _, s in found do
			local note = if s.missing then "  (godot not found)" else ""
			table.insert(items, {
				label = s.name,
				detail = config.display(s) .. note .. "  · not saved",
				group = "Detected",
				icon = "run",
				current = s.name == current,
				cfg = s,
			})
		end
	end
	table.insert(items, { label = "Edit configurations…", group = "Manage", icon = "sliders", edit = true })
	cx:pick({ items = items, placeholder = placeholder, action = action, icon = "play" }):next(function(item, _err, cx2)
		if item == nil or cx2 == nil then
			return
		end
		if item.edit then
			edit(cx2, root)
		else
			on_pick(cx2, item.cfg)
		end
	end)
end

-- -------------------------------------------------------------- commands

local function with_root(fn)
	return function(cx)
		updates.touch(cx)
		local root = current_root(cx)
		if root == nil then
			no_project(cx)
			return
		end
		fn(cx, root)
	end
end

tern.command({
	id = "run",
	title = "Run selected configuration",
	icon = "play",
	group = "Run",
	keys = { "ctrl+shift+f10" },
	available = function(cx)
		return cached_root(cx) ~= nil
	end,
	run = with_root(function(cx, root)
		local name = selected[root] or (read_state()[root] or {}).selected
		if type(name) == "string" then
			local cfg = find_config(cx, root, name)
			if cfg then
				run_config(cx, root, cfg)
				return
			end
		end
		choose(cx, root, "Run configuration…", "run", function(cx2, cfg)
			run_config(cx2, root, cfg)
		end)
	end),
})

tern.command({
	id = "pick",
	title = "Run configuration…",
	icon = "run",
	group = "Run",
	keys = { "alt+shift+f10" },
	available = function(cx)
		return cached_root(cx) ~= nil
	end,
	run = with_root(function(cx, root)
		choose(cx, root, "Run configuration…", "run", function(cx2, cfg)
			run_config(cx2, root, cfg)
		end)
	end),
})

tern.command({
	id = "run_args",
	title = "Run with arguments…",
	icon = "prompt",
	group = "Run",
	available = function(cx)
		return cached_root(cx) ~= nil
	end,
	run = with_root(function(cx, root)
		choose(cx, root, "Run with arguments…", "choose", function(cx2, cfg)
			cx2:prompt({ value = cfg.args, placeholder = "Arguments for " .. cfg.name, icon = "prompt", action = "run" }):next(function(args, _err, cx3)
				if args == nil or cx3 == nil then
					return
				end
				-- Once: the saved configuration keeps its own arguments.
				launch(cx3, root, {
					name = cfg.name,
					program = cfg.program,
					args = args,
					cwd = cfg.cwd,
					env = cfg.env,
					before = cfg.before,
				})
			end)
		end)
	end),
})

tern.command({
	id = "stop",
	title = "Stop run",
	icon = "stop",
	group = "Run",
	keys = { "alt+shift+f2" },
	available = function(cx)
		return cached_root(cx) ~= nil
	end,
	run = with_root(function(cx, root)
		local name = selected[root]
		local id = if name then pane_of(root, name) else nil
		local pane = pane_info(cx, id)
		if pane and pane.busy and not pane.exited then
			cx:run(id, "\3")
		else
			cx:toast("info", "Nothing to stop", if name then name .. " isn't running" else "No configuration is selected")
		end
	end),
})

tern.command({
	id = "edit",
	title = "Edit run configurations",
	icon = "sliders",
	group = "Run",
	available = function(cx)
		return cached_root(cx) ~= nil
	end,
	run = with_root(edit),
})

tern.command({
	id = "edit_file",
	title = "Edit run configurations file",
	icon = "file-code",
	group = "Run",
	available = function(cx)
		return cached_root(cx) ~= nil
	end,
	run = with_root(edit_file),
})

-- ------------------------------------------------------------ link route

-- `tern-run://run?root=<dir>&name=<configuration>` runs a configuration: the
-- way the editor block's Run button reaches this half (a block's `cx:open`
-- goes through the window's link routes).
tern.route.link(function(link, cx)
	local action, query = string.match(link.url, "^tern%-run:/*([%w_]+)%??(.*)$")
	if action == nil then
		return nil
	end
	local q = util.parse_query(query or "")
	if action == "run" and q.root and q.name then
		local cfg = find_config(cx, q.root, q.name)
		if cfg then
			run_config(cx, q.root, cfg)
		else
			cx:toast("error", "Can't run " .. q.name, "No such configuration in " .. util.tilde(q.root))
		end
	else
		cx:toast("error", "Unknown run link", link.url)
	end
	return { handled = true }
end)

-- ---------------------------------------------------------------- events

tern.on("window_start", function(cx)
	-- Forget run panes that no longer exist (a restart, a closed pane).
	local st = read_state()
	local forgot = false
	for _, e in st do
		if type(e) == "table" and type(e.panes) == "table" then
			for name, id in e.panes do
				if pane_info(cx, id) == nil then
					e.panes[name] = nil
					forgot = true
				end
			end
		end
	end
	if forgot then
		write_state(st)
	end
	sync_mem()
	for _, p in cx.session:panes() do
		touch(p.cwd)
		if owned[p.pane] and p.busy then
			busy[p.pane] = true
		end
	end
	tern.chrome.refresh()
end)

tern.on("focus", function(ev, cx)
	local p = pane_info(cx, ev.pane)
	if p then
		touch(p.cwd)
	end
	sync_mem()
	tern.chrome.refresh()
end)

tern.on("cwd", function(ev, _cx)
	touch(ev.path)
end)

tern.on("pane_created", function(ev, cx)
	local p = pane_info(cx, ev.pane)
	if p then
		touch(p.cwd)
	end
end)

tern.on("command_started", function(ev, _cx)
	if owned[ev.pane] then
		busy[ev.pane] = true
		tern.chrome.refresh()
	end
end)

tern.on("command_finished", function(ev, _cx)
	if owned[ev.pane] then
		busy[ev.pane] = nil
		tern.chrome.refresh()
	end
	local w = waiting[ev.pane]
	if w then
		waiting[ev.pane] = nil
		w.timer:cancel()
		-- Let the prompt draw before typing into it.
		tern.timer(60, function(cx)
			if cx then
				send_line(cx, ev.pane, w.line, w.root, w.name)
			end
		end)
	end
end)

tern.on("pane_closed", function(ev, _cx)
	if owned[ev.pane] or busy[ev.pane] then
		busy[ev.pane] = nil
		owned[ev.pane] = nil
		tern.chrome.refresh()
	end
	local w = waiting[ev.pane]
	if w then
		waiting[ev.pane] = nil
		w.timer:cancel()
	end
end)

-- ---------------------------------------------------------------- status

-- Pure: reads only the caches above. Every change to them calls
-- `tern.chrome.refresh()`, which drops Tern's per-input cache of this result.
local function run_segments(pane)
	local cwd = pane.cwd
	if cwd == nil or cwd == "" then
		return nil
	end
	local root = roots[cwd]
	if not root then
		return nil
	end
	local name = selected[root]
	if name == nil then
		return { { text = "▶ Run…", command = PICK } }
	end
	local running = false
	for id, o in owned do
		if o.root == root and o.name == name and busy[id] then
			running = true
			break
		end
	end
	if running then
		return { { text = "▶ " .. name .. " · running", tone = "accent", command = PICK } }
	end
	return { { text = "▶ " .. name, command = PICK } }
end

-- Update offers (lib/updates.luau) come after the run segment, in any pane.
tern.chrome.status(function(pane)
	local segments = run_segments(pane) or {}
	for _, segment in updates.segments() do
		table.insert(segments, segment)
	end
	if #segments == 0 then
		return nil
	end
	return segments
end)

tern.command({
	id = "shell-info",
	title = "Show shell detection",
	icon = "terminal",
	run = function(cx)
		local id = cx.session:focused()
		local _, seen = shell_target(cx, id, pane_info(cx, id))
		cx:toast("info", "Shell detection (focused pane)", seen)
	end,
})

-- Daily update checks that only offer: the plugin itself.
updates.setup({ package = "run", name = "Run" })

