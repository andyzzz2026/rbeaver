use bytes::Bytes;
use compact_str::CompactString;
use mysql_async::consts::{ColumnFlags, ColumnType as MySqlColType};
use mysql_async::{Column, Value};
use rbeaver_core::{CellValue, ColumnMeta, ColumnType};

/// Maps a MySQL/MariaDB wire column type + flags to RBeaver's normalized `ColumnType`
/// and a human-readable raw type name.
pub fn map_mysql_column_type(
    col_type: MySqlColType,
    flags: ColumnFlags,
) -> (ColumnType, CompactString) {
    let is_unsigned = flags.contains(ColumnFlags::UNSIGNED_FLAG);
    let is_binary = flags.contains(ColumnFlags::BINARY_FLAG);

    match col_type {
        MySqlColType::MYSQL_TYPE_TINY => {
            let raw = if is_unsigned {
                "TINYINT UNSIGNED"
            } else {
                "TINYINT"
            };
            (ColumnType::Integer, CompactString::const_new(raw))
        }
        MySqlColType::MYSQL_TYPE_SHORT => {
            let raw = if is_unsigned {
                "SMALLINT UNSIGNED"
            } else {
                "SMALLINT"
            };
            (ColumnType::Integer, CompactString::const_new(raw))
        }
        MySqlColType::MYSQL_TYPE_INT24 => {
            let raw = if is_unsigned {
                "MEDIUMINT UNSIGNED"
            } else {
                "MEDIUMINT"
            };
            (ColumnType::Integer, CompactString::const_new(raw))
        }
        MySqlColType::MYSQL_TYPE_LONG => {
            let raw = if is_unsigned { "INT UNSIGNED" } else { "INT" };
            (ColumnType::Integer, CompactString::const_new(raw))
        }
        MySqlColType::MYSQL_TYPE_LONGLONG => {
            if is_unsigned {
                // Store UNSIGNED BIGINT as Text/Decimal buffer so values > i64::MAX never overflow.
                (
                    ColumnType::Decimal,
                    CompactString::const_new("BIGINT UNSIGNED"),
                )
            } else {
                (ColumnType::Integer, CompactString::const_new("BIGINT"))
            }
        }
        MySqlColType::MYSQL_TYPE_YEAR => (ColumnType::Integer, CompactString::const_new("YEAR")),
        MySqlColType::MYSQL_TYPE_FLOAT => (ColumnType::Float, CompactString::const_new("FLOAT")),
        MySqlColType::MYSQL_TYPE_DOUBLE => (ColumnType::Float, CompactString::const_new("DOUBLE")),
        MySqlColType::MYSQL_TYPE_DECIMAL | MySqlColType::MYSQL_TYPE_NEWDECIMAL => {
            (ColumnType::Decimal, CompactString::const_new("DECIMAL"))
        }
        MySqlColType::MYSQL_TYPE_DATE | MySqlColType::MYSQL_TYPE_NEWDATE => {
            (ColumnType::Date, CompactString::const_new("DATE"))
        }
        MySqlColType::MYSQL_TYPE_TIME | MySqlColType::MYSQL_TYPE_TIME2 => {
            (ColumnType::Time, CompactString::const_new("TIME"))
        }
        MySqlColType::MYSQL_TYPE_DATETIME | MySqlColType::MYSQL_TYPE_DATETIME2 => {
            (ColumnType::DateTime, CompactString::const_new("DATETIME"))
        }
        MySqlColType::MYSQL_TYPE_TIMESTAMP | MySqlColType::MYSQL_TYPE_TIMESTAMP2 => (
            ColumnType::Timestamp,
            CompactString::const_new("TIMESTAMP"),
        ),
        MySqlColType::MYSQL_TYPE_JSON => (ColumnType::Json, CompactString::const_new("JSON")),
        MySqlColType::MYSQL_TYPE_BIT => (ColumnType::Binary, CompactString::const_new("BIT")),
        MySqlColType::MYSQL_TYPE_TINY_BLOB
        | MySqlColType::MYSQL_TYPE_MEDIUM_BLOB
        | MySqlColType::MYSQL_TYPE_LONG_BLOB
        | MySqlColType::MYSQL_TYPE_BLOB => {
            if is_binary {
                (ColumnType::Binary, CompactString::const_new("BLOB"))
            } else {
                (ColumnType::Text, CompactString::const_new("TEXT"))
            }
        }
        MySqlColType::MYSQL_TYPE_VARCHAR | MySqlColType::MYSQL_TYPE_VAR_STRING => {
            if is_binary {
                (ColumnType::Binary, CompactString::const_new("VARBINARY"))
            } else {
                (ColumnType::Text, CompactString::const_new("VARCHAR"))
            }
        }
        MySqlColType::MYSQL_TYPE_STRING => {
            if is_binary {
                (ColumnType::Binary, CompactString::const_new("BINARY"))
            } else {
                (ColumnType::Text, CompactString::const_new("CHAR"))
            }
        }
        MySqlColType::MYSQL_TYPE_ENUM => (ColumnType::Text, CompactString::const_new("ENUM")),
        MySqlColType::MYSQL_TYPE_SET => (ColumnType::Text, CompactString::const_new("SET")),
        MySqlColType::MYSQL_TYPE_GEOMETRY => {
            (ColumnType::Binary, CompactString::const_new("GEOMETRY"))
        }
        MySqlColType::MYSQL_TYPE_NULL => (ColumnType::Unknown, CompactString::const_new("NULL")),
        other => (
            ColumnType::Unknown,
            CompactString::from(format!("{other:?}")),
        ),
    }
}

/// Converts a `mysql_async::Column` into `rbeaver_core::ColumnMeta`, preserving
/// `org_name` and `org_table` for server-side sorting and inline grid editing.
pub fn column_to_meta(col: &Column) -> ColumnMeta {
    let flags = col.flags();
    let (data_type, raw_type_name) = map_mysql_column_type(col.column_type(), flags);

    let name = CompactString::from(col.name_str().as_ref());
    let org_name = col.org_name_str();
    let original_name = if org_name.is_empty() {
        None
    } else {
        Some(CompactString::from(org_name.as_ref()))
    };

    let org_table = col.org_table_str();
    let source_table = if !org_table.is_empty() {
        Some(CompactString::from(org_table.as_ref()))
    } else {
        let tbl = col.table_str();
        if tbl.is_empty() {
            None
        } else {
            Some(CompactString::from(tbl.as_ref()))
        }
    };

    let schema = col.schema_str();
    let source_schema = if schema.is_empty() {
        None
    } else {
        Some(CompactString::from(schema.as_ref()))
    };

    ColumnMeta {
        name,
        original_name,
        source_table,
        source_schema,
        data_type,
        raw_type_name,
        is_primary_key: flags.contains(ColumnFlags::PRI_KEY_FLAG),
        nullable: !flags.contains(ColumnFlags::NOT_NULL_FLAG),
    }
}

/// Converts a `mysql_async::Value` to a `CellValue` matching the target `ColumnType`.
pub fn mysql_value_to_cell(value: Value, target_type: ColumnType) -> CellValue {
    match value {
        Value::NULL => CellValue::Null,
        Value::Int(i) => match target_type {
            ColumnType::Integer => CellValue::Int(i),
            ColumnType::Float => CellValue::Float(i as f64),
            ColumnType::Boolean => CellValue::Bool(i != 0),
            ColumnType::Binary => CellValue::Bytes(Bytes::from(i.to_be_bytes().to_vec())),
            _ => CellValue::Text(CompactString::from(i.to_string())),
        },
        Value::UInt(u) => match target_type {
            ColumnType::Integer => match i64::try_from(u) {
                Ok(i) => CellValue::Int(i),
                Err(_) => CellValue::Text(CompactString::from(u.to_string())),
            },
            ColumnType::Float => CellValue::Float(u as f64),
            ColumnType::Boolean => CellValue::Bool(u != 0),
            ColumnType::Binary => CellValue::Bytes(Bytes::from(u.to_be_bytes().to_vec())),
            _ => CellValue::Text(CompactString::from(u.to_string())),
        },
        Value::Float(f) => match target_type {
            ColumnType::Float => CellValue::Float(f64::from(f)),
            _ => CellValue::Text(CompactString::from(f.to_string())),
        },
        Value::Double(d) => match target_type {
            ColumnType::Float => CellValue::Float(d),
            _ => CellValue::Text(CompactString::from(d.to_string())),
        },
        Value::Bytes(bytes) => {
            if matches!(target_type, ColumnType::Binary) {
                return CellValue::Bytes(Bytes::from(bytes));
            }
            // Text protocol queries (`query_iter`) return numbers as ASCII bytes!
            if let Ok(s) = std::str::from_utf8(&bytes) {
                match target_type {
                    ColumnType::Integer => {
                        if let Ok(i) = s.parse::<i64>() {
                            return CellValue::Int(i);
                        }
                    }
                    ColumnType::Float => {
                        if let Ok(f) = s.parse::<f64>() {
                            return CellValue::Float(f);
                        }
                    }
                    ColumnType::Boolean => {
                        if s == "1" || s.eq_ignore_ascii_case("true") {
                            return CellValue::Bool(true);
                        } else if s == "0" || s.eq_ignore_ascii_case("false") {
                            return CellValue::Bool(false);
                        }
                    }
                    _ => {}
                }
                CellValue::Text(CompactString::from(s))
            } else {
                CellValue::Bytes(Bytes::from(bytes))
            }
        }
        Value::Date(year, month, day, hour, min, sec, micro) => {
            let formatted = if hour == 0 && min == 0 && sec == 0 && micro == 0
                && matches!(target_type, ColumnType::Date)
            {
                format!("{year:04}-{month:02}-{day:02}")
            } else if micro > 0 {
                format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02}.{micro:06}")
            } else {
                format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02}")
            };
            CellValue::Text(CompactString::from(formatted))
        }
        Value::Time(is_neg, days, hours, mins, secs, micro) => {
            let total_hours = u64::from(days) * 24 + u64::from(hours);
            let sign = if is_neg { "-" } else { "" };
            let formatted = if micro > 0 {
                format!("{sign}{total_hours:02}:{mins:02}:{secs:02}.{micro:06}")
            } else {
                format!("{sign}{total_hours:02}:{mins:02}:{secs:02}")
            };
            CellValue::Text(CompactString::from(formatted))
        }
    }
}
