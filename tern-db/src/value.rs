//! Typed cell values: what the server sent, kept apart from how it is drawn.
//!
//! NULL is its own variant, never an empty string, so row editing can tell
//! "no value" from "the empty value". [`decode`] reads the binary format of
//! the extended protocol by type; [`Value::display`] and [`Value::cell`]
//! draw a value for the results table.

use std::fmt::Write as _;
use std::net::{Ipv4Addr, Ipv6Addr};

use postgres::types::{Kind, Type};

/// One cell of a result set.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
	/// SQL NULL.
	Null,
	/// `bool`.
	Bool(bool),
	/// `int2`, `int4`, `int8`, `oid`.
	Int(i64),
	/// `float4`, `float8`.
	Float(f64),
	/// `numeric` and `money`, exact: the decimal text, never a float.
	Numeric(String),
	/// Character data (`text`, `varchar`, `char`, `name`, `xml`, enum labels).
	Text(String),
	/// `date`, `time`, `timetz`, `timestamp`, `timestamptz`, `interval`, in ISO form.
	Temporal(String),
	/// `json` and `jsonb`, compacted.
	Json(String),
	/// `bytea`.
	Bytes(Vec<u8>),
	/// Identifiers that read as text but are not prose: `uuid`, `inet`, `cidr`, `macaddr`, bit strings.
	Ident(String),
	/// An array of any depth; nested arrays are `Array` elements.
	Array(Vec<Value>),
	/// A type this client cannot read: its type name and the raw binary bytes.
	Unknown(String, Vec<u8>),
}

/// How a cell is styled in the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
	/// Muted `NULL`.
	Null,
	/// Ordinary text.
	Plain,
	/// A number: tabular figures.
	Number,
	/// An identifier, time or blob: tabular figures, never wrapped.
	Mono,
}

/// A cell as drawn: its text and how to style it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
	/// What to show.
	pub text: String,
	/// How to show it.
	pub style: Style,
}

/// Longest cell text sent to the table; longer text is cut with `…`.
pub const MAX_CELL_CHARS: usize = 400;
/// Bytes of a `bytea` shown before the cut.
pub const BYTEA_PREVIEW: usize = 24;

impl Value {
	/// The value as text: what a person would read, `NULL` for NULL.
	pub fn display(&self) -> String {
		match self {
			Self::Null => "NULL".to_owned(),
			Self::Bool(b) => b.to_string(),
			Self::Int(n) => n.to_string(),
			Self::Float(f) => float_text(*f),
			Self::Numeric(s) | Self::Text(s) | Self::Temporal(s) | Self::Json(s) | Self::Ident(s) => s.clone(),
			Self::Bytes(b) => bytea_text(b),
			Self::Array(items) => array_text(items),
			Self::Unknown(ty, raw) => format!("<{ty}> {}", bytea_text(raw)),
		}
	}

	/// The value as the table draws it.
	pub fn cell(&self) -> Cell {
		let style = match self {
			Self::Null => Style::Null,
			Self::Int(_) | Self::Float(_) | Self::Numeric(_) => Style::Number,
			Self::Temporal(_) | Self::Json(_) | Self::Bytes(_) | Self::Ident(_) | Self::Unknown(..) => Style::Mono,
			Self::Bool(_) | Self::Text(_) | Self::Array(_) => Style::Plain,
		};
		Cell { text: cut(&self.display(), MAX_CELL_CHARS), style }
	}
}

/// Cuts `s` to `max` characters, marking the cut with `…`.
fn cut(s: &str, max: usize) -> String {
	let mut chars = s.chars();
	let head: String = chars.by_ref().take(max).collect();
	if chars.next().is_some() { format!("{head}…") } else { head }
}

fn float_text(f: f64) -> String {
	if f.is_nan() {
		"NaN".to_owned()
	} else if f.is_infinite() {
		if f > 0.0 { "Infinity" } else { "-Infinity" }.to_owned()
	} else {
		f.to_string()
	}
}

/// One CSV field: quoted when it holds a comma, a quote or a line break, and when it is the empty string (so that the
/// empty string and NULL, which is nothing at all, stay different).
pub fn csv_field(v: &Value, out: &mut Vec<u8>) {
	let text = match v {
		Value::Null => return,
		Value::Bytes(b) => {
			let mut s = String::from("0x");
			for byte in b {
				s.push_str(&format!("{byte:02X}"));
			}
			s
		}
		other => other.display(),
	};
	if text.is_empty() || text.contains([',', '"', '\n', '\r']) {
		out.push(b'"');
		out.extend(text.replace('"', "\"\"").bytes());
		out.push(b'"');
	} else {
		out.extend(text.bytes());
	}
}

/// `\\x` plus hex of the first [`BYTEA_PREVIEW`] bytes, then `…` and the size when cut.
pub fn bytea_text(bytes: &[u8]) -> String {
	let mut out = String::from("\\x");
	for b in bytes.iter().take(BYTEA_PREVIEW) {
		let _ = write!(out, "{b:02x}");
	}
	if bytes.len() > BYTEA_PREVIEW {
		let _ = write!(out, "… ({} bytes)", bytes.len());
	}
	out
}

/// An array in Postgres' text form: `{1,2,NULL,"a b"}`.
pub fn array_text(items: &[Value]) -> String {
	let mut out = String::from("{");
	for (i, item) in items.iter().enumerate() {
		if i > 0 {
			out.push(',');
		}
		match item {
			Value::Null => out.push_str("NULL"),
			Value::Array(inner) => out.push_str(&array_text(inner)),
			Value::Text(s) | Value::Json(s) => out.push_str(&quote_element(s)),
			other => out.push_str(&other.display()),
		}
	}
	out.push('}');
	out
}

/// Quotes an array element the way `array_out` does.
fn quote_element(s: &str) -> String {
	let plain = !s.is_empty()
		&& !s.eq_ignore_ascii_case("null")
		&& !s.chars().any(|c| matches!(c, '{' | '}' | ',' | '"' | '\\') || c.is_whitespace());
	if plain {
		return s.to_owned();
	}
	let mut out = String::from("\"");
	for c in s.chars() {
		if c == '"' || c == '\\' {
			out.push('\\');
		}
		out.push(c);
	}
	out.push('"');
	out
}

/// Why a cell could not be read.
#[derive(Debug, thiserror::Error)]
#[error("cannot read {ty} value: {why}")]
pub struct DecodeError {
	ty: String,
	why: &'static str,
}

fn bad(ty: &Type, why: &'static str) -> DecodeError {
	DecodeError { ty: ty.name().to_owned(), why }
}

struct Reader<'a> {
	buf: &'a [u8],
	ty: &'a Type,
}

impl<'a> Reader<'a> {
	fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
		if self.buf.len() < n {
			return Err(bad(self.ty, "truncated"));
		}
		let (head, rest) = self.buf.split_at(n);
		self.buf = rest;
		Ok(head)
	}

	fn i16(&mut self) -> Result<i16, DecodeError> {
		Ok(i16::from_be_bytes(self.take(2)?.try_into().expect("2 bytes")))
	}

	fn i32(&mut self) -> Result<i32, DecodeError> {
		Ok(i32::from_be_bytes(self.take(4)?.try_into().expect("4 bytes")))
	}

	fn i64(&mut self) -> Result<i64, DecodeError> {
		Ok(i64::from_be_bytes(self.take(8)?.try_into().expect("8 bytes")))
	}
}

/// Reads one binary-format cell of type `ty`.
pub fn decode(ty: &Type, raw: &[u8]) -> Result<Value, DecodeError> {
	if let Kind::Array(elem) = ty.kind() {
		return decode_array(ty, elem, raw);
	}
	if let Kind::Domain(base) = ty.kind() {
		return decode(base, raw);
	}
	if matches!(ty.kind(), Kind::Enum(_)) {
		return text(ty, raw).map(Value::Text);
	}
	let mut r = Reader { buf: raw, ty };
	let value = match *ty {
		Type::BOOL => Value::Bool(*raw.first().ok_or_else(|| bad(ty, "truncated"))? != 0),
		Type::INT2 => Value::Int(i64::from(r.i16()?)),
		Type::INT4 => Value::Int(i64::from(r.i32()?)),
		Type::INT8 => Value::Int(r.i64()?),
		Type::OID | Type::XID | Type::CID | Type::REGPROC => Value::Int(i64::from(r.i32()? as u32)),
		Type::FLOAT4 => {
			// Widening an f32 shows float noise (0.1 as f64 is 0.10000000149…): go through its shortest decimal text.
			let f = f32::from_bits(r.i32()? as u32);
			Value::Float(f.to_string().parse().unwrap_or_else(|_| f64::from(f)))
		}
		Type::FLOAT8 => Value::Float(f64::from_bits(r.i64()? as u64)),
		Type::NUMERIC => Value::Numeric(numeric_text(&mut r)?),
		Type::MONEY => {
			let cents = r.i64()?;
			Value::Numeric(format!(
				"{}{}.{:02}",
				if cents < 0 { "-" } else { "" },
				cents.unsigned_abs() / 100,
				cents.unsigned_abs() % 100
			))
		}
		Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::XML | Type::UNKNOWN => {
			Value::Text(text(ty, raw)?)
		}
		Type::CHAR => Value::Text(raw.iter().map(|&b| char::from(b)).collect()),
		Type::BYTEA => Value::Bytes(raw.to_vec()),
		Type::JSON => Value::Json(compact_json(&text(ty, raw)?)),
		Type::JSONB => {
			let (version, body) = raw.split_first().ok_or_else(|| bad(ty, "truncated"))?;
			if *version != 1 {
				return Err(bad(ty, "unknown jsonb version"));
			}
			Value::Json(compact_json(&text(ty, body)?))
		}
		Type::DATE => Value::Temporal(date_text(r.i32()?)),
		Type::TIME => Value::Temporal(time_text(r.i64()?)),
		Type::TIMETZ => {
			let t = r.i64()?;
			let west = r.i32()?;
			Value::Temporal(format!("{}{}", time_text(t), offset_text(-i64::from(west))))
		}
		Type::TIMESTAMP => Value::Temporal(timestamp_text(r.i64()?, false)),
		Type::TIMESTAMPTZ => Value::Temporal(timestamp_text(r.i64()?, true)),
		Type::INTERVAL => {
			let micros = r.i64()?;
			let days = r.i32()?;
			let months = r.i32()?;
			Value::Temporal(interval_text(months, days, micros))
		}
		Type::UUID => {
			let b = r.take(16)?;
			Value::Ident(format!(
				"{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
				b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
			))
		}
		Type::INET | Type::CIDR => Value::Ident(inet_text(&mut r, *ty == Type::CIDR)?),
		Type::MACADDR | Type::MACADDR8 => {
			Value::Ident(raw.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"))
		}
		Type::BIT | Type::VARBIT => {
			let bits = usize::try_from(r.i32()?).map_err(|_| bad(ty, "negative length"))?;
			let bytes = r.buf;
			let mut s = String::with_capacity(bits);
			for i in 0..bits {
				let byte = bytes.get(i / 8).ok_or_else(|| bad(ty, "truncated"))?;
				s.push(if byte & (0x80 >> (i % 8)) != 0 { '1' } else { '0' });
			}
			Value::Ident(s)
		}
		_ => Value::Unknown(ty.name().to_owned(), raw.to_vec()),
	};
	Ok(value)
}

fn text(ty: &Type, raw: &[u8]) -> Result<String, DecodeError> {
	std::str::from_utf8(raw).map(str::to_owned).map_err(|_| bad(ty, "not UTF-8"))
}

fn compact_json(s: &str) -> String {
	serde_json::from_str::<serde_json::Value>(s).map_or_else(|_| s.to_owned(), |v| v.to_string())
}

fn decode_array(ty: &Type, elem: &Type, raw: &[u8]) -> Result<Value, DecodeError> {
	let mut r = Reader { buf: raw, ty };
	let ndim = r.i32()?;
	let _has_null = r.i32()?;
	let _elem_oid = r.i32()?;
	if !(0..=6).contains(&ndim) {
		return Err(bad(ty, "bad dimension count"));
	}
	let mut dims = Vec::new();
	for _ in 0..ndim {
		let len = usize::try_from(r.i32()?).map_err(|_| bad(ty, "negative length"))?;
		let _lower_bound = r.i32()?;
		dims.push(len);
	}
	fn build(r: &mut Reader<'_>, elem: &Type, dims: &[usize], ty: &Type) -> Result<Value, DecodeError> {
		let Some((&len, rest)) = dims.split_first() else {
			let n = r.i32()?;
			return if n < 0 {
				Ok(Value::Null)
			} else {
				decode(elem, r.take(usize::try_from(n).map_err(|_| bad(ty, "bad length"))?)?)
			};
		};
		let mut items = Vec::with_capacity(len.min(1 << 16));
		for _ in 0..len {
			items.push(build(r, elem, rest, ty)?);
		}
		Ok(Value::Array(items))
	}
	if dims.is_empty() {
		return Ok(Value::Array(Vec::new()));
	}
	build(&mut r, elem, &dims, ty)
}

/// `numeric` in binary: base-10000 digits with a weight and a display scale.
fn numeric_text(r: &mut Reader<'_>) -> Result<String, DecodeError> {
	let ndigits = usize::try_from(r.i16()?).map_err(|_| bad(r.ty, "negative digit count"))?;
	let weight = i32::from(r.i16()?);
	let sign = r.i16()? as u16;
	let dscale = usize::try_from(r.i16()?).map_err(|_| bad(r.ty, "negative scale"))?;
	match sign {
		0xC000 => return Ok("NaN".to_owned()),
		0xD000 => return Ok("Infinity".to_owned()),
		0xF000 => return Ok("-Infinity".to_owned()),
		0x0000 | 0x4000 => {}
		_ => return Err(bad(r.ty, "bad sign")),
	}
	let mut digits = Vec::with_capacity(ndigits);
	for _ in 0..ndigits {
		digits.push(r.i16()?);
	}
	let mut out = String::new();
	if sign == 0x4000 {
		out.push('-');
	}
	// Integer part: groups from weight down to 0.
	if weight < 0 {
		out.push('0');
	} else {
		for i in 0..=weight {
			let d = digits.get(i as usize).copied().unwrap_or(0);
			if i == 0 {
				let _ = write!(out, "{d}");
			} else {
				let _ = write!(out, "{d:04}");
			}
		}
	}
	if dscale > 0 {
		out.push('.');
		let mut frac = String::new();
		// Fractional groups start at weight -1.
		let mut idx = weight + 1;
		while frac.len() < dscale {
			let d = if idx >= 0 { digits.get(idx as usize).copied().unwrap_or(0) } else { 0 };
			let _ = write!(frac, "{d:04}");
			idx += 1;
		}
		frac.truncate(dscale);
		out.push_str(&frac);
	}
	Ok(out)
}

const USECS_PER_SEC: i64 = 1_000_000;
const USECS_PER_DAY: i64 = 86_400 * USECS_PER_SEC;

/// Days since 1970-01-01 to (year, month, day); Howard Hinnant's civil-from-days.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
	let z = z + 719_468;
	let era = z.div_euclid(146_097);
	let doe = z.rem_euclid(146_097);
	let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
	let y = yoe + era * 400;
	let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
	let mp = (5 * doy + 2) / 153;
	let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
	let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
	(if m <= 2 { y + 1 } else { y }, m, d)
}

/// A Unix time in milliseconds as UTC `(year, month, day, hour, minute, second)`.
pub fn civil_from_unix_ms(ms: u64) -> (i64, u32, u32, u32, u32, u32) {
	let secs = (ms / 1000) as i64;
	let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
	let rem = secs.rem_euclid(86_400) as u32;
	(y, m, d, rem / 3600, rem / 60 % 60, rem % 60)
}

/// Days from 2000-01-01 (Postgres' epoch) to 1970-01-01.
const PG_EPOCH_DAYS: i64 = 10_957;

fn ymd_text(year: i64, month: u32, day: u32) -> String {
	if year <= 0 { format!("{:04}-{month:02}-{day:02} BC", 1 - year) } else { format!("{year:04}-{month:02}-{day:02}") }
}

fn date_text(days: i32) -> String {
	match days {
		i32::MAX => "infinity".to_owned(),
		i32::MIN => "-infinity".to_owned(),
		d => {
			let (y, m, d) = civil_from_days(i64::from(d) + PG_EPOCH_DAYS);
			ymd_text(y, m, d)
		}
	}
}

fn time_text(micros: i64) -> String {
	let secs = micros.div_euclid(USECS_PER_SEC);
	let frac = micros.rem_euclid(USECS_PER_SEC);
	let mut out = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
	frac_text(&mut out, frac);
	out
}

/// Appends `.ffffff` without trailing zeros, or nothing for zero.
fn frac_text(out: &mut String, micros: i64) {
	if micros != 0 {
		let f = format!("{micros:06}");
		out.push('.');
		out.push_str(f.trim_end_matches('0'));
	}
}

/// `+HH:MM` (seconds east of UTC), seconds shown only when nonzero.
fn offset_text(east: i64) -> String {
	let sign = if east < 0 { '-' } else { '+' };
	let a = east.abs();
	let mut out = format!("{sign}{:02}:{:02}", a / 3600, a / 60 % 60);
	if a % 60 != 0 {
		let _ = write!(out, ":{:02}", a % 60);
	}
	out
}

fn timestamp_text(micros: i64, zoned: bool) -> String {
	match micros {
		i64::MAX => return "infinity".to_owned(),
		i64::MIN => return "-infinity".to_owned(),
		_ => {}
	}
	let days = micros.div_euclid(USECS_PER_DAY);
	let rem = micros.rem_euclid(USECS_PER_DAY);
	let (y, m, d) = civil_from_days(days + PG_EPOCH_DAYS);
	let mut out = format!("{}T{}", ymd_text(y, m, d), time_text(rem));
	if zoned {
		out.push('Z');
	}
	out
}

fn interval_text(months: i32, days: i32, micros: i64) -> String {
	let mut parts = Vec::new();
	let (years, mons) = (months / 12, months % 12);
	if years != 0 {
		parts.push(format!("{years} year{}", if years.abs() == 1 { "" } else { "s" }));
	}
	if mons != 0 {
		parts.push(format!("{mons} mon{}", if mons.abs() == 1 { "" } else { "s" }));
	}
	if days != 0 {
		parts.push(format!("{days} day{}", if days.abs() == 1 { "" } else { "s" }));
	}
	if micros != 0 || parts.is_empty() {
		let sign = if micros < 0 { "-" } else { "" };
		parts.push(format!("{sign}{}", time_text(micros.abs())));
	}
	parts.join(" ")
}

fn inet_text(r: &mut Reader<'_>, cidr: bool) -> Result<String, DecodeError> {
	let family = r.take(1)?[0];
	let bits = r.take(1)?[0];
	let _is_cidr = r.take(1)?[0];
	let n = r.take(1)?[0] as usize;
	let addr = r.take(n)?;
	let (text, max) = match (family, addr.len()) {
		(2, 4) => (Ipv4Addr::new(addr[0], addr[1], addr[2], addr[3]).to_string(), 32),
		(3, 16) => {
			let octets: [u8; 16] = addr.try_into().expect("16 bytes");
			(Ipv6Addr::from(octets).to_string(), 128)
		}
		_ => return Err(bad(r.ty, "bad address")),
	};
	Ok(if cidr || bits != max { format!("{text}/{bits}") } else { text })
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn csv_fields_quote_only_what_needs_it_and_tell_null_from_empty() {
		let mut b = Vec::new();
		for v in [
			Value::Text("plain".into()),
			Value::Null,
			Value::Text(String::new()),
			Value::Text("a,\"b\"\nc".into()),
			Value::Bytes(vec![1, 255]),
		] {
			csv_field(&v, &mut b);
			b.push(b'|');
		}
		assert_eq!(String::from_utf8(b).unwrap(), "plain||\"\"|\"a,\"\"b\"\"\nc\"|0x01FF|");
	}

	#[test]
	fn unix_milliseconds_become_civil_time() {
		assert_eq!(civil_from_unix_ms(0), (1970, 1, 1, 0, 0, 0));
		assert_eq!(civil_from_unix_ms(1_000_000_000_000), (2001, 9, 9, 1, 46, 40));
	}

	fn numeric(digits: &[i16], weight: i16, sign: u16, dscale: i16) -> Vec<u8> {
		let mut b = Vec::new();
		b.extend((digits.len() as i16).to_be_bytes());
		b.extend(weight.to_be_bytes());
		b.extend(sign.to_be_bytes());
		b.extend(dscale.to_be_bytes());
		for d in digits {
			b.extend(d.to_be_bytes());
		}
		b
	}

	fn num(digits: &[i16], weight: i16, sign: u16, dscale: i16) -> String {
		match decode(&Type::NUMERIC, &numeric(digits, weight, sign, dscale)).unwrap() {
			Value::Numeric(s) => s,
			other => panic!("{other:?}"),
		}
	}

	fn array(elem_oid: i32, dims: &[i32], elems: &[Option<&[u8]>]) -> Vec<u8> {
		let mut b = Vec::new();
		b.extend((dims.len() as i32).to_be_bytes());
		b.extend(i32::from(elems.iter().any(Option::is_none)).to_be_bytes());
		b.extend(elem_oid.to_be_bytes());
		for d in dims {
			b.extend(d.to_be_bytes());
			b.extend(1i32.to_be_bytes());
		}
		for e in elems {
			match e {
				Some(bytes) => {
					b.extend((bytes.len() as i32).to_be_bytes());
					b.extend(*bytes);
				}
				None => b.extend((-1i32).to_be_bytes()),
			}
		}
		b
	}

	#[test]
	fn null_is_not_the_empty_string() {
		let null = Value::Null;
		let empty = Value::Text(String::new());
		assert_eq!(null.display(), "NULL");
		assert_eq!(empty.display(), "");
		assert_eq!(null.cell().style, Style::Null);
		assert_eq!(empty.cell().style, Style::Plain);
		assert_ne!(null, empty);
		// The text "NULL" is a string, and draws as plain text.
		assert_eq!(Value::Text("NULL".into()).cell().style, Style::Plain);
	}

	#[test]
	fn integers_floats_and_bools_decode_and_draw_as_numbers() {
		assert_eq!(decode(&Type::INT2, &(-7i16).to_be_bytes()).unwrap(), Value::Int(-7));
		assert_eq!(decode(&Type::INT4, &2_147_483_647i32.to_be_bytes()).unwrap(), Value::Int(2_147_483_647));
		assert_eq!(decode(&Type::INT8, &i64::MIN.to_be_bytes()).unwrap(), Value::Int(i64::MIN));
		assert_eq!(decode(&Type::OID, &u32::MAX.to_be_bytes()).unwrap(), Value::Int(i64::from(u32::MAX)));
		assert_eq!(decode(&Type::BOOL, &[1]).unwrap().display(), "true");
		assert_eq!(Value::Int(5).cell().style, Style::Number);
		assert_eq!(Value::Float(1.5).cell().style, Style::Number);
		assert_eq!(Value::Bool(true).cell().style, Style::Plain);
		// float4 shows its own shortest text, not the widened float noise.
		assert_eq!(decode(&Type::FLOAT4, &0.1f32.to_bits().to_be_bytes()).unwrap().display(), "0.1");
		assert_eq!(decode(&Type::FLOAT8, &0.1f64.to_bits().to_be_bytes()).unwrap().display(), "0.1");
		assert_eq!(decode(&Type::FLOAT8, &f64::NAN.to_bits().to_be_bytes()).unwrap().display(), "NaN");
		assert_eq!(decode(&Type::FLOAT8, &f64::NEG_INFINITY.to_bits().to_be_bytes()).unwrap().display(), "-Infinity");
	}

	#[test]
	fn numeric_stays_exact() {
		assert_eq!(num(&[1234, 5678], 0, 0, 4), "1234.5678");
		assert_eq!(num(&[10], -1, 0, 3), "0.001");
		assert_eq!(num(&[1, 0, 0, 5000], 2, 0, 1), "100000000.5");
		assert_eq!(num(&[1, 2000], 1, 0, 0), "12000");
		assert_eq!(num(&[1], 1, 0, 0), "10000");
		assert_eq!(num(&[], 0, 0, 0), "0");
		assert_eq!(num(&[15, 5000], 0, 0x4000, 2), "-15.50");
		assert_eq!(num(&[], 0, 0xC000, 0), "NaN");
		assert_eq!(Value::Numeric("12.50".into()).cell().style, Style::Number);
	}

	#[test]
	fn timestamps_are_iso() {
		let ts = |micros: i64, ty: &Type| decode(ty, &micros.to_be_bytes()).unwrap().display();
		assert_eq!(ts(0, &Type::TIMESTAMP), "2000-01-01T00:00:00");
		assert_eq!(ts(86_400_000_000 + 500_000, &Type::TIMESTAMP), "2000-01-02T00:00:00.5");
		assert_eq!(ts(-1, &Type::TIMESTAMP), "1999-12-31T23:59:59.999999");
		assert_eq!(ts(59 * 86_400_000_000, &Type::TIMESTAMPTZ), "2000-02-29T00:00:00Z");
		assert_eq!(ts(i64::MAX, &Type::TIMESTAMPTZ), "infinity");
		assert_eq!(ts(i64::MIN, &Type::TIMESTAMP), "-infinity");
		assert_eq!(decode(&Type::DATE, &9132i32.to_be_bytes()).unwrap().display(), "2025-01-01");
		assert_eq!(decode(&Type::DATE, &i32::MAX.to_be_bytes()).unwrap().display(), "infinity");
		assert_eq!(
			decode(&Type::TIME, &(13 * 3_600_000_000i64 + 5_000_000).to_be_bytes()).unwrap().display(),
			"13:00:05"
		);
		assert_eq!(Value::Temporal("2000-01-01".into()).cell().style, Style::Mono);
	}

	#[test]
	fn timetz_and_intervals_read_like_postgres() {
		let mut tz = (3_600_000_000i64).to_be_bytes().to_vec();
		tz.extend((-7200i32).to_be_bytes()); // two hours east of UTC
		assert_eq!(decode(&Type::TIMETZ, &tz).unwrap().display(), "01:00:00+02:00");
		let mut iv = (4 * 3_600_000_000i64 + 5 * 60_000_000 + 6_000_000).to_be_bytes().to_vec();
		iv.extend(3i32.to_be_bytes());
		iv.extend(14i32.to_be_bytes());
		assert_eq!(decode(&Type::INTERVAL, &iv).unwrap().display(), "1 year 2 mons 3 days 04:05:06");
	}

	#[test]
	fn json_is_compact_and_jsonb_loses_its_version_byte() {
		let j = decode(&Type::JSON, br#"{ "a": 1,  "b": [1, 2] }"#).unwrap();
		assert_eq!(j.display(), r#"{"a":1,"b":[1,2]}"#);
		let mut jb = vec![1u8];
		jb.extend(br#"{"k" : null}"#);
		assert_eq!(decode(&Type::JSONB, &jb).unwrap().display(), r#"{"k":null}"#);
		// Not JSON after all: shown as sent.
		assert_eq!(decode(&Type::JSON, b"not json").unwrap().display(), "not json");
		assert_eq!(j.cell().style, Style::Mono);
	}

	#[test]
	fn bytea_shows_hex_and_is_cut() {
		assert_eq!(Value::Bytes(vec![0xde, 0xad, 0xbe, 0xef]).display(), "\\xdeadbeef");
		assert_eq!(Value::Bytes(vec![]).display(), "\\x");
		let long = Value::Bytes(vec![0xab; 100]).display();
		assert!(long.starts_with(&format!("\\x{}", "ab".repeat(BYTEA_PREVIEW))), "{long}");
		assert!(long.ends_with("… (100 bytes)"), "{long}");
		assert_eq!(Value::Bytes(vec![1]).cell().style, Style::Mono);
	}

	#[test]
	fn arrays_print_in_braces_with_nulls_and_quoting() {
		let ints = array(23, &[3], &[Some(&1i32.to_be_bytes()), None, Some(&3i32.to_be_bytes())]);
		assert_eq!(decode(&Type::INT4_ARRAY, &ints).unwrap().display(), "{1,NULL,3}");
		let texts = array(25, &[4], &[Some(b"a b"), Some(b""), Some(b"NULL"), Some(b"x")]);
		assert_eq!(decode(&Type::TEXT_ARRAY, &texts).unwrap().display(), "{\"a b\",\"\",\"NULL\",x}");
		let empty = array(23, &[], &[]);
		assert_eq!(decode(&Type::INT4_ARRAY, &empty).unwrap().display(), "{}");
		let grid = array(
			23,
			&[2, 2],
			&[
				Some(&1i32.to_be_bytes()),
				Some(&2i32.to_be_bytes()),
				Some(&3i32.to_be_bytes()),
				Some(&4i32.to_be_bytes()),
			],
		);
		assert_eq!(decode(&Type::INT4_ARRAY, &grid).unwrap().display(), "{{1,2},{3,4}}");
		assert_eq!(Value::Array(vec![]).cell().style, Style::Plain);
	}

	#[test]
	fn identifiers_read_as_text() {
		let uuid = [0x12u8, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
		assert_eq!(decode(&Type::UUID, &uuid).unwrap().display(), "12345678-9abc-def0-1122-334455667788");
		assert_eq!(decode(&Type::INET, &[2, 32, 0, 4, 10, 0, 0, 1]).unwrap().display(), "10.0.0.1");
		assert_eq!(decode(&Type::INET, &[2, 24, 0, 4, 10, 0, 0, 0]).unwrap().display(), "10.0.0.0/24");
		assert_eq!(decode(&Type::MACADDR, &[8, 0, 0x2b, 1, 2, 3]).unwrap().display(), "08:00:2b:01:02:03");
		assert_eq!(decode(&Type::VARBIT, &[0, 0, 0, 5, 0b1011_0000]).unwrap().display(), "10110");
	}

	#[test]
	fn long_text_is_cut_for_the_table_but_kept_whole_in_the_value() {
		let long = "x".repeat(MAX_CELL_CHARS + 50);
		let v = Value::Text(long.clone());
		assert_eq!(v.display(), long);
		let cell = v.cell();
		assert_eq!(cell.text.chars().count(), MAX_CELL_CHARS + 1);
		assert!(cell.text.ends_with('…'));
	}

	#[test]
	fn truncated_input_is_an_error_not_a_panic() {
		assert!(decode(&Type::INT4, &[0, 1]).is_err());
		assert!(decode(&Type::NUMERIC, &[0, 3, 0, 0]).is_err());
		assert!(decode(&Type::INT4_ARRAY, &[0, 0, 0, 1]).is_err());
	}
}
