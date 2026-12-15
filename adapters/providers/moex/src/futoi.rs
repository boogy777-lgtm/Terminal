//! Decoder for MOEX ISS FUTOI responses, not a transport or coverage assertion.
//!
//! `available_at` is an observed-time policy: the later of receipt and
//! publication plus the selected access profile's delay. In particular, an
//! archival response received today is not treated as observed in the past.

use chrono::{FixedOffset, NaiveDate, NaiveDateTime, TimeZone};
use serde_json::Value;
use std::{collections::HashSet, fmt};
use terminal_domain::{
    identity::TradingDate,
    positioning::{Cohort, Family, Position, PositionError, PositionRow},
};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_COLUMNS: usize = 128;
/// Maximum number of FUTOI records in one response; reaching it is not coverage proof.
pub const PAGE_LIMIT: usize = 1_000;
const FIELDS: [(&str, &str); 13] = [
    ("sess_id", "int32"),
    ("seqnum", "int32"),
    ("tradedate", "date"),
    ("tradetime", "time"),
    ("ticker", "string"),
    ("clgroup", "string"),
    ("pos", "int64"),
    ("pos_long", "int64"),
    ("pos_short", "int64"),
    ("pos_long_num", "int64"),
    ("pos_short_num", "int64"),
    ("systime", "datetime"),
    ("trade_session_date", "date"),
];
const DATE_FIELDS: [(&str, &str); 2] = [("from", "date"), ("till", "date")];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    PublicDelayed,
    Authorized,
}

impl Access {
    pub fn delay_seconds(self) -> i64 {
        match self {
            Self::PublicDelayed => 15 * 86_400,
            Self::Authorized => 0,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Page {
    pub rows: Vec<PositionRow>,
    /// Bounds actually supplied in `futoi.dates`; not proof of complete history.
    pub dates: Option<(NaiveDate, NaiveDate)>,
}

#[derive(Debug)]
pub enum Error {
    InputTooLarge,
    Json(serde_json::Error),
    ProviderError,
    Malformed {
        section: &'static str,
        detail: String,
    },
    Column {
        section: &'static str,
        detail: String,
    },
    Row {
        row: usize,
        field: &'static str,
        detail: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooLarge => write!(f, "FUTOI response exceeds {MAX_BYTES} bytes"),
            Self::Json(e) => write!(f, "invalid FUTOI JSON: {e}"),
            Self::ProviderError => f.write_str("MOEX FUTOI returned an ERROR_MESSAGE envelope"),
            Self::Malformed { section, detail } => write!(f, "{section}: {detail}"),
            Self::Column { section, detail } => write!(f, "{section} columns: {detail}"),
            Self::Row { row, field, detail } => {
                write!(f, "futoi row {row} field {field}: {detail}")
            }
        }
    }
}

impl std::error::Error for Error {}

fn malformed(section: &'static str, detail: impl Into<String>) -> Error {
    Error::Malformed {
        section,
        detail: detail.into(),
    }
}

fn row_error(row: usize, field: &'static str, detail: impl Into<String>) -> Error {
    Error::Row {
        row,
        field,
        detail: detail.into(),
    }
}

struct Table<'a> {
    section: &'static str,
    indexes: Vec<usize>,
    width: usize,
    rows: &'a [Value],
}

impl<'a> Table<'a> {
    fn new(
        root: &'a Value,
        section: &'static str,
        fields: &[(&str, &str)],
        limit: usize,
    ) -> Result<Self, Error> {
        let object = root
            .as_object()
            .ok_or_else(|| malformed(section, "expected object"))?;
        let columns = object
            .get("columns")
            .and_then(Value::as_array)
            .ok_or_else(|| malformed(section, "missing or invalid columns array"))?;
        if columns.len() > MAX_COLUMNS {
            return Err(Error::Column {
                section,
                detail: format!("more than {MAX_COLUMNS} columns"),
            });
        }
        let mut names = HashSet::new();
        for value in columns {
            let name = value.as_str().ok_or_else(|| Error::Column {
                section,
                detail: "column name is not a string".into(),
            })?;
            if !names.insert(name) {
                return Err(Error::Column {
                    section,
                    detail: "duplicate column name".into(),
                });
            }
        }
        let indexes = fields
            .iter()
            .map(|(name, _)| {
                columns
                    .iter()
                    .position(|v| v.as_str() == Some(*name))
                    .ok_or_else(|| Error::Column {
                        section,
                        detail: format!("missing column {name}"),
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(metadata) = object.get("metadata") {
            let metadata = metadata
                .as_object()
                .ok_or_else(|| malformed(section, "metadata must be an object"))?;
            for (name, expected) in fields {
                let actual = metadata
                    .get(*name)
                    .and_then(Value::as_object)
                    .and_then(|entry| entry.get("type"))
                    .and_then(Value::as_str);
                if actual != Some(*expected) {
                    return Err(malformed(
                        section,
                        format!("metadata type for {name}: expected {expected}"),
                    ));
                }
            }
        }
        let rows = object
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| malformed(section, "missing or invalid data array"))?;
        if rows.len() > limit {
            return Err(malformed(section, format!("more than {limit} rows")));
        }
        Ok(Self {
            section,
            indexes,
            width: columns.len(),
            rows,
        })
    }

    fn row(&self, index: usize) -> Result<&'a [Value], Error> {
        let row = self.rows[index]
            .as_array()
            .ok_or_else(|| malformed(self.section, format!("row {index} is not an array")))?;
        if row.len() != self.width {
            return Err(malformed(
                self.section,
                format!(
                    "row {index} has {} values, expected {}",
                    row.len(),
                    self.width
                ),
            ));
        }
        Ok(row)
    }
}

fn text<'a>(value: &'a Value, row: usize, field: &'static str) -> Result<&'a str, Error> {
    value
        .as_str()
        .ok_or_else(|| row_error(row, field, "expected string"))
}

fn integer(value: &Value, row: usize, field: &'static str) -> Result<i64, Error> {
    // Number's lexical representation is preserved by serde_json's arbitrary_precision.
    // Parsing the token as i64 rejects decimals, exponents, strings and overflow.
    let number = value
        .as_number()
        .ok_or_else(|| row_error(row, field, "expected integer JSON number"))?;
    number.as_i64().ok_or_else(|| {
        row_error(
            row,
            field,
            "expected exact signed 64-bit integer JSON number",
        )
    })
}

fn date(value: &str) -> Option<NaiveDate> {
    let b = value.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !b
            .iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return None;
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()
}

fn moscow_timestamp(value: &str) -> Option<i64> {
    let b = value.as_bytes();
    if b.len() != 19
        || b[10] != b' '
        || b[13] != b':'
        || b[16] != b':'
        || date(&value[..10]).is_none()
        || !b[11..]
            .iter()
            .enumerate()
            .all(|(i, c)| i == 2 || i == 5 || c.is_ascii_digit())
    {
        return None;
    }
    let local = NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S").ok()?;
    // Exclude the transition day, whose repeated hour is ambiguous.
    if local.date() < NaiveDate::from_ymd_opt(2014, 10, 27)? {
        return None;
    }
    FixedOffset::east_opt(3 * 3600)?
        .from_local_datetime(&local)
        .single()
        .map(|v| v.timestamp())
}

/// Parse one response. Exactly 1000 rows are allowed, but do not imply coverage.
///
/// The published access delay is applied to `systime`, with checked arithmetic.
/// `received_at` is an observation in UTC Unix seconds and floors availability;
/// it must be supplied by the caller, not reconstructed from the payload.
pub fn parse(input: &[u8], access: Access, received_at: i64) -> Result<Page, Error> {
    if input.len() > MAX_BYTES {
        return Err(Error::InputTooLarge);
    }
    let root: Value = serde_json::from_slice(input).map_err(Error::Json)?;
    let object = root
        .as_object()
        .ok_or_else(|| malformed("response", "expected object"))?;
    let futoi = object
        .get("futoi")
        .ok_or_else(|| malformed("futoi", "missing section"))?;
    if futoi
        .get("columns")
        .and_then(Value::as_array)
        .is_some_and(|columns| columns.len() == 1 && columns[0].as_str() == Some("ERROR_MESSAGE"))
    {
        // The server can return an error in a successful HTTP response. Do not
        // echo the provider-controlled message into diagnostics.
        return Err(Error::ProviderError);
    }
    let table = Table::new(futoi, "futoi", &FIELDS, PAGE_LIMIT)?;
    let mut rows = Vec::with_capacity(table.rows.len());
    for i in 0..table.rows.len() {
        let row = table.row(i)?;
        let get = |n: usize| &row[table.indexes[n]];
        let n = |index: usize| integer(get(index), i, FIELDS[index].0);
        let s = |index: usize| text(get(index), i, FIELDS[index].0);
        let session = n(0)?;
        let sequence = n(1)?;
        for (field, value) in [("sess_id", session), ("seqnum", sequence)] {
            if i32::try_from(value).is_err() {
                return Err(row_error(
                    i,
                    field,
                    "integer is outside the MOEX int32 range",
                ));
            }
        }
        let trade_date = s(2)?;
        let trade_time = s(3)?;
        let traded_at =
            moscow_timestamp(&format!("{trade_date} {trade_time}")).ok_or_else(|| {
                row_error(
                    i,
                    "tradedate/tradetime",
                    "invalid Moscow date/time or before fixed UTC+03",
                )
            })?;
        let family = Family::new(s(4)?)
            .map_err(|e| row_error(i, "ticker", format!("invalid family: {e:?}")))?;
        let cohort = match s(5)? {
            "FIZ" => Cohort::PhysicalPerson,
            "YUR" => Cohort::LegalEntity,
            _ => return Err(row_error(i, "clgroup", "unknown cohort")),
        };
        let net = n(6)?;
        let long = n(7)?;
        let short = n(8)?;
        let long_persons = n(9)?;
        let short_persons = n(10)?;
        let position =
            Position::new(net, long, short, long_persons, short_persons).map_err(|e| {
                let field = match e {
                    PositionError::InvalidSign => {
                        if long < 0 {
                            "pos_long"
                        } else {
                            "pos_short"
                        }
                    }
                    PositionError::InconsistentNet => "pos",
                    PositionError::NegativePersons => {
                        if long_persons < 0 {
                            "pos_long_num"
                        } else {
                            "pos_short_num"
                        }
                    }
                };
                row_error(i, field, e.to_string())
            })?;
        let published_at = moscow_timestamp(s(11)?).ok_or_else(|| {
            row_error(
                i,
                "systime",
                "invalid Moscow datetime or before fixed UTC+03",
            )
        })?;
        let session_date =
            if get(12).is_null() {
                None
            } else {
                let session_date_text = s(12)?;
                if date(session_date_text).is_none() {
                    return Err(row_error(i, "trade_session_date", "invalid date"));
                }
                Some(TradingDate::new(session_date_text).map_err(|e| {
                    row_error(i, "trade_session_date", format!("invalid date: {e:?}"))
                })?)
            };
        let available_at = published_at
            .checked_add(access.delay_seconds())
            .ok_or_else(|| row_error(i, "systime", "availability timestamp overflow"))?
            .max(received_at);
        rows.push(PositionRow {
            family,
            cohort,
            session,
            sequence,
            traded_at,
            published_at,
            session_date,
            received_at,
            available_at,
            position,
        });
    }
    let dates = if let Some(value) = object.get("futoi.dates") {
        let table = Table::new(value, "futoi.dates", &DATE_FIELDS, 1)?;
        if table.rows.is_empty() {
            None
        } else {
            let row = table.row(0)?;
            let bound = |index: usize| -> Result<NaiveDate, Error> {
                let name = DATE_FIELDS[index].0;
                let value = row[table.indexes[index]]
                    .as_str()
                    .and_then(date)
                    .ok_or_else(|| malformed("futoi.dates", format!("invalid {name} date")))?;
                Ok(value)
            };
            let from = bound(0)?;
            let till = bound(1)?;
            if from > till {
                return Err(malformed("futoi.dates", "from is after till"));
            }
            Some((from, till))
        }
    } else {
        None
    };
    Ok(Page { rows, dates })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // MOEX official OpenAPI:
    // https://github.com/moexalgo/moexalgo.github.io/blob/0443bf45286702ed91d5ee341b422bc28da04bdc/static/openapi/openapi.yaml
    // /iss/analyticalproducts/futoi/securities/{ticker}.json, lines 3915-3977. The published Si
    // examples are from 2026-01-09; session date is 2026-01-12. The same
    // example was confirmed live using from=2026-01-09&till=2026-01-09. Unlike a
    // live observation, the accompanying dates example ends 2026-01-09.
    fn official() -> Value {
        let metadata: serde_json::Map<String, Value> = FIELDS
            .iter()
            .map(|(name, ty)| ((*name).into(), json!({"type": ty})))
            .collect();
        json!({
            "futoi": {
                "metadata": metadata,
                "columns": FIELDS.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
                "data": [
                    [7475, 58, "2026-01-09", "23:50:00", "Si", "YUR", -1301278, 3282087, -4583365, 395, 108, "2026-01-09 23:50:09", "2026-01-12"],
                    [7475, 58, "2026-01-09", "23:50:00", "Si", "FIZ", 1301278, 1403249, -101971, 14517, 2426, "2026-01-09 23:50:09", "2026-01-12"]
                ]
            },
            "futoi.dates": {
                "metadata": {"from":{"type":"date"}, "till":{"type":"date"}},
                "columns": ["from", "till"],
                "data": [["2020-01-03", "2026-01-09"]]
            }
        })
    }

    fn decode(value: &Value, access: Access, received: i64) -> Result<Page, Error> {
        parse(&serde_json::to_vec(value).unwrap(), access, received)
    }

    #[test]
    fn official_si_preserves_all_fields_and_observed_delay() {
        let received = 1_767_991_000;
        let page = decode(&official(), Access::PublicDelayed, received).unwrap();
        assert_eq!(
            page.dates,
            Some((date("2020-01-03").unwrap(), date("2026-01-09").unwrap()))
        );
        assert_eq!(page.rows.len(), 2);
        let yur = &page.rows[0];
        assert_eq!(yur.family.as_str(), "Si");
        assert_eq!(yur.cohort, Cohort::LegalEntity);
        assert_eq!((yur.session, yur.sequence), (7475, 58));
        assert_eq!(yur.traded_at, 1_767_991_800);
        assert_eq!(yur.published_at, 1_767_991_809);
        assert_eq!(
            yur.session_date,
            Some(TradingDate::new("2026-01-12").unwrap())
        );
        assert_eq!(yur.received_at, received);
        assert_eq!(yur.available_at, 1_767_991_809 + 15 * 86_400);
        assert_eq!(
            yur.position,
            Position::new(-1301278, 3282087, -4583365, 395, 108).unwrap()
        );
        let fiz = &page.rows[1];
        assert_eq!(fiz.cohort, Cohort::PhysicalPerson);
        assert_eq!(
            fiz.position,
            Position::new(1301278, 1403249, -101971, 14517, 2426).unwrap()
        );
        let authorized = decode(&official(), Access::Authorized, i64::MAX).unwrap();
        assert_eq!(authorized.rows[0].available_at, i64::MAX);
        let authorized = decode(&official(), Access::Authorized, 0).unwrap();
        assert_eq!(
            authorized.rows[0].available_at,
            authorized.rows[0].published_at
        );
        let delayed_late = decode(&official(), Access::PublicDelayed, i64::MAX).unwrap();
        assert_eq!(delayed_late.rows[0].available_at, i64::MAX);
        assert_eq!(Access::PublicDelayed.delay_seconds(), 15 * 86_400);
        assert_eq!(Access::Authorized.delay_seconds(), 0);
    }

    #[test]
    fn observed_null_session_dates_preserve_all_rows_and_counts() {
        // Live HTTPS Si response for 2026-01-09: 350 rows, two null session
        // dates. This is the observed YUR row; the other 349 here are synthetic.
        let observed = json!([
            7475,
            1,
            "2026-01-09",
            "19:05:00",
            "Si",
            "YUR",
            -1305696,
            3277932,
            -4583628,
            395,
            109,
            "2026-01-09 19:05:07",
            null
        ]);
        let mut v = official();
        let known = v["futoi"]["data"][0].clone();
        let mut rows = vec![known; 350];
        rows[0] = observed;
        rows[1][12] = Value::Null;
        v["futoi"]["data"] = Value::Array(rows);
        let page = decode(&v, Access::Authorized, 0).unwrap();
        assert_eq!(page.rows.len(), 350);
        assert_eq!(
            page.rows
                .iter()
                .filter(|row| row.session_date.is_none())
                .count(),
            2
        );
        assert_eq!(
            page.rows[0].position,
            Position::new(-1305696, 3277932, -4583628, 395, 109).unwrap()
        );
        assert_eq!(page.rows[0].session_date, None);
        assert_eq!(
            page.rows[2].session_date,
            Some(TradingDate::new("2026-01-12").unwrap())
        );
    }

    #[test]
    fn shuffled_columns_and_large_exact_integers() {
        let mut v = official();
        // Above 2^53: no floating-point or JavaScript number conversion.
        let row = v["futoi"]["data"][0].as_array_mut().unwrap();
        row[6] = json!(9_007_199_254_740_993_i64);
        row[7] = json!(9_007_199_254_740_994_i64);
        row[8] = json!(-1);
        row[9] = json!(9_007_199_254_740_995_i64);
        let cols = v["futoi"]["columns"].as_array_mut().unwrap();
        cols.reverse();
        for row in v["futoi"]["data"].as_array_mut().unwrap() {
            row.as_array_mut().unwrap().reverse();
        }
        v["futoi.dates"]["columns"] = json!(["till", "from"]);
        v["futoi.dates"]["data"] = json!([["2026-01-09", "2020-01-03"]]);
        let page = decode(&v, Access::Authorized, 0).unwrap();
        assert_eq!(
            page.rows[0].position,
            Position::new(
                9_007_199_254_740_993,
                9_007_199_254_740_994,
                -1,
                9_007_199_254_740_995,
                108
            )
            .unwrap()
        );
        assert_eq!(page.rows[0].family.as_str(), "Si");
        assert_eq!(page.dates.unwrap().0, date("2020-01-03").unwrap());
    }

    #[test]
    fn rejects_missing_duplicate_and_bad_metadata() {
        let mut v = official();
        v["futoi"]["columns"][0] = json!("unknown");
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("missing column sess_id"));
        let mut v = official();
        v["futoi"]["columns"][12] = json!("unknown");
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("missing column trade_session_date"));
        let mut v = official();
        v["futoi"]["columns"][0] = json!("seqnum");
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("duplicate column name"));
        let mut v = official();
        v["futoi"]["metadata"]["pos"]["type"] = json!("double");
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("metadata type for pos"));
        let mut v = official();
        v["futoi.dates"]["metadata"]["from"]["type"] = json!("string");
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("metadata type for from"));
        let mut v = official();
        v["futoi"].as_object_mut().unwrap().remove("metadata");
        assert!(decode(&v, Access::Authorized, 0).is_ok());
    }

    #[test]
    fn detects_moex_error_envelope_without_echoing_message() {
        let response = json!({
            "futoi": {
                "columns": ["ERROR_MESSAGE"],
                "data": [["Invalid date value."]],
                "metadata": {"ERROR_MESSAGE": {"type": "string"}}
            }
        });
        let error = decode(&response, Access::PublicDelayed, 0).unwrap_err();
        assert!(matches!(&error, Error::ProviderError));
        assert_eq!(
            error.to_string(),
            "MOEX FUTOI returned an ERROR_MESSAGE envelope"
        );
        let mut response = response;
        response["futoi"]["data"][0][0] = json!("provider text ".repeat(10_000));
        assert_eq!(
            decode(&response, Access::Authorized, 0)
                .unwrap_err()
                .to_string(),
            "MOEX FUTOI returned an ERROR_MESSAGE envelope"
        );
    }

    #[test]
    fn rejects_signs_net_and_numeric_coercions() {
        for (index, value, field) in [
            (7, json!(-1), "pos_long"),
            (8, json!(1), "pos_short"),
            (9, json!(-1), "pos_long_num"),
            (10, json!(-1), "pos_short_num"),
            (6, json!(1), "pos"),
            (7, json!("3282087"), "pos_long"),
            (7, json!(3282087.0), "pos_long"),
        ] {
            let mut v = official();
            v["futoi"]["data"][0][index] = value;
            let error = decode(&v, Access::Authorized, 0).unwrap_err().to_string();
            assert!(error.contains(field), "{error}");
        }
        // Exercise lexical tokens, not serde_json's json! float formatting.
        for token in ["1e0", "9223372036854775808", "-9223372036854775809"] {
            let raw = serde_json::to_string(&official())
                .unwrap()
                .replacen("-1301278", token, 1);
            assert!(
                parse(raw.as_bytes(), Access::Authorized, 0).is_err(),
                "{token}"
            );
        }
        let mut v = official();
        v["futoi"]["data"][0][0] = json!(2_147_483_648_i64);
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("int32 range"));
        let mut v = official();
        v["futoi"]["data"][0][6] = json!(-1);
        v["futoi"]["data"][0][7] = json!(i64::MAX);
        v["futoi"]["data"][0][8] = json!(i64::MIN);
        let page = decode(&v, Access::Authorized, 0).unwrap();
        assert_eq!(page.rows[0].position.signed_short(), i64::MIN);
        assert_eq!(
            page.rows[0].position.short(),
            9_223_372_036_854_775_808_i128
        );
    }

    #[test]
    fn dates_time_and_shape_are_validated_without_coverage_inference() {
        let mut v = official();
        v.as_object_mut().unwrap().remove("futoi.dates");
        assert_eq!(decode(&v, Access::Authorized, 0).unwrap().dates, None);
        v["futoi.dates"] = json!({"columns":["from","till"], "data":[]});
        assert_eq!(decode(&v, Access::Authorized, 0).unwrap().dates, None);
        v["futoi.dates"]["data"] = json!([["2026-01-10", "2026-01-09"]]);
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("from is after till"));
        v["futoi.dates"]["data"] =
            json!([["2026-01-01", "2026-01-09"], ["2026-01-01", "2026-01-10"]]);
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("more than 1 rows"));
        let mut v = official();
        v["futoi"]["data"][0][2] = json!("2026-02-29");
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("tradedate/tradetime"));
        let mut v = official();
        v["futoi"]["data"][0][11] = json!("2014-10-26 01:30:00");
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("systime"));
        let mut v = official();
        v["futoi"]["data"][0][12] = json!("2026-13-01");
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("trade_session_date"));
        v["futoi"]["data"][0][12] = json!(123);
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("trade_session_date"));
        let mut v = official();
        v["futoi"]["data"][0][5] = json!("OTHER");
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("unknown cohort"));
        let mut v = official();
        v["futoi"]["data"][0].as_array_mut().unwrap().pop();
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("expected 13"));
    }

    #[test]
    fn bounded_rows_and_input() {
        let mut v = official();
        let row = v["futoi"]["data"][0].clone();
        v["futoi"]["data"] = Value::Array(vec![row.clone(); PAGE_LIMIT]);
        assert_eq!(
            decode(&v, Access::Authorized, 0).unwrap().rows.len(),
            PAGE_LIMIT
        );
        v["futoi"]["data"].as_array_mut().unwrap().push(row);
        assert!(decode(&v, Access::Authorized, 0)
            .unwrap_err()
            .to_string()
            .contains("more than 1000 rows"));
        assert!(matches!(
            parse(&vec![b' '; MAX_BYTES + 1], Access::Authorized, 0),
            Err(Error::InputTooLarge)
        ));
    }
}
