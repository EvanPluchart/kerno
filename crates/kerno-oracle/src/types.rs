//! Oracle's values in Kerno's terms: the kind of a result column, its
//! type's name, and each value as text (raw bytes for binary columns),
//! picked by the column's `db_type()`: the driver has no "any value" (K89,
//! the type table of `docs/plans/M13.md`, "What the driver really does").

use std::io::Read;

use kerno_core::TypeKind;
use kerno_core::dialect::hex;
use kerno_core::result::BatchBuilder;
use oracledb::{
    DbCollection, DbObject, JsonValue, Lob, Metadata, OracleIntervalDS, OracleIntervalYM,
    OracleNumber, OracleTimestamp, Row, Vector, VectorData,
};

/// The most of one LOB a cell holds: past it the value is cut, and the
/// result says so in a notice ([`Cell::cut`]).
pub const CELL_LIMIT: usize = 16 * 1024 * 1024;

/// How much of a LOB one read asks for.
const LOB_PAGE: usize = 1024 * 1024;

/// What the value of a cell was, beyond its text.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cell {
    /// A LOB longer than [`CELL_LIMIT`]: only its start is shown.
    pub cut: bool,
}

/// The kind of a column, by its type: `NUMBER(p, 0)` is an integer, any
/// other `NUMBER` exact (never a float: the driver reads it exactly), a
/// `DATE` holds a time, the zoned timestamps are shown in UTC.
pub(crate) fn kind(column: &Metadata) -> TypeKind {
    match column.db_type().name() {
        "DB_TYPE_NUMBER" if column.scale() == 0 && column.precision() > 0 => TypeKind::Integer,
        "DB_TYPE_BINARY_INTEGER" => TypeKind::Integer,
        "DB_TYPE_NUMBER" => TypeKind::Decimal,
        "DB_TYPE_BINARY_FLOAT" | "DB_TYPE_BINARY_DOUBLE" => TypeKind::Float,
        "DB_TYPE_BOOLEAN" => TypeKind::Boolean,
        "DB_TYPE_CHAR"
        | "DB_TYPE_NCHAR"
        | "DB_TYPE_VARCHAR"
        | "DB_TYPE_NVARCHAR"
        | "DB_TYPE_LONG"
        | "DB_TYPE_LONG_NVARCHAR"
        | "DB_TYPE_CLOB"
        | "DB_TYPE_NCLOB" => TypeKind::Text,
        "DB_TYPE_RAW" | "DB_TYPE_LONG_RAW" | "DB_TYPE_BLOB" => TypeKind::Binary,
        "DB_TYPE_DATE" | "DB_TYPE_TIMESTAMP" => TypeKind::DateTime,
        "DB_TYPE_TIMESTAMP_TZ" | "DB_TYPE_TIMESTAMP_LTZ" => TypeKind::DateTimeTz,
        "DB_TYPE_INTERVAL_DS" | "DB_TYPE_INTERVAL_YM" => TypeKind::Interval,
        "DB_TYPE_JSON" => TypeKind::Json,
        "DB_TYPE_VECTOR" => TypeKind::Array,
        _ => TypeKind::Other,
    }
}

/// Why a column's values cannot be shown, in words, or `None`: a nested
/// `CURSOR(…)`, a `BFILE` (the driver reads neither as text), and an opaque
/// object type such as `SYS.ANYDATA`, which has no attributes to show (review
/// of K89: it was shown as `SYS.ANYDATA()`, its value gone). The query fails
/// rather than show a value that is not the stored one.
pub(crate) fn unreadable(column: &Metadata) -> Option<String> {
    let name = column.name();
    match column.db_type().name() {
        "DB_TYPE_CURSOR" => Some(format!(
            "column {name} is a cursor (CURSOR(…)), which Kerno cannot show yet: run its query \
             on its own"
        )),
        "DB_TYPE_BFILE" => Some(format!(
            "column {name} is a BFILE, which Oracle's driver cannot read yet: \
             DBMS_LOB.GETLENGTH({name}) or TO_BLOB({name}) shows what it points to"
        )),
        "DB_TYPE_OBJECT" => {
            let object = column.object_type().ok().flatten()?;
            (!object.is_collection() && object.attributes().is_empty()).then(|| {
                format!(
                    "column {name} is a {}, whose value Oracle's driver cannot read: convert it in \
                     the statement (for SYS.ANYDATA, its ACCESSNUMBER, ACCESSVARCHAR2 or \
                     GETTYPENAME)",
                    object.fqn()
                )
            })
        }
        _ => None,
    }
}

/// The type's name as Oracle writes it (`NUMBER(14,2)`, `TIMESTAMP(6)
/// WITH TIME ZONE`).
pub(crate) fn type_name(column: &Metadata) -> String {
    column.data_type()
}

/// Writes the value of column `index` of `row` (of `column`) into the row
/// being built. `row` is taken from: LOBs, objects and collections are
/// moved out of it.
pub(crate) fn push(
    builder: &mut BatchBuilder,
    row: &mut Row,
    index: usize,
    column: &Metadata,
) -> Result<Cell, oracledb::Error> {
    let mut cell = Cell::default();
    let name = column.db_type().name();
    let text: Option<String> = match name {
        "DB_TYPE_NUMBER" | "DB_TYPE_BINARY_INTEGER" => row
            .get::<Option<OracleNumber>>(index)?
            .map(|n| n.to_string()),
        "DB_TYPE_BINARY_FLOAT" => row
            .get::<Option<f32>>(index)?
            .map(|v| float(f64::from(v), v.to_string())),
        "DB_TYPE_BINARY_DOUBLE" => row
            .get::<Option<f64>>(index)?
            .map(|v| float(v, v.to_string())),
        "DB_TYPE_BOOLEAN" => row.get::<Option<bool>>(index)?.map(|v| v.to_string()),
        "DB_TYPE_RAW" | "DB_TYPE_LONG_RAW" => {
            match row.get::<Option<Vec<u8>>>(index)? {
                Some(bytes) => builder.push_bytes(&bytes),
                None => builder.push_null(),
            }
            return Ok(cell);
        }
        "DB_TYPE_DATE" | "DB_TYPE_TIMESTAMP" => row
            .get::<Option<OracleTimestamp>>(index)?
            .map(|t| timestamp(&t, false)),
        "DB_TYPE_TIMESTAMP_TZ" | "DB_TYPE_TIMESTAMP_LTZ" => row
            .get::<Option<OracleTimestamp>>(index)?
            .map(|t| timestamp(&t, true)),
        "DB_TYPE_INTERVAL_DS" => row
            .get::<Option<OracleIntervalDS>>(index)?
            .map(|i| interval_ds(&i)),
        "DB_TYPE_INTERVAL_YM" => row
            .get::<Option<OracleIntervalYM>>(index)?
            .map(|i| interval_ym(&i)),
        "DB_TYPE_JSON" => row.get::<Option<JsonValue>>(index)?.map(|j| json(&j)),
        "DB_TYPE_VECTOR" => row.get::<Option<Vector>>(index)?.map(|v| vector(&v)),
        "DB_TYPE_CLOB" | "DB_TYPE_NCLOB" | "DB_TYPE_BLOB" => {
            match row.take::<Option<Lob>>(index)? {
                None => None,
                Some(lob) => {
                    let (bytes, cut) = read_lob(lob, name != "DB_TYPE_BLOB")?;
                    cell.cut = cut;
                    builder.push_bytes(&bytes);
                    return Ok(cell);
                }
            }
        }
        "DB_TYPE_OBJECT" => object_text(row, index, column)?,
        _ => row.get::<Option<String>>(index)?,
    };
    match text {
        Some(text) => builder.push_text(&text),
        None => builder.push_null(),
    }
    Ok(cell)
}

/// A binary float as Oracle's `TO_CHAR` writes the three special values.
fn float(value: f64, shortest: String) -> String {
    if value.is_nan() {
        "Nan".into()
    } else if value == f64::INFINITY {
        "Inf".into()
    } else if value == f64::NEG_INFINITY {
        "-Inf".into()
    } else {
        shortest
    }
}

/// `YYYY-MM-DD HH:MI:SS[.fffffffff]`, a year before 1 as `-4712`. A zoned
/// value comes from the driver as its instant in UTC, its zone lost
/// (`ora_type/timestamp.rs` keeps none): it is said so, ` UTC`, never passed
/// off as the stored text (K89, D-155).
pub(crate) fn timestamp(t: &OracleTimestamp, zoned: bool) -> String {
    // A year before 1 as Oracle's `SYYYY` writes it (`-0001`, `-4712`), its
    // four digits after the sign (review of K89: `-001`).
    let year = match t.year() {
        year if year < 0 => format!("-{:04}", year.unsigned_abs()),
        year => format!("{year:04}"),
    };
    let mut text = format!(
        "{year}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.month(),
        t.day(),
        t.hour(),
        t.minute(),
        t.second()
    );
    if t.nanoseconds() != 0 {
        let fraction = format!("{:09}", t.nanoseconds());
        text.push('.');
        text.push_str(fraction.trim_end_matches('0'));
    }
    if zoned {
        text.push_str(" UTC");
    }
    text
}

/// Oracle's own text: `+DD HH:MI:SS.fffffffff`, the sign before the days.
pub(crate) fn interval_ds(i: &OracleIntervalDS) -> String {
    let negative =
        i.days() < 0 || i.hours() < 0 || i.minutes() < 0 || i.seconds() < 0 || i.nanoseconds() < 0;
    format!(
        "{}{:02} {:02}:{:02}:{:02}.{:09}",
        if negative { '-' } else { '+' },
        i.days().unsigned_abs(),
        i.hours().unsigned_abs(),
        i.minutes().unsigned_abs(),
        i.seconds().unsigned_abs(),
        i.nanoseconds().unsigned_abs()
    )
}

/// Oracle's own text: `+YY-MM`.
pub(crate) fn interval_ym(i: &OracleIntervalYM) -> String {
    let negative = i.years() < 0 || i.months() < 0;
    format!(
        "{}{:02}-{:02}",
        if negative { '-' } else { '+' },
        i.years().unsigned_abs(),
        i.months().unsigned_abs()
    )
}

/// JSON text. The driver gives an object as a `HashMap`, its stored key
/// order lost (two reads of one row gave two orders): the keys are written
/// in alphabetical order, the same each time; `JSON_SERIALIZE(col)` in the
/// statement gives the server's own text (K89, D-155).
pub(crate) fn json(value: &JsonValue) -> String {
    let quoted = |text: &str| {
        let mut out = String::with_capacity(text.len() + 2);
        out.push('"');
        for c in text.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if u32::from(c) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(c))),
                c => out.push(c),
            }
        }
        out.push('"');
        out
    };
    match value {
        JsonValue::Null => "null".into(),
        JsonValue::Boolean(b) => b.to_string(),
        JsonValue::Number(n) => n.to_string(),
        // As the server writes them (`JSON_SERIALIZE`: `"Inf"`, `"-Inf"`,
        // `"Nan"`), never Rust's bare `inf`, which is no JSON (review of K89).
        JsonValue::BinaryDouble(f) if !f.is_finite() => quoted(&float(*f, String::new())),
        JsonValue::BinaryFloat(f) if !f.is_finite() => quoted(&float(f64::from(*f), String::new())),
        JsonValue::BinaryDouble(f) => f.to_string(),
        JsonValue::BinaryFloat(f) => f.to_string(),
        JsonValue::String(s) => quoted(s),
        JsonValue::Raw(bytes) | JsonValue::JsonId(bytes) => quoted(&hex(bytes)),
        JsonValue::Timestamp(t) => quoted(&t.to_string()),
        JsonValue::IntervalDS(i) => quoted(&i.to_string()),
        JsonValue::IntervalYM(i) => quoted(&i.to_string()),
        JsonValue::Vector(v) => vector(v),
        JsonValue::JsonArray(items) => {
            let items: Vec<String> = items.iter().map(json).collect();
            format!("[{}]", items.join(","))
        }
        JsonValue::JsonObject(fields) => {
            let mut keys: Vec<&String> = fields.keys().collect();
            keys.sort();
            let fields: Vec<String> = keys
                .into_iter()
                .map(|key| format!("{}:{}", quoted(key), json(&fields[key])))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
    }
}

/// `[1.5,-2.25,3]`; a sparse vector as Oracle writes it, `[dimensions,
/// [indices], [values]]`.
pub(crate) fn vector(value: &Vector) -> String {
    let values = |data: &VectorData| -> String {
        let items: Vec<String> = match data {
            VectorData::Float32(x) => x.iter().map(f32::to_string).collect(),
            VectorData::Float64(x) => x.iter().map(f64::to_string).collect(),
            VectorData::Int8(x) => x.iter().map(i8::to_string).collect(),
            VectorData::Binary(x) => x.iter().map(u8::to_string).collect(),
        };
        format!("[{}]", items.join(","))
    };
    match value {
        Vector::Dense(data) => values(data),
        Vector::Sparse(sparse) => {
            let indices: Vec<String> = sparse.indices().iter().map(usize::to_string).collect();
            format!(
                "[{},[{}],{}]",
                sparse.num_dimensions(),
                indices.join(","),
                values(sparse.values())
            )
        }
    }
}

/// A LOB read in pages up to [`CELL_LIMIT`]: its bytes (a character LOB's
/// as UTF-8, cut at a character's end), and whether it was cut.
fn read_lob(mut lob: Lob, character: bool) -> Result<(Vec<u8>, bool), oracledb::Error> {
    let mut bytes = Vec::new();
    let mut page = vec![0u8; LOB_PAGE];
    let mut cut = false;
    loop {
        let read = lob.read(&mut page).map_err(oracledb::Error::from)?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&page[..read]);
        if bytes.len() > CELL_LIMIT {
            cut = true;
            bytes.truncate(CELL_LIMIT);
            if character {
                let end = match std::str::from_utf8(&bytes) {
                    Ok(_) => bytes.len(),
                    Err(error) => error.valid_up_to(),
                };
                bytes.truncate(end);
            }
            break;
        }
    }
    Ok((bytes, cut))
}

/// An object as its constructor (`SHOP.ADDRESS('1 Main St', 'Paris')`), a
/// collection likewise (`SHOP.TAG_LIST('vip', 'newsletter')`): what SQL
/// would make it from. Neither can be bound back by the driver.
fn object_text(
    row: &mut Row,
    index: usize,
    column: &Metadata,
) -> Result<Option<String>, oracledb::Error> {
    let collection = column
        .object_type()?
        .is_some_and(|object_type| object_type.is_collection());
    let literal = |value: Option<String>, string: bool| match value {
        None => "NULL".to_string(),
        Some(text) if string => format!("'{}'", text.replace('\'', "''")),
        Some(text) => text,
    };
    if collection {
        let Some(items) = row.take::<Option<DbCollection>>(index)? else {
            return Ok(None);
        };
        let name = items.object_type().fqn();
        let string = items
            .object_type()
            .element_metadata()
            .is_some_and(|element| element.db_type().is_string_type());
        let values: Vec<Option<String>> = Vec::try_from(items)?;
        let values: Vec<String> = values.into_iter().map(|v| literal(v, string)).collect();
        return Ok(Some(format!("{name}({})", values.join(", "))));
    }
    let Some(object) = row.take::<Option<DbObject>>(index)? else {
        return Ok(None);
    };
    let object_type = object.object_type().clone();
    let mut values = Vec::new();
    for attribute in object_type.attributes() {
        let value: Option<String> = object.get(attribute.name())?;
        values.push(literal(value, attribute.db_type().is_string_type()));
    }
    Ok(Some(format!(
        "{}({})",
        object_type.fqn(),
        values.join(", ")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_intervals_are_written_as_oracle_does() {
        let t = OracleTimestamp::new_timestamp(2024, 2, 29, 13, 37, 42, 500_000_000);
        assert_eq!(timestamp(&t, false), "2024-02-29 13:37:42.5");
        assert_eq!(timestamp(&t, true), "2024-02-29 13:37:42.5 UTC");
        let d = OracleTimestamp::new_date(-4712, 1, 1);
        assert_eq!(timestamp(&d, false), "-4712-01-01 00:00:00");
        // 1 BC, as `TO_CHAR(…, 'SYYYY')` writes it (review of K89).
        let bc = OracleTimestamp::new_date(-1, 12, 31);
        assert_eq!(timestamp(&bc, false), "-0001-12-31 00:00:00");
        assert_eq!(interval_ym(&OracleIntervalYM::new(1, 2)), "+01-02");
        assert_eq!(interval_ym(&OracleIntervalYM::new(-1, -2)), "-01-02");
        assert_eq!(
            interval_ds(&OracleIntervalDS::new(3, 4, 5, 6, 789_000_000)),
            "+03 04:05:06.789000000"
        );
        assert_eq!(float(f64::INFINITY, String::new()), "Inf");
        assert_eq!(float(f64::NAN, String::new()), "Nan");
    }

    #[test]
    fn json_keys_come_in_one_order() {
        let mut fields = std::collections::HashMap::new();
        for (key, value) in [("b", 2), ("a", 1), ("c", 3)] {
            fields.insert(key.to_string(), JsonValue::String(value.to_string()));
        }
        let object = JsonValue::JsonObject(fields);
        assert_eq!(json(&object), r#"{"a":"1","b":"2","c":"3"}"#);
        assert_eq!(json(&JsonValue::String("a\"b\n".into())), r#""a\"b\n""#);
        // Infinities and NaN as the server's JSON_SERIALIZE writes them
        // (asked of the server, review of K89).
        let specials = JsonValue::JsonArray(vec![
            JsonValue::BinaryDouble(f64::INFINITY),
            JsonValue::BinaryDouble(f64::NEG_INFINITY),
            JsonValue::BinaryFloat(f32::NAN),
            JsonValue::BinaryDouble(1.5),
        ]);
        assert_eq!(json(&specials), r#"["Inf","-Inf","Nan",1.5]"#);
    }
}
