--!nonstrict
-- Which project a directory belongs to, and the run configurations a project
-- suggests without a `.tern/run.json`. Only `tern.fs` and `tern.getenv`: no
-- processes. `root` is cheap (a few listings); `suggestions` reads project
-- files, so call it when a picker or the editor opens, never from a formatter.

local util = require("./util")

local detect = {}

export type Suggestion = {
	name: string,
	program: string,
	args: string,
	cwd: string,
	env: { [string]: string },
	before: string,
	-- Always true: marks the row as not saved.
	detected: boolean,
	-- The program is a placeholder because no binary was found.
	missing: boolean?,
	-- Which detector made it.
	source: string,
}

local FILE = ".tern/run.json"
local MAX_FILE = 256 * 1024

-- Single file names that mark a project directory.
local MARKER_FILES: { [string]: boolean } = {
	["project.godot"] = true,
	["Cargo.toml"] = true,
	["build.gradle"] = true,
	["build.gradle.kts"] = true,
	["settings.gradle"] = true,
	["settings.gradle.kts"] = true,
	["pom.xml"] = true,
}
local MARKER_SUFFIXES = { ".csproj", ".sln", ".slnx" }

-- Directories the .NET scan never enters.
local SKIP_DIRS: { [string]: boolean } = {
	bin = true,
	obj = true,
	[".git"] = true,
	[".godot"] = true,
	node_modules = true,
	target = true,
	build = true,
	[".idea"] = true,
	[".vs"] = true,
}

-- Extensions that are files for sure; listing them as directories is skipped.
local FILE_EXT: { [string]: boolean } = {}
for ext in
	string.gmatch(
		"cs csproj props targets md txt json yml yaml xml png jpg jpeg gif webp svg ico tscn tres gd gdshader uid import cfg sln slnx user dll exe pdb so a lock toml sh py wav ogg mp3 glb gltf obj blend ttf otf godot tmp log bak razor cshtml css js ts html csv pdf zip fbx mtl",
		"%S+"
	)
do
	FILE_EXT[ext] = true
end

local MAX_SCAN_DIRS = 400
local MAX_SCAN_DEPTH = 3
local MAX_PROJECTS = 40

local function exists(path: string): boolean
	return tern.fs.exists(path)
end

-- Whether `names` (a directory's entries) mark a project.
local function marks_project(names: { string }): boolean
	for _, name in names do
		if MARKER_FILES[name] then
			return true
		end
		for _, suffix in MARKER_SUFFIXES do
			if #name > #suffix and util.ends_with(name, suffix) then
				return true
			end
		end
	end
	return false
end

-- Parent directory, or nil at "/".
local function up(dir: string): string?
	if dir == "/" or dir == "" then
		return nil
	end
	return util.parent(dir)
end

-- The project root `dir` belongs to, or nil.
--  1. The nearest ancestor (dir included) holding `.tern/run.json`.
--  2. Else, when a marker file (csproj, sln, project.godot, Cargo.toml,
--     Gradle, pom.xml) sits anywhere between `dir` and the git root: the git
--     root. A git root at or above $HOME is ignored (a dotfiles repo).
--  3. Else, with no git root, the topmost marker directory below $HOME.
function detect.root(dir: string): string?
	if dir == nil or dir == "" or string.sub(dir, 1, 1) ~= "/" then
		return nil
	end
	local start = util.normalize(dir)
	local at: string? = start
	while at do
		if exists(util.join(at, FILE)) then
			return at
		end
		at = up(at)
	end

	local home = util.home()
	local topmost: string? = nil
	at = start
	while at do
		if at == "/" or (home and util.inside(home, at)) then
			break -- $HOME, everything above it and "/" are never a project
		end
		if marks_project(util.entries(at)) then
			topmost = at
		end
		if exists(util.join(at, ".git")) then
			return if topmost then at else nil
		end
		at = up(at)
	end
	return topmost
end

local function pick_unique(used: { [string]: boolean }, name: string): string
	if not used[name] then
		used[name] = true
		return name
	end
	local n = 2
	while used[name .. " " .. n] do
		n += 1
	end
	used[name .. " " .. n] = true
	return name .. " " .. n
end

local function new(name: string, program: string, args: string, source: string): Suggestion
	return {
		name = name,
		program = program,
		args = args,
		cwd = "",
		env = {},
		before = "",
		detected = true,
		source = source,
	}
end

local function with_suffix(names: { string }, suffixes: { string }): { string }
	local out: { string } = {}
	for _, name in names do
		for _, suffix in suffixes do
			if #name > #suffix and util.ends_with(name, suffix) then
				table.insert(out, name)
				break
			end
		end
	end
	return out
end

-- ---------------------------------------------------------------- Godot

local function path_binary(): string?
	local path = tern.getenv("PATH")
	if path == nil or path == "" then
		return nil
	end
	for _, name in { "godot4", "godot", "godot-mono" } do
		for dir in string.gmatch(path, "[^:]+") do
			if exists(util.join(dir, name)) then
				return name
			end
		end
	end
	return nil
end

-- "Godot_v4.7.2-stable_mono_linux.x86_64" → 4, 7, 2, mono = true.
local function godot_release(name: string): (number?, number?, number?, boolean?)
	local major, minor, patch = string.match(name, "^Godot_v(%d+)%.(%d+)%.?(%d*)")
	if major == nil or not util.ends_with(name, "_linux.x86_64") then
		return nil
	end
	return tonumber(major), tonumber(minor), tonumber(patch) or 0, string.find(name, "_mono_", 1, true) ~= nil
end

-- The newest Godot download beside the project (`<root>/../godot/`), as a path
-- relative to the root. Mono builds win for a C# project, plain builds
-- otherwise; the other kind is the fallback.
local function sibling_binary(root: string, csharp: boolean): string?
	local dir = util.join(util.parent(root), "godot")
	local best: { [string]: any } = {}
	for _, name in util.entries(dir) do
		local major, minor, patch, mono = godot_release(name)
		if major then
			local kind = if mono == csharp then "preferred" else "other"
			-- A stable build outranks a release candidate of the same version.
			local score = (major * 1000000 + minor * 1000 + patch) * 2 + (if string.find(name, "-stable", 1, true) then 1 else 0)
			local current = best[kind]
			if current == nil or score > current.score then
				best[kind] = { score = score, name = name }
			end
		end
	end
	local chosen = best.preferred or best.other
	if chosen then
		return "../godot/" .. chosen.name
	end
	return nil
end

-- Where a Godot lives that the app's PATH cannot see. Tern launched from the
-- Dock or Finder inherits launchd's PATH (/usr/bin:/bin:/usr/sbin:/sbin), so a
-- wrapper in ~/.local/bin or Homebrew, or an installed Godot.app, is never on it.
-- The result is absolute: the pane's PATH may lack the directory too, and the
-- run line single-quotes `program`, so neither `~` nor a bare name would work.
-- Only reached when the PATH and the sibling downloads found nothing.
local function known_binary(csharp: boolean): string?
	local home = util.home()
	local dirs: { string } = {}
	if home and home ~= "" then
		table.insert(dirs, util.join(home, ".local/bin"))
		table.insert(dirs, util.join(home, "bin"))
	end
	for _, dir in { "/opt/homebrew/bin", "/usr/local/bin", "/snap/bin" } do
		table.insert(dirs, dir)
	end
	for _, name in { "godot4", "godot", "godot-mono" } do
		for _, dir in dirs do
			local candidate = util.join(dir, name)
			if exists(candidate) then
				return candidate
			end
		end
	end

	-- The binary inside a bundle by its real path; only a symlink to it loses
	-- Godot its assemblies. A C# project wants the Mono build.
	local apps = { "/Applications" }
	if home and home ~= "" then
		table.insert(apps, util.join(home, "Applications"))
	end
	local bundles = if csharp then { "Godot_mono.app", "Godot.app" } else { "Godot.app", "Godot_mono.app" }
	for _, bundle in bundles do
		for _, dir in apps do
			local candidate = util.join(dir, bundle .. "/Contents/MacOS/Godot")
			if exists(candidate) then
				return candidate
			end
		end
	end
	return nil
end

-- `dotnet build <target>` for the project's solution (or its only csproj).
local function dotnet_build(names: { string }): string
	local slns = with_suffix(names, { ".sln", ".slnx" })
	if #slns == 1 then
		return "dotnet build " .. util.word(slns[1])
	end
	if #slns == 0 then
		local projects = with_suffix(names, { ".csproj" })
		if #projects == 1 then
			return "dotnet build " .. util.word(projects[1])
		end
	end
	return ""
end

local function godot(root: string, names: { string }, out: { Suggestion }, used: { [string]: boolean })
	if not exists(util.join(root, "project.godot")) then
		return
	end
	local csharp = #with_suffix(names, { ".csproj", ".sln", ".slnx" }) > 0
	local program = path_binary() or sibling_binary(root, csharp) or known_binary(csharp)
	local missing = program == nil
	local player = new(pick_unique(used, "Player"), program or "godot", "--path .", "godot")
	player.missing = missing
	if csharp then
		player.before = dotnet_build(names)
	end
	local editor = new(pick_unique(used, "Editor"), program or "godot", "--path . --editor", "godot")
	editor.missing = missing
	-- The editor loads the C# assembly, so it needs the same build.
	editor.before = player.before
	table.insert(out, player)
	table.insert(out, editor)
end

-- --------------------------------------------------------------- .NET

-- Whether a project file is a runnable, non-Godot, non-test project.
local function runnable_dotnet(text: string): boolean
	if string.find(text, "Godot.NET.Sdk", 1, true) then
		return false
	end
	if string.find(text, "Microsoft.NET.Test.Sdk", 1, true) then
		return false
	end
	if string.find(text, "<OutputType>%s*[%w]*Exe%s*</OutputType>") then
		return true
	end
	-- The web and worker SDKs build executables without saying so.
	return string.find(text, 'Sdk="Microsoft.NET.Sdk.Web', 1, true) ~= nil
		or string.find(text, 'Sdk="Microsoft.NET.Sdk.Worker', 1, true) ~= nil
		or string.find(text, 'Sdk="Microsoft.NET.Sdk.BlazorWebAssembly', 1, true) ~= nil
end

-- Project files under `root` (depth 0 to 3), as relative paths, breadth first.
local function find_projects(root: string): { string }
	local found: { string } = {}
	local queue: { { dir: string, rel: string, depth: number } } = { { dir = root, rel = "", depth = 0 } }
	local scanned = 0
	local i = 1
	while i <= #queue and scanned < MAX_SCAN_DIRS and #found < MAX_PROJECTS do
		local item = queue[i]
		i += 1
		scanned += 1
		for _, name in util.entries(item.dir) do
			local rel = if item.rel == "" then name else item.rel .. "/" .. name
			if util.ends_with(name, ".csproj") then
				table.insert(found, rel)
			elseif item.depth < MAX_SCAN_DEPTH and string.sub(name, 1, 1) ~= "." and not SKIP_DIRS[name] then
				local ext = string.match(name, "%.([%w_]+)$")
				if (ext == nil or not FILE_EXT[string.lower(ext)]) and util.is_dir(util.join(item.dir, name)) then
					table.insert(queue, { dir = util.join(item.dir, name), rel = rel, depth = item.depth + 1 })
				end
			end
		end
	end
	return found
end

local function dotnet(root: string, out: { Suggestion }, used: { [string]: boolean })
	for _, rel in find_projects(root) do
		local text = util.read_small(util.join(root, rel), MAX_FILE)
		if text and runnable_dotnet(text) then
			local stem = string.match(util.basename(rel), "^(.*)%.csproj$") or rel
			local s = new(pick_unique(used, stem), "dotnet", "run --project " .. util.word(rel), "dotnet")
			table.insert(out, s)
		end
	end
end

-- --------------------------------------------------------------- Rust

local function rust(root: string, out: { Suggestion }, used: { [string]: boolean })
	local text = util.read_small(util.join(root, "Cargo.toml"), MAX_FILE)
	if text == nil then
		return
	end
	if string.find("\n" .. text, "\n%[package%]") then
		table.insert(out, new(pick_unique(used, "cargo run"), "cargo", "run", "rust"))
	end
	local bin_dir = util.join(root, "src/bin")
	for _, name in util.entries(bin_dir) do
		local stem = string.match(name, "^(.+)%.rs$")
		if stem == nil and exists(util.join(util.join(bin_dir, name), "main.rs")) then
			stem = name
		end
		if stem then
			table.insert(
				out,
				new(pick_unique(used, "cargo run " .. stem), "cargo", "run --bin " .. util.word(stem), "rust")
			)
		end
	end
end

-- --------------------------------------------------------------- JVM

local function jvm(root: string, names: { string }, out: { Suggestion }, used: { [string]: boolean })
	local gradle = false
	for _, candidate in { "build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts" } do
		if table.find(names, candidate) then
			gradle = true
		end
	end
	if gradle then
		local build = util.read_small(util.join(root, "build.gradle.kts"), MAX_FILE)
			or util.read_small(util.join(root, "build.gradle"), MAX_FILE)
			or ""
		local boot = string.find(build, "org.springframework.boot", 1, true) ~= nil
		local wrapper = exists(util.join(root, "gradlew"))
		local task = if boot then "bootRun" else "run"
		table.insert(
			out,
			new(pick_unique(used, "gradle " .. task), if wrapper then "./gradlew" else "gradle", task, "gradle")
		)
	end
	if table.find(names, "pom.xml") then
		local pom = util.read_small(util.join(root, "pom.xml"), MAX_FILE) or ""
		local boot = string.find(pom, "spring-boot", 1, true) ~= nil
		local goal = if boot then "spring-boot:run" else "exec:java"
		local wrapper = exists(util.join(root, "mvnw"))
		table.insert(out, new(pick_unique(used, "mvn " .. goal), if wrapper then "./mvnw" else "mvn", goal, "maven"))
	end
end

-- ------------------------------------------------------------ entry point

-- Configurations `root` suggests, in a stable order: Godot, .NET, Rust, Gradle,
-- Maven. A suggestion whose name is in `skip` (a saved configuration of that
-- name) is left out.
function detect.suggestions(root: string, skip: { [string]: boolean }?): { Suggestion }
	local names = util.entries(root)
	local all: { Suggestion } = {}
	local used: { [string]: boolean } = {}
	godot(root, names, all, used)
	dotnet(root, all, used)
	rust(root, all, used)
	jvm(root, names, all, used)
	if skip == nil then
		return all
	end
	local out: { Suggestion } = {}
	for _, s in all do
		if not skip[s.name] then
			table.insert(out, s)
		end
	end
	return out
end

return detect
