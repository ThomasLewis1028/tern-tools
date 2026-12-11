--!nonstrict
-- db, window half: "Open database…" lists the connections `tern-db list --json` knows, asks which one,
-- and opens it in a new tab named after it, running `tern-db open '<name>'`; its last rows add a connection and manage
-- them. "Add database connection…" and "Manage database connections" open `tern-db add` and `tern-db connections`
-- in a tab of their own.
--
-- tern-db itself is a standalone program (cargo install --path tern-db, from the tern-tools checkout): this plugin
-- only starts it. It looks for the binary on the login shell's PATH, then in ~/.cargo/bin, then in the checkout's
-- target/release. The connections, their ssh tunnels and their passwords are tern-db's.
-- On Windows it looks for tern-db.exe (PATH, then %USERPROFILE%\.cargo\bin, then target\release) and writes the tab's
-- command line for PowerShell, which is the shell Tern starts there.

local LIST_TIMEOUT_MS = 8000

local WINDOWS = tern.runtime.os == "windows"
local PLAIN = if WINDOWS then "tern-db.exe" else "tern-db"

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

-- Where tern-db may be, in the order to try. `false` is "whatever PATH finds".
local function candidates(): { any }
	local found = { false }
	local home = if WINDOWS then tern.getenv("USERPROFILE") else tern.getenv("HOME")
	local cargo = tern.getenv("CARGO_HOME")
	if cargo and cargo ~= "" then
		table.insert(found, cargo .. "/bin/" .. PLAIN)
	elseif home and home ~= "" then
		table.insert(found, home .. "/.cargo/bin/" .. PLAIN)
	end
	-- The linked package is <repo>/plugins/db; the workspace builds into <repo>/target.
	table.insert(found, tern.plugin.dir .. "/../../target/release/" .. PLAIN)
	return found
end

-- The first line of a process's complaint, for a toast.
local function first_line(text: string): string
	local line = text:match("[^\r\n]+")
	return if line then line else "no output"
end

-- Runs `tern-db list --json` with the first candidate that starts; calls done(connections, bin, cx)
-- or reports why not.
local function list(cx, done)
	local tried = candidates()
	local function attempt(i: number)
		if i > #tried then
			cx:toast("error", "tern-db is not installed", "Run `cargo install --path .` in the tern-db repository.")
			return
		end
		local bin = tried[i]
		if bin and not tern.fs.exists(bin) then
			return attempt(i + 1)
		end
		local program = if bin then bin else PLAIN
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
			-- Not found or not executable: try the next place.
			attempt(i + 1)
		end
	end
	attempt(1)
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

-- Where tern-db is, for the commands that do not need `list`: the first candidate that exists, else whatever PATH finds.
local function locate(): string
	for _, bin in candidates() do
		if bin and tern.fs.exists(bin) then
			return bin
		end
	end
	return PLAIN
end

-- Opens `tern-db <args>` in a new tab named `name`. `config` is the connections file to give it, when one is known.
local function open_tab(cx, name: string, args: string, config: string?)
	local flag = if config and config ~= "" then " --config " .. quote(config) else ""
	local tab, err = cx.layout:tab({
		name = name,
		launch = { command = invoke(locate()) .. flag .. " " .. args },
	})
	if err then
		cx:toast("error", if tab then name .. " opened incomplete" else name .. " not opened", err)
	end
end

tern.command({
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
					open_tab(cx3, "Add database connection", "add", config)
					return
				elseif item.kind == "manage" then
					open_tab(cx3, "Database connections", "connections", config)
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

tern.command({
	id = "window",
	title = "Open tern-db",
	icon = "database",
	run = function(cx)
		open_tab(cx, "Databases", "open", nil)
	end,
})

tern.command({
	id = "add",
	title = "Add database connection…",
	icon = "plus",
	run = function(cx)
		open_tab(cx, "Add database connection", "add", nil)
	end,
})

tern.command({
	id = "manage",
	title = "Manage database connections",
	icon = "settings",
	run = function(cx)
		open_tab(cx, "Database connections", "connections", nil)
	end,
})
