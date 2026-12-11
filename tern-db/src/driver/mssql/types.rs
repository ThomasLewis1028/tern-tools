//! SQL Server values: tiberius' `ColumnData` read into the engine-neutral [`Value`], and its column types named
//! and classified for the table.

use tiberius::{Column, ColumnData, ColumnType};

use crate::driver::{ColumnKind, ColumnMeta};
use crate::value::Value;

/// A result column as the table needs it. The type name is the engine's own (`nvarchar`, `datetime2`); the stream
/// does not say length or precision, so those appear only when the column was described (DEC-033).
pub fn column_meta(c: &Column) -> ColumnMeta {
	let ty = c.column_type();
	ColumnMeta {
		name: c.name().to_owned(),
		type_name: type_name(ty).to_owned(),
		kind: column_kind(ty),
		table_oid: None,
		column_id: None,
	}
}

fn type_name(t: ColumnType) -> &'static str {
	match t {
		ColumnType::Null => "null",
		ColumnType::Bit | ColumnType::Bitn => "bit",
		ColumnType::Int1 => "tinyint",
		ColumnType::Int2 => "smallint",
		ColumnType::Int4 | ColumnType::Intn => "int",
		ColumnType::Int8 => "bigint",
		ColumnType::Datetime4 => "smalldatetime",
		ColumnType::Float4 => "real",
		ColumnType::Float8 | ColumnType::Floatn => "float",
		ColumnType::Money => "money",
		ColumnType::Money4 => "smallmoney",
		ColumnType::Datetime | ColumnType::Datetimen => "datetime",
		ColumnType::Guid => "uniqueidentifier",
		ColumnType::Decimaln => "decimal",
		ColumnType::Numericn => "numeric",
		ColumnType::Daten => "date",
		ColumnType::Timen => "time",
		ColumnType::Datetime2 => "datetime2",
		ColumnType::DatetimeOffsetn => "datetimeoffset",
		ColumnType::BigVarBin => "varbinary",
		ColumnType::BigVarChar => "varchar",
		ColumnType::BigBinary => "binary",
		ColumnType::BigChar => "char",
		ColumnType::NVarchar => "nvarchar",
		ColumnType::NChar => "nchar",
		ColumnType::Xml => "xml",
		ColumnType::Udt => "udt",
		ColumnType::Text => "text",
		ColumnType::Image => "image",
		ColumnType::NText => "ntext",
		ColumnType::SSVariant => "sql_variant",
	}
}

fn column_kind(t: ColumnType) -> ColumnKind {
	match t {
		ColumnType::Int1
		| ColumnType::Int2
		| ColumnType::Int4
		| ColumnType::Int8
		| ColumnType::Intn
		| ColumnType::Float4
		| ColumnType::Float8
		| ColumnType::Floatn
		| ColumnType::Money
		| ColumnType::Money4
		| ColumnType::Decimaln
		| ColumnType::Numericn => ColumnKind::Number,
		ColumnType::Datetime4
		| ColumnType::Datetime
		| ColumnType::Datetimen
		| ColumnType::Daten
		| ColumnType::Timen
		| ColumnType::Datetime2
		| ColumnType::DatetimeOffsetn => ColumnKind::Temporal,
		ColumnType::BigVarBin | ColumnType::BigBinary | ColumnType::Image => ColumnKind::Binary,
		ColumnType::Guid => ColumnKind::Ident,
		_ => ColumnKind::Text,
	}
}

/// One cell.
pub fn value(data: ColumnData<'_>) -> Value {
	match data {
		ColumnData::U8(v) => v.map_or(Value::Null, |n| Value::Int(i64::from(n))),
		ColumnData::I16(v) => v.map_or(Value::Null, |n| Value::Int(i64::from(n))),
		ColumnData::I32(v) => v.map_or(Value::Null, |n| Value::Int(i64::from(n))),
		ColumnData::I64(v) => v.map_or(Value::Null, Value::Int),
		// A `real` shown with the digits that identify it, not those of its widening to `f64`.
		ColumnData::F32(v) => v.map_or(Value::Null, |f| Value::Float(f.to_string().parse().unwrap_or(f64::from(f)))),
		ColumnData::F64(v) => v.map_or(Value::Null, Value::Float),
		ColumnData::Bit(v) => v.map_or(Value::Null, Value::Bool),
		ColumnData::String(v) => v.map_or(Value::Null, |s| Value::Text(s.into_owned())),
		ColumnData::Guid(v) => v.map_or(Value::Null, |g| Value::Ident(g.hyphenated().to_string().to_uppercase())),
		ColumnData::Binary(v) => v.map_or(Value::Null, |b| Value::Bytes(b.into_owned())),
		ColumnData::Numeric(v) => v.map_or(Value::Null, |n| Value::Numeric(n.to_string())),
		ColumnData::Xml(v) => v.map_or(Value::Null, |x| Value::Text(x.into_owned().into_string())),
		ColumnData::DateTime(v) => v.map_or(Value::Null, |d| {
			let millis = u64::from(d.seconds_fragments()) * 10 / 3;
			temporal(civil(i64::from(d.days()) + DAYS_1900), clock(millis / 1000, Some((millis % 1000 * 1_000_000, 3))))
		}),
		ColumnData::SmallDateTime(v) => v.map_or(Value::Null, |d| {
			let minutes = u64::from(d.seconds_fragments());
			temporal(civil(i64::from(d.days()) + DAYS_1900), clock(minutes * 60, None))
		}),
		ColumnData::Time(v) => v.map_or(Value::Null, |t| Value::Temporal(time_text(t.increments(), t.scale()))),
		ColumnData::Date(v) => v.map_or(Value::Null, |d| Value::Temporal(civil(i64::from(d.days()) - DAYS_TO_UNIX))),
		ColumnData::DateTime2(v) => v.map_or(Value::Null, |d| {
			Value::Temporal(format!(
				"{} {}",
				civil(i64::from(d.date().days()) - DAYS_TO_UNIX),
				time_text(d.time().increments(), d.time().scale())
			))
		}),
		ColumnData::DateTimeOffset(v) => v.map_or(Value::Null, |d| Value::Temporal(offset_text(d))),
	}
}

/// Days from 1970-01-01 back to 1900-01-01 (negative: 1900 is before 1970), as an offset to add to a day count
/// since 1900 to get one since 1970.
const DAYS_1900: i64 = -25_567;
/// Days between 0001-01-01 and 1970-01-01.
const DAYS_TO_UNIX: i64 = 719_162;

fn temporal(date: String, time: String) -> Value {
	Value::Temporal(format!("{date} {time}"))
}

/// `yyyy-mm-dd` for a count of days since 1970-01-01.
fn civil(days: i64) -> String {
	let (y, m, d) = civil_from_days(days);
	format!("{y:04}-{m:02}-{d:02}")
}

/// Howard Hinnant's days-to-civil: the proleptic Gregorian date of a day count since 1970-01-01.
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

/// `hh:mm:ss`, with `.fraction` when `fraction` is `(nanoseconds, digits)`.
fn clock(seconds: u64, fraction: Option<(u64, usize)>) -> String {
	let base = format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60);
	match fraction {
		Some((nanos, digits)) if digits > 0 => {
			let text = format!("{nanos:09}");
			format!("{base}.{}", &text[..digits])
		}
		_ => base,
	}
}

/// A `time(scale)` from its count of 10^-scale second increments.
fn time_text(increments: u64, scale: u8) -> String {
	let scale = scale.min(7);
	let per_second = 10u64.pow(u32::from(scale));
	let seconds = increments / per_second;
	let frac = increments % per_second;
	let nanos = frac * 10u64.pow(9 - u32::from(scale));
	clock(seconds, Some((nanos, scale as usize)))
}

/// A `datetimeoffset`: the stored time is UTC, shown in its own offset.
fn offset_text(d: tiberius::time::DateTimeOffset) -> String {
	let utc = d.datetime2();
	let per_second = 10u64.pow(u32::from(utc.time().scale().min(7)));
	let secs = (utc.time().increments() / per_second) as i64 + i64::from(d.offset()) * 60;
	let days = i64::from(utc.date().days()) - DAYS_TO_UNIX + secs.div_euclid(86_400);
	let secs = secs.rem_euclid(86_400) as u64;
	let scale = utc.time().scale().min(7);
	let frac = utc.time().increments() % per_second;
	let nanos = frac * 10u64.pow(9 - u32::from(scale));
	let off = d.offset();
	format!(
		"{} {} {}{:02}:{:02}",
		civil(days),
		clock(secs, Some((nanos, scale as usize))),
		if off < 0 { '-' } else { '+' },
		off.abs() / 60,
		off.abs() % 60
	)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn civil_dates_round_trip_known_days() {
		assert_eq!(civil(0), "1970-01-01");
		assert_eq!(civil(DAYS_1900), "1900-01-01");
		assert_eq!(civil(19_701), "2023-12-10");
		assert_eq!(civil(-DAYS_TO_UNIX), "0001-01-01");
		assert_eq!(civil(11_016), "2000-02-29");
	}

	#[test]
	fn times_carry_their_scale() {
		assert_eq!(time_text(0, 0), "00:00:00");
		assert_eq!(time_text(13 * 3600 * 10_000_000 + 45 * 600_000_000, 7), "13:45:00.0000000");
		assert_eq!(time_text(12_345, 3), "00:00:12.345");
	}

	#[test]
	fn datetimes_and_offsets_read_like_the_server_prints_them() {
		use tiberius::time::{Date, DateTime, DateTime2, SmallDateTime, Time};
		// 2026-12-10 13:45:30.500 as a legacy datetime (1/300 s ticks).
		let days_1900_to_2026_12_10 = 46_364;
		let frag = (13 * 3600 + 45 * 60 + 30) * 300 + 150;
		assert_eq!(
			value(ColumnData::DateTime(Some(DateTime::new(days_1900_to_2026_12_10, frag)))),
			Value::Temporal("2026-12-10 13:45:30.500".into())
		);
		assert_eq!(
			value(ColumnData::SmallDateTime(Some(SmallDateTime::new(46_364, 13 * 60 + 45)))),
			Value::Temporal("2026-12-10 13:45:00".into())
		);
		let dt2 = DateTime2::new(Date::new(738_614), Time::new(0, 0));
		assert_eq!(value(ColumnData::DateTime2(Some(dt2))), Value::Temporal("2023-04-05 00:00:00".into()));
	}
}
