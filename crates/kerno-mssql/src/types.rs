//! SQL Server's values in Kerno's terms: the kind of a result column, its
//! type's name, and each value in the server's text form (what `CAST(… AS
//! nvarchar)` and SSMS show), raw bytes for binary columns.

use kerno_core::TypeKind;
use kerno_core::result::BatchBuilder;
use tiberius::time::{Date, DateTime, DateTime2, DateTimeOffset, SmallDateTime, Time};
use tiberius::{ColumnData, ColumnType, numeric::Numeric};

/// The kind of a column of `ty`.
pub(crate) fn kind(ty: ColumnType) -> TypeKind {
    use ColumnType::*;
    match ty {
        Bit | Bitn => TypeKind::Boolean,
        Int1 | Int2 | Int4 | Int8 | Intn => TypeKind::Integer,
        Float4 | Float8 | Floatn => TypeKind::Float,
        Money | Money4 | Decimaln | Numericn => TypeKind::Decimal,
        Datetime4 | Datetime | Datetimen | Datetime2 => TypeKind::DateTime,
        Daten => TypeKind::Date,
        Timen => TypeKind::Time,
        DatetimeOffsetn => TypeKind::DateTimeTz,
        Guid => TypeKind::Uuid,
        // `rowversion`, and the CLR types (`hierarchyid`, `geometry`,
        // `geography`), whose text needs `.ToString()` in the query.
        BigVarBin | BigBinary | Image | Udt => TypeKind::Binary,
        BigVarChar | BigChar | NVarchar | NChar | Text | NText => TypeKind::Text,
        Xml | SSVariant | Null => TypeKind::Other,
    }
}

/// The name of a column's type, made exact by its first value where the
/// result's metadata gives only a family (`Intn` is `tinyint` to `bigint`).
/// tiberius does not pass on lengths, precisions and scales: the names are
/// bare (`nvarchar`, `decimal`); the table's structure has them in full.
pub(crate) fn type_name(ty: ColumnType, first: Option<&ColumnData<'_>>) -> &'static str {
    use ColumnType::*;
    match (ty, first) {
        (Intn, Some(ColumnData::U8(_))) | (Int1, _) => "tinyint",
        (Intn, Some(ColumnData::I16(_))) | (Int2, _) => "smallint",
        (Intn, Some(ColumnData::I64(_))) | (Int8, _) => "bigint",
        (Intn, _) | (Int4, _) => "int",
        (Floatn, Some(ColumnData::F32(_))) | (Float4, _) => "real",
        (Floatn, _) | (Float8, _) => "float",
        (Datetimen, Some(ColumnData::SmallDateTime(_))) | (Datetime4, _) => "smalldatetime",
        (Datetimen, _) | (Datetime, _) => "datetime",
        (Money4, _) => "smallmoney",
        (Money, _) => "money",
        (Decimaln, _) => "decimal",
        (Numericn, _) => "numeric",
        (Bit | Bitn, _) => "bit",
        (Daten, _) => "date",
        (Timen, _) => "time",
        (Datetime2, _) => "datetime2",
        (DatetimeOffsetn, _) => "datetimeoffset",
        (Guid, _) => "uniqueidentifier",
        (BigVarBin, _) => "varbinary",
        (BigBinary, _) => "binary",
        (Image, _) => "image",
        (Udt, _) => "udt",
        (BigVarChar, _) => "varchar",
        (BigChar, _) => "char",
        (NVarchar, _) => "nvarchar",
        (NChar, _) => "nchar",
        (Text, _) => "text",
        (NText, _) => "ntext",
        (Xml, _) => "xml",
        (SSVariant, _) => "sql_variant",
        (Null, _) => "null",
    }
}

/// Writes `value`, of a column of `ty`, into the row being built: `NULL`,
/// the bytes of a binary value, the text of any other.
pub(crate) fn push(builder: &mut BatchBuilder, ty: ColumnType, value: &ColumnData<'_>) {
    let text = match (ty, value) {
        // A binary value inside a `sql_variant` (kind Other) is shown as
        // T-SQL writes it, `0x…`: its bytes would be read as text (D-156).
        (ty, ColumnData::Binary(Some(bytes))) if kind(ty) == TypeKind::Binary => {
            return builder.push_bytes(bytes);
        }
        (ColumnType::Money | ColumnType::Money4, value) => money(value),
        (_, value) => text(value),
    };
    match text {
        Some(text) => builder.push_text(&text),
        None => builder.push_null(),
    }
}

/// The server's text form of `value`; `None` for NULL. A binary value is
/// written as `0x…`, as T-SQL writes it (it reaches the grid as bytes, see
/// [`push`]; here only inside a `sql_variant`).
pub(crate) fn text(value: &ColumnData<'_>) -> Option<String> {
    Some(match value {
        ColumnData::U8(value) => (*value)?.to_string(),
        ColumnData::I16(value) => (*value)?.to_string(),
        ColumnData::I32(value) => (*value)?.to_string(),
        ColumnData::I64(value) => (*value)?.to_string(),
        // The shortest form that reads back the same, with an exponent past
        // 1e16 or under 1e-5 (Rust's `Debug`), as SQL Server writes floats.
        ColumnData::F32(value) => format!("{:?}", (*value)?),
        ColumnData::F64(value) => format!("{:?}", (*value)?),
        ColumnData::Bit(value) => if (*value)? { "1" } else { "0" }.to_string(),
        ColumnData::String(value) => value.as_deref()?.to_string(),
        ColumnData::Guid(value) => (*value)?.to_string().to_uppercase(),
        ColumnData::Binary(value) => {
            let bytes = value.as_deref()?;
            format!("0x{}", kerno_core::dialect::hex(bytes).to_uppercase())
        }
        ColumnData::Numeric(value) => numeric((*value)?),
        ColumnData::Xml(value) => value.as_deref()?.to_string(),
        ColumnData::DateTime(value) => datetime((*value)?),
        ColumnData::SmallDateTime(value) => small_datetime((*value)?),
        ColumnData::Time(value) => time((*value)?),
        ColumnData::Date(value) => date((*value)?),
        ColumnData::DateTime2(value) => datetime2((*value)?),
        ColumnData::DateTimeOffset(value) => datetime_offset((*value)?),
    })
}

/// A `money` column's value as SQL Server prints it: four decimals.
/// tiberius gives it as an f64 already divided by 10⁴ (`raw as f64 / 1e4`),
/// which past about 5.5·10¹¹ more than one stored value may give: the
/// value is then shown as `≈` and the float, never as four wrong decimals
/// (review of K88, D-156: `922337203685477.5807` read `…477.6250`).
/// ponytail: ask tiberius-ng to give money as a Numeric of scale 4.
fn money(value: &ColumnData<'_>) -> Option<String> {
    let ColumnData::F64(value) = value else {
        return text(value);
    };
    let value = (*value)?;
    // The stored values (in 10⁻⁴) that tiberius would turn into `value`.
    let near = (value * 1e4).round() as i64;
    let mut stored =
        (near.saturating_sub(2)..=near.saturating_add(2)).filter(|&raw| raw as f64 / 1e4 == value);
    Some(match (stored.next(), stored.next()) {
        (Some(raw), None) => numeric(Numeric::new_with_scale(i128::from(raw), 4)),
        _ => format!("≈{value:?}"),
    })
}

/// `-12.340`: the digits of the value with the point `scale` from the end.
fn numeric(value: Numeric) -> String {
    let digits = value.value().unsigned_abs().to_string();
    let scale = usize::from(value.scale());
    let sign = if value.value() < 0 { "-" } else { "" };
    if scale == 0 {
        return format!("{sign}{digits}");
    }
    let digits = format!("{digits:0>width$}", width = scale + 1);
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    format!("{sign}{whole}.{fraction}")
}

/// The day `days` after 0001-01-01, as `YYYY-MM-DD` (the proleptic
/// Gregorian calendar, Howard Hinnant's `civil_from_days`).
fn day(days: i64) -> String {
    // Days from 0001-01-01 to 0000-03-01, the start of the algorithm's era.
    let z = days + 365 - 59;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days from 0001-01-01 to 1900-01-01, where `datetime` counts from.
const DAYS_TO_1900: i64 = 693_595;

/// `hh:mm:ss` and, with a `scale`, `.fffffff` of `increments` units of
/// 10^-`scale` seconds since midnight.
fn clock(increments: u64, scale: u8) -> String {
    let unit = 10u64.pow(u32::from(scale));
    let seconds = increments / unit;
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match scale {
        0 => format!("{h:02}:{m:02}:{s:02}"),
        _ => format!(
            "{h:02}:{m:02}:{s:02}.{:0width$}",
            increments % unit,
            width = usize::from(scale)
        ),
    }
}

fn date(value: Date) -> String {
    day(i64::from(value.days()))
}

fn time(value: Time) -> String {
    clock(value.increments(), value.scale())
}

fn datetime2(value: DateTime2) -> String {
    format!("{} {}", date(value.date()), time(value.time()))
}

/// The UTC date and time of a `datetimeoffset` moved by its offset, then
/// the offset: `2023-01-01 09:00:00.0000000 +01:00`.
fn datetime_offset(value: DateTimeOffset) -> String {
    let utc = value.datetime2();
    let scale = utc.time().scale();
    let unit = 10i64.pow(u32::from(scale));
    let per_day = 86_400 * unit;
    let offset = i64::from(value.offset());
    let local = i64::from(utc.date().days()) * per_day
        + i64::try_from(utc.time().increments()).unwrap_or(0)
        + offset * 60 * unit;
    let sign = if offset < 0 { '-' } else { '+' };
    format!(
        "{} {} {sign}{:02}:{:02}",
        day(local.div_euclid(per_day)),
        clock(local.rem_euclid(per_day).unsigned_abs(), scale),
        offset.abs() / 60,
        offset.abs() % 60
    )
}

/// `datetime`: days since 1900-01-01 and 1/300 s since midnight, shown to
/// the millisecond as SQL Server rounds it (`.000`, `.003`, `.007`).
fn datetime(value: DateTime) -> String {
    let millis = (u64::from(value.seconds_fragments()) * 10 + 1) / 3;
    format!(
        "{} {}",
        day(DAYS_TO_1900 + i64::from(value.days())),
        clock(millis, 3)
    )
}

/// `smalldatetime`: days since 1900-01-01 and minutes since midnight.
fn small_datetime(value: SmallDateTime) -> String {
    format!(
        "{} {}",
        day(DAYS_TO_1900 + i64::from(value.days())),
        clock(u64::from(value.seconds_fragments()) * 60, 0)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_count_from_the_first_of_january_of_year_one() {
        assert_eq!(day(0), "0001-01-01");
        assert_eq!(day(DAYS_TO_1900), "1900-01-01");
        // 1970-01-01, 2000-02-29 and the last day SQL Server holds.
        assert_eq!(day(719_162), "1970-01-01");
        assert_eq!(day(730_178), "2000-02-29");
        assert_eq!(day(3_652_058), "9999-12-31");
    }

    #[test]
    fn times_keep_the_column_s_scale() {
        assert_eq!(time(Time::new(0, 0)), "00:00:00");
        assert_eq!(
            time(Time::new(86_399 * 10_000_000 + 1, 7)),
            "23:59:59.0000001"
        );
        assert_eq!(time(Time::new(45_296_789, 3)), "12:34:56.789");
    }

    #[test]
    fn datetime_milliseconds_are_rounded_as_the_server_shows_them() {
        let at = |fragments| datetime(DateTime::new(44_925, fragments));
        assert_eq!(at(0), "2023-01-01 00:00:00.000");
        assert_eq!(at(1), "2023-01-01 00:00:00.003");
        assert_eq!(at(2), "2023-01-01 00:00:00.007");
        assert_eq!(at(300 * 3600 * 8 + 150), "2023-01-01 08:00:00.500");
        assert_eq!(
            small_datetime(SmallDateTime::new(44_925, 8 * 60 + 30)),
            "2023-01-01 08:30:00"
        );
        assert_eq!(datetime(DateTime::new(-1, 0)), "1899-12-31 00:00:00.000");
    }

    #[test]
    fn an_offset_moves_the_utc_time_and_follows_it() {
        let utc = DateTime2::new(Date::new(738_520), Time::new(8 * 3_600 * 10_000_000, 7));
        assert_eq!(
            datetime_offset(DateTimeOffset::new(utc, 90)),
            "2023-01-01 09:30:00.0000000 +01:30"
        );
        // West of Greenwich, across midnight.
        let early = DateTime2::new(Date::new(738_520), Time::new(3_600, 0));
        assert_eq!(
            datetime_offset(DateTimeOffset::new(early, -300)),
            "2022-12-31 20:00:00 -05:00"
        );
    }

    #[test]
    fn decimals_keep_their_scale_and_sign() {
        assert_eq!(numeric(Numeric::new_with_scale(1234, 2)), "12.34");
        assert_eq!(numeric(Numeric::new_with_scale(-5, 3)), "-0.005");
        assert_eq!(numeric(Numeric::new_with_scale(12, 0)), "12");
        assert_eq!(numeric(Numeric::new_with_scale(0, 2)), "0.00");
        assert_eq!(
            money(&ColumnData::F64(Some(12.5))).as_deref(),
            Some("12.5000")
        );
    }

    /// Review of K88 (D-156): a money tiberius cannot give exactly is shown
    /// as approximate, never with four wrong decimals.
    #[test]
    fn a_money_is_exact_or_says_it_is_not() {
        // What tiberius-ng 0.13.2 makes of the stored 64-bit value.
        let shown = |raw: i64| money(&ColumnData::F64(Some(raw as f64 / 1e4))).unwrap();
        let exact = |raw: i64| numeric(Numeric::new_with_scale(i128::from(raw), 4));
        assert_eq!(shown(i64::MAX), "≈922337203685477.6");
        assert_eq!(shown(i64::MIN), "≈-922337203685477.6");
        assert_eq!(shown(1_234_567_890_123_456), "123456789012.3456");
        assert_eq!(shown(-5), "-0.0005");
        for start in [
            0,
            5_497_558_138_860_000,
            8_000_000_000_000_000,
            -9_007_199_254_740_000,
        ] {
            let mut approximate = 0;
            for raw in start..start + 20_000 {
                let text = shown(raw);
                match text.strip_prefix('≈') {
                    Some(_) => approximate += 1,
                    None => assert_eq!(text, exact(raw), "{raw}"),
                }
            }
            // Exact while one stored value gives one float.
            assert_eq!(
                approximate == 0,
                start.unsigned_abs() < 5_497_558_138_880_000,
                "{start}"
            );
        }
    }
}
