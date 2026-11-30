//! The crate's reply value as Kerno's own ([`RespValue`]): no type of the
//! `redis` crate leaves this crate.

use kerno_core::keyvalue::RespValue;
use redis::Value;

/// `value` as Kerno's reply tree, every kind kept: bytes stay bytes, a
/// map's keys of any kind, a big number its digits.
pub(crate) fn resp(value: Value) -> RespValue {
    let pairs = |pairs: Vec<(Value, Value)>| {
        pairs
            .into_iter()
            .map(|(key, value)| (resp(key), resp(value)))
            .collect()
    };
    let all = |items: Vec<Value>| items.into_iter().map(resp).collect();
    match value {
        Value::Nil => RespValue::Nil,
        Value::Int(number) => RespValue::Int(number),
        Value::BulkString(bytes) => RespValue::Bulk(bytes),
        Value::SimpleString(text) => RespValue::Simple(text),
        Value::Okay => RespValue::Okay,
        Value::Array(items) => RespValue::Array(all(items)),
        Value::Map(map) => RespValue::Map(pairs(map)),
        Value::Set(items) => RespValue::Set(all(items)),
        Value::Double(number) => RespValue::Double(number),
        Value::Boolean(flag) => RespValue::Boolean(flag),
        Value::VerbatimString { format, text } => RespValue::Verbatim {
            format: format.to_string(),
            text,
        },
        // Without the crate's `num-bigint` feature, the digits as bytes.
        Value::BigNumber(digits) => {
            RespValue::BigNumber(String::from_utf8_lossy(&digits).into_owned())
        }
        Value::Push { kind, data } => RespValue::Push {
            kind: kind.to_string(),
            data: all(data),
        },
        Value::Attribute { data, attributes } => RespValue::Attribute {
            data: Box::new(resp(*data)),
            attributes: pairs(attributes),
        },
        Value::ServerError(error) => RespValue::Error {
            code: Some(error.code().to_string()),
            message: error.details().unwrap_or_default().to_string(),
        },
        // A kind of a later release of the crate: said, never dropped.
        other => RespValue::Error {
            code: None,
            message: format!("a reply Kerno cannot read: {other:?}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind of the trial's replies (`HGETALL` a map, scores as
    /// doubles with infinities, a script's `{big_number=…}`, `INFO` verbatim),
    /// parsed from the bytes the servers send, by the crate's own parser.
    #[test]
    fn every_resp3_kind_becomes_kerno_s_own() {
        let parse = |bytes: &[u8]| resp(redis::parse_redis_value(bytes).unwrap());
        assert_eq!(
            parse(b"%2\r\n$1\r\na\r\n:1\r\n:7\r\n#t\r\n"),
            RespValue::Map(vec![
                (RespValue::Bulk(b"a".to_vec()), RespValue::Int(1)),
                (RespValue::Int(7), RespValue::Boolean(true)),
            ])
        );
        assert_eq!(
            parse(b"*3\r\n,inf\r\n,-inf\r\n,1.5\r\n"),
            RespValue::Array(vec![
                RespValue::Double(f64::INFINITY),
                RespValue::Double(f64::NEG_INFINITY),
                RespValue::Double(1.5),
            ])
        );
        assert!(matches!(parse(b",nan\r\n"), RespValue::Double(n) if n.is_nan()));
        assert_eq!(
            parse(b"(3492890328409238509324850943850943825024385\r\n"),
            RespValue::BigNumber("3492890328409238509324850943850943825024385".into())
        );
        assert_eq!(
            parse(b"=15\r\ntxt:Some string\r\n"),
            RespValue::Verbatim {
                format: "txt".into(),
                text: "Some string".into()
            }
        );
        assert_eq!(
            parse(b"$4\r\n\xff\xfe\n \r\n"),
            RespValue::Bulk(b"\xff\xfe\n ".to_vec())
        );
        assert_eq!(
            parse(b"~2\r\n+a\r\n_\r\n"),
            RespValue::Set(vec![RespValue::Simple("a".into()), RespValue::Nil])
        );
        assert_eq!(
            parse(b"*2\r\n+OK\r\n-WRONGTYPE Operation against a key\r\n"),
            RespValue::Array(vec![
                RespValue::Okay,
                RespValue::Error {
                    code: Some("WRONGTYPE".into()),
                    message: "Operation against a key".into()
                }
            ])
        );
        assert_eq!(
            parse(b">2\r\n$10\r\ninvalidate\r\n*1\r\n$1\r\nk\r\n"),
            RespValue::Push {
                kind: "invalidate".into(),
                data: vec![RespValue::Array(vec![RespValue::Bulk(b"k".to_vec())])]
            }
        );
    }
}
