use std::error::Error;
use std::fmt::Write;
use std::net::{Ipv4Addr, Ipv6Addr};

use bytes::Bytes;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use compact_str::CompactString;
use rbeaver_core::{CellValue, ColumnType, UNSUPPORTED_BINARY_FALLBACK_PREFIX};
use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, Type};
use uuid::Uuid;

const MAX_FALLBACK_HEX_PREVIEW_BYTES: usize = 64;

/// Maps a PostgreSQL `Type` to RBeaver's normalized `ColumnType` and raw type name.
pub fn map_pg_type(pg_type: &Type) -> (ColumnType, CompactString) {
    let raw = CompactString::from(pg_type.name());
    let col_type = match *pg_type {
        Type::BOOL => ColumnType::Boolean,
        Type::INT2 | Type::INT4 | Type::INT8 | Type::OID => ColumnType::Integer,
        Type::FLOAT4 | Type::FLOAT8 => ColumnType::Float,
        Type::NUMERIC | Type::MONEY => ColumnType::Decimal,
        Type::JSON | Type::JSONB => ColumnType::Json,
        Type::UUID => ColumnType::Uuid,
        Type::DATE => ColumnType::Date,
        Type::TIME | Type::TIMETZ => ColumnType::Time,
        Type::TIMESTAMP => ColumnType::DateTime,
        Type::TIMESTAMPTZ => ColumnType::Timestamp,
        Type::BYTEA => ColumnType::Binary,
        Type::TEXT
        | Type::VARCHAR
        | Type::BPCHAR
        | Type::NAME
        | Type::CHAR
        | Type::XML
        | Type::INET
        | Type::CIDR
        | Type::MACADDR
        | Type::MACADDR8
        | Type::INTERVAL
        | Type::POINT
        | Type::LINE
        | Type::LSEG
        | Type::BOX
        | Type::PATH
        | Type::POLYGON
        | Type::CIRCLE
        | Type::BOOL_ARRAY
        | Type::INT2_ARRAY
        | Type::INT4_ARRAY
        | Type::INT8_ARRAY
        | Type::FLOAT4_ARRAY
        | Type::FLOAT8_ARRAY
        | Type::TEXT_ARRAY
        | Type::VARCHAR_ARRAY
        | Type::UUID_ARRAY => ColumnType::Text,
        _ => ColumnType::Unknown,
    };
    (col_type, raw)
}

/// Decodes a single column from a `tokio_postgres::Row` directly into `CellValue`.
pub fn decode_pg_cell(row: &Row, idx: usize, pg_type: &Type) -> CellValue {
    let (col_type, _) = map_pg_type(pg_type);
    match *pg_type {
        Type::BOOL => match row.try_get::<_, Option<bool>>(idx) {
            Ok(Some(v)) => CellValue::Bool(v),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::INT2 => match row.try_get::<_, Option<i16>>(idx) {
            Ok(Some(v)) => CellValue::Int(i64::from(v)),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::INT4 => match row.try_get::<_, Option<i32>>(idx) {
            Ok(Some(v)) => CellValue::Int(i64::from(v)),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::INT8 => match row.try_get::<_, Option<i64>>(idx) {
            Ok(Some(v)) => CellValue::Int(v),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::OID => match row.try_get::<_, Option<u32>>(idx) {
            Ok(Some(v)) => CellValue::Int(i64::from(v)),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::FLOAT4 => match row.try_get::<_, Option<f32>>(idx) {
            Ok(Some(v)) => CellValue::Float(f64::from(v)),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::FLOAT8 => match row.try_get::<_, Option<f64>>(idx) {
            Ok(Some(v)) => CellValue::Float(v),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::XML | Type::UNKNOWN => {
            match row.try_get::<_, Option<String>>(idx) {
                Ok(Some(s)) => CellValue::Text(CompactString::from(s)),
                Ok(None) => CellValue::Null,
                Err(_) => fallback_decode(row, idx, col_type),
            }
        }
        Type::CHAR => match row.try_get::<_, Option<i8>>(idx) {
            Ok(Some(c)) => CellValue::Text(CompactString::from((c as u8 as char).to_string())),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::UUID => match row.try_get::<_, Option<Uuid>>(idx) {
            Ok(Some(u)) => CellValue::Text(CompactString::from(u.to_string())),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::JSON | Type::JSONB => match row.try_get::<_, Option<serde_json::Value>>(idx) {
            Ok(Some(v)) => CellValue::Text(CompactString::from(v.to_string())),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::DATE => match row.try_get::<_, Option<NaiveDate>>(idx) {
            Ok(Some(d)) => CellValue::Text(CompactString::from(d.to_string())),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::TIME => match row.try_get::<_, Option<NaiveTime>>(idx) {
            Ok(Some(t)) => CellValue::Text(CompactString::from(t.to_string())),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::TIMETZ => decode_custom_text::<PgTimeTzText>(row, idx, col_type),
        Type::TIMESTAMP => match row.try_get::<_, Option<NaiveDateTime>>(idx) {
            Ok(Some(dt)) => CellValue::Text(CompactString::from(
                dt.format("%Y-%m-%d %H:%M:%S%.f").to_string(),
            )),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::TIMESTAMPTZ => match row.try_get::<_, Option<DateTime<Utc>>>(idx) {
            Ok(Some(dt)) => CellValue::Text(CompactString::from(dt.to_rfc3339())),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::INTERVAL => decode_custom_text::<PgIntervalText>(row, idx, col_type),
        Type::BYTEA => match row.try_get::<_, Option<Vec<u8>>>(idx) {
            Ok(Some(b)) => CellValue::Bytes(Bytes::from(b)),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx, col_type),
        },
        Type::NUMERIC => decode_custom_text::<PgNumericText>(row, idx, col_type),
        Type::MONEY => decode_custom_text::<PgMoneyText>(row, idx, col_type),
        Type::INET | Type::CIDR => decode_custom_text::<PgInetText>(row, idx, col_type),
        Type::MACADDR | Type::MACADDR8 => decode_custom_text::<PgMacAddrText>(row, idx, col_type),
        Type::POINT
        | Type::LINE
        | Type::LSEG
        | Type::BOX
        | Type::PATH
        | Type::POLYGON
        | Type::CIRCLE => decode_custom_text::<PgGeomText>(row, idx, col_type),
        Type::BOOL_ARRAY => format_array_cell::<bool>(row, idx, col_type),
        Type::INT2_ARRAY => format_array_cell::<i16>(row, idx, col_type),
        Type::INT4_ARRAY => format_array_cell::<i32>(row, idx, col_type),
        Type::INT8_ARRAY => format_array_cell::<i64>(row, idx, col_type),
        Type::FLOAT4_ARRAY => format_array_cell::<f32>(row, idx, col_type),
        Type::FLOAT8_ARRAY => format_array_cell::<f64>(row, idx, col_type),
        Type::TEXT_ARRAY | Type::VARCHAR_ARRAY => format_string_array_cell(row, idx, col_type),
        Type::UUID_ARRAY => format_array_cell::<Uuid>(row, idx, col_type),
        _ => fallback_decode(row, idx, col_type),
    }
}

fn decode_custom_text<T>(row: &Row, idx: usize, col_type: ColumnType) -> CellValue
where
    T: for<'a> FromSql<'a> + Into<String>,
{
    match row.try_get::<_, Option<T>>(idx) {
        Ok(Some(v)) => CellValue::Text(CompactString::from(v.into())),
        Ok(None) => CellValue::Null,
        Err(_) => fallback_decode(row, idx, col_type),
    }
}

fn format_array_cell<T>(row: &Row, idx: usize, col_type: ColumnType) -> CellValue
where
    T: for<'a> FromSql<'a> + std::fmt::Display,
{
    match row.try_get::<_, Option<Vec<Option<T>>>>(idx) {
        Ok(Some(items)) => {
            let mut out = String::from("{");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                match item {
                    Some(v) => {
                        let _ = write!(&mut out, "{v}");
                    }
                    None => out.push_str("NULL"),
                }
            }
            out.push('}');
            CellValue::Text(CompactString::from(out))
        }
        Ok(None) => CellValue::Null,
        Err(_) => fallback_decode(row, idx, col_type),
    }
}

fn format_string_array_cell(row: &Row, idx: usize, col_type: ColumnType) -> CellValue {
    match row.try_get::<_, Option<Vec<Option<String>>>>(idx) {
        Ok(Some(items)) => CellValue::Text(CompactString::from(format_pg_text_array(&items))),
        Ok(None) => CellValue::Null,
        Err(_) => fallback_decode(row, idx, col_type),
    }
}

/// Formats a PostgreSQL `text[]` / `varchar[]` array with proper PostgreSQL quoting and escaping
/// so elements containing commas, quotes, backslashes, whitespace, or `"NULL"` round-trip safely.
pub fn format_pg_text_array(items: &[Option<String>]) -> String {
    let mut out = String::from("{");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match item {
            None => out.push_str("NULL"),
            Some(s) => {
                let needs_quotes = s.is_empty()
                    || s.eq_ignore_ascii_case("NULL")
                    || s.bytes().any(|b| {
                        matches!(b, b',' | b'{' | b'}' | b'"' | b'\\') || b.is_ascii_whitespace()
                    });
                if needs_quotes {
                    out.push('"');
                    for ch in s.chars() {
                        match ch {
                            '\\' => out.push_str("\\\\"),
                            '"' => out.push_str("\\\""),
                            other => out.push(other),
                        }
                    }
                    out.push('"');
                } else {
                    out.push_str(s);
                }
            }
        }
    }
    out.push('}');
    out
}

/// Safe fallback decoder that guarantees compatibility with the target `ColumnBuffer`
/// (preventing `BufferMismatch` errors from aborting an entire query) and never emits
/// raw binary control characters or unbounded hex strings into UI text cells.
fn fallback_decode(row: &Row, idx: usize, col_type: ColumnType) -> CellValue {
    match col_type {
        ColumnType::Binary => match row.try_get::<_, Option<RawBytesFallback>>(idx) {
            Ok(Some(RawBytesFallback(bytes))) => CellValue::Bytes(bytes),
            Ok(None) | Err(_) => CellValue::Null,
        },
        ColumnType::Boolean | ColumnType::Integer | ColumnType::Float => {
            tracing::warn!(
                col_idx = idx,
                ?col_type,
                "PostgreSQL typed decode failed; substituting NULL to avoid ColumnBuffer mismatch"
            );
            CellValue::Null
        }
        _ => match row.try_get::<_, Option<RawFallback>>(idx) {
            Ok(Some(RawFallback(text))) => CellValue::Text(CompactString::from(text)),
            Ok(None) | Err(_) => CellValue::Null,
        },
    }
}

struct RawBytesFallback(Bytes);

impl<'a> FromSql<'a> for RawBytesFallback {
    fn from_sql(
        _ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn Error + Sync + Send>> {
        Ok(Self(Bytes::copy_from_slice(raw)))
    }

    fn accepts(_ty: &Type) -> bool {
        true
    }
}

/// Formats an unhandled PostgreSQL wire payload safely:
/// - Accepts clean UTF-8 text (e.g. PostgreSQL custom `ENUM` / `DOMAIN` values) without binary control bytes.
/// - Otherwise returns a bounded `[binary: <type>, N bytes] 0x...` preview so large or binary payloads
///   never corrupt UI rendering or blow up memory.
pub fn format_pg_fallback_payload(type_name: &str, raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw)
        && !s
            .bytes()
            .any(|b| b == 0 || (b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r')))
    {
        return s.to_string();
    }

    let shown = raw.len().min(MAX_FALLBACK_HEX_PREVIEW_BYTES);
    let mut out = String::with_capacity(type_name.len() + 32 + shown * 2);
    let _ = write!(
        &mut out,
        "{UNSUPPORTED_BINARY_FALLBACK_PREFIX} {type_name}, {} bytes] 0x",
        raw.len()
    );
    for b in &raw[..shown] {
        let _ = write!(&mut out, "{b:02X}");
    }
    if raw.len() > MAX_FALLBACK_HEX_PREVIEW_BYTES {
        out.push('…');
    }
    out
}

/// Catch-all `FromSql` decoder for custom/enum/unhandled PG types.
struct RawFallback(String);

impl<'a> FromSql<'a> for RawFallback {
    fn from_sql(
        ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn Error + Sync + Send>> {
        Ok(Self(format_pg_fallback_payload(ty.name(), raw)))
    }

    fn accepts(_ty: &Type) -> bool {
        true
    }
}

// -----------------------------------------------------------------------------
// Pure-Rust Binary Wire Decoders for PostgreSQL Special Types
// -----------------------------------------------------------------------------

struct PgNumericText(String);
impl From<PgNumericText> for String {
    fn from(v: PgNumericText) -> Self {
        v.0
    }
}
impl<'a> FromSql<'a> for PgNumericText {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_numeric_binary(raw)
            .map(Self)
            .ok_or_else(|| "invalid PostgreSQL binary NUMERIC payload".into())
    }
    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
    }
}

struct PgInetText(String);
impl From<PgInetText> for String {
    fn from(v: PgInetText) -> Self {
        v.0
    }
}
impl<'a> FromSql<'a> for PgInetText {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_inet_binary(raw)
            .map(Self)
            .ok_or_else(|| "invalid PostgreSQL binary INET/CIDR payload".into())
    }
    fn accepts(ty: &Type) -> bool {
        matches!(*ty, Type::INET | Type::CIDR)
    }
}

struct PgMacAddrText(String);
impl From<PgMacAddrText> for String {
    fn from(v: PgMacAddrText) -> Self {
        v.0
    }
}
impl<'a> FromSql<'a> for PgMacAddrText {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_macaddr_binary(raw)
            .map(Self)
            .ok_or_else(|| "invalid PostgreSQL binary MACADDR payload".into())
    }
    fn accepts(ty: &Type) -> bool {
        matches!(*ty, Type::MACADDR | Type::MACADDR8)
    }
}

struct PgIntervalText(String);
impl From<PgIntervalText> for String {
    fn from(v: PgIntervalText) -> Self {
        v.0
    }
}
impl<'a> FromSql<'a> for PgIntervalText {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_interval_binary(raw)
            .map(Self)
            .ok_or_else(|| "invalid PostgreSQL binary INTERVAL payload".into())
    }
    fn accepts(ty: &Type) -> bool {
        *ty == Type::INTERVAL
    }
}

struct PgTimeTzText(String);
impl From<PgTimeTzText> for String {
    fn from(v: PgTimeTzText) -> Self {
        v.0
    }
}
impl<'a> FromSql<'a> for PgTimeTzText {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_timetz_binary(raw)
            .map(Self)
            .ok_or_else(|| "invalid PostgreSQL binary TIMETZ payload".into())
    }
    fn accepts(ty: &Type) -> bool {
        *ty == Type::TIMETZ
    }
}

struct PgMoneyText(String);
impl From<PgMoneyText> for String {
    fn from(v: PgMoneyText) -> Self {
        v.0
    }
}
impl<'a> FromSql<'a> for PgMoneyText {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_money_binary(raw)
            .map(Self)
            .ok_or_else(|| "invalid PostgreSQL binary MONEY payload".into())
    }
    fn accepts(ty: &Type) -> bool {
        *ty == Type::MONEY
    }
}

struct PgGeomText(String);
impl From<PgGeomText> for String {
    fn from(v: PgGeomText) -> Self {
        v.0
    }
}
impl<'a> FromSql<'a> for PgGeomText {
    fn from_sql(ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_geometric_binary(ty, raw)
            .map(Self)
            .ok_or_else(|| "invalid PostgreSQL binary geometric payload".into())
    }
    fn accepts(ty: &Type) -> bool {
        matches!(
            *ty,
            Type::POINT
                | Type::LINE
                | Type::LSEG
                | Type::BOX
                | Type::PATH
                | Type::POLYGON
                | Type::CIRCLE
        )
    }
}

/// Decodes PostgreSQL binary `INET` / `CIDR` wire format into canonical text
/// (e.g. `192.168.1.1`, `10.0.0.0/8`, `2001:db8::1/64`).
pub fn decode_pg_inet_binary(raw: &[u8]) -> Option<String> {
    if raw.len() < 4 {
        return None;
    }
    let family = raw[0];
    let bits = raw[1];
    let is_cidr = raw[2] != 0;
    let nb = raw[3] as usize;
    if raw.len() != 4 + nb {
        return None;
    }
    match (family, nb) {
        (2, 4) if bits <= 32 => {
            let ip = Ipv4Addr::new(raw[4], raw[5], raw[6], raw[7]);
            if is_cidr || bits < 32 {
                Some(format!("{ip}/{bits}"))
            } else {
                Some(ip.to_string())
            }
        }
        (3, 16) if bits <= 128 => {
            let octets: [u8; 16] = raw[4..20].try_into().ok()?;
            let ip = Ipv6Addr::from(octets);
            if is_cidr || bits < 128 {
                Some(format!("{ip}/{bits}"))
            } else {
                Some(ip.to_string())
            }
        }
        _ => None,
    }
}

/// Decodes PostgreSQL binary `MACADDR` (6 bytes) or `MACADDR8` (8 bytes) into colon-separated hex.
pub fn decode_pg_macaddr_binary(raw: &[u8]) -> Option<String> {
    if raw.len() != 6 && raw.len() != 8 {
        return None;
    }
    let mut out = String::with_capacity(raw.len() * 3 - 1);
    for (i, b) in raw.iter().enumerate() {
        if i > 0 {
            out.push(':');
        }
        let _ = write!(&mut out, "{b:02x}");
    }
    Some(out)
}

/// Decodes PostgreSQL binary `INTERVAL` (16 bytes: `i64` usec + `i32` days + `i32` months).
pub fn decode_pg_interval_binary(raw: &[u8]) -> Option<String> {
    if raw.len() != 16 {
        return None;
    }
    let time_us = i64::from_be_bytes(raw[0..8].try_into().ok()?);
    let days = i32::from_be_bytes(raw[8..12].try_into().ok()?);
    let months = i32::from_be_bytes(raw[12..16].try_into().ok()?);

    let years = months / 12;
    let rem_months = months % 12;
    let mut parts: Vec<String> = Vec::new();
    if years != 0 {
        parts.push(format!(
            "{years} {}",
            if years.abs() == 1 { "year" } else { "years" }
        ));
    }
    if rem_months != 0 {
        parts.push(format!(
            "{rem_months} {}",
            if rem_months.abs() == 1 { "mon" } else { "mons" }
        ));
    }
    if days != 0 {
        parts.push(format!(
            "{days} {}",
            if days.abs() == 1 { "day" } else { "days" }
        ));
    }
    if time_us != 0 || parts.is_empty() {
        let sign = if time_us < 0 { "-" } else { "" };
        let abs_us = i128::from(time_us).unsigned_abs();
        let total_secs = abs_us / 1_000_000;
        let rem_us = (abs_us % 1_000_000) as u32;
        let hours = total_secs / 3600;
        let mins = (total_secs % 3600) / 60;
        let secs = total_secs % 60;
        if rem_us > 0 {
            let frac = format!("{rem_us:06}");
            let trimmed = frac.trim_end_matches('0');
            parts.push(format!("{sign}{hours:02}:{mins:02}:{secs:02}.{trimmed}"));
        } else {
            parts.push(format!("{sign}{hours:02}:{mins:02}:{secs:02}"));
        }
    }
    Some(parts.join(" "))
}

/// Decodes PostgreSQL binary `TIMETZ` (12 bytes: `i64` usec since midnight + `i32` tz seconds west of UTC).
pub fn decode_pg_timetz_binary(raw: &[u8]) -> Option<String> {
    if raw.len() != 12 {
        return None;
    }
    let time_us = i64::from_be_bytes(raw[0..8].try_into().ok()?);
    let tz_west_secs = i32::from_be_bytes(raw[8..12].try_into().ok()?);
    if time_us < 0 {
        return None;
    }
    let total_secs = (time_us as u64) / 1_000_000;
    let rem_us = ((time_us as u64) % 1_000_000) as u32;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;

    // PG stores timezone offset as seconds WEST of UTC; ISO-8601 is EAST of UTC.
    let iso_offset = -i64::from(tz_west_secs);
    let sign = if iso_offset >= 0 { '+' } else { '-' };
    let abs_off = iso_offset.unsigned_abs();
    let oh = abs_off / 3600;
    let om = (abs_off % 3600) / 60;
    let os = abs_off % 60;

    let mut out = format!("{hours:02}:{mins:02}:{secs:02}");
    if rem_us > 0 {
        let frac = format!("{rem_us:06}");
        let trimmed = frac.trim_end_matches('0');
        let _ = write!(&mut out, ".{trimmed}");
    }
    if os > 0 {
        let _ = write!(&mut out, "{sign}{oh:02}:{om:02}:{os:02}");
    } else {
        let _ = write!(&mut out, "{sign}{oh:02}:{om:02}");
    }
    Some(out)
}

/// Decodes PostgreSQL binary `MONEY` (8-byte signed integer cents) into exact decimal text.
pub fn decode_pg_money_binary(raw: &[u8]) -> Option<String> {
    if raw.len() != 8 {
        return None;
    }
    let cents = i64::from_be_bytes(raw[0..8].try_into().ok()?);
    let sign = if cents < 0 { "-" } else { "" };
    let abs = i128::from(cents).unsigned_abs();
    let whole = abs / 100;
    let frac = abs % 100;
    Some(format!("{sign}{whole}.{frac:02}"))
}

fn read_be_f64(raw: &[u8], offset: usize) -> Option<f64> {
    let slice: [u8; 8] = raw.get(offset..offset + 8)?.try_into().ok()?;
    Some(f64::from_be_bytes(slice))
}

fn format_pg_points_list(raw: &[u8], offset: usize, count: usize) -> Option<String> {
    let needed = count.checked_mul(16)?.checked_add(offset)?;
    if raw.len() != needed {
        return None;
    }
    let mut out = String::with_capacity(count.saturating_mul(16));
    for i in 0..count {
        if i > 0 {
            out.push(',');
        }
        let base = offset + i * 16;
        let x = read_be_f64(raw, base)?;
        let y = read_be_f64(raw, base + 8)?;
        let _ = write!(&mut out, "({x},{y})");
    }
    Some(out)
}

/// Decodes PostgreSQL binary geometric types (`point`, `line`, `lseg`, `box`, `path`, `polygon`, `circle`).
pub fn decode_pg_geometric_binary(ty: &Type, raw: &[u8]) -> Option<String> {
    match *ty {
        Type::POINT => {
            if raw.len() != 16 {
                return None;
            }
            let x = read_be_f64(raw, 0)?;
            let y = read_be_f64(raw, 8)?;
            Some(format!("({x},{y})"))
        }
        Type::LINE => {
            if raw.len() != 24 {
                return None;
            }
            let a = read_be_f64(raw, 0)?;
            let b = read_be_f64(raw, 8)?;
            let c = read_be_f64(raw, 16)?;
            Some(format!("{{{a},{b},{c}}}"))
        }
        Type::LSEG => {
            if raw.len() != 32 {
                return None;
            }
            let x1 = read_be_f64(raw, 0)?;
            let y1 = read_be_f64(raw, 8)?;
            let x2 = read_be_f64(raw, 16)?;
            let y2 = read_be_f64(raw, 24)?;
            Some(format!("[({x1},{y1}),({x2},{y2})]"))
        }
        Type::BOX => {
            if raw.len() != 32 {
                return None;
            }
            let x1 = read_be_f64(raw, 0)?;
            let y1 = read_be_f64(raw, 8)?;
            let x2 = read_be_f64(raw, 16)?;
            let y2 = read_be_f64(raw, 24)?;
            Some(format!("({x1},{y1}),({x2},{y2})"))
        }
        Type::CIRCLE => {
            if raw.len() != 24 {
                return None;
            }
            let x = read_be_f64(raw, 0)?;
            let y = read_be_f64(raw, 8)?;
            let r = read_be_f64(raw, 16)?;
            Some(format!("<({x},{y}),{r}>"))
        }
        Type::PATH => {
            if raw.len() < 5 {
                return None;
            }
            let closed = raw[0] != 0;
            let npts = i32::from_be_bytes(raw[1..5].try_into().ok()?);
            if npts < 0 {
                return None;
            }
            let pts = format_pg_points_list(raw, 5, npts as usize)?;
            if closed {
                Some(format!("({pts})"))
            } else {
                Some(format!("[{pts}]"))
            }
        }
        Type::POLYGON => {
            if raw.len() < 4 {
                return None;
            }
            let npts = i32::from_be_bytes(raw[0..4].try_into().ok()?);
            if npts < 0 {
                return None;
            }
            let pts = format_pg_points_list(raw, 4, npts as usize)?;
            Some(format!("({pts})"))
        }
        _ => None,
    }
}

/// Decodes PostgreSQL's base-10000 binary `NUMERIC` representation into a canonical decimal string.
pub fn decode_pg_numeric_binary(raw: &[u8]) -> Option<String> {
    if raw.len() < 8 {
        return None;
    }
    let ndigits = i16::from_be_bytes([raw[0], raw[1]]) as usize;
    let weight = i16::from_be_bytes([raw[2], raw[3]]);
    let sign = u16::from_be_bytes([raw[4], raw[5]]);
    let dscale = u16::from_be_bytes([raw[6], raw[7]]) as usize;

    match sign {
        0xC000 => return Some("NaN".to_string()),
        0xD000 => return Some("Infinity".to_string()),
        0xF000 => return Some("-Infinity".to_string()),
        0x0000 | 0x4000 => {}
        _ => return None,
    }

    if raw.len() < 8 + ndigits * 2 {
        return None;
    }

    let mut digits = Vec::with_capacity(ndigits);
    for i in 0..ndigits {
        let off = 8 + i * 2;
        digits.push(i16::from_be_bytes([raw[off], raw[off + 1]]));
    }

    let mut out = String::new();
    if sign == 0x4000 {
        out.push('-');
    }

    if ndigits == 0 {
        out.push('0');
        if dscale > 0 {
            out.push('.');
            for _ in 0..dscale {
                out.push('0');
            }
        }
        return Some(out);
    }

    // Integer part: groups from index 0..=weight
    if weight < 0 {
        out.push('0');
    } else {
        let int_groups = (weight as usize) + 1;
        for g in 0..int_groups {
            let val = digits.get(g).copied().unwrap_or(0);
            if g == 0 {
                let _ = write!(&mut out, "{val}");
            } else {
                let _ = write!(&mut out, "{val:04}");
            }
        }
    }

    // Fractional part: `dscale` decimal digits after '.'
    if dscale > 0 {
        out.push('.');
        let mut frac = String::with_capacity(dscale + 4);
        if weight < -1 {
            let leading_zero_groups = (-weight - 1) as usize;
            for _ in 0..leading_zero_groups {
                frac.push_str("0000");
                if frac.len() >= dscale {
                    break;
                }
            }
        }
        let start_idx = if weight < 0 { 0 } else { (weight as usize) + 1 };
        for &d in digits.iter().skip(start_idx) {
            if frac.len() >= dscale {
                break;
            }
            let _ = write!(&mut frac, "{d:04}");
        }
        while frac.len() < dscale {
            frac.push('0');
        }
        frac.truncate(dscale);
        out.push_str(&frac);
    }

    Some(out)
}
