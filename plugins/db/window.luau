--!nonstrict
-- db, window half: "Open database…" lists the connections `tern-db list --json` knows, asks which one,
-- and opens it in a new tab named after it, running `tern-db open '<name>'`; its last rows add a connection and manage
-- them. "Add database connection…" and "Manage database connections" open `tern-db add` and `tern-db connections`
-- in a tab of their own.
--
-- tern-db itself is a standalone program: this plugin only starts it. lib/install.luau finds it (login shell's PATH,
-- ~/.cargo/bin, the copy this plugin downloaded into its data folder, the checkout's target/release) and, when there is
-- none, offers "Download tern-db": the newest GitHub release, checked against its SHA-256 sums. "Update tern-db" does
-- the same for a downloaded copy. The connections, their ssh tunnels and their passwords are tern-db's.
-- On Windows it looks for tern-db.exe.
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

-- The first line of a process's complaint, for a toast.
local function first_line(text: string): string
	local line = text:match("[^\r\n]+")
	return if line then line else "no output"
end

-- Runs `tern-db list --json` with the tern-db that install finds (or downloads); calls done(connections, found, cx)
-- or reports why not.
local function list(cx, done)
	install.ensure(cx, function(found, cx1)
		local program = found.program
		local ok, err = pcall(tern.process.run, { program, "list", "--json" }, { timeout_ms = LIST_TIMEOUT_MS }, function(result, cx2)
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
	end)
end

local function describe(c: any): string
	local where = if type(c.ssh) == "string" then "via " .. c.ssh else tostring(c.host) .. ":" .. tostring(c.port)
	local mode = if c.read_only == false then "read-write" else "read-only"
	return where .. " · " .. tostring(c.database) .. " · " .. mode
end

-- Whether version text "1.2.3" is at least a.b.c.
local function at_least(version: string?, a: number, b: number, c: number): boolean
	local x, y, z = string.match(version or "", "^(%d+)%.(%d+)%.(%d+)")
	if not x then
		return false
	end
	local have = { tonumber(x), tonumber(y), tonumber(z) }
	local want = { a, b, c }
	for i = 1, 3 do
		if have[i] ~= want[i] then
			return have[i] > want[i]
		end
	end
	return true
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

-- Opens a tab named `name` with a shell and runs `<program> <args>` in it, written for that shell. `args` are words
-- after the program: plain strings are quoted when needed, { q = text } always. `config` is the connections file to
-- give it, when one is known.
local function launch(cx, found: any, name: string, args: { any }, config: string?)
	local pane_id = cx.layout:new_tab({})
	if pane_id == nil then
		cx:toast("error", name .. " not opened", "The tab could not be opened")
		return
	end
	local info = cx.session:pane(pane_id)
	if info and info.tab then
		pcall(function()
			cx.layout:name_tab(info.tab, name)
		end)
	end
	local function build(target)
		local words = {}
		-- tern-db.exe started from WSL gets pipes, not a console, so it speaks TSP over stdin and stdout (0.1.3+), and the
		-- WSL pty in front of the pipes is made raw for as long as it runs.
		-- (TERN_DB_TEST_WSL=1, tests only: take any posix pane for a WSL one, to run the stdio mode on Linux.)
		local wsl = target.flavor == "wsl" or tern.getenv("TERN_DB_TEST_WSL") == "1"
		if wsl then
			if not at_least(found.version, 0, 1, 3) then
				error("tern-db " .. tostring(found.version) .. " cannot draw through WSL. Update tern-db (WSL needs 0.1.3 or newer).", 0)
			end
			table.insert(words, "--tsp-stdio")
		end
		if type(config) == "string" and config ~= "" then
			-- tern-db is a Windows program on Windows, also under WSL, so only Git Bash's spelling of the path changes
			-- (and with an unknown shell, forward slashes are what Git Bash, PowerShell and cmd all accept).
			local flavor = if target.guess then "msys" else target.flavor
			table.insert(words, "--config")
			table.insert(words, { q = if flavor == "wsl" then config else shell.path(flavor, config) })
		end
		for _, a in args do
			table.insert(words, a)
		end
		local line, guessed = shell.line({ program = found.program, args = words }, target)
		if wsl then
			line = shell.raw_tty(line, target.family)
		end
		return line, guessed
	end
	type_when_ready(pane_id, name, build, 0)
end

-- Finds tern-db (offering the download when it is missing), then opens it in a tab.
local function open_tab(cx, name: string, args: { any })
	install.ensure(cx, function(found, cx2)
		launch(cx2, found, name, args, nil)
	end)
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
				detail = "Look for PostgreSQL on an ssh host, test it, save it",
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
					launch(cx3, found, "Add database connection", { "add" }, config)
					return
				elseif item.kind == "manage" then
					launch(cx3, found, "Database connections", { "connections" }, config)
					return
				end
				local name = item.connection.name
				launch(cx3, found, name, { "open", { q = name } }, item.connection.config)
			end)
		end)
	end,
})

command({
	id = "window",
	title = "Open tern-db",
	icon = "database",
	run = function(cx)
		open_tab(cx, "Databases", { "open" })
	end,
})

command({
	id = "add",
	title = "Add database connection…",
	icon = "plus",
	run = function(cx)
		open_tab(cx, "Add database connection", { "add" })
	end,
})

command({
	id = "manage",
	title = "Manage database connections",
	icon = "settings",
	run = function(cx)
		open_tab(cx, "Database connections", { "connections" })
	end,
})

tern.command({
	id = "shell-info",
	title = "Show shell detection",
	icon = "terminal",
	run = function(cx)
		local _, seen = detect_shell(cx, cx.session:focused())
		cx:toast("info", "Shell detection (focused pane)", seen)
	end,
})

-- Daily update checks that only offer (lib/updates.luau): the plugin itself, and the tern-db this plugin downloaded.
updates.setup({
	package = "db",
	name = "Database",
	binary = {
		name = "tern-db",
		installed = install.downloaded_version,
		latest = install.check_latest,
		command = {
			id = "update",
			title = "Update tern-db",
			icon = "download",
			run = function(cx)
				install.update(cx)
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
