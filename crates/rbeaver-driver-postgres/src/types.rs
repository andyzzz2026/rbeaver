use std::error::Error;
use std::fmt::Write;

use bytes::Bytes;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use compact_str::CompactString;
use rbeaver_core::{CellValue, ColumnType};
use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, Type};
use uuid::Uuid;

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
        | Type::INTERVAL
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
    match *pg_type {
        Type::BOOL => match row.try_get::<_, Option<bool>>(idx) {
            Ok(Some(v)) => CellValue::Bool(v),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::INT2 => match row.try_get::<_, Option<i16>>(idx) {
            Ok(Some(v)) => CellValue::Int(i64::from(v)),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::INT4 => match row.try_get::<_, Option<i32>>(idx) {
            Ok(Some(v)) => CellValue::Int(i64::from(v)),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::INT8 => match row.try_get::<_, Option<i64>>(idx) {
            Ok(Some(v)) => CellValue::Int(v),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::OID => match row.try_get::<_, Option<u32>>(idx) {
            Ok(Some(v)) => CellValue::Int(i64::from(v)),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::FLOAT4 => match row.try_get::<_, Option<f32>>(idx) {
            Ok(Some(v)) => CellValue::Float(f64::from(v)),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::FLOAT8 => match row.try_get::<_, Option<f64>>(idx) {
            Ok(Some(v)) => CellValue::Float(v),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::XML | Type::UNKNOWN => {
            match row.try_get::<_, Option<String>>(idx) {
                Ok(Some(s)) => CellValue::Text(CompactString::from(s)),
                Ok(None) => CellValue::Null,
                Err(_) => fallback_decode(row, idx),
            }
        }
        Type::CHAR => match row.try_get::<_, Option<i8>>(idx) {
            Ok(Some(c)) => CellValue::Text(CompactString::from((c as u8 as char).to_string())),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::UUID => match row.try_get::<_, Option<Uuid>>(idx) {
            Ok(Some(u)) => CellValue::Text(CompactString::from(u.to_string())),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::JSON | Type::JSONB => match row.try_get::<_, Option<serde_json::Value>>(idx) {
            Ok(Some(v)) => CellValue::Text(CompactString::from(v.to_string())),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::DATE => match row.try_get::<_, Option<NaiveDate>>(idx) {
            Ok(Some(d)) => CellValue::Text(CompactString::from(d.to_string())),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::TIME => match row.try_get::<_, Option<NaiveTime>>(idx) {
            Ok(Some(t)) => CellValue::Text(CompactString::from(t.to_string())),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::TIMESTAMP => match row.try_get::<_, Option<NaiveDateTime>>(idx) {
            Ok(Some(dt)) => CellValue::Text(CompactString::from(
                dt.format("%Y-%m-%d %H:%M:%S%.f").to_string(),
            )),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::TIMESTAMPTZ => match row.try_get::<_, Option<DateTime<Utc>>>(idx) {
            Ok(Some(dt)) => CellValue::Text(CompactString::from(dt.to_rfc3339())),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::BYTEA => match row.try_get::<_, Option<Vec<u8>>>(idx) {
            Ok(Some(b)) => CellValue::Bytes(Bytes::from(b)),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::NUMERIC => match row.try_get::<_, Option<PgNumericText>>(idx) {
            Ok(Some(n)) => CellValue::Text(CompactString::from(n.0)),
            Ok(None) => CellValue::Null,
            Err(_) => fallback_decode(row, idx),
        },
        Type::BOOL_ARRAY => format_array_cell::<bool>(row, idx),
        Type::INT2_ARRAY => format_array_cell::<i16>(row, idx),
        Type::INT4_ARRAY => format_array_cell::<i32>(row, idx),
        Type::INT8_ARRAY => format_array_cell::<i64>(row, idx),
        Type::FLOAT4_ARRAY => format_array_cell::<f32>(row, idx),
        Type::FLOAT8_ARRAY => format_array_cell::<f64>(row, idx),
        Type::TEXT_ARRAY | Type::VARCHAR_ARRAY => format_array_cell::<String>(row, idx),
        Type::UUID_ARRAY => format_array_cell::<Uuid>(row, idx),
        _ => fallback_decode(row, idx),
    }
}

fn format_array_cell<T>(row: &Row, idx: usize) -> CellValue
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
        Err(_) => fallback_decode(row, idx),
    }
}

fn fallback_decode(row: &Row, idx: usize) -> CellValue {
    match row.try_get::<_, Option<RawFallback>>(idx) {
        Ok(Some(RawFallback(text))) => CellValue::Text(CompactString::from(text)),
        Ok(None) | Err(_) => CellValue::Null,
    }
}

/// Catch-all `FromSql` decoder for custom/enum/unhandled PG types.
struct RawFallback(String);

impl<'a> FromSql<'a> for RawFallback {
    fn from_sql(
        _ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn Error + Sync + Send>> {
        if let Ok(s) = std::str::from_utf8(raw) {
            Ok(Self(s.to_string()))
        } else {
            let mut hex = String::with_capacity(2 + raw.len() * 2);
            hex.push_str("0x");
            for b in raw {
                let _ = write!(&mut hex, "{b:02X}");
            }
            Ok(Self(hex))
        }
    }

    fn accepts(_ty: &Type) -> bool {
        true
    }
}

/// Pure-Rust decoder for PostgreSQL binary `NUMERIC` wire format into exact decimal text.
struct PgNumericText(String);

impl<'a> FromSql<'a> for PgNumericText {
    fn from_sql(
        _ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_numeric_binary(raw)
            .map(Self)
            .ok_or_else(|| "invalid PostgreSQL binary NUMERIC payload".into())
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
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
