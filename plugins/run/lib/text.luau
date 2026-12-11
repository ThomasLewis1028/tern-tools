--!nonstrict
-- Text-field arithmetic for the editor block. Strings are UTF-8 and carets are
-- byte offsets (the count of bytes before the caret, always on a character
-- boundary); the surface speaks UTF-16 code units, so the helpers convert.

local text = {}

local function valid(s: string): boolean
	return utf8.len(s) ~= nil
end

-- Length of `s` in UTF-16 code units.
function text.u16len(s: string): number
	if not valid(s) then
		return #s
	end
	local n = 0
	for _, cp in utf8.codes(s) do
		n += if cp > 0xFFFF then 2 else 1
	end
	return n
end

-- UTF-16 offset of the caret at byte offset `cursor`.
function text.to_u16(s: string, cursor: number): number
	return text.u16len(string.sub(s, 1, cursor))
end

-- Byte offset of the caret at UTF-16 offset `units` (an offset inside a
-- surrogate pair rounds down; past the end clamps).
function text.from_u16(s: string, units: number): number
	if not valid(s) then
		return math.min(units, #s)
	end
	local n = 0
	for pos, cp in utf8.codes(s) do
		local width = if cp > 0xFFFF then 2 else 1
		if n + width > units then
			return pos - 1
		end
		n += width
	end
	return #s
end

-- Caret one character left of `cursor`.
function text.prev(s: string, cursor: number): number
	if cursor <= 0 then
		return 0
	end
	if not valid(s) then
		return cursor - 1
	end
	local at = utf8.offset(s, -1, cursor + 1)
	return if at then at - 1 else cursor - 1
end

-- Caret one character right of `cursor`.
function text.next(s: string, cursor: number): number
	if cursor >= #s then
		return #s
	end
	if not valid(s) then
		return cursor + 1
	end
	local at = utf8.offset(s, 2, cursor + 1)
	return if at then at - 1 else #s
end

-- `s` with `insert` put at byte `cursor`; returns the new text and caret.
function text.insert(s: string, cursor: number, insert: string): (string, number)
	return string.sub(s, 1, cursor) .. insert .. string.sub(s, cursor + 1), cursor + #insert
end

-- `s` with bytes `from`..`to` (caret offsets, from <= to) replaced.
function text.splice(s: string, from: number, to: number, insert: string): (string, number)
	return string.sub(s, 1, from) .. insert .. string.sub(s, to + 1), from + #insert
end

-- Start (byte offset) of the line holding `cursor`.
function text.line_start(s: string, cursor: number): number
	local before = string.sub(s, 1, cursor)
	local last = 0
	for pos in string.gmatch(before, "()\n") do
		last = pos
	end
	return last
end

-- End (byte offset, before the newline) of the line holding `cursor`.
function text.line_end(s: string, cursor: number): number
	local nl = string.find(s, "\n", cursor + 1, true)
	return if nl then nl - 1 else #s
end

-- Characters between `a` and `b` (byte offsets, a <= b).
function text.chars_between(s: string, a: number, b: number): number
	local piece = string.sub(s, a + 1, b)
	return if valid(piece) then utf8.len(piece) else #piece
end

-- Byte offset `n` characters after `from`, not past `limit`.
function text.advance(s: string, from: number, n: number, limit: number): number
	local at = from
	for _ = 1, n do
		if at >= limit then
			break
		end
		at = math.min(text.next(s, at), limit)
	end
	return at
end

return text
