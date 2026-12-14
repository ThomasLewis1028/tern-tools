--!nonstrict
-- Run from the repository root: luau tests/luau/shell_test.luau
-- Tests plugins/db/lib/shell.luau (plugins/run/lib/shell.luau is the same file; CI diffs them).

local shell = require("../../plugins/db/lib/shell")

local failures = 0
local count = 0

local function eq(name: string, got: any, want: any)
	count += 1
	if got ~= want then
		failures += 1
		print(string.format("FAIL %s\n   got:  %s\n   want: %s", name, tostring(got), tostring(want)))
	end
end

local function raises(name: string, fn: () -> any, needle: string)
	count += 1
	local ok, err = pcall(fn)
	if ok or not string.find(tostring(err), needle, 1, true) then
		failures += 1
		print(string.format("FAIL %s: expected an error with %q, got %s", name, needle, tostring(err)))
	end
end

-- ---------------------------------------------------------------- detecting the shell

eq("basename path", shell.basename("/usr/bin/zsh"), "zsh")
eq("basename exe", shell.basename("C:\\Program Files\\Git\\bin\\bash.exe"), "bash")
eq("basename exe + args", shell.basename("C:\\Program Files\\Git\\bin\\bash.exe -l -i"), "bash")
eq("basename quoted", shell.basename('"C:\\Program Files\\PowerShell\\7\\pwsh.exe" -NoLogo'), "pwsh")
eq("basename upper", shell.basename("CMD.EXE"), "cmd")
eq("basename empty", shell.basename(""), nil)
eq("basename nil", shell.basename(nil), nil)
for name, family in {
	bash = "posix", zsh = "posix", sh = "posix", dash = "posix", ksh = "posix", fish = "fish", pwsh = "pwsh",
	powershell = "powershell", cmd = "cmd", nu = "nu", nushell = "nu", wsl = "posix",
} do
	eq("family of " .. name, shell.family_of(name), family)
end
eq("family of a program that is not a shell", shell.family_of("godot"), nil)
eq("family of Windows PowerShell path", shell.family_of("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"), "powershell")

local function target(os, program, setting)
	local t = shell.target(os, program, setting)
	return t.family .. "/" .. t.flavor
end
eq("linux bash", target("linux", "bash", ""), "posix/native")
eq("linux zsh", target("linux", "zsh", nil), "posix/native")
eq("linux fish", target("linux", "fish", ""), "fish/native")
eq("linux nothing known", target("linux", nil, nil), "posix/native")
eq("macos pwsh", target("macos", "pwsh", nil), "pwsh/native")
eq("windows git bash", target("windows", "bash", "C:\\Program Files\\Git\\bin\\bash.exe"), "posix/msys")
eq("windows bash, empty setting", target("windows", "bash", ""), "posix/msys")
eq("windows wsl", target("windows", "wsl", ""), "posix/wsl")
eq("windows wsl by setting", target("windows", "bash", "wsl.exe -d Ubuntu"), "posix/wsl")
eq("windows system32 bash is wsl", target("windows", "bash", "C:\\Windows\\System32\\bash.exe"), "posix/wsl")
eq("windows pwsh", target("windows", "pwsh", ""), "pwsh/native")
eq("windows powershell", target("windows", "powershell", ""), "powershell/native")
eq("windows cmd", target("windows", "cmd", ""), "cmd/native")
eq("windows fish under msys", target("windows", "fish", ""), "fish/msys")
eq("the setting wins over a program that names the launcher", target("linux", "bash", "/usr/bin/fish"), "fish/native")
eq("the setting wins on Windows too", target("windows", "bash", "C:\\Program Files\\PowerShell\\7\\pwsh.exe"), "pwsh/native")
eq("windows unknown program falls back to the setting", target("windows", "godot", "C:\\Program Files\\Git\\bin\\bash.exe"), "posix/msys")
eq("windows nothing known: Windows PowerShell syntax", target("windows", nil, ""), "powershell/native")

-- ---------------------------------------------------------------- paths

eq("native keeps", shell.path("native", "C:\\Users\\x"), "C:\\Users\\x")
eq("msys drive", shell.path("msys", "C:\\Users\\tlewis2\\AppData\\Local\\Tern\\plugin-data\\db\\bin\\1271baf00115\\tern-db.exe"), "C:/Users/tlewis2/AppData/Local/Tern/plugin-data/db/bin/1271baf00115/tern-db.exe")
eq("msys forward slashes", shell.path("msys", "d:/work/x"), "d:/work/x")
eq("msys bare drive", shell.path("msys", "C:"), "C:/")
eq("msys unc", shell.path("msys", "\\\\server\\share\\dir"), "//server/share/dir")
eq("msys posix path untouched", shell.path("msys", "/c/Users/x"), "/c/Users/x")
eq("msys relative untouched", shell.path("msys", "tern-db.exe"), "tern-db.exe")
eq("wsl drive", shell.path("wsl", "C:\\Users\\x y"), "/mnt/c/Users/x y")
eq("wsl lowercases the drive", shell.path("wsl", "D:/Work"), "/mnt/d/Work")
eq("wsl localhost share", shell.path("wsl", "\\\\wsl.localhost\\Ubuntu\\home\\thomas"), "/home/thomas")
eq("wsl$ share", shell.path("wsl", "\\\\wsl$\\Ubuntu\\home\\thomas"), "/home/thomas")
eq("wsl posix path untouched", shell.path("wsl", "/home/x"), "/home/x")

-- ---------------------------------------------------------------- quoting

local SAMPLES = { "plain", "a b", "it's", "$HOME `x` \"y\"", "a&b|c;d", "100%", "50% off %PATH%", "back\\slash", "tail\\", "ünï ☃", "" }

local WANT_POSIX = { "'plain'", "'a b'", "'it'\\''s'", "'$HOME `x` \"y\"'", "'a&b|c;d'", "'100%'", "'50% off %PATH%'", "'back\\slash'", "'tail\\'", "'ünï ☃'", "''" }
local WANT_FISH = { "'plain'", "'a b'", "'it\\'s'", "'$HOME `x` \"y\"'", "'a&b|c;d'", "'100%'", "'50% off %PATH%'", "'back\\\\slash'", "'tail\\\\'", "'ünï ☃'", "''" }
local WANT_PS = { "'plain'", "'a b'", "'it''s'", "'$HOME `x` \"y\"'", "'a&b|c;d'", "'100%'", "'50% off %PATH%'", "'back\\slash'", "'tail\\'", "'ünï ☃'", "''" }
local WANT_CMD = { '"plain"', '"a b"', '"it\'s"', '"$HOME `x` \\"y\\""', '"a&b|c;d"', '"100%"', '"50% off %PATH%"', '"back\\slash"', '"tail\\\\"', '"ünï ☃"', '""' }
local WANT_NU = { "'plain'", "'a b'", '"it\'s"', "'$HOME `x` \"y\"'", "'a&b|c;d'", "'100%'", "'50% off %PATH%'", "'back\\slash'", "'tail\\'", "'ünï ☃'", "''" }

for family, wants in { posix = WANT_POSIX, fish = WANT_FISH, pwsh = WANT_PS, powershell = WANT_PS, cmd = WANT_CMD, nu = WANT_NU } do
	for i, sample in SAMPLES do
		eq(family .. " quote " .. sample, shell.quote(family, sample), wants[i])
	end
end
eq("powershell doubles typographic quotes", shell.quote("pwsh", "a\u{2019}b\u{2018}"), "'a\u{2019}\u{2019}b\u{2018}\u{2018}'")
eq("nu escapes a quote with backslashes", shell.quote("nu", "it's \\ \"x\"\n"), '"it\'s \\\\ \\"x\\"\\n"')
eq("cmd doubles backslashes before a quote", shell.quote("cmd", 'a\\"b'), '"a\\\\\\"b"')
raises("cmd rejects a line break", function() return shell.quote("cmd", "a\nb") end, "line break")

eq("word keeps a safe word", shell.word("posix", "--config"), "--config")
eq("word keeps a path", shell.word("posix", "C:/Users/x/connections.toml"), "C:/Users/x/connections.toml")
eq("word quotes a space", shell.word("posix", "my db"), "'my db'")
eq("word quotes empty", shell.word("posix", ""), "''")
eq("posix leaves % alone", shell.word("posix", "100%"), "100%")
eq("fish quotes %", shell.word("fish", "100%"), "'100%'")
eq("powershell quotes a comma (an array operator)", shell.word("pwsh", "a,b"), "'a,b'")
eq("cmd keeps a backslash path bare", shell.word("cmd", "C:\\x\\y.exe"), "C:\\x\\y.exe")

-- ---------------------------------------------------------------- lines

local POSIX = { family = "posix", flavor = "native" }
local FISH = { family = "fish", flavor = "native" }
local PWSH = { family = "pwsh", flavor = "native" }
local PS5 = { family = "powershell", flavor = "native" }
local CMD = { family = "cmd", flavor = "native" }
local NU = { family = "nu", flavor = "native" }
local MSYS = { family = "posix", flavor = "msys" }
local WSL = { family = "posix", flavor = "wsl" }

local EXE = "C:\\Users\\tlewis2\\AppData\\Local\\Tern\\plugin-data\\db\\bin\\1271baf00115\\tern-db.exe"

-- The bug report: Git Bash got `& 'C:\...\tern-db.exe' add`.
eq("db add, Git Bash", shell.line({ program = EXE, args = { "add" } }, MSYS), "'C:/Users/tlewis2/AppData/Local/Tern/plugin-data/db/bin/1271baf00115/tern-db.exe' add")
eq("db add, WSL", shell.line({ program = EXE, args = { "add" } }, WSL), "'/mnt/c/Users/tlewis2/AppData/Local/Tern/plugin-data/db/bin/1271baf00115/tern-db.exe' add")
eq("db add, pwsh", shell.line({ program = EXE, args = { "add" } }, PWSH), "& '" .. EXE .. "' add")
eq("db add, Windows PowerShell", shell.line({ program = EXE, args = { "add" } }, PS5), "& '" .. EXE .. "' add")
eq("db add, cmd", shell.line({ program = EXE, args = { "add" } }, CMD), '"' .. EXE .. '" add')
eq("db add, posix on Linux", shell.line({ program = "/home/t/.cargo/bin/tern-db", args = { "add" } }, POSIX), "'/home/t/.cargo/bin/tern-db' add")
eq("db add, bare name from PATH", shell.line({ program = "tern-db", args = { "add" } }, POSIX), "'tern-db' add")
eq("db add, fish", shell.line({ program = "tern-db", args = { "add" } }, FISH), "'tern-db' add")
eq("db add, nu", shell.line({ program = "tern-db", args = { "add" } }, NU), "^'tern-db' add")
eq(
	"db open with a config and a name",
	shell.line({ program = "tern-db", args = { "--config", { q = "/home/t/it's.toml" }, "open", { q = "klods" } } }, POSIX),
	"'tern-db' --config '/home/t/it'\\''s.toml' open 'klods'"
)
eq(
	"db open, Git Bash config path",
	shell.line({ program = EXE, args = { "--config", shell.path("msys", "C:\\Users\\t\\a b\\c.toml"), "open", "Sales & Ops" } }, MSYS),
	"'C:/Users/tlewis2/AppData/Local/Tern/plugin-data/db/bin/1271baf00115/tern-db.exe' --config 'C:/Users/t/a b/c.toml' open 'Sales & Ops'"
)

-- The run plugin's line, byte for byte what it typed on Linux before.
local RUN = {
	cwd = "/home/t/My Game",
	clear = true,
	before = "dotnet build App.sln",
	env = { B = "2", A = "it's" },
	program = "/opt/godot/Godot_v4.7.2.x86_64",
	raw_args = "--path . --verbose",
}
eq(
	"run line, posix",
	shell.line(RUN, POSIX),
	"cd '/home/t/My Game' && clear && dotnet build App.sln && A='it'\\''s' B='2' '/opt/godot/Godot_v4.7.2.x86_64' --path . --verbose"
)
eq("run line, grouped before", shell.line({ program = "x", before = "a; b", clear = true }, POSIX), "clear && { a; b; } && 'x'")
eq("run line, before with && stays bare", shell.line({ program = "x", before = "a && b" }, POSIX), "a && b && 'x'")
eq("run line, ~/ program", shell.line({ program = "~/bin/my tool" }, POSIX), "\"$HOME\"'/bin/my tool'")
eq(
	"run line, fish",
	shell.line(RUN, FISH),
	"cd '/home/t/My Game' && clear && dotnet build App.sln && A='it\\'s' B='2' '/opt/godot/Godot_v4.7.2.x86_64' --path . --verbose"
)
eq("run line, fish grouped before", shell.line({ program = "x", before = "a; b" }, FISH), "begin; a; b; end && 'x'")
eq(
	"run line, Git Bash with a Windows cwd and program",
	shell.line({ cwd = "D:\\Games\\My Game", clear = true, program = "D:\\Godot\\Godot.exe", raw_args = "--path ." }, MSYS),
	"cd 'D:/Games/My Game' && clear && 'D:/Godot/Godot.exe' --path ."
)
eq(
	"run line, WSL with a Windows cwd",
	shell.line({ cwd = "D:\\Games\\My Game", clear = true, program = "dotnet", before = "dotnet build" }, WSL),
	"cd '/mnt/d/Games/My Game' && clear && dotnet build && 'dotnet'"
)
eq(
	"run line, pwsh",
	shell.line({ cwd = "C:\\My Game", clear = true, before = "dotnet build", program = "C:\\Godot\\Godot.exe", raw_args = "--path ." }, PWSH),
	"Set-Location -LiteralPath 'C:\\My Game' && Clear-Host && dotnet build && & 'C:\\Godot\\Godot.exe' --path ."
)
eq(
	"run line, Windows PowerShell chains with $?",
	shell.line({ cwd = "C:\\My Game", clear = true, before = "dotnet build", program = "C:\\Godot\\Godot.exe", raw_args = "--path ." }, PS5),
	"Set-Location -LiteralPath 'C:\\My Game'; if ($?) { Clear-Host; if ($?) { dotnet build; if ($?) { & 'C:\\Godot\\Godot.exe' --path . } } }"
)
eq("run line, powershell single step has no chain", shell.line({ program = "x" }, PS5), "& 'x'")
eq("run line, powershell grouped before", shell.line({ program = "x", before = "a; b" }, PWSH), "& { a; b } && & 'x'")
eq("run line, powershell ~/ program", shell.line({ program = "~/bin/x" }, PWSH), "& ($HOME + '/bin/x')")
eq(
	"run line, pwsh env is scoped to the program",
	shell.line({ program = "x", env = { B = "it's", A = "1" } }, PWSH),
	"& { $__e1 = [Environment]::GetEnvironmentVariable('A'); $__e2 = [Environment]::GetEnvironmentVariable('B'); $env:A = '1'; $env:B = 'it''s'; try { & 'x' } finally { [Environment]::SetEnvironmentVariable('A', $__e1); [Environment]::SetEnvironmentVariable('B', $__e2) } }"
)
eq(
	"run line, cmd",
	shell.line({ cwd = "C:\\My Game", clear = true, before = "dotnet build", env = { A = "1 & 2" }, program = "C:\\Godot\\Godot.exe", raw_args = "--path ." }, CMD),
	'cd /d "C:\\My Game" && cls && dotnet build && set "A=1 & 2" && "C:\\Godot\\Godot.exe" --path .'
)
eq("run line, cmd grouped before", shell.line({ program = "x", before = "a & b" }, CMD), '(a & b) && "x"')
eq("run line, cmd ~/ program", shell.line({ program = "~/bin/x" }, CMD), '"%USERPROFILE%\\bin\\x"')
raises("cmd rejects a quote in an env value", function() return shell.line({ program = "x", env = { A = 'a"b' } }, CMD) end, "double quote")
eq(
	"run line, nu",
	shell.line({ cwd = "/home/t", clear = true, before = "echo hi", env = { A = "1" }, program = "/opt/g", raw_args = "--x" }, NU),
	"cd '/home/t'; clear; echo hi; with-env { A: '1' } { ^'/opt/g' --x }"
)
raises("a bad environment variable name", function() return shell.line({ program = "x", env = { ["A B"] = "1" } }, POSIX) end, "bad environment variable name")

-- ---------------------------------------------------------------- every name a Git Bash pane may report

for _, name in {
	"bash", "bash.exe", "sh.exe", "git-bash.exe", "mintty", "mintty.exe", "-bash", "BASH.EXE",
	"C:\\Program Files\\Git\\usr\\bin\\bash.exe",
	"C:\\Program Files\\Git\\bin\\bash.exe",
	"C:\\Program Files\\Git\\git-bash.exe",
	"C:\\Program Files\\Git\\usr\\bin\\mintty.exe",
	"C:\\Users\\Thomas Lewis\\scoop\\apps\\git\\current\\bin\\bash.exe",
	"/usr/bin/bash", "/bin/sh",
} do
	local t = shell.target("windows", name, "")
	eq("Git Bash name " .. name, t.family .. "/" .. t.flavor .. "/" .. tostring(t.known), "posix/msys/true")
end

-- ---------------------------------------------------------------- unknown shell, and when it is read

-- A pane that has only just been created: no program, or the launcher. Reading it then guesses on Windows...
for _, early in { "", "launcher" } do
	local t = shell.target("windows", early, "")
	eq("early pane is unknown on Windows: " .. early, t.known, false)
	eq("early pane is a guess on Windows: " .. early, t.guess, true)
end
eq("a nil program on Windows is unknown", shell.target("windows", nil, nil).known, false)
-- ...and reading it again once the shell is up finds bash.
local ready = shell.target("windows", "bash", "")
eq("ready pane is Git Bash", ready.family .. "/" .. ready.flavor .. "/" .. tostring(ready.known) .. "/" .. tostring(ready.guess), "posix/msys/true/false")
eq("unknown off Windows is posix, not a guess", shell.target("linux", "", "").guess, false)
eq("unknown off Windows is posix", shell.target("linux", "", "").family, "posix")
eq("known shells are not guesses", shell.target("windows", "pwsh", "").guess, false)
eq(
	"describe",
	shell.describe("windows", "", "", "", shell.target("windows", "", "")),
	'os=windows program="" setting="" cwd="" -> powershell/native (shell unknown, guessed)'
)
eq(
	"describe a known shell",
	shell.describe("windows", "bash.exe", "", "C:\\Users\\t", shell.target("windows", "bash.exe", "", "C:\\Users\\t")),
	'os=windows program="bash.exe" setting="" cwd="C:\\\\Users\\\\t" -> posix/msys'
)

-- ---------------------------------------------------------------- the line every shell reads

local GUESS = shell.target("windows", "", "")
local function guessed(spec)
	local line, fell_back = shell.line(spec, GUESS)
	return line .. "|" .. tostring(fell_back)
end
eq("polyglot: the bug report's program", guessed({ program = EXE, args = { "add" } }), "C:/Users/tlewis2/AppData/Local/Tern/plugin-data/db/bin/1271baf00115/tern-db.exe add|false")
eq("polyglot: forward slashes already", guessed({ program = "C:/tools/tern-db.exe", args = { "connections" } }), "C:/tools/tern-db.exe connections|false")
eq("polyglot: a program on PATH", guessed({ program = "tern-db.exe", args = { "open" } }), "tern-db.exe open|false")
eq(
	"polyglot: a config path and a plain name",
	guessed({ program = "C:\\tools\\tern-db.exe", args = { "--config", { q = "C:/Users/t/.config/tern-db/connections.toml" }, "open", { q = "klods" } } }),
	"C:/tools/tern-db.exe --config C:/Users/t/.config/tern-db/connections.toml open klods|false"
)
eq(
	"a user name with a space takes the PowerShell fallback",
	guessed({ program = "C:\\Users\\Thomas Lewis\\AppData\\Local\\Tern\\tern-db.exe", args = { "add" } }),
	"& 'C:\\Users\\Thomas Lewis\\AppData\\Local\\Tern\\tern-db.exe' add|true"
)
eq("a connection name with spaces takes the fallback", guessed({ program = "C:/t/tern-db.exe", args = { "open", { q = "klods (ds1)" } } }), "& 'C:/t/tern-db.exe' open 'klods (ds1)'|true")
eq("a backslash config path takes the fallback", guessed({ program = "C:/t/tern-db.exe", args = { "--config", { q = "C:\\Users\\t\\c.toml" } } }), "& 'C:/t/tern-db.exe' --config 'C:\\Users\\t\\c.toml'|true")
eq("a ~/ program takes the fallback", guessed({ program = "~/bin/x" }), "& ($HOME + '/bin/x')|true")
eq(
	"a run line always takes the fallback (it needs cd and &&)",
	guessed({ cwd = "C:\\My Game", clear = true, program = "C:\\Godot\\Godot.exe", raw_args = "--path ." }),
	"Set-Location -LiteralPath 'C:\\My Game'; if ($?) { Clear-Host; if ($?) { & 'C:\\Godot\\Godot.exe' --path . } }|true"
)
eq("env forces the fallback", guessed({ program = "C:/t/x.exe", env = { A = "1" } }):sub(-5), "|true")
eq("a known shell is never a fallback", select(2, shell.line({ program = EXE, args = { "add" } }, shell.target("windows", "bash", ""))), false)
eq("known Git Bash line", (shell.line({ program = EXE, args = { "add" } }, shell.target("windows", "bash", ""))), "'C:/Users/tlewis2/AppData/Local/Tern/plugin-data/db/bin/1271baf00115/tern-db.exe' add")

-- ---------------------------------------------------------------- WSL or Git Bash: both report "bash"

for cwd, want in {
	["\\\\wsl.localhost\\Ubuntu\\home\\thomas"] = "wsl", ["\\\\wsl$\\Ubuntu\\home\\thomas"] = "wsl", ["\\\\WSL.LOCALHOST\\Debian"] = "wsl",
	["//wsl.localhost/Ubuntu/home/t"] = "wsl", ["/mnt/c/Users/t"] = "wsl", ["/mnt/d"] = "wsl", ["/home/thomas"] = "wsl", ["/"] = "wsl", ["/usr/bin"] = "wsl",
	["C:\\Users\\t"] = "windows", ["c:/Users/t"] = "windows", ["D:"] = "windows", ["/c/Users/t"] = "windows", ["/d"] = "windows", ["/cygdrive/c/Users/t"] = "windows",
} do
	eq("cwd kind " .. cwd, shell.cwd_kind(cwd), want)
end
eq("cwd kind of a share", shell.cwd_kind("\\\\server\\share\\x"), nil)
eq("cwd kind of nothing", shell.cwd_kind(""), nil)
eq("cwd kind of nil", shell.cwd_kind(nil), nil)
eq("cwd kind of a relative path", shell.cwd_kind("projects/x"), nil)

local function tc(program, setting, cwd)
	local t = shell.target("windows", program, setting, cwd)
	return t.family .. "/" .. t.flavor .. "/" .. (if t.known then "known" elseif t.inferred then "inferred" elseif t.guess then "guess" else "default")
end
-- Thomas's work Tern: wsl.exe, whose pane reports bash and a WSL path.
eq("WSL: bash with a \\wsl.localhost cwd", tc("bash", "", "\\\\wsl.localhost\\Ubuntu\\home\\thomas"), "posix/wsl/known")
eq("WSL: bash with a POSIX cwd", tc("bash", "", "/home/thomas/work"), "posix/wsl/known")
eq("WSL: bash with a /mnt cwd", tc("bash", "", "/mnt/c/Users/t"), "posix/wsl/known")
eq("WSL: the setting says wsl.exe, the cwd is a Windows path", tc("bash", "wsl.exe", "C:\\Users\\t"), "posix/wsl/known")
eq("WSL: the setting is a path to wsl.exe", tc("bash", "C:\\Windows\\System32\\wsl.exe -d Ubuntu", ""), "posix/wsl/known")
eq("WSL: the program says wsl", tc("wsl.exe", "", "C:\\Users\\t"), "posix/wsl/known")
eq("WSL: System32 bash.exe", tc("C:\\Windows\\System32\\bash.exe", "", ""), "posix/wsl/known")
eq("Git Bash: bash with a drive cwd", tc("bash", "", "C:\\Users\\t"), "posix/msys/known")
eq("Git Bash: bash with an MSYS drive cwd", tc("bash.exe", "", "/c/Users/t"), "posix/msys/known")
eq("Git Bash: bash and no cwd yet", tc("bash", "", nil), "posix/msys/known")
eq("Git Bash by setting, drive cwd", tc("bash", "C:\\Program Files\\Git\\bin\\bash.exe", "D:\\src"), "posix/msys/known")
eq("unknown program, WSL cwd: bash in WSL is inferred", tc("", "", "\\\\wsl.localhost\\Ubuntu\\home\\t"), "posix/wsl/inferred")
eq("unknown program, /home cwd: inferred WSL", tc(nil, nil, "/home/t"), "posix/wsl/inferred")
eq("unknown program, drive cwd: a guess", tc("", "", "C:\\Users\\t"), "powershell/native/guess")
eq("unknown program, no cwd: a guess", tc("", "", nil), "powershell/native/guess")
eq("inferred WSL is never the polyglot", (shell.line({ program = EXE, args = { "add" } }, shell.target("windows", "", "", "/home/t"))), "'/mnt/c/Users/tlewis2/AppData/Local/Tern/plugin-data/db/bin/1271baf00115/tern-db.exe' add")
eq("a WSL pane gets /mnt/c paths for tern-db.exe", (shell.line({ program = EXE, args = { "add" } }, shell.target("windows", "bash", "", "\\\\wsl.localhost\\Ubuntu\\home\\t"))), "'/mnt/c/Users/tlewis2/AppData/Local/Tern/plugin-data/db/bin/1271baf00115/tern-db.exe' add")
eq("a drive-cwd unknown shell still gets the polyglot", (shell.line({ program = EXE, args = { "add" } }, shell.target("windows", "", "", "C:\\Users\\t"))), "C:/Users/tlewis2/AppData/Local/Tern/plugin-data/db/bin/1271baf00115/tern-db.exe add")
eq("off Windows the cwd changes nothing", tostring(shell.target("linux", "bash", "", "/home/t").flavor), "native")

-- PowerShell panes, which is what coworkers use: recognised from the program once the shell is up.
for _, name in {
	"pwsh", "pwsh.exe", "C:\\Program Files\\PowerShell\\7\\pwsh.exe", "C:\\Users\\Thomas Lewis\\AppData\\Local\\Microsoft\\WindowsApps\\pwsh.exe",
} do
	eq("PowerShell 7 program " .. name, tc(name, "", "C:\\Users\\t"), "pwsh/native/known")
end
for _, name in {
	"powershell", "powershell.exe", "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe", "POWERSHELL.EXE",
} do
	eq("Windows PowerShell program " .. name, tc(name, "", "C:\\Users\\t"), "powershell/native/known")
end
eq("cmd program", tc("cmd.exe", "", "C:\\Users\\t"), "cmd/native/known")
eq("PowerShell in a WSL directory stays PowerShell", tc("pwsh.exe", "", "\\\\wsl.localhost\\Ubuntu\\home\\t"), "pwsh/native/known")
eq("the db line in PowerShell 7 and 5.1 is the same", (shell.line({ program = EXE, args = { "add" } }, shell.target("windows", "pwsh.exe", "", "C:\\x"))), (shell.line({ program = EXE, args = { "add" } }, shell.target("windows", "powershell.exe", "", "C:\\x"))))

-- ---------------------------------------------------------------- tern-db inside WSL

local WSL_TARGET = shell.target("windows", "bash", "wsl.exe", "/home/thomas")
local WSL_BIN = "~/.local/share/tern-db/bin/tern-db"
local SHARED = shell.path("wsl", "C:\\Users\\Thomas Lewis\\AppData\\Roaming\\tern-db\\connections.toml")
eq("the shared connections file as WSL spells it", SHARED, "/mnt/c/Users/Thomas Lewis/AppData/Roaming/tern-db/connections.toml")
eq(
	"the copy in WSL's home is typed with $HOME, no Windows path",
	shell.line({ program = WSL_BIN, args = { "--config", { q = SHARED }, "open", { q = "Sales & Ops" } } }, WSL_TARGET),
	"\"$HOME\"'/.local/share/tern-db/bin/tern-db' --config '/mnt/c/Users/Thomas Lewis/AppData/Roaming/tern-db/connections.toml' open 'Sales & Ops'"
)
eq("tern-db on WSL's PATH is typed bare", shell.line({ program = "tern-db", args = { "add" } }, WSL_TARGET), "'tern-db' add")
eq(
	"the same in fish",
	shell.line({ program = WSL_BIN, args = { "add" } }, shell.target("windows", "fish", "wsl.exe", "/home/thomas")),
	"\"$HOME\"'/.local/share/tern-db/bin/tern-db' add"
)

-- The Windows tern-db.exe that WSL asks to keep passwords (DEC-049): its path as WSL spells it, handed over as an
-- environment variable in front of the program.
local HELPER_WIN = "C:\\Users\\Thomas Lewis\\AppData\\Local\\Tern\\plugin-data\\db\\bin\\1271baf00115\\tern-db.exe"
local HELPER = "/mnt/c/Users/Thomas Lewis/AppData/Local/Tern/plugin-data/db/bin/1271baf00115/tern-db.exe"
eq("the helper's path as WSL spells it", shell.path("wsl", HELPER_WIN), HELPER)
eq(
	"the helper path goes in front of tern-db in WSL",
	shell.line({ program = WSL_BIN, args = { "--config", { q = SHARED }, "open", { q = "Sales" } }, env = { TERN_DB_WINDOWS_HELPER = HELPER } }, WSL_TARGET),
	"TERN_DB_WINDOWS_HELPER='" .. HELPER .. "' \"$HOME\"'/.local/share/tern-db/bin/tern-db' --config '/mnt/c/Users/Thomas Lewis/AppData/Roaming/tern-db/connections.toml' open 'Sales'"
)
eq(
	"and in a popup's line, which then ends the shell",
	shell.line({ program = "tern-db", args = { "add", "--popup" }, env = { TERN_DB_WINDOWS_HELPER = HELPER }, then_exit = true }, WSL_TARGET),
	"TERN_DB_WINDOWS_HELPER='" .. HELPER .. "' 'tern-db' add --popup; exit"
)
eq(
	"a quote in the path is quoted, not spliced",
	shell.line({ program = "tern-db", env = { TERN_DB_WINDOWS_HELPER = "/mnt/c/it's/tern-db.exe" } }, WSL_TARGET),
	"TERN_DB_WINDOWS_HELPER='/mnt/c/it'\\''s/tern-db.exe' 'tern-db'"
)

-- A popup pane ends with the program: the shell's own "exit afterwards".
local function popup(target)
	return shell.line({ program = EXE, args = { "add", "--popup" }, then_exit = true }, target)
end
local function posix_popup(target)
	return shell.line({ program = "/usr/bin/tern-db", args = { "add", "--popup" }, then_exit = true }, target)
end
eq("exit after, bash", posix_popup(POSIX), "'/usr/bin/tern-db' add --popup; exit")
eq("exit after, fish", posix_popup(FISH), "'/usr/bin/tern-db' add --popup; exit")
eq("exit after, WSL", popup(WSL), "'/mnt/c/Users/tlewis2/AppData/Local/Tern/plugin-data/db/bin/1271baf00115/tern-db.exe' add --popup; exit")
eq("exit after, pwsh", popup(PWSH), "& '" .. EXE .. "' add --popup; exit")
eq("exit after, Windows PowerShell", popup(PS5), "& '" .. EXE .. "' add --popup; exit")
eq("exit after, cmd", popup(CMD), '"' .. EXE .. '" add --popup & exit')
eq("exit after, nu", posix_popup(NU), "^'/usr/bin/tern-db' add --popup; exit")
eq(
	"exit after, Windows PowerShell with a cd keeps the step guard",
	shell.line({ program = EXE, cwd = "C:\\x", then_exit = true }, PS5),
	"Set-Location -LiteralPath 'C:\\x'; if ($?) { & '" .. EXE .. "' }; exit"
)
eq("no exit unless asked", shell.line({ program = EXE, args = { "add" } }, PWSH), "& '" .. EXE .. "' add")
if failures > 0 then
	error(string.format("%d of %d shell tests failed", failures, count), 0)
end
print(string.format("shell tests: %d passed", count))
