--!nonstrict
-- db, window half: "Open database…" lists the connections `tern-db list --json` knows, asks which one,
-- and opens it in a new tab named after it, running `tern-db open '<name>'`; its last rows add a connection and manage
-- them. "Open Databases" opens the window with every connection in a tab named Databases, or focuses the one already
-- open in this session. "Add database connection…" and "Manage database connections" open `tern-db add --popup` and
-- `tern-db connections --popup` in a pane floated over the focused one; its shell ends with tern-db (`; exit`), which closes it.
--
-- tern-db itself is a standalone program: this plugin only starts it. lib/install.luau finds it (login shell's PATH,
-- ~/.cargo/bin, the copy this plugin downloaded into its data folder, the checkout's target/release) and, when there is
-- none, offers "Download tern-db": the newest GitHub release, checked against its SHA-256 sums. "Update tern-db" does
-- the same for a downloaded copy. The connections, their ssh tunnels and their passwords are tern-db's.
-- On Windows it looks for tern-db.exe, except in a tab whose shell is WSL: there the Linux build runs inside WSL (it is
-- found, downloaded and updated there, lib/install.luau; DEC-011), sharing %APPDATA%\tern-db\connections.toml.
--
-- A tab is opened as a plain shell and, once that shows its prompt, the command is typed into it, written in the language
-- of the shell the pane really runs (lib/shell.luau: bash, zsh, fish, PowerShell, cmd, nushell; Git Bash and WSL get
-- their own path spelling). Tern offers no way to start a program without a shell, and a Launch.command is parsed by
-- the user's shell, so guessing PowerShell on Windows broke Git Bash. The tab stays a shell after tern-db exits.

local install = require("./lib/install")
local updates = require("./lib/updates")
local shell = require("./lib/shell")

local LIST_TIMEOUT_MS = 8000

local READY_POLL_MS = 50
local READY_GIVE_UP_MS = 10000
-- The share of the pane it floats over that a popup takes: wide enough for the form, small enough to read as a popup.
local POPUP_SIZE = { 0.6, 0.7 }
-- The name of the tab that holds the window of every connection (the one "Open Databases" looks for).
local WINDOW_TAB = "Databases"
-- The first tern-db that has `add --popup` and `connections --popup`.
local POPUP_VERSION = { 0, 1, 7 }
-- The first tern-db that has SQLite (connections of kind "sqlite" and `open-file`).
local SQLITE_VERSION = { 0, 1, 10 }

-- The first line of a process's complaint, for a toast.
local function first_line(text: string): string
	local line = text:match("[^\r\n]+")
	return if line then line else "no output"
end

-- The shell a pane runs (lib/shell.luau): the target { family, flavor, known, guess }, plus what it was made from. Read
-- once the shell is up: a pane that has only just been created reports no program, or its launcher.
local function detect_shell(cx, pane_id: number?)
	local program, cwd = nil, nil
	if pane_id then
		local ok, info = pcall(function()
			return cx.session:pane(pane_id)
		end)
		if ok and info then
			program = info.program
			cwd = info.cwd
		end
	end
	local setting_ok, setting = pcall(function()
		return cx.settings:get("shell")
	end)
	local setting_text = if setting_ok and type(setting) == "string" then setting else nil
	local cwd_text = if type(cwd) == "string" then cwd else nil
	local target = shell.target(tern.runtime.os, program, setting_text, cwd_text)
	return target, shell.describe(tern.runtime.os, program, setting_text, cwd_text, target)
end

-- Tests only: the path of a stand-in for wsl.exe. Every pane then counts as WSL, on any OS, and the stand-in is what runs.
local TEST_WSL = tern.getenv("TERN_DB_TEST_WSL")
if TEST_WSL == "" then
	TEST_WSL = nil
end

-- The WSL a new tab will run, or nil. `w` as lib/install.luau wants it: { exe, distro, name, mnt }. Decided before the
-- tab exists: from Settings › Shell when it names WSL (`wsl.exe`, `wsl.exe -d Ubuntu`, System32\bash.exe), else, when
-- the setting is empty, from the pane that has focus (a WSL tab, or one in a \\wsl.localhost\… directory).
local function wsl_context(cx)
	local exe = TEST_WSL or "wsl.exe"
	local setting = nil
	local ok, value = pcall(function()
		return cx.settings:get("shell")
	end)
	if ok and type(value) == "string" and value ~= "" then
		setting = value
	end
	if not TEST_WSL then
		if tern.runtime.os ~= "windows" then
			return nil
		end
		local target = nil
		if setting then
			target = shell.target(tern.runtime.os, nil, setting, nil)
		else
			local focused_ok, pane_id = pcall(function()
				return cx.session:focused()
			end)
			target = detect_shell(cx, if focused_ok then pane_id else nil)
		end
		if target.flavor ~= "wsl" then
			return nil
		end
	end
	-- `wsl.exe -d Ubuntu`, `--distribution Ubuntu`, `--distribution=Ubuntu`: the distro to reach, else the default one.
	local name = nil
	if setting then
		name = setting:match("%s%-d%s+([^%s\"]+)") or setting:match("%s%-%-distribution[%s=]+([^%s\"]+)")
	end
	return {
		exe = exe,
		distro = if name then { "-d", name } else nil,
		name = name,
		mnt = function(path: string): string
			return shell.path("wsl", path)
		end,
	}
end

-- The connections file shared with a native Windows tern-db, as WSL spells it: %APPDATA%\tern-db\connections.toml
-- (/mnt/c/Users/<you>/AppData/Roaming/tern-db/connections.toml). The folder is made when it is missing. Consoles, history
-- and window state stay in WSL's own XDG folders. nil when there is no %APPDATA%.
local function shared_config(w): string?
	local appdata = tern.getenv("APPDATA")
	if not appdata or appdata == "" then
		return nil
	end
	local sep = if appdata:find("\\", 1, true) then "\\" else "/"
	local dir = appdata .. sep .. "tern-db"
	pcall(tern.fs.mkdir, dir)
	return w.mnt(dir .. sep .. "connections.toml")
end

-- Notes which tern-db this command is about (the one inside WSL, or the native one) and returns the WSL context.
local function enter(cx)
	local w = wsl_context(cx)
	install.use_wsl(w)
	return w
end

-- Runs `tern-db list --json` with the tern-db that install finds (or downloads; inside WSL in a WSL tab); calls
-- done(connections, found, cx) or reports why not. `found.default_config` is the connections file to pass when the list
-- names none (WSL: the shared one).
local function list(cx, done)
	local w = enter(cx)
	local config = if w then shared_config(w) else nil
	install.ensure(cx, function(found, cx1)
		found.default_config = config
		local argv
		if w then
			argv = install.wsl_argv(w, found, if config then { "--config", config, "list", "--json" } else { "list", "--json" })
		else
			argv = { found.program, "list", "--json" }
		end
		local ok, err = pcall(tern.process.run, argv, { timeout_ms = LIST_TIMEOUT_MS }, function(result, cx2)
			if result.status ~= 0 then
				cx2:toast("error", "tern-db list failed", first_line(result.stderr))
				return
			end
			local decoded_ok, connections = pcall(tern.json.decode, result.stdout)
			if not decoded_ok or type(connections) ~= "table" then
				cx2:toast("error", "tern-db list gave no JSON", first_line(result.stdout))
				return
			end
			done(connections, found, cx2)
		end)
		if not ok then
			cx1:toast("error", "tern-db would not start", tostring(err))
		end
	end, w)
end

local function describe(c: any): string
	local mode = if c.read_only == false then "read-write" else "read-only"
	if c.kind == "sqlite" then
		-- A file: the path is the whole address.
		return "SQLite · " .. tostring(c.database) .. " · " .. mode
	end
	local where = if type(c.ssh) == "string" then "via " .. c.ssh else tostring(c.host) .. ":" .. tostring(c.port)
	return where .. " · " .. tostring(c.database) .. " · " .. mode
end

local HINT_TITLE = "Couldn't tell which shell this is"
local HINT_SUB = "Set Settings › General › Shell. Use Show shell detection and send what it says."

-- Types the line `build(cx, target)` makes into `pane` once its shell shows a prompt (typed earlier, a slow shell start
-- would eat or mangle it). The shell is detected then, not when the pane was made.
local function type_when_ready(pane_id: number, name: string, build, waited: number)
	tern.timer(READY_POLL_MS, function(cx)
		if cx == nil then
			return
		end
		local ok, info = pcall(function()
			return cx.session:pane(pane_id)
		end)
		if not ok or info == nil or info.exited then
			return
		end
		local ready = info.at_prompt == true
			or (info.at_prompt == nil and not info.busy and waited >= 500)
			or waited >= READY_GIVE_UP_MS
		if not ready then
			type_when_ready(pane_id, name, build, waited + READY_POLL_MS)
			return
		end
		local target, seen = detect_shell(cx, pane_id)
		tern.log.debug("shell detection for " .. name, seen)
		local built, line, guessed = pcall(build, target)
		if not built then
			cx:toast("error", name .. " not opened", tostring(line))
			return
		end
		if guessed then
			cx:toast("info", HINT_TITLE, HINT_SUB)
		end
		local sent, err = pcall(function()
			cx:run(pane_id, line .. "\r")
		end)
		if not sent then
			cx:toast("error", "tern-db not started", tostring(err))
		end
	end)
end

-- A pane for a popup, floated over the focused pane (`cx.layout:float`, about 60% by 70% of it), or nil when there is no
-- pane to float over or Tern refused. The pane is closed again when it could not be floated.
local function float_pane(cx)
	local over = cx.session:focused()
	if over == nil then
		return nil
	end
	local pane_id = cx.layout:split(over, "right", {})
	if pane_id == nil then
		return nil
	end
	local floated, why = cx.layout:float(pane_id, over, "tr", { focus = true, size = POPUP_SIZE })
	if not floated then
		tern.log.debug("popup not floated", tostring(why))
		pcall(function()
			cx.layout:close(pane_id)
		end)
		return nil
	end
	-- The popup is where the keys go: the form is the point of it. Once it is focused the size is asked for again, in
	-- place (Tern clamps a float to a share of the frame, so this may still come out smaller than asked).
	pcall(function()
		cx.layout:focus(pane_id)
		cx.layout:float(pane_id, nil, nil, { focus = false, size = POPUP_SIZE })
	end)
	return pane_id
end

local launch_now

-- Opens a tab named `name` with a shell and runs `<program> <args>` in it, written for that shell. `args` are words
-- after the program: plain strings are quoted when needed, { q = text } always. `config` is the connections file to
-- give it, when one is known.
-- With `popup`, the tab is a pane floated over the focused one instead (Tern floats only panes of a tab, and tern-db is given
-- `--popup`, which needs 0.1.7), and it closes when tern-db ends.
-- In WSL, passwords are remembered by the Windows tern-db.exe (DEC-049): it is installed first when it is missing, and
-- tern-db is told where it is (TERN_DB_WINDOWS_HELPER). Everything else starts at once.
local function launch(cx, found: any, name: string, args: { any }, config: string?, popup: boolean?)
	if found.wsl and not TEST_WSL then
		install.ensure_helper(cx, found.wsl, function(helper, cx2)
			found.helper = helper
			launch_now(cx2, found, name, args, config, popup)
		end)
	else
		launch_now(cx, found, name, args, config, popup)
	end
end

function launch_now(cx, found: any, name: string, args: { any }, config: string?, popup: boolean?)
	local pane_id = nil
	local floating = false
	if popup then
		pane_id = float_pane(cx)
		floating = pane_id ~= nil
	end
	if pane_id == nil then
		pane_id = cx.layout:new_tab({})
	end
	if pane_id == nil then
		cx:toast("error", name .. " not opened", "The tab could not be opened")
		return
	end
	if not floating then
		local info = cx.session:pane(pane_id)
		if info and info.tab then
			pcall(function()
				cx.layout:name_tab(info.tab, name)
			end)
		end
	elseif install.at_least(found.version, POPUP_VERSION[1], POPUP_VERSION[2], POPUP_VERSION[3]) then
		table.insert(args, "--popup")
	end
	local function build(target)
		local words = {}
		if found.wsl then
			-- A tern-db inside WSL, for a posix shell there; the connections file is a /mnt/c path already.
			if target.flavor ~= "wsl" and not TEST_WSL then
				error("This tab is not a WSL shell, but tern-db was set up inside WSL. Set Settings › Shell to wsl.exe or use a WSL tab.", 0)
			end
			local file = if type(config) == "string" and config ~= "" then config else found.default_config
			if file then
				table.insert(words, "--config")
				table.insert(words, { q = file })
			end
		else
			if target.flavor == "wsl" then
				error("This tab runs WSL, where tern-db.exe cannot draw (DEC-011). Set Settings › Shell to wsl.exe: the plugin then installs tern-db inside WSL.", 0)
			end
			if type(config) == "string" and config ~= "" then
				-- Only Git Bash's spelling of the path changes (and with an unknown shell, forward slashes are what Git
				-- Bash, PowerShell and cmd all accept).
				local flavor = if target.guess then "msys" else target.flavor
				table.insert(words, "--config")
				table.insert(words, { q = shell.path(flavor, config) })
			end
		end
		for _, a in args do
			table.insert(words, a)
		end
		-- A popup's shell ends with tern-db (`; exit`), and Tern closes the pane when its shell ends.
		local env = if found.wsl and found.helper then { TERN_DB_WINDOWS_HELPER = found.helper } else nil
		return shell.line({ program = found.program, args = words, env = env, then_exit = floating }, target)
	end
	type_when_ready(pane_id, name, build, 0)
end

-- Finds tern-db (offering the download when it is missing), then opens it in a tab, or in a floated popup.
local function open_tab(cx, name: string, args: { any }, popup: boolean?)
	local w = enter(cx)
	local config = if w then shared_config(w) else nil
	install.ensure(cx, function(found, cx2)
		found.default_config = config
		launch(cx2, found, name, args, nil, popup)
	end, w)
end

-- The pane of a window of every connection that is already open in this session: a tab named Databases with a command
-- running in it. Nil when there is none, so a second one is never opened by "Open Databases".
local function open_databases_pane(cx): number?
	local ok, found = pcall(function()
		local current = nil
		for _, s in cx.session:sessions() do
			if s.current then
				current = s.id
			end
		end
		for _, t in cx.session:tabs() do
			if t.name == WINDOW_TAB and t.busy and (current == nil or t.session == nil or t.session == current) then
				return t.pane
			end
		end
		return nil
	end)
	if ok then
		return found
	end
	return nil
end

local function command(def)
	local run = def.run
	def.run = function(cx)
		updates.touch(cx)
		run(cx)
	end
	tern.command(def)
end

command({
	id = "open",
	title = "Open database…",
	icon = "database",
	run = function(cx)
		list(cx, function(connections, found, cx2)
			local items = {}
			for _, c in connections do
				table.insert(items, { label = c.name, detail = describe(c), icon = "database", connection = c })
			end
			local config = if #connections > 0 then connections[1].config else nil
			table.insert(items, {
				label = "Add connection…",
				detail = "PostgreSQL, SQL Server or a SQLite file: test it, save it",
				icon = "plus",
				kind = "add",
			})
			table.insert(items, {
				label = "Manage connections…",
				detail = "Edit, duplicate, delete, test",
				icon = "settings",
				kind = "manage",
			})
			cx2:pick({ items = items, placeholder = "Open database…", icon = "database", action = "open" }):next(function(item, _err, cx3)
				if not item or not cx3 then
					return
				end
				if item.kind == "add" then
					launch(cx3, found, "Add database connection", { "add" }, config, true)
					return
				elseif item.kind == "manage" then
					launch(cx3, found, "Database connections", { "connections" }, config, true)
					return
				end
				local name = item.connection.name
				launch(cx3, found, name, { "open", { q = name } }, item.connection.config)
			end)
		end)
	end,
})

-- "Open SQLite file…": asks for the path of a database file and opens it alone in a tab named after the file, read-only,
-- without saving a connection for it (`tern-db open-file`). A file that is worth keeping goes in with Add database connection….
command({
	id = "sqlite",
	title = "Open SQLite file…",
	icon = "database",
	run = function(cx)
		cx:prompt({ placeholder = "Path of a SQLite database file (absolute, or ~/…)", icon = "database", action = "open" })
			:next(function(typed, _err, cx2)
				if type(typed) ~= "string" or not cx2 then
					return
				end
				local path = typed:match("^%s*(.-)%s*$")
				if path == "" then
					return
				end
				local name = path:match("([^/\\]+)[/\\]*$") or path
				local w = enter(cx2)
				local config = if w then shared_config(w) else nil
				install.ensure(cx2, function(found, cx3)
					if not install.at_least(found.version, SQLITE_VERSION[1], SQLITE_VERSION[2], SQLITE_VERSION[3]) then
						cx3:toast("error", "This tern-db cannot open a SQLite file", "Update tern-db: SQLite needs 0.1.10 or newer.")
						return
					end
					found.default_config = config
					launch(cx3, found, name, { "open-file", { q = path } }, nil, false)
				end, w)
			end)
	end,
})

-- The id stays `window` (it was "Open tern-db"): a binding to it keeps working.
command({
	id = "window",
	title = "Open Databases",
	icon = "database",
	run = function(cx)
		local existing = open_databases_pane(cx)
		if existing then
			cx.layout:focus(existing)
			return
		end
		open_tab(cx, WINDOW_TAB, { "open" })
	end,
})

command({
	id = "add",
	title = "Add database connection…",
	icon = "plus",
	run = function(cx)
		open_tab(cx, "Add database connection", { "add" }, true)
	end,
})

command({
	id = "manage",
	title = "Manage database connections",
	icon = "settings",
	run = function(cx)
		open_tab(cx, "Database connections", { "connections" }, true)
	end,
})

tern.command({
	id = "shell-info",
	title = "Show shell detection",
	icon = "terminal",
	run = function(cx)
		local _, seen = detect_shell(cx, cx.session:focused())
		cx:toast("info", "Shell detection (focused pane)", seen)
		local w = enter(cx)
		if not w then
			return
		end
		install.resolve_wsl(cx, w, function(found, cx2)
			if found then
				cx2:toast("info", "tern-db runs in WSL: " .. found.program, "version " .. found.version .. (if found.source == "path" then ", on WSL's PATH" else ", installed by this plugin"))
			else
				cx2:toast("info", "tern-db runs in WSL: not installed there yet", "Open database… offers the download.")
			end
		end)
	end,
})

-- Daily update checks that only offer (lib/updates.luau): the plugin itself, and the tern-db this plugin downloaded.
updates.setup({
	package = "db",
	name = "Database",
	binary = {
		name = "tern-db",
		installed = install.downloaded_version,
		latest = function(cx, cb)
			enter(cx)
			install.check_latest(cx, cb)
		end,
		command = {
			id = "update",
			title = "Update tern-db",
			icon = "download",
			run = function(cx)
				install.update(cx, enter(cx))
			end,
		},
	},
})
install.on_change = updates.refresh

tern.chrome.status(function(_pane)
	local segments = updates.segments()
	if #segments == 0 then
		return nil
	end
	return segments
end)
