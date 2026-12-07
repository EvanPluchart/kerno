//! Oracle in the copy of tables (K89 O5a, D-174): its types to and from
//! PostgreSQL, MySQL, MariaDB and SQL Server, and what a value must be to
//! reach an Oracle column unchanged. The ranges are Oracle's documentation
//! of each type and the other engines' of theirs, checked on `kerno-oracle`
//! (23ai): `NUMBER(p,s)` rounds digits past its scale and a bare `NUMBER`
//! past 38 significant digits without a word, a `TIMESTAMP(n)` rounds its
//! fraction, `''` is NULL, and a `DATE` before 1582-10-15 is a Julian date.
//! Nothing is ported from DBeaver; its principle (the same engine keeps the
//! type) is D-063's.

use super::{Mapped, Unmapped, keyable, labels, longest_label, mapped, noted, refused, split_type};
use crate::config::Engine;
use crate::result::TypeKind;
use crate::schema::ColumnInfo;

/// An Oracle type as its catalog writes it (`NUMBER(10,2)`, `NUMBER(*,0)`,
/// `VARCHAR2(50 CHAR)`, `TIMESTAMP(6) WITH TIME ZONE`, `INTERVAL DAY(3) TO
/// SECOND(6)`): its words in upper case without the sizes, each size in
/// order (`None` for `*`), and whether a length counts characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OracleType {
    pub name: String,
    pub args: Vec<Option<i64>>,
    pub chars: bool,
}

impl OracleType {
    pub fn of(data_type: &str) -> Self {
        let upper = data_type.trim().to_ascii_uppercase();
        // A 23ai domain after the type is not part of it.
        let upper = upper.split(" DOMAIN ").next().unwrap_or_default();
        let (mut name, mut args, mut chars) = (String::new(), Vec::new(), false);
        let (mut depth, mut arg) = (0, String::new());
        for c in upper.chars() {
            match c {
                '(' => {
                    depth += 1;
                    arg.clear();
                }
                ')' | ',' if depth > 0 => {
                    let word = arg.trim();
                    chars |= word.ends_with(" CHAR");
                    let number = word.trim_end_matches(" CHAR").trim_end_matches(" BYTE");
                    args.push(number.trim().parse().ok());
                    arg.clear();
                    if c == ')' {
                        depth -= 1;
                    }
                }
                _ if depth > 0 => arg.push(c),
                _ => name.push(c),
            }
        }
        Self {
            name: name.split_whitespace().collect::<Vec<_>>().join(" "),
            args,
            chars,
        }
    }

    fn arg(&self, at: usize) -> Option<i64> {
        self.args.get(at).copied().flatten()
    }

    /// The digits after the point a number column keeps (`NUMBER(10,2)`:
    /// 2; `NUMBER(10)`: 0; `NUMBER(5,-2)`: -2), `None` for a `NUMBER` or a
    /// `FLOAT` that keeps 38 significant digits wherever they are.
    pub fn scale(&self) -> Option<i64> {
        match (self.name.as_str(), self.args.as_slice()) {
            ("NUMBER", [_, scale]) => *scale,
            ("NUMBER", [Some(_)]) => Some(0),
            _ => None,
        }
    }

    /// Whether Oracle stores an empty value of this type as NULL: every
    /// text and byte type but the LOBs, which hold an empty value
    /// (`EMPTY_CLOB()`, `EMPTY_BLOB()`; verified on 23ai).
    pub fn empty_is_null(&self) -> bool {
        matches!(
            self.name.as_str(),
            "CHAR" | "NCHAR" | "VARCHAR2" | "NVARCHAR2" | "VARCHAR" | "LONG" | "RAW" | "LONG RAW"
        )
    }

    pub fn is_lob(&self) -> bool {
        matches!(self.name.as_str(), "CLOB" | "NCLOB" | "BLOB")
    }
}

/// What every Oracle date and time leaving Oracle is told.
const OLD_DATES: &str = "a year before 1 is refused; before 1582-10-15 Oracle counts in the \
                         Julian calendar, the others in the Gregorian: the same text names \
                         another day";

/// Text Oracle stores as NULL when empty.
const EMPTY_TEXT: &str = "an empty text is stored as NULL (Oracle's rule), counted in the report";

/// Bytes past what an Oracle literal holds.
const BLOB_LIMIT: &str = "a value of more than 2,000 bytes is refused: an Oracle literal holds no \
                          more, and Kerno writes literals";

/// The objects of a database's own and the types Kerno does not read or
/// write as values, refused in words whatever the other side.
fn refused_types(column: &ColumnInfo, ty: &OracleType) -> Option<Unmapped> {
    let name = &column.name;
    let why = match ty.name.as_str() {
        "MDSYS.SDO_GEOMETRY" | "SDO_GEOMETRY" | "PUBLIC.SDO_GEOMETRY" => format!(
            "`{name} SDO_GEOMETRY` is not copied: its text forms (WKT, GeoJSON) leave out \
             parts of the value (its SRID, its own attributes); skip the column"
        ),
        "SYS.XMLTYPE" | "XMLTYPE" | "PUBLIC.XMLTYPE" => format!(
            "`{name} XMLTYPE` is not copied: Oracle's driver does not read it yet; skip the \
             column, or copy XMLSERIALIZE({name} AS CLOB) through a view"
        ),
        "BFILE" => format!(
            "`{name} BFILE` is not copied: it points to a file on the server, which a copy \
             cannot bring"
        ),
        _ if column.kind == TypeKind::Other && ty.name.contains('.') => format!(
            "`{name} {}` is not copied: a value of an object type or a collection is written \
             as its constructor, SQL that Kerno does not run as a value; skip the column",
            column.data_type
        ),
        _ => return None,
    };
    Some(Unmapped(why))
}

/// Between two Oracle databases: the type as the catalog writes it, a 23ai
/// domain left out (it must exist on the target first: said), objects and
/// the types Kerno does not write refused.
pub(super) fn oracle_to_itself(column: &ColumnInfo) -> Result<Mapped, Unmapped> {
    let ty = OracleType::of(&column.data_type);
    if let Some(refusal) = refused_types(column, &ty) {
        return Err(refusal);
    }
    match column.data_type.to_ascii_uppercase().find(" DOMAIN ") {
        Some(at) => noted(
            column.data_type[..at].trim(),
            format!(
                "the domain {} is not copied: create it on the target and add it by hand",
                column.data_type[at + 8..].trim()
            ),
        ),
        None => mapped(column.data_type.clone()),
    }
}

/// An integer of `digits` decimal digits on a `to` server: the smallest
/// type that holds every value (`NUMBER(5)` reaches 99,999, past
/// `smallint`).
fn integer(digits: i64, to: Engine) -> String {
    let decimal = |word: &str| format!("{word}({},0)", digits.clamp(1, 65));
    match (digits, to) {
        (..=4, _) => "smallint".into(),
        (..=9, Engine::Postgres) => "integer".into(),
        (..=9, _) => "int".into(),
        (..=18, _) => "bigint".into(),
        (_, Engine::Postgres) => decimal("numeric"),
        _ => decimal("decimal"),
    }
}

/// From Oracle to PostgreSQL, MySQL, MariaDB or SQL Server (D-174): each
/// type to the one that holds its every value, said where a value can
/// change (a fraction cut, a zone dropped), refused where none does.
pub(super) fn from_oracle(to: Engine, column: &ColumnInfo) -> Result<Mapped, Unmapped> {
    let ty = OracleType::of(&column.data_type);
    if let Some(refusal) = refused_types(column, &ty) {
        return Err(refusal);
    }
    let (postgres, sql_server) = (to == Engine::Postgres, to == Engine::SqlServer);
    let pick = |pg: &str, my: &str, ms: &str| -> String {
        if postgres {
            pg
        } else if sql_server {
            ms
        } else {
            my
        }
        .to_string()
    };
    let key = column.primary_key_position.is_some();
    let length = ty.arg(0).unwrap_or(1);
    let unbounded = || {
        if postgres {
            noted(
                "numeric",
                "Oracle's NUMBER: up to 38 significant digits, 1E-130 to 1E125, which numeric \
                 holds",
            )
        } else if sql_server {
            noted(
                "decimal(38,10)",
                "Oracle's NUMBER without a scale: a value with more than 28 digits before the \
                 point or 10 after it is refused",
            )
        } else {
            noted(
                "decimal(65,30)",
                "Oracle's NUMBER without a scale: a value with more than 35 digits before the \
                 point or 30 after it is refused",
            )
        }
    };
    let too_fine = |most: i64| {
        Err(Unmapped(format!(
            "`{} {}`: {} keeps at most {most} digits after the point; type a target type",
            column.name,
            column.data_type,
            to.label()
        )))
    };
    // A time of `digits` (Oracle's default 6) on an engine that keeps
    // `most`.
    let fraction = |base: &str, suffix: &str, most: i64, why: &str| {
        let digits = ty.arg(0).unwrap_or(6);
        let data_type = format!("{base}({}){suffix}", digits.min(most));
        let cut = (digits > most)
            .then(|| format!("fractions of a second cut to {most} digits: Oracle keeps {digits}"));
        let note = [Some(why.to_string()), cut, Some(OLD_DATES.to_string())]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        noted(data_type, note)
    };
    let long_text = || {
        if postgres {
            mapped("text")
        } else if sql_server {
            keyable(
                key,
                "nvarchar(max)",
                "nvarchar(450)",
                "SQL Server keys at most 900 bytes, longer values are refused",
            )
        } else {
            keyable(
                key,
                "longtext",
                "varchar(255)",
                "MySQL cannot key a TEXT column, longer values are refused",
            )
        }
    };
    let no_float_specials = |data_type: String| {
        if postgres {
            mapped(data_type)
        } else {
            noted(
                data_type,
                format!(
                    "NaN and the infinities are refused: {} has none",
                    to.label()
                ),
            )
        }
    };
    match ty.name.as_str() {
        "NUMBER" => match (ty.args.as_slice(), ty.scale()) {
            ([], _) => unbounded(),
            ([Some(p), _], Some(s)) if s < 0 => noted(
                integer(p - s, to),
                format!(
                    "NUMBER({p},{s}) holds whole numbers rounded to {} digits",
                    -s
                ),
            ),
            ([Some(p), ..], Some(0)) => mapped(integer(*p, to)),
            ([None, _], Some(0)) => mapped(integer(38, to)),
            (_, Some(s)) => {
                // `NUMBER(2,5)` holds 0.000dd: the target needs as many
                // digits as the scale.
                let p = ty.arg(0).unwrap_or(38).max(s);
                if postgres {
                    mapped(format!("numeric({p},{s})"))
                } else if sql_server && s > 38 {
                    too_fine(38)
                } else if !sql_server && s > 30 {
                    too_fine(30)
                } else {
                    mapped(format!("decimal({p},{s})"))
                }
            }
            _ => unbounded(),
        },
        "FLOAT" => unbounded().map(|found| Mapped {
            note: Some(format!(
                "Oracle's FLOAT is a decimal NUMBER, not a binary float; {}",
                found.note.unwrap_or_default()
            )),
            ..found
        }),
        "BINARY_FLOAT" => no_float_specials(pick("real", "float", "real")),
        "BINARY_DOUBLE" => no_float_specials(pick("double precision", "double", "float")),
        "BOOLEAN" => mapped(pick("boolean", "tinyint(1)", "bit")),
        "CHAR" | "NCHAR" if postgres => mapped(format!("char({length})")),
        "CHAR" | "NCHAR" if sql_server => mapped(format!("nchar({length})")),
        "CHAR" | "NCHAR" if length <= 255 => mapped(format!("char({length})")),
        "CHAR" | "NCHAR" => mapped(format!("varchar({length})")),
        // A VARCHAR2 counted in characters may hold characters outside the
        // BMP, two UTF-16 units each on SQL Server.
        "VARCHAR2" | "VARCHAR" if sql_server && ty.chars => match length * 2 {
            units if units <= 4000 => noted(
                format!("nvarchar({units})"),
                "twice the length: SQL Server counts a character outside the BMP (an emoji) as two",
            ),
            _ => long_text(),
        },
        "VARCHAR2" | "VARCHAR" | "NVARCHAR2" if sql_server => mapped(format!("nvarchar({length})")),
        "VARCHAR2" | "VARCHAR" | "NVARCHAR2" => mapped(format!("varchar({length})")),
        "CLOB" | "NCLOB" | "LONG" => long_text(),
        "RAW" if postgres => mapped("bytea"),
        "RAW" => mapped(format!("varbinary({length})")),
        "BLOB" | "LONG RAW" => mapped(pick("bytea", "longblob", "varbinary(max)")),
        "DATE" => noted(
            pick("timestamp(0)", "datetime(0)", "datetime2(0)"),
            format!("an Oracle DATE holds a time to the second; {OLD_DATES}"),
        ),
        "TIMESTAMP" => {
            let most = if sql_server { 7 } else { 6 };
            fraction(&pick("timestamp", "datetime", "datetime2"), "", most, "")
        }
        "TIMESTAMP WITH TIME ZONE" | "TIMESTAMP WITH LOCAL TIME ZONE" => {
            let local = ty.name.contains("LOCAL");
            if postgres {
                fraction(
                    "timestamp",
                    " with time zone",
                    6,
                    "the instant is kept, not its zone: PostgreSQL shows it in the session's \
                     time zone",
                )
            } else if sql_server {
                fraction(
                    "datetimeoffset",
                    "",
                    7,
                    if local {
                        "the instant, at the Oracle session's offset"
                    } else {
                        "the instant and its offset; a region (Europe/Paris) becomes its offset \
                         at that time"
                    },
                )
            } else {
                fraction(
                    "datetime",
                    "",
                    6,
                    "converted to UTC: MySQL keeps no time zone",
                )
            }
        }
        "INTERVAL YEAR TO MONTH" | "INTERVAL DAY TO SECOND" if postgres => {
            let digits = if ty.name.ends_with("SECOND") {
                ty.arg(1).unwrap_or(6)
            } else {
                0
            };
            if digits > 6 {
                noted(
                    "interval",
                    format!("fractions of a second cut to 6 digits: Oracle keeps {digits}"),
                )
            } else {
                mapped("interval")
            }
        }
        "INTERVAL YEAR TO MONTH" | "INTERVAL DAY TO SECOND" => Err(Unmapped(format!(
            "`{} {}` has no {} equivalent: {} has no interval type; skip the column or type a \
             target type (its text: +DD HH:MI:SS.FF)",
            column.name,
            column.data_type,
            to.label(),
            to.label()
        ))),
        "JSON" if postgres => noted(
            "jsonb",
            "JSON as Oracle writes it (JSON_SERIALIZE); jsonb keeps its keys sorted",
        ),
        "JSON" if sql_server => noted(
            "nvarchar(max)",
            "JSON as text: SQL Server before 2025 has no JSON type",
        ),
        "JSON" => mapped("json"),
        "ROWID" | "UROWID" => noted(
            if sql_server {
                format!("nvarchar({})", ty.arg(0).unwrap_or(18).max(18))
            } else {
                format!("varchar({})", ty.arg(0).unwrap_or(18).max(18))
            },
            "the address of a row in the source database, as its text",
        ),
        _ => refused(column, to),
    }
}

/// From PostgreSQL, MySQL, MariaDB or SQL Server to Oracle (D-174): text to
/// `VARCHAR2(n CHAR)` (or a `CLOB` past what Oracle's 4,000 bytes hold),
/// times to `TIMESTAMP(n)`, numbers to the `NUMBER` of their range; an
/// empty text becomes NULL there, which is said. What Oracle has no type
/// for (a time of day, a bit string, an interval of months and seconds) is
/// refused.
pub(super) fn to_oracle(from: Engine, column: &ColumnInfo) -> Result<Mapped, Unmapped> {
    let (name, args, unsigned) = split_type(&column.data_type);
    let to = Engine::Oracle;
    let key = column.primary_key_position.is_some();
    let max = column.data_type.to_ascii_lowercase().contains("(max)");
    if from != Engine::Postgres && super::SPATIAL.contains(&name.as_str()) {
        return refused(column, to);
    }
    if from == Engine::SqlServer {
        match name.as_str() {
            "sql_variant" => return super::variant_refused(column),
            "geometry" | "geography" => {
                return Err(Unmapped(format!(
                    "`{} {name}` has no faithful form on Oracle: its text (WKT) leaves out the \
                     SRID; skip the column",
                    column.name
                )));
            }
            "hierarchyid" => {
                return noted(
                    "VARCHAR2(4000 CHAR)",
                    "its text form (/1/3/), which hierarchyid::Parse reads back",
                );
            }
            "rowversion" | "timestamp" => {
                return noted(
                    "RAW(8)",
                    "a row version's 8 bytes: SQL Server sets a rowversion itself",
                );
            }
            _ => {}
        }
    }
    let long_text = || {
        keyable(
            key,
            "CLOB",
            "VARCHAR2(4000 CHAR)",
            "Oracle cannot key a CLOB, longer values are refused",
        )
    };
    let text = |kind: &str, n: u32, most: u32| {
        if max || n > most {
            return long_text();
        }
        // Oracle holds 4,000 bytes in a VARCHAR2 and 2,000 in a CHAR
        // (MAX_STRING_SIZE = STANDARD), whatever the count of characters.
        let bytes = if kind == "CHAR" { 2000 } else { 4000 };
        if n * 4 > bytes {
            noted(
                format!("{kind}({n} CHAR)"),
                format!(
                    "Oracle holds at most {bytes} bytes there: a longer value is refused; {EMPTY_TEXT}"
                ),
            )
        } else {
            noted(format!("{kind}({n} CHAR)"), EMPTY_TEXT)
        }
    };
    let precision = |default: u32| args.first().copied().unwrap_or(default).min(9);
    match column.kind {
        TypeKind::Integer => mapped(match (name.as_str(), unsigned) {
            ("smallint" | "int2", false) => "NUMBER(5)",
            ("tinyint", _) => "NUMBER(3)",
            ("smallint", true) | ("year", _) => "NUMBER(5)",
            ("mediumint", _) => "NUMBER(8)",
            ("integer" | "int" | "int4" | "oid" | "xid" | "cid", _) => "NUMBER(10)",
            ("bigint" | "int8", true) => "NUMBER(20)",
            _ => "NUMBER(19)",
        }),
        TypeKind::Boolean if from == Engine::Postgres => mapped("BOOLEAN"),
        TypeKind::Boolean => noted(
            "BOOLEAN",
            "a BOOLEAN holds true and false: another value of the source is refused",
        ),
        TypeKind::Decimal => match (name.as_str(), args.as_slice()) {
            ("money", _) if from == Engine::Postgres => {
                noted("NUMBER(19,2)", "money as a number, without its currency")
            }
            ("money", _) => mapped("NUMBER(19,4)"),
            ("smallmoney", _) => mapped("NUMBER(10,4)"),
            (_, [p, s]) if *p <= 38 => mapped(format!("NUMBER({p},{s})")),
            (_, [p]) if *p <= 38 => mapped(format!("NUMBER({p})")),
            (_, []) => noted(
                "NUMBER",
                "numeric without a precision: Oracle keeps 38 significant digits, a value with \
                 more is refused",
            ),
            _ => Err(Unmapped(format!(
                "`{} {}`: Oracle keeps at most 38 digits; type a target type",
                column.name, column.data_type
            ))),
        },
        TypeKind::Float => mapped(match name.as_str() {
            "real" | "float4" | "float" if from != Engine::SqlServer || name == "real" => {
                "BINARY_FLOAT"
            }
            _ => "BINARY_DOUBLE",
        }),
        TypeKind::Text => match (name.as_str(), args.first().copied()) {
            ("character varying" | "varchar" | "nvarchar", Some(n)) => text("VARCHAR2", n, 4000),
            ("character" | "char" | "bpchar" | "nchar", n) => text("CHAR", n.unwrap_or(1), 2000),
            ("name", _) => text("VARCHAR2", 63, 4000),
            ("\"char\"", _) => text("CHAR", 1, 2000),
            ("sysname", _) => text("VARCHAR2", 128, 4000),
            ("xml", _) => noted("CLOB", "XML as text"),
            _ => long_text(),
        },
        TypeKind::Binary => match (name.as_str(), args.first()) {
            ("binary" | "varbinary", Some(n)) if *n <= 2000 && !max => noted(
                format!("RAW({n})"),
                "an empty value is stored as NULL (Oracle's rule), counted in the report",
            ),
            _ => keyable(key, "BLOB", "RAW(2000)", "Oracle cannot key a BLOB").map(|found| {
                match found.note {
                    Some(_) => found,
                    None => Mapped {
                        note: Some(BLOB_LIMIT.into()),
                        ..found
                    },
                }
            }),
        },
        TypeKind::Date => mapped("DATE"),
        TypeKind::Time => Err(Unmapped(format!(
            "`{} {}` has no Oracle equivalent: Oracle has no time-of-day type; skip the column, \
             or type INTERVAL DAY TO SECOND or VARCHAR2 yourself",
            column.name, column.data_type
        ))),
        TypeKind::DateTime => match name.as_str() {
            "datetime" if from == Engine::SqlServer => mapped("TIMESTAMP(3)"),
            "smalldatetime" => mapped("TIMESTAMP(0)"),
            "timestamp" if from != Engine::Postgres => noted(
                format!("TIMESTAMP({})", precision(0)),
                "the wall-clock time in the source session's time zone",
            ),
            _ => mapped(format!(
                "TIMESTAMP({})",
                precision(match from {
                    Engine::Postgres => 6,
                    Engine::SqlServer => 7,
                    _ => 0,
                })
            )),
        },
        TypeKind::DateTimeTz if from == Engine::SqlServer => {
            mapped(format!("TIMESTAMP({}) WITH TIME ZONE", precision(7)))
        }
        TypeKind::DateTimeTz => noted(
            format!("TIMESTAMP({}) WITH TIME ZONE", precision(6)),
            "stored at UTC (+00:00): PostgreSQL keeps no offset",
        ),
        TypeKind::Uuid => noted("VARCHAR2(36 CHAR)", "UUID as its text"),
        TypeKind::Json if name == "jsonb" => noted(
            "JSON",
            "JSON as jsonb prints it: keys sorted, spaces normalised",
        ),
        TypeKind::Json => mapped("JSON"),
        TypeKind::Enum if name == "set" => noted(
            "VARCHAR2(4000 CHAR)",
            format!("set values as comma-separated text; {EMPTY_TEXT}"),
        ),
        TypeKind::Enum => noted(
            format!("VARCHAR2({} CHAR)", longest_label(column)),
            format!(
                "enum ({}): the target column takes any text",
                labels(column)
            ),
        ),
        _ => refused(column, to),
    }
}

/// `name` as the `to` server folds it: a plain lower-case name copied into
/// Oracle in upper case (Oracle stores an unquoted name so, and `customers`
/// would otherwise need quotes there forever), a plain upper-case Oracle
/// name in lower case elsewhere. Any other name keeps its spelling.
pub(super) fn folded(from: Engine, to: Engine, name: &str) -> String {
    let plain = |upper: bool| {
        name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name.chars().all(|c| {
                c.is_ascii_digit()
                    || c == '_'
                    || (c.is_ascii_alphabetic() && c.is_ascii_uppercase() == upper)
            })
    };
    if to == Engine::Oracle && from != Engine::Oracle && plain(false) {
        name.to_ascii_uppercase()
    } else if from == Engine::Oracle && to != Engine::Oracle && plain(true) {
        name.to_ascii_lowercase()
    } else {
        name.to_string()
    }
}

/// An Oracle interval as the driver writes it (`+01-02`, `-03
/// 04:05:06.789000000`) as an ISO 8601 duration PostgreSQL reads
/// (`P1Y2M`, `P-3DT-4H-5M-6.789S`), its fraction cut to `digits`.
pub(super) fn interval_for_postgres(text: &str, digits: usize) -> Option<String> {
    let text = text.trim();
    let (sign, rest) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text.strip_prefix('+').unwrap_or(text)),
    };
    let number = |part: &str| part.parse::<u64>().ok();
    if let Some((days, clock)) = rest.split_once(' ') {
        let mut parts = clock.split(':');
        let (hours, minutes, seconds) = (parts.next()?, parts.next()?, parts.next()?);
        let (whole, fraction) = seconds.split_once('.').unwrap_or((seconds, ""));
        let fraction: String = fraction.chars().take(digits).collect();
        let fraction = fraction.trim_end_matches('0');
        let seconds = match fraction.is_empty() {
            true => format!("{}", number(whole)?),
            false => format!("{}.{fraction}", number(whole)?),
        };
        return Some(format!(
            "P{sign}{}DT{sign}{}H{sign}{}M{sign}{seconds}S",
            number(days)?,
            number(hours)?,
            number(minutes)?
        ));
    }
    let (years, months) = rest.split_once('-')?;
    Some(format!(
        "P{sign}{}Y{sign}{}M",
        number(years)?,
        number(months)?
    ))
}

/// Why `text` would not reach the Oracle number column `target` as it is:
/// Oracle rounds digits past the column's scale, and a `NUMBER` without one
/// past 38 significant digits, without a word (both verified on 23ai).
pub(super) fn number_change(text: &str, target: &OracleType) -> Option<String> {
    // An exponent hides the digits (`1e-05` passed a scale of 2: D-182).
    let plain;
    let text = if text.contains(['e', 'E']) {
        let Some(expanded) = super::without_exponent(text) else {
            return Some("is not a number Kerno can check against the column".into());
        };
        plain = expanded;
        &plain
    } else {
        text
    };
    let text = text.trim().trim_start_matches(['-', '+']);
    if !text.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let fraction = fraction.trim_end_matches('0');
    match target.scale() {
        Some(scale) if scale >= 0 => (fraction.len() as i64 > scale).then(|| {
            format!("has more than {scale} digits after the point: Oracle would round it")
        }),
        Some(scale) => {
            let ending = whole.len().saturating_sub((-scale) as usize);
            (!fraction.is_empty() || whole[ending..].bytes().any(|b| b != b'0')).then(|| {
                format!(
                    "is not a whole number of {} digits rounded to {}: Oracle would round it",
                    target.arg(0).unwrap_or(38),
                    -scale
                )
            })
        }
        None => {
            // Zeros at either end are the exponent's, not digits: 1E125
            // written out holds one.
            let digits = format!("{whole}{fraction}");
            let significant = digits.trim_matches('0').len();
            (significant > 38).then(|| {
                format!("has {significant} significant digits: Oracle keeps 38 and would round it")
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(data_type: &str, kind: TypeKind) -> ColumnInfo {
        ColumnInfo {
            name: "c".into(),
            data_type: data_type.into(),
            kind,
            nullable: true,
            default: None,
            generation: None,
            on_update: None,
            invisible: false,
            primary_key_position: None,
            comment: None,
            collation: None,
            enum_values: Vec::new(),
        }
    }

    #[test]
    fn oracle_types_are_read_with_their_sizes() {
        let ty = |text: &str| OracleType::of(text);
        assert_eq!(ty("NUMBER(10,2)").args, vec![Some(10), Some(2)]);
        assert_eq!(ty("NUMBER(10,2)").scale(), Some(2));
        assert_eq!(ty("NUMBER(19)").scale(), Some(0));
        assert_eq!(ty("NUMBER(*,0)").args, vec![None, Some(0)]);
        assert_eq!(ty("NUMBER(*,0)").scale(), Some(0));
        assert_eq!(ty("NUMBER(5,-2)").scale(), Some(-2));
        assert_eq!(ty("NUMBER").scale(), None);
        assert_eq!(ty("FLOAT(126)").scale(), None);
        let varchar = ty("VARCHAR2(50 CHAR)");
        assert_eq!((varchar.name.as_str(), varchar.chars), ("VARCHAR2", true));
        assert_eq!(varchar.args, vec![Some(50)]);
        assert!(!ty("CHAR(5 BYTE)").chars);
        let zoned = ty("TIMESTAMP(6) WITH TIME ZONE");
        assert_eq!(zoned.name, "TIMESTAMP WITH TIME ZONE");
        assert_eq!(zoned.args, vec![Some(6)]);
        let interval = ty("INTERVAL DAY(3) TO SECOND(6)");
        assert_eq!(interval.name, "INTERVAL DAY TO SECOND");
        assert_eq!(interval.args, vec![Some(3), Some(6)]);
        assert_eq!(ty("VARCHAR2(320 BYTE) DOMAIN SHOP.EMAIL").name, "VARCHAR2");
        assert!(ty("RAW(16)").empty_is_null() && !ty("CLOB").empty_is_null());
    }

    #[test]
    fn integers_take_the_type_of_their_digits() {
        assert_eq!(integer(4, Engine::Postgres), "smallint");
        assert_eq!(integer(5, Engine::Postgres), "integer");
        assert_eq!(integer(9, Engine::MySql), "int");
        assert_eq!(integer(10, Engine::SqlServer), "bigint");
        assert_eq!(integer(18, Engine::MySql), "bigint");
        assert_eq!(integer(19, Engine::Postgres), "numeric(19,0)");
        assert_eq!(integer(38, Engine::SqlServer), "decimal(38,0)");
    }

    #[test]
    fn names_are_folded_as_the_target_folds_them() {
        use Engine::{MySql, Oracle, Postgres};
        assert_eq!(folded(Postgres, Oracle, "order_items"), "ORDER_ITEMS");
        assert_eq!(folded(Postgres, Oracle, "Mixed"), "Mixed");
        assert_eq!(folded(Oracle, MySql, "ORDER_ITEMS"), "order_items");
        assert_eq!(folded(Oracle, Postgres, "Mixed"), "Mixed");
        assert_eq!(folded(Oracle, Oracle, "orders"), "orders");
        assert_eq!(folded(Postgres, MySql, "orders"), "orders");
        assert_eq!(folded(Postgres, Oracle, "1st"), "1st");
    }

    #[test]
    fn intervals_become_iso_durations() {
        assert_eq!(interval_for_postgres("+01-02", 6), Some("P1Y2M".into()));
        assert_eq!(interval_for_postgres("-01-02", 6), Some("P-1Y-2M".into()));
        assert_eq!(
            interval_for_postgres("+03 04:05:06.789000000", 6),
            Some("P3DT4H5M6.789S".into())
        );
        assert_eq!(
            interval_for_postgres("-999999999 23:59:59.999999999", 6),
            Some("P-999999999DT-23H-59M-59.999999S".into())
        );
        assert_eq!(
            interval_for_postgres("+00 00:00:00.000000000", 6),
            Some("P0DT0H0M0S".into())
        );
        assert_eq!(interval_for_postgres("tomorrow", 6), None);
    }

    #[test]
    fn a_number_oracle_would_round_is_found() {
        let at = |text: &str, data_type: &str| number_change(text, &OracleType::of(data_type));
        assert_eq!(at("1.23", "NUMBER(5,2)"), None);
        assert_eq!(at("1.2300", "NUMBER(5,2)"), None);
        assert!(at("1.239", "NUMBER(5,2)").is_some());
        assert!(at("1.5", "NUMBER(10)").is_some());
        assert_eq!(at("-12300", "NUMBER(5,-2)"), None);
        assert!(at("12345", "NUMBER(5,-2)").is_some());
        let digits38 = "1.2345678901234567890123456789012345678";
        assert_eq!(at(digits38, "NUMBER"), None);
        assert!(at(&format!("{digits38}9"), "NUMBER").is_some());
        assert_eq!(at(&format!("1{}", "0".repeat(125)), "NUMBER"), None);
        assert_eq!(at(&format!("0.{}1", "0".repeat(129)), "FLOAT(126)"), None);
        assert_eq!(at("3.4028235e38", "NUMBER"), None);
        // An exponent no longer hides digits past the scale (D-182).
        assert!(at("1e-05", "NUMBER(10,2)").is_some());
        assert!(at("1.5E0", "NUMBER(10)").is_some());
        assert_eq!(at("1.25e1", "NUMBER(10,1)"), None);
        assert!(at("1e99999", "NUMBER").is_some());
    }

    /// Each row of the mapping, from Oracle.
    #[test]
    fn oracle_types_map_to_every_engine() {
        use Engine::{MariaDb, MySql, Postgres, SqlServer};
        let map = |to: Engine, data_type: &str, kind: TypeKind| {
            from_oracle(to, &column(data_type, kind))
                .map(|found| found.data_type)
                .map_err(|why| why.0)
        };
        let rows: &[(&str, TypeKind, [&str; 4])] = &[
            (
                "NUMBER(4)",
                TypeKind::Integer,
                ["smallint", "smallint", "smallint", "smallint"],
            ),
            (
                "NUMBER(5)",
                TypeKind::Integer,
                ["integer", "int", "int", "int"],
            ),
            (
                "NUMBER(10)",
                TypeKind::Integer,
                ["bigint", "bigint", "bigint", "bigint"],
            ),
            (
                "NUMBER(19)",
                TypeKind::Integer,
                [
                    "numeric(19,0)",
                    "decimal(19,0)",
                    "decimal(19,0)",
                    "decimal(19,0)",
                ],
            ),
            (
                "NUMBER(*,0)",
                TypeKind::Integer,
                [
                    "numeric(38,0)",
                    "decimal(38,0)",
                    "decimal(38,0)",
                    "decimal(38,0)",
                ],
            ),
            (
                "NUMBER(5,-2)",
                TypeKind::Integer,
                ["integer", "int", "int", "int"],
            ),
            (
                "NUMBER(20,6)",
                TypeKind::Decimal,
                [
                    "numeric(20,6)",
                    "decimal(20,6)",
                    "decimal(20,6)",
                    "decimal(20,6)",
                ],
            ),
            (
                "NUMBER(2,5)",
                TypeKind::Decimal,
                [
                    "numeric(5,5)",
                    "decimal(5,5)",
                    "decimal(5,5)",
                    "decimal(5,5)",
                ],
            ),
            (
                "NUMBER",
                TypeKind::Decimal,
                [
                    "numeric",
                    "decimal(65,30)",
                    "decimal(65,30)",
                    "decimal(38,10)",
                ],
            ),
            (
                "FLOAT(126)",
                TypeKind::Decimal,
                [
                    "numeric",
                    "decimal(65,30)",
                    "decimal(65,30)",
                    "decimal(38,10)",
                ],
            ),
            (
                "BINARY_FLOAT",
                TypeKind::Float,
                ["real", "float", "float", "real"],
            ),
            (
                "BINARY_DOUBLE",
                TypeKind::Float,
                ["double precision", "double", "double", "float"],
            ),
            (
                "BOOLEAN",
                TypeKind::Boolean,
                ["boolean", "tinyint(1)", "tinyint(1)", "bit"],
            ),
            (
                "CHAR(5 BYTE)",
                TypeKind::Text,
                ["char(5)", "char(5)", "char(5)", "nchar(5)"],
            ),
            (
                "CHAR(300 CHAR)",
                TypeKind::Text,
                ["char(300)", "varchar(300)", "varchar(300)", "nchar(300)"],
            ),
            (
                "NCHAR(5)",
                TypeKind::Text,
                ["char(5)", "char(5)", "char(5)", "nchar(5)"],
            ),
            (
                "VARCHAR2(50 BYTE)",
                TypeKind::Text,
                ["varchar(50)", "varchar(50)", "varchar(50)", "nvarchar(50)"],
            ),
            (
                "VARCHAR2(50 CHAR)",
                TypeKind::Text,
                ["varchar(50)", "varchar(50)", "varchar(50)", "nvarchar(100)"],
            ),
            (
                "VARCHAR2(4000 CHAR)",
                TypeKind::Text,
                [
                    "varchar(4000)",
                    "varchar(4000)",
                    "varchar(4000)",
                    "nvarchar(max)",
                ],
            ),
            (
                "NVARCHAR2(50)",
                TypeKind::Text,
                ["varchar(50)", "varchar(50)", "varchar(50)", "nvarchar(50)"],
            ),
            (
                "CLOB",
                TypeKind::Text,
                ["text", "longtext", "longtext", "nvarchar(max)"],
            ),
            (
                "NCLOB",
                TypeKind::Text,
                ["text", "longtext", "longtext", "nvarchar(max)"],
            ),
            (
                "LONG",
                TypeKind::Text,
                ["text", "longtext", "longtext", "nvarchar(max)"],
            ),
            (
                "RAW(16)",
                TypeKind::Binary,
                ["bytea", "varbinary(16)", "varbinary(16)", "varbinary(16)"],
            ),
            (
                "BLOB",
                TypeKind::Binary,
                ["bytea", "longblob", "longblob", "varbinary(max)"],
            ),
            (
                "LONG RAW",
                TypeKind::Binary,
                ["bytea", "longblob", "longblob", "varbinary(max)"],
            ),
            (
                "DATE",
                TypeKind::DateTime,
                ["timestamp(0)", "datetime(0)", "datetime(0)", "datetime2(0)"],
            ),
            (
                "TIMESTAMP(9)",
                TypeKind::DateTime,
                ["timestamp(6)", "datetime(6)", "datetime(6)", "datetime2(7)"],
            ),
            (
                "TIMESTAMP(3)",
                TypeKind::DateTime,
                ["timestamp(3)", "datetime(3)", "datetime(3)", "datetime2(3)"],
            ),
            (
                "TIMESTAMP(6) WITH TIME ZONE",
                TypeKind::DateTimeTz,
                [
                    "timestamp(6) with time zone",
                    "datetime(6)",
                    "datetime(6)",
                    "datetimeoffset(6)",
                ],
            ),
            (
                "TIMESTAMP(6) WITH LOCAL TIME ZONE",
                TypeKind::DateTimeTz,
                [
                    "timestamp(6) with time zone",
                    "datetime(6)",
                    "datetime(6)",
                    "datetimeoffset(6)",
                ],
            ),
            (
                "JSON",
                TypeKind::Json,
                ["jsonb", "json", "json", "nvarchar(max)"],
            ),
            (
                "ROWID",
                TypeKind::Other,
                ["varchar(18)", "varchar(18)", "varchar(18)", "nvarchar(18)"],
            ),
        ];
        for (data_type, kind, targets) in rows {
            for (to, expected) in [Postgres, MySql, MariaDb, SqlServer]
                .into_iter()
                .zip(targets)
            {
                assert_eq!(
                    map(to, data_type, *kind),
                    Ok(expected.to_string()),
                    "{data_type} to {to:?}"
                );
            }
        }
        // Intervals reach PostgreSQL only.
        assert_eq!(
            map(Postgres, "INTERVAL DAY(3) TO SECOND(6)", TypeKind::Interval),
            Ok("interval".into())
        );
        assert_eq!(
            map(Postgres, "INTERVAL YEAR(4) TO MONTH", TypeKind::Interval),
            Ok("interval".into())
        );
        for to in [MySql, MariaDb, SqlServer] {
            let refused = map(to, "INTERVAL YEAR(4) TO MONTH", TypeKind::Interval).unwrap_err();
            assert!(refused.contains("no interval type"), "{refused}");
        }
        // Refused whatever the target, with the reason.
        for (data_type, words) in [
            ("SHOP.ADDRESS", "constructor"),
            ("SHOP.TAG_LIST", "constructor"),
            ("MDSYS.SDO_GEOMETRY", "SRID"),
            ("SYS.XMLTYPE", "XMLSERIALIZE"),
            ("BFILE", "file on the server"),
            ("VECTOR(3,FLOAT32,DENSE)", "no PostgreSQL equivalent"),
        ] {
            let kind = if data_type.starts_with("VECTOR") {
                TypeKind::Array
            } else {
                TypeKind::Other
            };
            let refused = map(Postgres, data_type, kind).unwrap_err();
            assert!(refused.contains(words), "{data_type}: {refused}");
        }
        // Each note that says what changes.
        let note = |to: Engine, data_type: &str, kind: TypeKind| {
            from_oracle(to, &column(data_type, kind))
                .unwrap()
                .note
                .unwrap_or_default()
        };
        assert!(note(Postgres, "DATE", TypeKind::DateTime).contains("Julian"));
        assert!(note(Postgres, "TIMESTAMP(9)", TypeKind::DateTime).contains("cut to 6"));
        assert!(note(SqlServer, "TIMESTAMP(9)", TypeKind::DateTime).contains("cut to 7"));
        assert!(note(MySql, "TIMESTAMP(6) WITH TIME ZONE", TypeKind::DateTimeTz).contains("UTC"));
        assert!(note(MySql, "BINARY_DOUBLE", TypeKind::Float).contains("NaN"));
        assert!(note(Postgres, "BINARY_DOUBLE", TypeKind::Float).is_empty());
    }

    /// Each row of the mapping, to Oracle.
    #[test]
    fn every_engine_s_types_map_to_oracle() {
        use Engine::{MariaDb, MySql, Postgres, SqlServer};
        let map = |from: Engine, data_type: &str, kind: TypeKind| {
            to_oracle(from, &column(data_type, kind))
                .map(|found| found.data_type)
                .map_err(|why| why.0)
        };
        for (from, data_type, kind, expected) in [
            (Postgres, "smallint", TypeKind::Integer, "NUMBER(5)"),
            (Postgres, "integer", TypeKind::Integer, "NUMBER(10)"),
            (Postgres, "bigint", TypeKind::Integer, "NUMBER(19)"),
            (MySql, "tinyint", TypeKind::Integer, "NUMBER(3)"),
            (MySql, "tinyint unsigned", TypeKind::Integer, "NUMBER(3)"),
            (MySql, "smallint unsigned", TypeKind::Integer, "NUMBER(5)"),
            (MariaDb, "mediumint", TypeKind::Integer, "NUMBER(8)"),
            (MySql, "int unsigned", TypeKind::Integer, "NUMBER(10)"),
            (MySql, "bigint unsigned", TypeKind::Integer, "NUMBER(20)"),
            (MySql, "year", TypeKind::Integer, "NUMBER(5)"),
            (SqlServer, "tinyint", TypeKind::Integer, "NUMBER(3)"),
            (Postgres, "boolean", TypeKind::Boolean, "BOOLEAN"),
            (MySql, "tinyint(1)", TypeKind::Boolean, "BOOLEAN"),
            (SqlServer, "bit", TypeKind::Boolean, "BOOLEAN"),
            (Postgres, "numeric(12,3)", TypeKind::Decimal, "NUMBER(12,3)"),
            (Postgres, "numeric", TypeKind::Decimal, "NUMBER"),
            (Postgres, "money", TypeKind::Decimal, "NUMBER(19,2)"),
            (SqlServer, "money", TypeKind::Decimal, "NUMBER(19,4)"),
            (SqlServer, "smallmoney", TypeKind::Decimal, "NUMBER(10,4)"),
            (MySql, "decimal(10,0)", TypeKind::Decimal, "NUMBER(10,0)"),
            (Postgres, "real", TypeKind::Float, "BINARY_FLOAT"),
            (
                Postgres,
                "double precision",
                TypeKind::Float,
                "BINARY_DOUBLE",
            ),
            (MySql, "float", TypeKind::Float, "BINARY_FLOAT"),
            (MySql, "double", TypeKind::Float, "BINARY_DOUBLE"),
            (SqlServer, "real", TypeKind::Float, "BINARY_FLOAT"),
            (SqlServer, "float", TypeKind::Float, "BINARY_DOUBLE"),
            (
                Postgres,
                "character varying(40)",
                TypeKind::Text,
                "VARCHAR2(40 CHAR)",
            ),
            (Postgres, "character varying", TypeKind::Text, "CLOB"),
            (Postgres, "varchar(5000)", TypeKind::Text, "CLOB"),
            (Postgres, "character(4)", TypeKind::Text, "CHAR(4 CHAR)"),
            (Postgres, "text", TypeKind::Text, "CLOB"),
            (Postgres, "name", TypeKind::Text, "VARCHAR2(63 CHAR)"),
            (Postgres, "xml", TypeKind::Text, "CLOB"),
            (MySql, "varchar(255)", TypeKind::Text, "VARCHAR2(255 CHAR)"),
            (MySql, "longtext", TypeKind::Text, "CLOB"),
            (
                SqlServer,
                "nvarchar(100)",
                TypeKind::Text,
                "VARCHAR2(100 CHAR)",
            ),
            (SqlServer, "nvarchar(max)", TypeKind::Text, "CLOB"),
            (SqlServer, "nchar(10)", TypeKind::Text, "CHAR(10 CHAR)"),
            (SqlServer, "sysname", TypeKind::Text, "VARCHAR2(128 CHAR)"),
            (
                SqlServer,
                "hierarchyid",
                TypeKind::Other,
                "VARCHAR2(4000 CHAR)",
            ),
            (Postgres, "bytea", TypeKind::Binary, "BLOB"),
            (MySql, "varbinary(16)", TypeKind::Binary, "RAW(16)"),
            (MySql, "binary(16)", TypeKind::Binary, "RAW(16)"),
            (MySql, "longblob", TypeKind::Binary, "BLOB"),
            (SqlServer, "varbinary(max)", TypeKind::Binary, "BLOB"),
            (SqlServer, "rowversion", TypeKind::Binary, "RAW(8)"),
            (Postgres, "date", TypeKind::Date, "DATE"),
            (
                Postgres,
                "timestamp without time zone",
                TypeKind::DateTime,
                "TIMESTAMP(6)",
            ),
            (
                Postgres,
                "timestamp(3) without time zone",
                TypeKind::DateTime,
                "TIMESTAMP(3)",
            ),
            (MySql, "datetime(6)", TypeKind::DateTime, "TIMESTAMP(6)"),
            (MySql, "datetime", TypeKind::DateTime, "TIMESTAMP(0)"),
            (MySql, "timestamp(3)", TypeKind::DateTime, "TIMESTAMP(3)"),
            (
                SqlServer,
                "datetime2(7)",
                TypeKind::DateTime,
                "TIMESTAMP(7)",
            ),
            (SqlServer, "datetime", TypeKind::DateTime, "TIMESTAMP(3)"),
            (
                SqlServer,
                "smalldatetime",
                TypeKind::DateTime,
                "TIMESTAMP(0)",
            ),
            (
                Postgres,
                "timestamp with time zone",
                TypeKind::DateTimeTz,
                "TIMESTAMP(6) WITH TIME ZONE",
            ),
            (
                SqlServer,
                "datetimeoffset(7)",
                TypeKind::DateTimeTz,
                "TIMESTAMP(7) WITH TIME ZONE",
            ),
            (Postgres, "uuid", TypeKind::Uuid, "VARCHAR2(36 CHAR)"),
            (
                SqlServer,
                "uniqueidentifier",
                TypeKind::Uuid,
                "VARCHAR2(36 CHAR)",
            ),
            (Postgres, "jsonb", TypeKind::Json, "JSON"),
            (MySql, "json", TypeKind::Json, "JSON"),
            (MySql, "set('a','b')", TypeKind::Enum, "VARCHAR2(4000 CHAR)"),
        ] {
            assert_eq!(
                map(from, data_type, kind),
                Ok(expected.into()),
                "{data_type} from {from:?}"
            );
        }
        let mut mood = column("mood", TypeKind::Enum);
        mood.enum_values = vec!["sad".into(), "happy".into()];
        assert_eq!(
            to_oracle(Postgres, &mood).unwrap().data_type,
            "VARCHAR2(5 CHAR)"
        );
        // A key column cannot be a CLOB or a BLOB.
        let mut key = column("text", TypeKind::Text);
        key.primary_key_position = Some(1);
        assert_eq!(
            to_oracle(Postgres, &key).unwrap().data_type,
            "VARCHAR2(4000 CHAR)"
        );
        // An empty text becomes NULL, said on the mapping page.
        let note = to_oracle(Postgres, &column("varchar(10)", TypeKind::Text))
            .unwrap()
            .note;
        assert!(note.unwrap().contains("stored as NULL"));
        // What Oracle has no type for, refused with the column named.
        for (from, data_type, kind, words) in [
            (
                Postgres,
                "time without time zone",
                TypeKind::Time,
                "time-of-day",
            ),
            (MySql, "time(3)", TypeKind::Time, "time-of-day"),
            (
                Postgres,
                "interval",
                TypeKind::Interval,
                "no Oracle equivalent",
            ),
            (Postgres, "bit(4)", TypeKind::Bit, "no Oracle equivalent"),
            (Postgres, "text[]", TypeKind::Array, "no Oracle equivalent"),
            (MySql, "point", TypeKind::Other, "no Oracle equivalent"),
            (SqlServer, "sql_variant", TypeKind::Other, "own type"),
            (SqlServer, "geography", TypeKind::Other, "SRID"),
            (Postgres, "numeric(40,2)", TypeKind::Decimal, "38 digits"),
        ] {
            let refused = map(from, data_type, kind).unwrap_err();
            assert!(refused.contains(words), "{data_type}: {refused}");
            assert!(refused.contains("`c "), "{refused}");
        }
    }

    #[test]
    fn oracle_to_oracle_keeps_the_type_but_a_domain() {
        let keep = |data_type: &str, kind: TypeKind| oracle_to_itself(&column(data_type, kind));
        for data_type in [
            "NUMBER(10,2)",
            "TIMESTAMP(9) WITH TIME ZONE",
            "VARCHAR2(5 CHAR)",
            "ROWID",
        ] {
            assert_eq!(
                keep(data_type, TypeKind::Text).unwrap().data_type,
                data_type
            );
        }
        let domain = keep("VARCHAR2(320 BYTE) DOMAIN SHOP.EMAIL", TypeKind::Text).unwrap();
        assert_eq!(domain.data_type, "VARCHAR2(320 BYTE)");
        assert!(domain.note.unwrap().contains("SHOP.EMAIL"));
        assert!(keep("SHOP.ADDRESS", TypeKind::Other).is_err());
    }
}
