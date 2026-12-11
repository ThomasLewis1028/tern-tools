--!nonstrict
-- `<root>/.tern/run.json`: the run configurations of a project.
--
-- {
--   "version": 1,
--   "configurations": [
--     { "name": "Player", "program": "../godot/Godot_v4.7.2-stable_mono_linux.x86_64",
--       "args": "--path .", "cwd": ".", "env": {}, "before": "dotnet build App.sln" }
--   ]
-- }
--
-- This module reads, validates, writes and turns a configuration into the
-- shell line a pane runs. It is pure apart from `tern.fs`, so both halves use
-- it.

local util = require("./util")

local config = {}

export type Config = {
	name: string,
	program: string,
	args: string,
	cwd: string,
	env: { [string]: string },
	before: string,
}

local FILE = ".tern/run.json"
local KEYS: { [string]: boolean } = {
	name = true,
	program = true,
	args = true,
	cwd = true,
	env = true,
	before = true,
}
local ENV_NAME = "^[A-Za-z_][A-Za-z0-9_]*$"

config.ENV_NAME = ENV_NAME

function config.path(root: string): string
	return util.join(root, FILE)
end

local function fail(where: string, message: string): never
	error(string.format("%s: %s", where, message), 0)
end

-- A string field that may be absent (read as "").
local function optional_string(value: any, where: string): string
	if value == nil then
		return ""
	end
	if type(value) ~= "string" then
		fail(where, "must be a string")
	end
	return value
end

-- Raises `where: message` for the first problem in `doc`.
local function validate(doc: any): { Config }
	if type(doc) ~= "table" or (doc[1] ~= nil) then
		fail("run.json", "must hold an object")
	end
	for key in doc do
		if key ~= "version" and key ~= "configurations" then
			fail(tostring(key), "unknown field (expected version, configurations)")
		end
	end
	if doc.version == nil then
		fail("version", "required")
	end
	if doc.version ~= 1 then
		fail("version", "must be 1")
	end
	local list = doc.configurations
	if list == nil then
		fail("configurations", "required")
	end
	if type(list) ~= "table" or (list[1] == nil and next(list) ~= nil) then
		fail("configurations", "must be an array")
	end
	local out: { Config } = {}
	local seen: { [string]: boolean } = {}
	for i, entry in list do
		local where = string.format("configurations[%d]", i)
		if type(entry) ~= "table" or entry[1] ~= nil then
			fail(where, "must be an object")
		end
		for key in entry do
			if not KEYS[key] then
				fail(where .. "." .. tostring(key), "unknown field (expected name, program, args, cwd, env, before)")
			end
		end
		local name = entry.name
		if type(name) ~= "string" or util.trim(name) == "" then
			fail(where .. ".name", if name == nil then "required" else "must be a non-empty string")
		end
		if seen[name] then
			fail(where .. ".name", string.format("duplicate name %q", name))
		end
		seen[name] = true
		local program = entry.program
		if program == nil or program == "" then
			fail(where .. ".program", "required")
		end
		if type(program) ~= "string" then
			fail(where .. ".program", "must be a string")
		end
		local env: { [string]: string } = {}
		if entry.env ~= nil then
			if type(entry.env) ~= "table" or entry.env[1] ~= nil then
				fail(where .. ".env", "must be an object of strings")
			end
			for k, v in entry.env do
				local ewhere = where .. ".env." .. tostring(k)
				if type(k) ~= "string" or not string.match(k, ENV_NAME) then
					fail(where .. ".env", string.format("%q is not a valid variable name", tostring(k)))
				end
				if type(v) ~= "string" then
					fail(ewhere, "must be a string")
				end
				env[k] = v
			end
		end
		table.insert(out, {
			name = name,
			program = program,
			args = optional_string(entry.args, where .. ".args"),
			cwd = optional_string(entry.cwd, where .. ".cwd"),
			env = env,
			before = optional_string(entry.before, where .. ".before"),
		})
	end
	return out
end

export type Loaded = {
	configs: { Config },
	-- The file exists.
	exists: boolean,
	-- The file's text as read (nil when absent or unreadable).
	raw: string?,
	-- Why the file can't be used (invalid JSON, a bad field); `configs` is empty then.
	error: string?,
}

-- Reads `<root>/.tern/run.json`. A missing file is an empty list; a broken one
-- carries `error` naming the field.
function config.load(root: string): Loaded
	local path = config.path(root)
	if not tern.fs.exists(path) then
		return { configs = {}, exists = false }
	end
	local ok, text = pcall(tern.fs.read, path, 1024 * 1024)
	if not ok then
		return { configs = {}, exists = true, error = ".tern/run.json: can't be read" }
	end
	local decoded, doc = pcall(tern.json.decode, text)
	if not decoded then
		return {
			configs = {},
			exists = true,
			raw = text,
			error = ".tern/run.json: isn't valid JSON (" .. util.message(doc) .. ")",
		}
	end
	local valid, configs = pcall(validate, doc)
	if not valid then
		return { configs = {}, exists = true, raw = text, error = tostring(configs) }
	end
	return { configs = configs, exists = true, raw = text }
end

local function json_string(s: string): string
	return tern.json.encode(s)
end

-- The file's text for `configs`: 2-space indent, fixed key order, optional
-- fields left out when empty, a trailing newline.
function config.encode(configs: { Config }): string
	local out: { string } = { "{", '  "version": 1,' }
	if #configs == 0 then
		table.insert(out, '  "configurations": []')
	else
		table.insert(out, '  "configurations": [')
		for i, c in configs do
			local fields: { string } = {
				'      "name": ' .. json_string(c.name),
				'      "program": ' .. json_string(c.program),
			}
			if c.args ~= "" then
				table.insert(fields, '      "args": ' .. json_string(c.args))
			end
			if c.cwd ~= "" then
				table.insert(fields, '      "cwd": ' .. json_string(c.cwd))
			end
			local keys: { string } = {}
			for k in c.env do
				table.insert(keys, k)
			end
			if #keys > 0 then
				table.sort(keys)
				local pairs_text: { string } = {}
				for _, k in keys do
					table.insert(pairs_text, "        " .. json_string(k) .. ": " .. json_string(c.env[k]))
				end
				table.insert(fields, '      "env": {\n' .. table.concat(pairs_text, ",\n") .. "\n      }")
			end
			if c.before ~= "" then
				table.insert(fields, '      "before": ' .. json_string(c.before))
			end
			table.insert(out, "    {\n" .. table.concat(fields, ",\n") .. "\n    }" .. (if i < #configs then "," else ""))
		end
		table.insert(out, "  ]")
	end
	table.insert(out, "}")
	return table.concat(out, "\n") .. "\n"
end

-- Writes `configs`, creating `.tern/`. Returns the text written. Raises on I/O errors.
function config.save(root: string, configs: { Config }): string
	local text = config.encode(configs)
	tern.fs.mkdir(util.join(root, ".tern"))
	tern.fs.write(config.path(root), text)
	return text
end

-- Creates an empty file when there is none. Returns its path.
function config.ensure(root: string): string
	local path = config.path(root)
	if not tern.fs.exists(path) then
		config.save(root, {})
	end
	return path
end

function config.find(configs: { Config }, name: string): Config?
	for _, c in configs do
		if c.name == name then
			return c
		end
	end
	return nil
end

-- `${root}` replaced. In the shell texts (`args`, `before`) the root is quoted
-- when it holds characters the shell would split on; everywhere else it is a
-- literal value that gets quoted when the line is built.
local function substitute(text: string, root: string, shell: boolean): string
	local value = if shell then util.word(root) else root
	local out = string.gsub(text, "%$%{root%}", function()
		return value
	end)
	return out
end

function config.expand(root: string, c: Config): Config
	local env: { [string]: string } = {}
	for k, v in c.env do
		env[k] = substitute(v, root, false)
	end
	return {
		name = c.name,
		program = substitute(c.program, root, false),
		args = substitute(c.args, root, true),
		cwd = substitute(c.cwd, root, false),
		env = env,
		before = substitute(c.before, root, true),
	}
end

local function sorted_keys(env: { [string]: string }): { string }
	local keys: { string } = {}
	for k in env do
		table.insert(keys, k)
	end
	table.sort(keys)
	return keys
end

-- The program as a shell word: quoted, but `~/…` still reaches $HOME.
local function program_word(program: string): string
	if string.sub(program, 1, 2) == "~/" then
		return '"$HOME"' .. util.quote(string.sub(program, 2))
	end
	return util.quote(program)
end

-- `before` as one && operand: grouped when it holds operators that would bind
-- looser than the &&.
local function before_operand(before: string): string
	local stripped = string.gsub(before, "&&", "")
	if string.find(stripped, "[;&|\n]") then
		return "{ " .. string.gsub(before, "[;%s]+$", "") .. "; }"
	end
	return before
end

-- The absolute working directory of `c` (its `cwd` against `root`).
function config.cwd(root: string, c: Config): string
	local x = config.expand(root, c)
	return util.resolve(root, if x.cwd == "" then "." else x.cwd)
end

-- The line a shell runs for `c`: change directory, clear, the `before`
-- command, then the program with its environment as an assignment prefix (not
-- `env`, so shell functions and aliases of the program still apply).
-- Returns the line and the absolute working directory. Raises when `~` can't
-- be resolved.
function config.line(root: string, c: Config): (string, string)
	local x = config.expand(root, c)
	local cwd = util.resolve(root, if x.cwd == "" then "." else x.cwd)
	local parts: { string } = { "cd " .. util.quote(cwd), "clear" }
	if util.trim(x.before) ~= "" then
		table.insert(parts, before_operand(util.trim(x.before)))
	end
	local words: { string } = {}
	for _, k in sorted_keys(x.env) do
		table.insert(words, k .. "=" .. util.quote(x.env[k]))
	end
	table.insert(words, program_word(x.program))
	if util.trim(x.args) ~= "" then
		table.insert(words, util.trim(x.args))
	end
	table.insert(parts, table.concat(words, " "))
	return table.concat(parts, " && "), cwd
end

-- What the configuration runs, for lists and previews: `KEY=v program args`
-- (no cd, no before). `${root}` stays as written.
function config.display(c: Config): string
	local words: { string } = {}
	for _, k in sorted_keys(c.env) do
		table.insert(words, k .. "=" .. util.word(c.env[k]))
	end
	table.insert(words, c.program)
	if util.trim(c.args) ~= "" then
		table.insert(words, util.trim(c.args))
	end
	return table.concat(words, " ")
end

-- Environment as `KEY=VALUE` lines, sorted.
function config.env_text(env: { [string]: string }): string
	local lines: { string } = {}
	for _, k in sorted_keys(env) do
		table.insert(lines, k .. "=" .. env[k])
	end
	return table.concat(lines, "\n")
end

-- `KEY=VALUE` lines to a table. Blank lines and `#` comments are skipped.
-- Returns the table, or nil and the first problem ("line 2: expected KEY=VALUE").
function config.parse_env(text: string): ({ [string]: string }?, string?)
	local env: { [string]: string } = {}
	for i, line in util.lines(text) do
		if util.trim(line) ~= "" and string.sub(util.trim(line), 1, 1) ~= "#" then
			local k, v = string.match(line, "^%s*([^=%s]+)=(.*)$")
			if k == nil or not string.match(k, ENV_NAME) then
				return nil, string.format("line %d: expected KEY=VALUE", i)
			end
			env[k] = v
		end
	end
	return env, nil
end

return config
