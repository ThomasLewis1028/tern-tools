--!nonstrict
-- Update checks that offer and never install on their own. The same file is in plugins/db/lib and plugins/run/lib
-- (each plugin installs alone, so each carries a copy; CI fails when they differ).
--
-- What it does, at most once every 24 hours, asynchronously and silently when offline:
--   * the plugin itself: `git ls-remote --tags` for `<package>-v*` tags (git over https, not the REST API); the highest
--     x.y.z tag is compared with the version in this plugin's own plugin.toml. Only for a copy installed from git, i.e.
--     one with a `.tern-origin.json` next to plugin.toml; a linked development copy never checks or offers.
--   * optionally a binary the plugin downloaded (db's tern-db), through the function the plugin gives it.
-- A newer version is offered three ways: one toast per version, a status segment (`⬆ …`, clickable) and a palette
-- command named for the version. "Update <name> plugin to X" runs `tern plugin install --force <source>`; the plugin
-- reloads and its new VM says "updated to X", from a marker in tern.kv.
--
-- Commands registered here (ids): update-plugin, check-updates, toggle-updates.
-- The plugin calls: setup(opts) once, segments() from its status formatter, touch(cx) from its commands.
--
-- Tests only: TERN_TOOLS_REPO_URL replaces https://github.com/ThomasLewis1028/tern-tools for ls-remote, and
-- TERN_TOOLS_PLUGIN_SOURCE (a directory holding one folder per package) replaces the install source. TERN_EXE names
-- the tern executable as it does in Tern's panes.

local updates = {}

local DAY = 86400
local RETRY = 3600
local START_DELAY_MS = 0
local REPO = "ThomasLewis1028/tern-tools"
local REPO_URL = "https://github.com/" .. REPO
local KV_KEY = "updates"

local WINDOWS = tern.runtime.os == "windows"

local cfg = nil -- set by setup
local own_version = nil -- the version this VM runs, from plugin.toml
local view = { plugin = nil, binary = nil } -- what to offer, for the status formatter; refreshed by `refresh`
local running = false
local tern_exe = nil

local function getenv(name: string): string?
	local v = tern.getenv(name)
	if v and v ~= "" then
		return v
	end
	return nil
end

local function now(): number
	local ok, t = pcall(os.time)
	return if ok then t else 0
end

local function first_line(text: string?): string
	local line = if text then text:match("[^\r\n]+") else nil
	return if line then line else "no output"
end

-- A process through tern.process.run. If it cannot even start, cb(nil, cx, why) runs at once with the same cx.
local function exec(cx, argv: { string }, opts, cb)
	local ok, err = pcall(tern.process.run, argv, opts, function(result, cx2)
		cb(result, cx2, nil)
	end)
	if not ok then
		cb(nil, cx, tostring(err))
	end
end

local function parse_version(text: string?): { number }?
	if not text then
		return nil
	end
	local a, b, c = text:match("^(%d+)%.(%d+)%.(%d+)$")
	if not a then
		return nil
	end
	return { tonumber(a), tonumber(b), tonumber(c) }
end

-- True when version text `a` is newer than `b`.
local function newer(a: string?, b: string?): boolean
	local x, y = parse_version(a), parse_version(b)
	if not x or not y then
		return false
	end
	for i = 1, 3 do
		if x[i] ~= y[i] then
			return x[i] > y[i]
		end
	end
	return false
end

---------------------------------------------------------------------------------------------------------------------
-- State in tern.kv: { disabled, last_check, last_try, plugin_latest, binary_latest, notified_plugin, notified_binary,
-- just_updated = { version } }
---------------------------------------------------------------------------------------------------------------------

local function load_state(): any
	local ok, st = pcall(tern.kv.get, KV_KEY)
	if ok and type(st) == "table" then
		return st
	end
	return {}
end

local function save_state(st: any)
	pcall(tern.kv.set, KV_KEY, st)
end

local function read_own_version(): string?
	local ok, text = pcall(tern.fs.read, tern.plugin.dir .. "/plugin.toml", 64 * 1024)
	if not ok then
		return nil
	end
	return ("\n" .. text):match('\nversion%s*=%s*"([^"]+)"')
end

-- A copy installed from git has the origin file `tern plugin install` writes; a linked or hand-copied one does not.
local function managed(): boolean
	return tern.fs.exists(tern.plugin.dir .. "/.tern-origin.json")
end

---------------------------------------------------------------------------------------------------------------------
-- What is on offer
---------------------------------------------------------------------------------------------------------------------

local function plugin_title(version: string): string
	return "Update " .. cfg.name .. " plugin to " .. version
end

local function toggle_title(disabled: boolean): string
	if disabled then
		return "Turn " .. cfg.name .. " update checks on"
	end
	return "Turn " .. cfg.name .. " update checks off"
end

-- Recomputes what is on offer from the stored latest versions and re-registers the commands whose titles carry a version.
function updates.refresh()
	local st = load_state()
	local plugin_pending = nil
	local binary_pending = nil
	if managed() then
		if newer(st.plugin_latest, own_version) then
			plugin_pending = st.plugin_latest
		end
		if cfg.binary then
			local have = cfg.binary.installed()
			if have and newer(st.binary_latest, have) then
				binary_pending = st.binary_latest
			end
		end
	end
	view = { plugin = plugin_pending, binary = binary_pending }

	if cfg.binary then
		local c = cfg.binary.command
		tern.command({
			id = c.id,
			title = if binary_pending then c.title .. " to " .. binary_pending else c.title,
			icon = c.icon,
			run = function(cx)
				updates.touch(cx)
				c.run(cx)
			end,
		})
	end
	tern.command({
		id = "update-plugin",
		title = plugin_title(plugin_pending or "…"),
		icon = "download",
		available = function(_cx)
			return view.plugin ~= nil
		end,
		run = function(cx)
			updates.update_plugin(cx)
		end,
	})
	tern.command({
		id = "toggle-updates",
		title = toggle_title(st.disabled == true),
		icon = "bell",
		run = function(cx)
			local s = load_state()
			s.disabled = not (s.disabled == true)
			save_state(s)
			updates.refresh()
			cx:toast("info", "Update checks are " .. (if s.disabled then "off" else "on") .. " for " .. cfg.name, if s.disabled then "Check for updates now still works." else "At most one check a day.")
		end,
	})
	pcall(tern.chrome.refresh)
end

-- Status segments to add to the plugin's own: { { text, tone, command } }.
function updates.segments(): { any }
	local out = {}
	if view.plugin then
		table.insert(out, { text = "⬆ " .. cfg.package .. " plugin " .. view.plugin, tone = "accent", command = "plugin." .. tern.plugin.id .. ".update-plugin" })
	end
	if view.binary then
		table.insert(out, { text = "⬆ " .. cfg.binary.name .. " " .. view.binary, tone = "accent", command = "plugin." .. tern.plugin.id .. "." .. cfg.binary.command.id })
	end
	return out
end

---------------------------------------------------------------------------------------------------------------------
-- Checking
---------------------------------------------------------------------------------------------------------------------

-- cb(version|nil, cx): the highest x.y.z tag `<package>-v*` in the repository, from `git ls-remote` over git's own
-- https protocol; nil on any failure.
local function check_plugin(cx, cb)
	local repo = getenv("TERN_TOOLS_REPO_URL") or REPO_URL
	local pattern = "refs/tags/" .. cfg.package .. "-v*"
	exec(cx, { "git", "ls-remote", "--tags", repo, pattern }, { timeout_ms = 30000, env = { GIT_TERMINAL_PROMPT = "0" } }, function(result, cx2, why)
		if not result or result.status ~= 0 then
			tern.log.debug("update check: git ls-remote failed", why or first_line(result and result.stderr))
			cb(nil, cx2)
			return
		end
		local best = nil
		local prefix = cfg.package .. "-v"
		for line in result.stdout:gmatch("[^\r\n]+") do
			local ref = line:match("\trefs/tags/(%S+)$")
			if ref then
				ref = ref:gsub("%^{}$", "")
				if ref:sub(1, #prefix) == prefix then
					local text = ref:sub(#prefix + 1)
					if parse_version(text) and (not best or newer(text, best)) then
						best = text
					end
				end
			end
		end
		cb(best, cx2)
	end)
end

-- Toasts each offered version once; `quiet` only records it (a manual check reports for itself).
local function announce(cx, st, quiet: boolean)
	if view.plugin and st.notified_plugin ~= view.plugin then
		st.notified_plugin = view.plugin
		if not quiet then
			cx:toast("info", cfg.name .. " plugin " .. view.plugin .. " is available", plugin_title(view.plugin) .. " in the palette")
		end
	end
	if view.binary and st.notified_binary ~= view.binary then
		st.notified_binary = view.binary
		if not quiet then
			cx:toast("info", cfg.binary.name .. " " .. view.binary .. " is available", cfg.binary.command.title .. " to " .. view.binary .. " in the palette")
		end
	end
end

-- Runs the checks: done(report, cx), where report = { plugin = version|nil, binary = version|nil, failed = boolean,
-- checked = { string } }. Stores what it found, refreshes what is offered and toasts each new version once.
local function run_checks(cx, manual: boolean, done)
	running = true
	local st = load_state()
	st.last_try = now()
	save_state(st)
	local report = { checked = {}, failed = true }
	local function finish(cx3)
		running = false
		local s = load_state()
		s.last_try = now()
		if report.plugin then
			s.plugin_latest = report.plugin
		end
		if report.binary then
			s.binary_latest = report.binary
		end
		if not report.failed then
			s.last_check = now()
		end
		save_state(s)
		updates.refresh()
		s = load_state()
		announce(cx3, s, manual)
		save_state(s)
		done(report, cx3)
	end
	local function binary_step(cx1)
		if not cfg.binary then
			finish(cx1)
			return
		end
		cfg.binary.latest(cx1, function(version, cx2)
			if version then
				report.binary = version
				report.failed = false
				table.insert(report.checked, cfg.binary.name .. " " .. (cfg.binary.installed() or "?"))
			end
			finish(cx2)
		end)
	end
	check_plugin(cx, function(version, cx1)
		if version then
			report.plugin = version
			report.failed = false
			table.insert(report.checked, cfg.name .. " plugin " .. (own_version or "?"))
		end
		binary_step(cx1)
	end)
end

-- Is a scheduled check due, and allowed? (Not a manual one.)
local function due(): boolean
	if running or not managed() then
		return false
	end
	local st = load_state()
	if st.disabled == true then
		return false
	end
	local t = now()
	if st.last_check and t - st.last_check < DAY then
		return false
	end
	if st.last_try and t - st.last_try < RETRY then
		return false
	end
	return true
end

-- Called on window_start, by a timer after load and by the plugin's commands: the scheduled check, when due.
function updates.touch(cx)
	if not due() then
		return
	end
	run_checks(cx, false, function() end)
end

---------------------------------------------------------------------------------------------------------------------
-- Updating the plugin
---------------------------------------------------------------------------------------------------------------------

-- Finds a `tern` that runs: TERN_EXE (what Tern's panes get), the login shell's PATH, then the usual places.
local function find_tern(cx, cb)
	if tern_exe then
		cb(tern_exe, cx)
		return
	end
	local list = {}
	local function add(path: string?)
		if path and path ~= "" then
			table.insert(list, path)
		end
	end
	add(getenv("TERN_EXE"))
	add(if WINDOWS then "tern.exe" else "tern")
	local home = if WINDOWS then getenv("USERPROFILE") else getenv("HOME")
	if WINDOWS then
		local local_app = getenv("LOCALAPPDATA")
		local program_files = getenv("ProgramFiles")
		if local_app then
			add(local_app .. "\\Programs\\Tern\\tern.exe")
			add(local_app .. "\\Tern\\tern.exe")
		end
		if program_files then
			add(program_files .. "\\Tern\\tern.exe")
		end
	else
		if home then
			add(home .. "/.local/bin/tern")
			add(home .. "/bin/tern")
		end
		add("/usr/local/bin/tern")
		add("/opt/homebrew/bin/tern")
		add("/Applications/Tern.app/Contents/MacOS/tern")
	end
	local function attempt(i: number, cx1)
		if i > #list then
			cb(nil, cx1)
			return
		end
		local path = list[i]
		local absolute = path:find("[/\\]") ~= nil
		if absolute and not tern.fs.exists(path) then
			attempt(i + 1, cx1)
			return
		end
		exec(cx1, { path, "--version" }, { timeout_ms = 10000 }, function(result, cx2)
			if result and result.status == 0 and result.stdout:match("^tern%s") then
				tern_exe = path
				cb(path, cx2)
			else
				attempt(i + 1, cx2)
			end
		end)
	end
	attempt(1, cx)
end

local function install_source(): string
	local base = getenv("TERN_TOOLS_PLUGIN_SOURCE")
	if base then
		return (base:gsub("[/\\]+$", "")) .. "/" .. cfg.package
	end
	return "github.com/" .. REPO .. "/plugins/" .. cfg.package
end

function updates.update_plugin(cx)
	local st = load_state()
	local target = view.plugin or st.plugin_latest
	if not target then
		cx:toast("info", cfg.name .. " plugin is up to date", own_version)
		return
	end
	local source = install_source()
	find_tern(cx, function(exe, cx2)
		if not exe then
			cx2:toast("error", "Could not find the tern executable", "Run: tern plugin install --force " .. source)
			return
		end
		cx2:toast("info", "Updating " .. cfg.name .. " plugin to " .. target, source)
		exec(cx2, { exe, "plugin", "install", "--force", source }, { timeout_ms = 120000 }, function(result, cx3, why)
			if not result or result.status ~= 0 then
				local text = if result then (if result.stderr ~= "" then result.stderr else result.stdout) else tostring(why)
				cx3:toast("error", "Could not update " .. cfg.name .. " plugin", (text:gsub("%s+$", "")):sub(1, 400))
				return
			end
			-- "installed ID VERSION (COMMIT) → DIR": what was really installed, which can be newer than the tag.
			local installed = result.stdout:match("installed%s+%S+%s+(%S+)") or target
			local s = load_state()
			s.just_updated = { version = installed }
			save_state(s)
			cx3:toast("success", "Installed " .. cfg.name .. " plugin " .. installed, first_line(result.stdout))
		end)
	end)
end

---------------------------------------------------------------------------------------------------------------------
-- Setup
---------------------------------------------------------------------------------------------------------------------

-- opts = {
--   package = "db",               the folder under plugins/ and the tag prefix (<package>-v1.2.3)
--   name = "Database",            what the user calls it
--   binary = {                    optional: a program the plugin downloaded
--     name = "tern-db",
--     installed = function(): string?,                the downloaded copy's version, nil when there is none
--     latest = function(cx, cb(version|nil, cx)),     asks (without the REST API) for the newest version, nil when it
--                                                     cannot or when the copy in use is not the downloaded one
--     command = { id, title, icon, run = function(cx) },  the plugin's own update command; its title gains " to X"
--   },
-- }
function updates.setup(opts)
	cfg = opts
	own_version = read_own_version()

	tern.command({
		id = "check-updates",
		title = "Check for " .. cfg.name .. " updates now" .. (if cfg.binary then " (plugin and " .. cfg.binary.name .. ")" else ""),
		icon = "search",
		run = function(cx)
			if not managed() then
				cx:toast("info", cfg.name .. " is a linked development copy", "Update checks are only for plugins installed from git.")
				return
			end
			if running then
				cx:toast("info", "Already checking for updates")
				return
			end
			run_checks(cx, true, function(report, cx2)
				if report.failed then
					cx2:toast("error", "Could not check for updates", "Is there a network connection, and is git installed?")
				elseif view.plugin or view.binary then
					local parts = {}
					if view.plugin then
						table.insert(parts, plugin_title(view.plugin))
					end
					if view.binary then
						table.insert(parts, cfg.binary.command.title .. " to " .. view.binary)
					end
					cx2:toast("info", "Updates are available", table.concat(parts, " · "))
				else
					cx2:toast("success", "Up to date", table.concat(report.checked, " · "))
				end
			end)
		end,
	})

	updates.refresh()

	tern.on("window_start", function(cx)
		updates.touch(cx)
	end)
	-- A window_start does not run for a plugin loaded or reloaded after the window opened, so a timer fired right after
	-- load also says "updated to X" (the marker from the VM that ran the install) and runs the scheduled check.
	tern.timer(START_DELAY_MS, function(cx)
		local st = load_state()
		if st.just_updated then
			local v = st.just_updated.version
			st.just_updated = nil
			save_state(st)
			if v == own_version then
				cx:toast("success", cfg.name .. " plugin updated to " .. v)
			end
		end
		updates.touch(cx)
	end)
end

return updates
