--!nonstrict
-- Finds the tern-db binary, and fetches it from GitHub when there is none.
--
-- Lookup order: the login shell's PATH, ~/.cargo/bin, the copy this plugin downloaded into
-- <plugin data>/bin/<archive hash>/, the checkout's target/release.
--
-- The download never uses api.github.com (60 unauthenticated requests an hour per IP, shared by everyone behind one
-- NAT). Releases publish each archive under a fixed unversioned name, so curl fetches
-- https://github.com/<repo>/releases/latest/download/SHA256SUMS and .../tern-db-<target>.<tar.gz|zip>: ordinary
-- github.com downloads. The SHA-256 is checked against the sums file, the archive is unpacked with tar and
-- `--version` tells which version it is. "Latest" is the release with the Latest badge; plugin releases are
-- created with --latest=false, so it is the newest tern-db.
-- Update reads the newest version from the redirect of https://github.com/<repo>/releases/latest (curl, headers only).
-- Only when that is not a tern-db tag (or the unversioned assets are missing, a 404) does it fall back to the REST
-- API: `gh api` when gh is installed and logged in (5000 requests an hour), else anonymously, with a clear message
-- for GitHub's rate limit.
--
-- Tests only: TERN_DB_GITHUB_API replaces https://api.github.com and TERN_DB_GITHUB_WEB replaces https://github.com
-- (a local server then plays GitHub over plain http). Nothing else reads them.

local install = {}

local WINDOWS = tern.runtime.os == "windows"
local PLAIN = if WINDOWS then "tern-db.exe" else "tern-db"
local SEP = if WINDOWS then "\\" else "/"

local REPO = "ThomasLewis1028/tern-tools"
local TAG_PREFIX = "tern-db-v"
local API = "https://api.github.com"
local WEB = "https://github.com"

local VERSION_TIMEOUT_MS = 5000
local API_TIMEOUT_MS = 15000
local SUMS_TIMEOUT_MS = 60 * 1000
local ARCHIVE_TIMEOUT_MS = 15 * 60 * 1000
local RELEASES_PER_PAGE = 50

local KV_KEY = "tern_db"

-- Set while a download runs, so a second command does not start another over the same files.
local busy = false

local function join(...): string
	return table.concat({ ... }, SEP)
end

local function env_url(name: string): string?
	local url = tern.getenv(name)
	if url and url ~= "" then
		return (url:gsub("/+$", ""))
	end
	return nil
end

local function api_override(): string?
	return env_url("TERN_DB_GITHUB_API")
end

local function web_base(): string
	return env_url("TERN_DB_GITHUB_WEB") or WEB
end

-- True when a test server stands in for GitHub: plain http is then allowed and addresses are not checked.
local function testing(): boolean
	return api_override() ~= nil or env_url("TERN_DB_GITHUB_WEB") ~= nil
end

local function wipe(path: string)
	pcall(tern.fs.remove, path)
end

local function first_line(text: string?): string
	local line = if text then text:match("[^\r\n]+") else nil
	return if line then line else "no output"
end

-- A process through tern.process.run. If it cannot even start, `cb(nil, cx, why)` runs at once with the same `cx`
-- (still valid: we are inside the call that received it).
local function exec(cx, argv: { string }, opts, cb)
	local ok, err = pcall(tern.process.run, argv, opts, function(result, cx2)
		cb(result, cx2, nil)
	end)
	if not ok then
		cb(nil, cx, tostring(err))
	end
end

-- A system program by its full path on Windows (Git for Windows puts a GNU tar that cannot read zip files, and a
-- `C:\` path it takes for a remote host, ahead of System32's), else by name.
local function system_program(name: string): string
	if WINDOWS then
		local root = tern.getenv("SystemRoot")
		if not root or root == "" then
			root = "C:\\Windows"
		end
		local full = join(root, "System32", name .. ".exe")
		if tern.fs.exists(full) then
			return full
		end
	end
	return name
end

-- "1.2.3" as { 1, 2, 3 }; nil for anything else (a prerelease is not offered).
local function parse_version(text: string): { number }?
	local a, b, c = text:match("^(%d+)%.(%d+)%.(%d+)$")
	if not a then
		return nil
	end
	return { tonumber(a), tonumber(b), tonumber(c) }
end

-- -1, 0 or 1.
local function compare(a: { number }, b: { number }): number
	for i = 1, 3 do
		if a[i] ~= b[i] then
			return if a[i] < b[i] then -1 else 1
		end
	end
	return 0
end

---------------------------------------------------------------------------------------------------------------------
-- Where tern-db is
---------------------------------------------------------------------------------------------------------------------

-- What was downloaded earlier: { version, path }, or nil.
local function downloaded(): any
	local ok, value = pcall(tern.kv.get, KV_KEY)
	if ok and type(value) == "table" and type(value.path) == "string" and type(value.version) == "string" then
		return value
	end
	return nil
end

-- The version of the copy this plugin downloaded, nil when there is none (or its file is gone).
function install.downloaded_version(): string?
	local copy = downloaded()
	if copy and tern.fs.exists(copy.path) then
		return copy.version
	end
	return nil
end

-- Where tern-db may be, in the order to try. A candidate with no `path` is "whatever PATH finds".
local function candidates(): { any }
	local found = { { source = "path" } }
	local home = if WINDOWS then tern.getenv("USERPROFILE") else tern.getenv("HOME")
	local cargo = tern.getenv("CARGO_HOME")
	if cargo and cargo ~= "" then
		table.insert(found, { source = "cargo", path = join(cargo, "bin", PLAIN) })
	elseif home and home ~= "" then
		table.insert(found, { source = "cargo", path = join(home, ".cargo", "bin", PLAIN) })
	end
	local copy = downloaded()
	if copy then
		table.insert(found, { source = "downloaded", path = copy.path })
	end
	-- The linked package is <repo>/plugins/db; the workspace builds into <repo>/target.
	table.insert(found, { source = "checkout", path = tern.plugin.dir .. "/../../target/release/" .. PLAIN })
	return found
end

-- The first candidate that runs `--version`: done({ program, source, version }, cx), or done(nil, cx).
-- `program` is what a command line starts: the bare name for PATH, else the full path.
function install.resolve(cx, done)
	local tried = candidates()
	local function attempt(i: number, cx1)
		if i > #tried then
			done(nil, cx1)
			return
		end
		local c = tried[i]
		if c.path and not tern.fs.exists(c.path) then
			attempt(i + 1, cx1)
			return
		end
		local program = if c.path then c.path else PLAIN
		exec(cx1, { program, "--version" }, { timeout_ms = VERSION_TIMEOUT_MS }, function(result, cx2)
			local version = if result and result.status == 0 then result.stdout:match("^tern%-db%s+(%S+)") else nil
			if version then
				done({ program = program, source = c.source, version = version }, cx2)
			else
				attempt(i + 1, cx2)
			end
		end)
	end
	attempt(1, cx)
end

---------------------------------------------------------------------------------------------------------------------
-- The platform and the newest release
---------------------------------------------------------------------------------------------------------------------

-- cb(target, archive_extension, why_not, cx): the Rust target the release is built for, or nil and a reason.
local function platform(cx, cb)
	if WINDOWS then
		-- A 32-bit process on 64-bit Windows reports the real CPU in PROCESSOR_ARCHITEW6432.
		local arch = (tern.getenv("PROCESSOR_ARCHITEW6432") or tern.getenv("PROCESSOR_ARCHITECTURE") or ""):upper()
		if arch == "AMD64" or arch == "ARM64" then
			-- Windows on ARM runs the x86-64 build.
			cb("x86_64-pc-windows-msvc", "zip", nil, cx)
		else
			cb(nil, nil, "Windows on " .. (if arch == "" then "an unknown CPU" else arch), cx)
		end
		return
	end
	exec(cx, { "uname", "-m" }, { timeout_ms = 3000 }, function(result, cx2)
		local machine = if result and result.status == 0 then result.stdout:gsub("%s+", "") else ""
		local os_name = tern.runtime.os
		if os_name == "linux" and (machine == "x86_64" or machine == "amd64") then
			cb("x86_64-unknown-linux-musl", "tar.gz", nil, cx2)
		elseif os_name == "macos" and (machine == "arm64" or machine == "aarch64") then
			cb("aarch64-apple-darwin", "tar.gz", nil, cx2)
		else
			cb(nil, nil, os_name .. " on " .. (if machine == "" then "an unknown CPU" else machine), cx2)
		end
	end)
end

-- Why GitHub said no, for a toast: a rate limit says when it lifts.
local function refusal(r): string
	local h = r.headers
	local limited = r.status == 429 or h["x-ratelimit-remaining"] == "0" or h["retry-after"] ~= nil
	if not limited then
		return "GitHub refused the request (" .. tostring(r.status) .. ")."
	end
	local seconds = tonumber(h["retry-after"])
	if not seconds then
		local reset = tonumber(h["x-ratelimit-reset"])
		local ok, now = pcall(os.time)
		if reset and ok then
			seconds = reset - now
		end
	end
	if seconds then
		return string.format("GitHub's API rate limit is used up. Try again in %d min.", math.max(1, math.ceil(seconds / 60)))
	end
	return "GitHub's API rate limit is used up. Try again later."
end

-- The newest published tern-db release in a /releases list: { version, tag, assets = { [name] = { url, size } } },
-- or nil and why.
local function parse_releases(body: string): (any, string?)
	local decoded, releases = pcall(tern.json.decode, body)
	if not decoded or type(releases) ~= "table" then
		return nil, "GitHub's release list was not JSON."
	end
	local best, best_version = nil, nil
	for _, rel in releases do
		local tag = if type(rel) == "table" then rel.tag_name else nil
		if type(tag) == "string" and tag:sub(1, #TAG_PREFIX) == TAG_PREFIX and not rel.draft and not rel.prerelease then
			local text = tag:sub(#TAG_PREFIX + 1)
			local parsed = parse_version(text)
			if parsed and (not best_version or compare(parsed, best_version) > 0) then
				best, best_version = { version = text, tag = tag, assets = {} }, parsed
				for _, asset in rel.assets or {} do
					if type(asset.name) == "string" and type(asset.browser_download_url) == "string" then
						best.assets[asset.name] = { url = asset.browser_download_url, size = tonumber(asset.size) }
					end
				end
			end
		end
	end
	if not best then
		return nil, "No tern-db release is published at github.com/" .. REPO .. " yet."
	end
	return best, nil
end

-- The fallback when the web download cannot say: the REST API. `gh api` first when gh is installed and logged in
-- (5000 requests an hour); else one anonymous request. cb(release, err, cx), where release is as parse_releases'.
local function latest_api(cx, cb)
	local path = "/repos/" .. REPO .. "/releases?per_page=" .. RELEASES_PER_PAGE
	local function anonymous(cx1)
		local url = (api_override() or API) .. path
		local opts = {
			headers = { Accept = "application/vnd.github+json", ["X-GitHub-Api-Version"] = "2022-11-28", ["User-Agent"] = "tern-db-plugin" },
			timeout_ms = API_TIMEOUT_MS,
		}
		local ok, err = pcall(tern.fetch, url, opts, function(r, cx2)
			if r.error then
				cb(nil, "Could not reach GitHub: " .. tostring(r.error), cx2)
				return
			end
			if r.status == 403 or r.status == 429 then
				cb(nil, refusal(r), cx2)
				return
			end
			if r.status ~= 200 then
				cb(nil, "GitHub answered " .. tostring(r.status) .. " for the release list.", cx2)
				return
			end
			local release, why = parse_releases(r.body)
			cb(release, why, cx2)
		end)
		if not ok then
			cb(nil, "Could not ask GitHub: " .. tostring(err), cx1)
		end
	end
	if testing() then
		anonymous(cx)
		return
	end
	exec(cx, { "gh", "auth", "status" }, { timeout_ms = 10000 }, function(auth, cx2)
		if not auth or auth.status ~= 0 then
			anonymous(cx2)
			return
		end
		exec(cx2, { "gh", "api", path }, { timeout_ms = 20000 }, function(res, cx3)
			local release = if res and res.status == 0 then parse_releases(res.stdout) else nil
			if release then
				cb(release, nil, cx3)
			else
				anonymous(cx3)
			end
		end)
	end)
end

-- The newest tern-db version without the API: the redirect of github.com/<repo>/releases/latest names the tag of the
-- release with the Latest badge. curl asks for the headers only and does not follow it.
-- cb(version, fallback, err, cx): a version; or fallback = true when the tag is not a tern-db one (plugin releases are
-- made with --latest=false, so that means someone forgot) or there is no redirect; or err when curl failed.
local function latest_version(cx, cb)
	local argv = { system_program("curl"), "--silent", "--show-error", "--head", "--connect-timeout", "20", "--max-time", "30" }
	if not testing() then
		for _, a in { "--proto", "=https" } do
			table.insert(argv, a)
		end
	end
	table.insert(argv, web_base() .. "/" .. REPO .. "/releases/latest")
	exec(cx, argv, { timeout_ms = 40000 }, function(result, cx2, why)
		if not result then
			cb(nil, false, "curl would not start: " .. tostring(why), cx2)
			return
		end
		if result.status ~= 0 then
			cb(nil, false, "Could not reach GitHub: " .. first_line(result.stderr), cx2)
			return
		end
		local location = nil
		for line in result.stdout:gmatch("[^\r\n]+") do
			location = line:match("^[Ll][Oo][Cc][Aa][Tt][Ii][Oo][Nn]:%s*(%S+)") or location
		end
		local tag = if location then location:match("/releases/tag/([^/?#]+)$") else nil
		local version = if tag and tag:sub(1, #TAG_PREFIX) == TAG_PREFIX then tag:sub(#TAG_PREFIX + 1) else nil
		if version and parse_version(version) then
			cb(version, false, nil, cx2)
		else
			cb(nil, true, nil, cx2)
		end
	end)
end

---------------------------------------------------------------------------------------------------------------------
-- Downloading
---------------------------------------------------------------------------------------------------------------------

-- An asset address from the API's JSON, if it is one of ours: this repository's releases on github.com (any, for a
-- test server). The web downloads build their addresses here and need no check.
local function trusted(url: string): boolean
	if testing() then
		return true
	end
	local prefix = WEB .. "/" .. REPO .. "/releases/download/"
	return url:sub(1, #prefix) == prefix
end

-- curl through tern.process: tern.fetch caps a body at 16 MiB and cannot write a file.
local function curl(cx, url: string, out: string, timeout_ms: number, cb)
	local argv = { system_program("curl"), "--fail", "--location", "--silent", "--show-error", "--retry", "2" }
	for _, a in { "--connect-timeout", "20", "--output", out } do
		table.insert(argv, a)
	end
	if not testing() then
		for _, a in { "--proto", "=https", "--proto-redir", "=https" } do
			table.insert(argv, a)
		end
	end
	table.insert(argv, url)
	exec(cx, argv, { timeout_ms = timeout_ms }, function(result, cx2, why)
		if not result then
			cb(false, "curl would not start: " .. tostring(why), cx2)
		elseif result.timed_out then
			cb(false, "the download timed out", cx2)
		elseif result.status ~= 0 then
			cb(false, first_line(result.stderr), cx2)
		else
			cb(true, nil, cx2)
		end
	end)
end

-- The 64 hex digits in some tool's output: `sha256sum`'s "<hash>  <file>", certutil's second line (older ones space the
-- digits), PowerShell's bare hash.
local function parse_hash(text: string): string?
	for line in text:gmatch("[^\r\n]+") do
		local word = line:match("^(%x+)%s")
		if word and #word == 64 then
			return word:lower()
		end
		local squeezed = line:gsub("%s", "")
		if #squeezed == 64 and squeezed:match("^%x+$") then
			return squeezed:lower()
		end
	end
	return nil
end

-- cb(hex|nil, why, cx): the SHA-256 of a file. sha256sum, else shasum on Unix; certutil, else PowerShell on Windows.
local function sha256_of(cx, path: string, cb)
	local strategies
	if WINDOWS then
		local quoted = "'" .. path:gsub("'", "''") .. "'"
		strategies = {
			{ "certutil", "-hashfile", path, "SHA256" },
			{ "powershell", "-NoProfile", "-NonInteractive", "-Command", "(Get-FileHash -Algorithm SHA256 -LiteralPath " .. quoted .. ").Hash" },
		}
	else
		strategies = { { "sha256sum", path }, { "shasum", "-a", "256", path } }
	end
	local last = "no hashing tool found"
	local function attempt(i: number, cx1)
		if i > #strategies then
			cb(nil, last, cx1)
			return
		end
		local argv = strategies[i]
		exec(cx1, argv, { timeout_ms = 120000 }, function(result, cx2, why)
			if not result then
				last = argv[1] .. " would not start"
			elseif result.status ~= 0 then
				last = argv[1] .. ": " .. first_line(if result.stderr ~= "" then result.stderr else result.stdout)
			else
				local hex = parse_hash(result.stdout)
				if hex then
					cb(hex, nil, cx2)
					return
				end
				last = argv[1] .. " printed no SHA-256"
			end
			attempt(i + 1, cx2)
		end)
	end
	attempt(1, cx)
end

-- The line of SHA256SUMS for `name`: "<hex>  <name>" (a `*` before the name marks binary mode).
local function expected_hash(sums: string, name: string): string?
	for line in sums:gmatch("[^\r\n]+") do
		local hex, file = line:match("^(%x+)%s+%*?(.-)%s*$")
		if hex and #hex == 64 and file == name then
			return hex:lower()
		end
	end
	return nil
end

-- Reports a failed download: the partial files go, the reason is shown.
local function fail(cx, tmp: string, text: string, sub: string?)
	wipe(tmp)
	busy = false
	cx:toast("error", text, sub)
end

-- Keeps only the version directory that is in use (a running Windows exe cannot be deleted; the next update tries again).
local function prune(keep: string)
	local bin = join(tern.plugin.data, "bin")
	local ok, names = pcall(tern.fs.list, bin)
	if not ok then
		return
	end
	for _, name in names do
		if name ~= keep then
			wipe(join(bin, name))
		end
	end
end

local function megabytes(size: number?): string
	if not size then
		return ""
	end
	return string.format(" (%.0f MB)", size / (1024 * 1024))
end

-- A download plan: what to fetch and how to check it.
--   archive_name  the file's name, also its line in the sums file
--   archive_url, sums_url
--   size          bytes, when known (for the toast)
--   version       the version the binary has to report, when known in advance (the API's versioned assets)
--   fallback      function(cx) run instead of failing when SHA256SUMS is not there (HTTP 404) or does not list the
--                 unversioned name (a release from before they existed)
-- Downloads it for this machine: done({ program, source, version }, cx) when it is installed and runs.
local function fetch_plan(cx, plan, ext: string, target: string, verb: string, done)
	local bin = join(tern.plugin.data, "bin")
	local tmp = join(bin, ".download")
	local archive_file = join(tmp, "archive." .. ext)
	local sums_file = join(tmp, "SHA256SUMS")
	wipe(tmp)
	local made, mkdir_err = pcall(tern.fs.mkdir, tmp)
	if not made then
		busy = false
		cx:toast("error", "Could not make a folder for the download", tostring(mkdir_err))
		return
	end

	cx:toast("info", "Downloading tern-db" .. (if plan.version then " " .. plan.version else "") .. megabytes(plan.size), "From github.com/" .. REPO)
	curl(cx, plan.sums_url, sums_file, SUMS_TIMEOUT_MS, function(ok, why, cx2)
		if not ok then
			if plan.fallback and why and why:find("404", 1, true) then
				wipe(tmp)
				plan.fallback(cx2)
				return
			end
			fail(cx2, tmp, "Could not download SHA256SUMS", why)
			return
		end
		local read_ok, text = pcall(tern.fs.read, sums_file, 256 * 1024)
		local expected = if read_ok then expected_hash(text, plan.archive_name) else nil
		if not expected then
			if plan.fallback then
				-- An older release: its sums list only the versioned names.
				wipe(tmp)
				plan.fallback(cx2)
				return
			end
			fail(cx2, tmp, "SHA256SUMS does not list " .. plan.archive_name, "It is not installed without a checksum.")
			return
		end
		-- A directory per archive: a running tab's binary is never overwritten, and a rebuilt release gets its own.
		local target_dir = join(bin, expected:sub(1, 12))
		local binary = join(target_dir, PLAIN)
		curl(cx2, plan.archive_url, archive_file, ARCHIVE_TIMEOUT_MS, function(ok2, why2, cx3)
			if not ok2 then
				fail(cx3, tmp, "Could not download tern-db", why2)
				return
			end
			sha256_of(cx3, archive_file, function(actual, why3, cx4)
				if not actual then
					fail(cx4, tmp, "Could not check the download's SHA-256", why3 .. ". The download was deleted.")
					return
				end
				if actual ~= expected then
					fail(cx4, tmp, "Checksum mismatch: tern-db was not installed", string.format("Expected %s…, got %s…. The download was deleted.", expected:sub(1, 12), actual:sub(1, 12)))
					return
				end
				wipe(target_dir)
				pcall(tern.fs.mkdir, target_dir)
				local tar = { system_program("tar"), if ext == "zip" then "-xf" else "-xzf", archive_file, "-C", target_dir }
				exec(cx4, tar, { timeout_ms = 120000 }, function(result, cx5, why4)
					if not result or result.status ~= 0 then
						wipe(target_dir)
						fail(cx5, tmp, "Could not unpack tern-db", if result then first_line(result.stderr) else tostring(why4))
						return
					end
					wipe(tmp)
					if not tern.fs.exists(binary) then
						wipe(target_dir)
						fail(cx5, tmp, "The archive holds no " .. PLAIN, plan.archive_name)
						return
					end
					local function check(cx6)
						exec(cx6, { binary, "--version" }, { timeout_ms = VERSION_TIMEOUT_MS }, function(res, cx7, why5)
							local version = if res and res.status == 0 then res.stdout:match("^tern%-db%s+(%S+)") else nil
							if not version or (plan.version and version ~= plan.version) then
								wipe(target_dir)
								local reason = if res then first_line(if res.stderr ~= "" then res.stderr else res.stdout) else tostring(why5)
								fail(cx7, tmp, "The downloaded tern-db does not run here", reason)
								return
							end
							tern.kv.set(KV_KEY, { version = version, path = binary, target = target })
							prune(expected:sub(1, 12))
							busy = false
							if install.on_change then
								install.on_change()
							end
							cx7:toast("success", "tern-db " .. version .. " " .. verb, binary)
							done({ program = binary, source = "downloaded", version = version }, cx7)
						end)
					end
					if WINDOWS then
						check(cx5)
					else
						exec(cx5, { "chmod", "+x", binary }, { timeout_ms = 5000 }, function(_res, cx6)
							check(cx6)
						end)
					end
				end)
			end)
		end)
	end)
end

-- The plan for the fixed, unversioned names of the Latest release: no API.
local function web_plan(target: string, ext: string, fallback)
	local base = web_base() .. "/" .. REPO .. "/releases/latest/download/"
	local name = string.format("tern-db-%s.%s", target, ext)
	return { archive_name = name, archive_url = base .. name, sums_url = base .. "SHA256SUMS", fallback = fallback }
end

-- The plan for an API release's versioned assets; nil (after a toast) when it cannot be used.
local function release_plan(cx, release, target: string, ext: string)
	local name = string.format("tern-db-%s-%s.%s", release.version, target, ext)
	local archive, sums = release.assets[name], release.assets["SHA256SUMS"]
	if not archive then
		cx:toast("error", "tern-db " .. release.version .. " has no build for " .. target, name .. " is not among the release's files.")
		return nil
	end
	if not sums then
		cx:toast("error", "tern-db " .. release.version .. " has no SHA256SUMS", "It is not downloaded without a checksum.")
		return nil
	end
	if not trusted(archive.url) or not trusted(sums.url) then
		cx:toast("error", "Refused a download address", "tern-db is only fetched from https://github.com/" .. REPO .. "/releases.")
		return nil
	end
	return {
		archive_name = name,
		archive_url = archive.url,
		sums_url = sums.url,
		size = archive.size,
		version = release.version,
	}
end

-- The API way: the newest tern-db release's versioned assets. `have` is the installed version (an update), or nil.
local function via_api(cx, target: string, ext: string, have: string?, verb: string, done)
	latest_api(cx, function(release, err, cx2)
		if not release then
			busy = false
			cx2:toast("error", "Could not look up tern-db", err)
			return
		end
		if have then
			local current, newest = parse_version(have), parse_version(release.version)
			if current and newest and compare(newest, current) <= 0 then
				busy = false
				cx2:toast("success", "tern-db is up to date", "Version " .. have)
				return
			end
		end
		local plan = release_plan(cx2, release, target, ext)
		if not plan then
			busy = false
			return
		end
		fetch_plan(cx2, plan, ext, target, verb, done)
	end)
end

-- Downloads the newest tern-db for this machine and installs it. done(found, cx) once it runs.
function install.download(cx, done)
	if busy then
		cx:toast("info", "tern-db is already downloading")
		return
	end
	busy = true
	platform(cx, function(target, ext, why, cx2)
		if not target then
			busy = false
			cx2:toast("error", "No tern-db download for " .. why, "Build it with: cargo install --git https://github.com/" .. REPO .. " tern-db")
			return
		end
		-- No SHA256SUMS under /releases/latest means the Latest badge is on a plugin release: ask the API.
		local plan = web_plan(target, ext, function(cx3)
			via_api(cx3, target, ext, nil, "installed", done)
		end)
		fetch_plan(cx2, plan, ext, target, "installed", done)
	end)
end

-- For the daily update check (lib/updates.luau): cb(version|nil, cx) with the newest tern-db version from the redirect of
-- /releases/latest, only when the copy in use is the downloaded one; nil otherwise and on any failure. Never the REST API.
function install.check_latest(cx, cb)
	install.resolve(cx, function(found, cx2)
		if not found or found.source ~= "downloaded" then
			cb(nil, cx2)
			return
		end
		latest_version(cx2, function(version, _fallback, err, cx3)
			if err then
				tern.log.debug("tern-db update check failed", err)
			end
			cb(version, cx3)
		end)
	end)
end

-- Set by the window half: called after a tern-db was downloaded or updated.
install.on_change = nil

-- The picker shown when there is no tern-db: one row, "Download tern-db". done(found, cx) runs once it is installed.
function install.offer(cx, done)
	platform(cx, function(target, _ext, why, cx2)
		if not target then
			cx2:toast("error", "tern-db is not installed, and there is no download for " .. why, "Build it with: cargo install --git https://github.com/" .. REPO .. " tern-db")
			return
		end
		cx2:pick({
			items = {
				{
					label = "Download tern-db",
					detail = "newest release, SHA-256 checked",
					icon = "download",
				},
			},
			placeholder = "tern-db is not installed",
			icon = "database",
			action = "download",
		}):next(function(item, _err, cx3)
			if item and cx3 then
				install.download(cx3, done)
			end
		end)
	end)
end

-- done(found, cx) with a tern-db that runs; offers the download when there is none.
function install.ensure(cx, done)
	install.resolve(cx, function(found, cx2)
		if found then
			done(found, cx2)
		else
			install.offer(cx2, done)
		end
	end)
end

-- "Update tern-db": replaces the downloaded copy when a newer release exists. A tern-db from anywhere else is the
-- user's to update.
function install.update(cx)
	install.resolve(cx, function(found, cx2)
		if not found then
			install.offer(cx2, function() end)
			return
		end
		if found.source ~= "downloaded" then
			local from = ({
				path = "on your PATH",
				cargo = "in ~/.cargo/bin",
				checkout = "built in the checkout's target/release",
			})[found.source]
			cx2:toast("info", "tern-db " .. found.version .. " is " .. from .. ", not a downloaded copy", "Update leaves it alone; update it the way you installed it.")
			return
		end
		if busy then
			cx2:toast("info", "tern-db is already downloading")
			return
		end
		busy = true
		local verb = "updated from " .. found.version
		latest_version(cx2, function(version, fallback, err, cx3)
			if err then
				busy = false
				cx3:toast("error", "Could not look up tern-db", err)
				return
			end
			if not fallback then
				local have, newest = parse_version(found.version), parse_version(version)
				if have and newest and compare(newest, have) <= 0 then
					busy = false
					cx3:toast("success", "tern-db is up to date", "Version " .. found.version)
					return
				end
			end
			platform(cx3, function(target, ext, why, cx4)
				if not target then
					busy = false
					cx4:toast("error", "No tern-db download for " .. why)
					return
				end
				if fallback then
					via_api(cx4, target, ext, found.version, verb, function() end)
					return
				end
				local plan = web_plan(target, ext, function(cx5)
					via_api(cx5, target, ext, found.version, verb, function() end)
				end)
				fetch_plan(cx4, plan, ext, target, verb, function() end)
			end)
		end)
	end)
end

return install
