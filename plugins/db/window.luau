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
-- On Windows it looks for tern-db.exe and writes the tab's command line for PowerShell, which is the shell Tern
-- starts there.

local install = require("./lib/install")
local updates = require("./lib/updates")

local LIST_TIMEOUT_MS = 8000

local WINDOWS = tern.runtime.os == "windows"

-- One argument quoted for the pane's login shell: POSIX single quotes, or PowerShell's (a quote is doubled).
local function quote(s: string): string
	if WINDOWS then
		return "'" .. s:gsub("'", "''") .. "'"
	end
	return "'" .. s:gsub("'", "'\\''") .. "'"
end

-- The program as the first word of a command line: PowerShell needs `&` to run a quoted path.
local function invoke(program: string): string
	if WINDOWS then
		return "& " .. quote(program)
	end
	return quote(program)
end

-- The first line of a process's complaint, for a toast.
local function first_line(text: string): string
	local line = text:match("[^\r\n]+")
	return if line then line else "no output"
end

-- Runs `tern-db list --json` with the tern-db that install finds (or downloads); calls done(connections, program, cx)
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
			done(connections, program, cx2)
		end)
		if not ok then
			cx1:toast("error", "tern-db would not start", tostring(err))
		end
	end)
end

-- `list --json` says which file each connection came from; `open` gets the same file, whatever
-- environment the new tab's shell has.
local function config_flag(c: any): string
	if type(c.config) == "string" and c.config ~= "" then
		return " --config " .. quote(c.config)
	end
	return ""
end

local function describe(c: any): string
	local where = if type(c.ssh) == "string" then "via " .. c.ssh else tostring(c.host) .. ":" .. tostring(c.port)
	local mode = if c.read_only == false then "read-write" else "read-only"
	return where .. " · " .. tostring(c.database) .. " · " .. mode
end

-- Opens `<program> <args>` in a new tab named `name`. `config` is the connections file to give it, when one is known.
local function launch(cx, program: string, name: string, args: string, config: string?)
	local flag = if config and config ~= "" then " --config " .. quote(config) else ""
	local tab, err = cx.layout:tab({
		name = name,
		launch = { command = invoke(program) .. flag .. " " .. args },
	})
	if err then
		cx:toast("error", if tab then name .. " opened incomplete" else name .. " not opened", err)
	end
end

-- Finds tern-db (offering the download when it is missing), then opens it in a tab.
local function open_tab(cx, name: string, args: string)
	install.ensure(cx, function(found, cx2)
		launch(cx2, found.program, name, args, nil)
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
		list(cx, function(connections, program, cx2)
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
					launch(cx3, program, "Add database connection", "add", config)
					return
				elseif item.kind == "manage" then
					launch(cx3, program, "Database connections", "connections", config)
					return
				end
				local name = item.connection.name
				local tab, err = cx3.layout:tab({
					name = name,
					launch = { command = invoke(program) .. config_flag(item.connection) .. " open " .. quote(name) },
				})
				if err then
					cx3:toast("error", if tab then "Database opened incomplete" else "Database not opened", err)
				end
			end)
		end)
	end,
})

command({
	id = "window",
	title = "Open tern-db",
	icon = "database",
	run = function(cx)
		open_tab(cx, "Databases", "open")
	end,
})

command({
	id = "add",
	title = "Add database connection…",
	icon = "plus",
	run = function(cx)
		open_tab(cx, "Add database connection", "add")
	end,
})

command({
	id = "manage",
	title = "Manage database connections",
	icon = "settings",
	run = function(cx)
		open_tab(cx, "Database connections", "connections")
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
