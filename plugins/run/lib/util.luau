--!nonstrict
-- Pure helpers shared by both halves: paths, shell quoting, URL escapes and
-- bounded file reads. Nothing here keeps state.

local util = {}

local HOME = tern.getenv("HOME")

-- Bounded reads: `max_bytes` also refuses FIFOs, devices and directories.
local MAX_READ = 1024 * 1024

function util.home(): string?
	return HOME
end

-- `path` without trailing slashes ("/" stays).
function util.trim_slashes(path: string): string
	local out = string.gsub(path, "(.)/+$", "%1")
	return out
end

-- `path` with `.` and `..` folded away. Pure text: symlinks are not looked at,
-- which is also how the shell's `cd` treats `..`.
function util.normalize(path: string): string
	local absolute = string.sub(path, 1, 1) == "/"
	local parts: { string } = {}
	for seg in string.gmatch(path, "[^/]+") do
		if seg == "." then
			-- nothing
		elseif seg == ".." then
			if #parts > 0 and parts[#parts] ~= ".." then
				table.remove(parts)
			elseif not absolute then
				table.insert(parts, "..")
			end
		else
			table.insert(parts, seg)
		end
	end
	local joined = table.concat(parts, "/")
	if absolute then
		return "/" .. joined
	end
	return if joined == "" then "." else joined
end

-- `path` made absolute against `base`. `~` and `~/…` are the home directory.
-- Raises when `~` is used with no HOME.
function util.resolve(base: string, path: string): string
	if path == "~" or string.sub(path, 1, 2) == "~/" then
		if HOME == nil or HOME == "" then
			error("HOME is not set, so " .. path .. " can't be resolved", 0)
		end
		return util.normalize(HOME .. string.sub(path, 2))
	end
	if string.sub(path, 1, 1) == "/" then
		return util.normalize(path)
	end
	if path == "" or path == "." then
		return base
	end
	return util.normalize((if base == "/" then "" else base) .. "/" .. path)
end

function util.parent(path: string): string
	local up = string.match(path, "^(.*)/[^/]*$")
	if up == nil or up == "" then
		return "/"
	end
	return up
end

function util.basename(path: string): string
	return string.match(path, "([^/]+)/*$") or path
end

function util.join(dir: string, name: string): string
	return if dir == "/" then "/" .. name else dir .. "/" .. name
end

-- `path` with the home directory shortened to `~`.
function util.tilde(path: string): string
	if HOME and HOME ~= "" then
		if path == HOME then
			return "~"
		elseif string.sub(path, 1, #HOME + 1) == HOME .. "/" then
			return "~" .. string.sub(path, #HOME + 1)
		end
	end
	return path
end

-- `path` is `root` or lies below it.
function util.inside(path: string, root: string): boolean
	return path == root or root == "/" or string.sub(path, 1, #root + 1) == root .. "/"
end

-- POSIX single quoting: safe for any bytes.
function util.quote(s: string): string
	local escaped = string.gsub(s, "'", "'\\''")
	return "'" .. escaped .. "'"
end

-- Text that needs no quoting in a shell word.
function util.shell_safe(s: string): boolean
	return string.match(s, "^[%w_%-%./+:@,=%%]+$") ~= nil
end

-- `s` as a shell word: raw when harmless, else quoted.
function util.word(s: string): string
	if s ~= "" and util.shell_safe(s) then
		return s
	end
	return util.quote(s)
end

function util.url_encode(s: string): string
	local out = string.gsub(s, "[^%w%-%._~]", function(c)
		return string.format("%%%02X", string.byte(c))
	end)
	return out
end

function util.url_decode(s: string): string
	local out = string.gsub(s, "%%(%x%x)", function(h)
		return string.char(tonumber(h, 16) :: number)
	end)
	return out
end

-- `a=1&b=2` as a table. Keys and values are URL-decoded.
function util.parse_query(query: string): { [string]: string }
	local out: { [string]: string } = {}
	for pair in string.gmatch(query, "[^&]+") do
		local k, v = string.match(pair, "^([^=]*)=?(.*)$")
		if k then
			out[util.url_decode(k)] = util.url_decode(v or "")
		end
	end
	return out
end

-- `text` split at line ends (\n or \r\n); a trailing newline adds no line.
function util.lines(text: string): { string }
	local out: { string } = {}
	if text == "" then
		return out
	end
	for line in string.gmatch(text .. "\n", "(.-)\r?\n") do
		table.insert(out, line)
	end
	if out[#out] == "" and string.sub(text, -1) == "\n" then
		table.remove(out)
	end
	return out
end

function util.trim(s: string): string
	local out = string.match(s, "^%s*(.-)%s*$")
	return out or s
end

function util.ends_with(s: string, suffix: string): boolean
	return #s >= #suffix and string.sub(s, -#suffix) == suffix
end

function util.starts_with(s: string, prefix: string): boolean
	return string.sub(s, 1, #prefix) == prefix
end

-- `tern.fs.list` that returns {} instead of raising (not a directory, no access).
function util.entries(dir: string): { string }
	local ok, list = pcall(tern.fs.list, dir)
	if ok and type(list) == "table" then
		return list
	end
	return {}
end

-- Whether `dir` lists as a directory.
function util.is_dir(dir: string): boolean
	return (pcall(tern.fs.list, dir))
end

-- A small regular file's text, or nil.
function util.read_small(path: string, max_bytes: number?): string?
	local ok, text = pcall(tern.fs.read, path, max_bytes or MAX_READ)
	if ok and type(text) == "string" then
		return text
	end
	return nil
end

-- First line of an error message, without Lua's `file:line:` prefix.
function util.message(err: any): string
	local text = tostring(err)
	text = string.match(text, "^[^\n]*") or text
	local stripped = string.match(text, "^[^:]*%.luau:%d+: (.*)$")
	return stripped or text
end

return util
