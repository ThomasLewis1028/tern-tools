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

if failures > 0 then
	error(string.format("%d of %d shell tests failed", failures, count), 0)
end
print(string.format("shell tests: %d passed", count))
