--!nonstrict
-- Command lines for the shell a Tern pane really runs. The same file is in plugins/db/lib and plugins/run/lib (each
-- plugin installs alone, so each carries a copy; CI fails when they differ). Pure: it reads no `tern` API, so it runs
-- under the standalone `luau` CLI (tests/luau/shell_test.luau).
--
-- A Launch.command, or a line typed into a pane, is parsed by the user's shell, so the line has to be written in that
-- shell's language. Families:
--   posix       bash, zsh, sh, dash, ksh, ash (also Git Bash / MSYS / Cygwin / WSL bash)
--   fish        fish 3.1+ (`VAR=value command` prefix, `&&`)
--   pwsh        PowerShell 7 (`&&` works)
--   powershell  Windows PowerShell 5.1 (no `&&`: `a; if ($?) { b }`)
--   cmd         cmd.exe
--   nu          nushell
-- and, for the posix, fish and nu families on Windows, how paths are spelled ("flavor"): `msys` (Git Bash, MSYS2,
-- Cygwin: `C:/Users/x`), `wsl` (`/mnt/c/Users/x`) or `native` (everything on Linux and macOS, and PowerShell and cmd).

local shell = {}

local SHELL_NAMES: { [string]: string } = {
	bash = "posix",
	zsh = "posix",
	sh = "posix",
	dash = "posix",
	ksh = "posix",
	ksh93 = "posix",
	mksh = "posix",
	ash = "posix",
	busybox = "posix",
	-- Git for Windows: its launchers, and the terminal that runs bash.
	["git-bash"] = "posix",
	mintty = "posix",
	msys2_shell = "posix",
	fish = "fish",
	pwsh = "pwsh",
	["pwsh-preview"] = "pwsh",
	powershell = "powershell",
	cmd = "cmd",
	nu = "nu",
	nushell = "nu",
}

-- Programs that start a posix shell inside WSL.
local WSL_NAMES: { [string]: boolean } = { wsl = true, ubuntu = true, debian = true, kali = true, opensuse = true }

-- The shell name in a program or a Settings › Shell value: `C:\Program Files\Git\bin\bash.exe -l` → "bash". Lowercase, no
-- directory, no `.exe`, nothing after it.
function shell.basename(text: string?): string?
	if text == nil then
		return nil
	end
	local s = string.lower(text)
	s = string.gsub(s, '^%s+', "")
	s = string.gsub(s, '^"([^"]*)"', "%1")
	-- A path with spaces ends at `.exe`; anything else ends at the first space.
	local upto_exe = string.match(s, "^(.-%.exe)")
	if upto_exe then
		s = upto_exe
	else
		s = string.match(s, "^(%S*)") or s
	end
	s = string.gsub(s, "^.*[\\/]", "")
	s = string.gsub(s, "%.exe$", "")
	-- A login shell's argv[0] is spelled `-bash`.
	s = string.gsub(s, "^%-(%a)", "%1")
	if s == "" then
		return nil
	end
	return s
end

-- The family of a program name or path, or nil when it is not a shell we know (a running program, say).
function shell.family_of(text: string?): string?
	local name = shell.basename(text)
	if name == nil then
		return nil
	end
	if WSL_NAMES[name] then
		return "posix"
	end
	return SHELL_NAMES[name]
end

-- True for a shell reached through WSL.
local function is_wsl(text: string?): boolean
	if text == nil then
		return false
	end
	local name = shell.basename(text)
	if name and WSL_NAMES[name] then
		return true
	end
	-- Windows' bash.exe launcher (System32) is WSL's, unlike Git's.
	return string.find(string.lower(text), "system32[\\/]bash", 1, false) ~= nil
end

-- What kind of place a pane's working directory is, from how Tern reports it:
--   "wsl"      \\wsl.localhost\<distro>\…, \\wsl$\…, /mnt/c/…, or a POSIX path that is not an MSYS drive path
--   "windows"  C:\…, C:/…, /c/… (Git Bash, MSYS2), /cygdrive/c/…
--   nil        empty, relative or unrecognised (a UNC share that is not WSL's)
function shell.cwd_kind(cwd: string?): string?
	if cwd == nil or cwd == "" then
		return nil
	end
	local p = string.lower(cwd)
	if string.match(p, "^[\\/][\\/]wsl[%.%$]") then
		return "wsl"
	end
	if string.match(p, "^%a:[\\/]") or string.match(p, "^%a:$") then
		return "windows"
	end
	if string.match(p, "^/mnt/%a/") or string.match(p, "^/mnt/%a$") then
		return "wsl"
	end
	if string.match(p, "^/%a/") or string.match(p, "^/%a$") or string.match(p, "^/cygdrive/") then
		return "windows"
	end
	if string.sub(p, 1, 1) == "/" then
		return "wsl"
	end
	return nil
end

-- What to write for a pane: `{ family, flavor, known, guess, inferred }`.
--   os       "linux", "macos" or "windows" (tern.runtime.os)
--   program  the pane's program (PaneInfo.program), e.g. "bash"; read when the shell is up, not when the pane is made
--            (a pane that has just been created reports nothing, or its launcher)
--   setting  the Settings › Shell value, "" or nil for the login shell
--   cwd      the pane's working directory (PaneInfo.cwd): the way to tell WSL's bash from Git Bash, which both report
--            "bash"
-- The family: the Settings › Shell value comes first (it is what Tern started the pane with, and `program` can name the
-- launcher instead: a pane running pwsh or fish reported "bash" in testing), then the pane's program. With neither the
-- shell is unknown (`known = false`): off Windows that is posix.
-- On Windows a posix, fish or nu shell is in WSL (`wsl` flavor: /mnt/c/… paths) when the setting or program says wsl or
-- the cwd looks like WSL's, else Git Bash / MSYS / Cygwin (`msys`: C:/… paths). An unknown shell whose cwd looks like WSL's
-- is taken for WSL's bash (`inferred`); an unknown shell otherwise is a `guess`: shell.line then writes a line every
-- Windows shell reads (see below) or, when it cannot, Windows PowerShell's syntax.
function shell.target(os: string, program: string?, setting: string?, cwd: string?): { family: string, flavor: string, known: boolean, guess: boolean, inferred: boolean }
	local family = shell.family_of(setting)
	if family == nil then
		family = shell.family_of(program)
	end
	local known = family ~= nil
	local wsl = os == "windows" and (is_wsl(program) or is_wsl(setting) or shell.cwd_kind(cwd) == "wsl")
	local inferred = false
	if not known then
		if os ~= "windows" then
			family = "posix"
		elseif wsl then
			family = "posix"
			inferred = true
		else
			family = "powershell"
		end
	end
	local flavor = "native"
	if os == "windows" and (family == "posix" or family == "fish" or family == "nu") then
		flavor = if wsl then "wsl" else "msys"
	end
	return { family = family, flavor = flavor, known = known, guess = os == "windows" and not known and not inferred, inferred = inferred }
end

-- For the debug toast: what was seen and what was chosen.
function shell.describe(os: string, program: string?, setting: string?, cwd: string?, target: any): string
	return string.format(
		"os=%s program=%q setting=%q cwd=%q -> %s/%s%s",
		os,
		program or "",
		setting or "",
		cwd or "",
		target.family,
		target.flavor,
		if target.known
			then ""
			else (if target.inferred
				then " (shell unknown, WSL inferred from the cwd)"
				else (if target.guess then " (shell unknown, guessed)" else " (shell unknown, default)"))
	)
end

---------------------------------------------------------------------------------------------------------------------
-- Paths
---------------------------------------------------------------------------------------------------------------------

-- A Windows path as the shell flavor spells it. A path that is not a Windows path (`/c/Users/x`, `./x`) is returned
-- unchanged, so a pane that already reports POSIX-style paths keeps working.
--   msys:   C:\Users\x   → C:/Users/x      \\server\share → //server/share
--   wsl:    C:\Users\x   → /mnt/c/Users/x  \\wsl.localhost\Ubuntu\home\x → /home/x
function shell.path(flavor: string, path: string): string
	if flavor == "native" then
		return path
	end
	local drive, rest = string.match(path, "^(%a):[\\/](.*)$")
	if drive == nil then
		drive = string.match(path, "^(%a):$")
		rest = ""
	end
	if drive then
		rest = string.gsub(rest, "\\", "/")
		if flavor == "wsl" then
			return "/mnt/" .. string.lower(drive) .. "/" .. rest
		end
		return drive .. ":/" .. rest
	end
	if string.match(path, "^\\\\") then
		local unc = string.gsub(path, "\\", "/")
		if flavor == "wsl" then
			local inner = string.match(unc, "^//wsl[%.%$][^/]*/[^/]+(/.*)$")
			if inner then
				return inner
			end
		end
		return unc
	end
	return path
end

---------------------------------------------------------------------------------------------------------------------
-- Quoting
---------------------------------------------------------------------------------------------------------------------

local function quote_posix(s: string): string
	local escaped = string.gsub(s, "'", "'\\''")
	return "'" .. escaped .. "'"
end

-- fish keeps `\\` and `\'` special inside single quotes.
local function quote_fish(s: string): string
	local escaped = string.gsub(s, "\\", "\\\\")
	escaped = string.gsub(escaped, "'", "\\'")
	return "'" .. escaped .. "'"
end

-- PowerShell also treats the typographic single quotes as quote characters.
local function quote_powershell(s: string): string
	local escaped = string.gsub(s, "'", "''")
	for _, q in { "\u{2018}", "\u{2019}", "\u{201A}", "\u{201B}" } do
		escaped = string.gsub(escaped, q, q .. q)
	end
	return "'" .. escaped .. "'"
end

-- cmd.exe: a double-quoted word as the program's argv parser reads it (backslashes before a quote are doubled, a quote
-- is `\"`). `%NAME%` still expands inside quotes when NAME is set; cmd has no way to prevent that on a typed line.
local function quote_cmd(s: string): string
	if string.find(s, "[\r\n]") then
		error("cmd.exe cannot take a line break in an argument", 0)
	end
	local escaped = string.gsub(s, '(\\*)"', function(slashes)
		return slashes .. slashes .. '\\"'
	end)
	escaped = string.gsub(escaped, "(\\+)$", "%1%1")
	return '"' .. escaped .. '"'
end

-- nushell: a single-quoted string is raw but cannot hold a quote; otherwise a double-quoted one with escapes.
local function quote_nu(s: string): string
	if not string.find(s, "['\r\n\t]") then
		return "'" .. s .. "'"
	end
	local escaped = string.gsub(s, "\\", "\\\\")
	escaped = string.gsub(escaped, '"', '\\"')
	escaped = string.gsub(escaped, "\n", "\\n")
	escaped = string.gsub(escaped, "\r", "\\r")
	escaped = string.gsub(escaped, "\t", "\\t")
	return '"' .. escaped .. '"'
end

local QUOTERS: { [string]: (string) -> string } = {
	posix = quote_posix,
	fish = quote_fish,
	pwsh = quote_powershell,
	powershell = quote_powershell,
	cmd = quote_cmd,
	nu = quote_nu,
}

-- Characters that need no quoting in a word of a family.
local SAFE: { [string]: string } = {
	posix = "^[%w_%-%./+:@,=%%]+$",
	fish = "^[%w_%-%./+:@,=]+$",
	pwsh = "^[%w_%-%./+:@]+$",
	powershell = "^[%w_%-%./+:@]+$",
	cmd = "^[%w_%-%./+:@\\]+$",
	nu = "^[%w_%-%./+:@]+$",
}

-- `s` as one word of the family's language, always quoted.
function shell.quote(family: string, s: string): string
	local q = QUOTERS[family]
	if q == nil then
		error("unknown shell family " .. tostring(family), 0)
	end
	return q(s)
end

-- `s` as one word: raw when harmless, else quoted.
function shell.word(family: string, s: string): string
	if s ~= "" and string.match(s, SAFE[family] or SAFE.posix) then
		return s
	end
	return shell.quote(family, s)
end

---------------------------------------------------------------------------------------------------------------------
-- Lines
---------------------------------------------------------------------------------------------------------------------

local ENV_NAME = "^[A-Za-z_][A-Za-z0-9_]*$"

local function sorted_keys(env: { [string]: string }?): { string }
	local keys: { string } = {}
	for k in env or {} do
		if not string.match(k, ENV_NAME) then
			error("bad environment variable name " .. tostring(k), 0)
		end
		table.insert(keys, k)
	end
	table.sort(keys)
	return keys
end

-- `~/…` as the program: quoted, but still reaching the home directory.
local function program_word(family: string, program: string): string
	local home = string.sub(program, 1, 2) == "~/"
	local rest = string.sub(program, 2)
	if family == "posix" or family == "fish" then
		if home then
			return '"$HOME"' .. QUOTERS[family](rest)
		end
		return QUOTERS[family](program)
	elseif family == "pwsh" or family == "powershell" then
		if home then
			return "($HOME + " .. quote_powershell(rest) .. ")"
		end
		return quote_powershell(program)
	elseif family == "cmd" then
		if home then
			local inner = quote_cmd(string.gsub(rest, "/", "\\"))
			return '"%USERPROFILE%' .. string.sub(inner, 2)
		end
		return quote_cmd(program)
	else -- nu
		if home then
			return "($nu.home-path | path join " .. quote_nu(string.sub(program, 3)) .. ")"
		end
		return quote_nu(program)
	end
end

-- `text` (the user's own commands) as one operand of the family's `&&`, grouped when it holds operators that would bind
-- looser than the `&&`.
function shell.group(family: string, text: string): string
	local stripped = string.gsub(text, "&&", "")
	if not string.find(stripped, "[;&|\n]") then
		return text
	end
	local body = string.gsub(text, "[;%s]+$", "")
	if family == "posix" then
		return "{ " .. body .. "; }"
	elseif family == "fish" then
		return "begin; " .. body .. "; end"
	elseif family == "pwsh" or family == "powershell" then
		return "& { " .. body .. " }"
	elseif family == "cmd" then
		return "(" .. body .. ")"
	else
		return "do { " .. body .. " }"
	end
end

-- One line of the family's language that, typed into its prompt (or given as a Launch.command), runs:
--   [cd cwd] [clear] [before] [env] program args
-- stopping at the first step that fails.
--   program   the executable, quoted here (`~/…` reaches the home directory)
--   args      words, quoted where needed; { q = text } entries are always quoted
--   raw_args  appended as written (the user's own argument text)
--   cwd       directory to start in
--   env       variables for the program
--   before    the user's own commands, run first (and written in the shell's own language)
--   clear     clear the screen first
-- `target` is { family, flavor }; a Windows `program` and `cwd` are spelled for the flavor.
local function build(spec: any, target: { family: string, flavor: string }): string
	local family, flavor = target.family, target.flavor
	local steps: { string } = {}

	if spec.cwd and spec.cwd ~= "" then
		local dir = shell.path(flavor, spec.cwd)
		if family == "pwsh" or family == "powershell" then
			table.insert(steps, "Set-Location -LiteralPath " .. quote_powershell(dir))
		elseif family == "cmd" then
			table.insert(steps, "cd /d " .. quote_cmd(dir))
		else
			table.insert(steps, "cd " .. QUOTERS[family](dir))
		end
	end
	if spec.clear then
		table.insert(steps, ({ pwsh = "Clear-Host", powershell = "Clear-Host", cmd = "cls" })[family] or "clear")
	end
	if spec.before and spec.before ~= "" then
		table.insert(steps, shell.group(family, spec.before))
	end

	local program = shell.path(flavor, spec.program)
	local words: { string } = {}
	for _, a in spec.args or {} do
		-- A plain string is quoted only when it needs it; { q = text } is always quoted.
		table.insert(words, if type(a) == "table" then shell.quote(family, a.q) else shell.word(family, a))
	end
	if spec.raw_args and spec.raw_args ~= "" then
		table.insert(words, spec.raw_args)
	end
	local tail = if #words > 0 then " " .. table.concat(words, " ") else ""
	local keys = sorted_keys(spec.env)
	local call = program_word(family, program)

	if family == "posix" or family == "fish" then
		local prefix = ""
		for _, k in keys do
			prefix ..= k .. "=" .. QUOTERS[family](spec.env[k]) .. " "
		end
		table.insert(steps, prefix .. call .. tail)
	elseif family == "pwsh" or family == "powershell" then
		local invocation = "& " .. call .. tail
		if #keys > 0 then
			-- Set for the program only: the previous values come back afterwards.
			local saves, sets, restores = {}, {}, {}
			for i, k in keys do
				table.insert(saves, string.format("$__e%d = [Environment]::GetEnvironmentVariable('%s')", i, k))
				table.insert(sets, string.format("$env:%s = %s", k, quote_powershell(spec.env[k])))
				table.insert(restores, string.format("[Environment]::SetEnvironmentVariable('%s', $__e%d)", k, i))
			end
			invocation = string.format(
				"& { %s; %s; try { %s } finally { %s } }",
				table.concat(saves, "; "),
				table.concat(sets, "; "),
				invocation,
				table.concat(restores, "; ")
			)
		end
		table.insert(steps, invocation)
	elseif family == "cmd" then
		for _, k in keys do
			if string.find(spec.env[k], '"', 1, true) then
				error("cmd.exe cannot take a double quote in an environment value", 0)
			end
			table.insert(steps, 'set "' .. k .. "=" .. spec.env[k] .. '"')
		end
		table.insert(steps, call .. tail)
	else -- nu
		local invocation = "^" .. call .. tail
		if #keys > 0 then
			local pairs_: { string } = {}
			for _, k in keys do
				table.insert(pairs_, k .. ": " .. quote_nu(spec.env[k]))
			end
			invocation = "with-env { " .. table.concat(pairs_, ", ") .. " } { " .. invocation .. " }"
		end
		table.insert(steps, invocation)
	end

	if family == "powershell" then
		-- Windows PowerShell 5.1 has no `&&`: each step runs only if the one before succeeded.
		local line = steps[#steps]
		for i = #steps - 1, 1, -1 do
			line = steps[i] .. "; if ($?) { " .. line .. " }"
		end
		return line
	elseif family == "nu" then
		return table.concat(steps, "; ")
	end
	return table.concat(steps, " && ")
end

-- A Windows program started from WSL gets pipes, not a console, and the WSL pty in front of them would cook and echo its
-- input. `line` is wrapped so the pty is raw for as long as it runs and sane again afterwards; the status of a failing
-- program is shown (bash and the like; fish has no `$?`, so there it is just restored).
function shell.raw_tty(line: string, family: string): string
	if family == "fish" then
		return "stty raw -echo; " .. line .. "; stty sane"
	end
	return 'stty raw -echo; ' .. line .. '; s=$?; stty sane; [ "$s" = 0 ] || echo "exit status $s"'
end

-- Characters that mean the same, unquoted, in bash, PowerShell 5 and 7 and cmd.exe.
local EVERYWHERE = "^[%w_%-%./:]+$"

-- When the shell is unknown, a line that every one of them reads the same way: the program as a forward-slash path
-- (`C:/Users/x/tern-db.exe`, which Git Bash, PowerShell and cmd.exe all run) and words that need no quoting anywhere.
-- Only a bare program and words qualify: no cd, clear, before or environment, which need each shell's own syntax.
local function polyglot(spec: any): string?
	if spec.cwd or spec.clear or spec.before or spec.raw_args or next(spec.env or {}) ~= nil then
		return nil
	end
	local program = shell.path("msys", spec.program)
	if not string.match(program, EVERYWHERE) then
		return nil
	end
	local words = { program }
	for _, a in spec.args or {} do
		local text = if type(a) == "table" then a.q else a
		if not string.match(text, EVERYWHERE) then
			return nil
		end
		table.insert(words, text)
	end
	return table.concat(words, " ")
end

-- The line for `target`; the second result is true when the shell is unknown on Windows and the line is Windows
-- PowerShell's syntax as a guess (tell the user to set Settings › General › Shell).
function shell.line(spec: any, target: { family: string, flavor: string, guess: boolean? }): (string, boolean)
	if target.guess then
		local same = polyglot(spec)
		if same then
			return same, false
		end
		return build(spec, target), true
	end
	return build(spec, target), false
end

return shell
