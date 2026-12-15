use chrono::{DateTime, NaiveDate};
use serde_json::{json, Value};
use terminal_analytics::positioning::{as_known, metrics, MissingReason, Quality, Ratio};
use terminal_domain::{identity::TradingDate, positioning::Family};
use terminal_provider_moex::{
    futoi::{parse, Access, PAGE_LIMIT},
    futoi_history::{history, latest, DateRange, GapReason, Query},
};

// FM-FUT-SAMPLE in docs/research/Finam_MOEX_Positioning_Audit.md, originally
// published in MOEX's notebook. Only the response envelope and dates bounds
// are constructed here; these two rows are the published sample, not live data.
fn sample() -> Value {
    let fields = [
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
    let metadata: serde_json::Map<String, Value> = fields
        .iter()
        .map(|(name, ty)| ((*name).into(), json!({"type": ty})))
        .collect();
    json!({
        "futoi": {
            "metadata": metadata,
            "columns": fields.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            "data": [
                [7396, 57, "2025-09-16", "23:50:00", "Si", "FIZ", 1242123, 1342558, -100435, 17231, 2251, "2025-09-16 23:50:10", "2025-09-17"],
                [7396, 57, "2025-09-16", "23:50:00", "Si", "YUR", -1242123, 4713864, -5955987, 445, 157, "2025-09-16 23:50:10", "2025-09-17"]
            ]
        },
        "futoi.dates": {
            "metadata": {"from": {"type": "date"}, "till": {"type": "date"}},
            "columns": ["from", "till"],
            "data": [["2025-09-16", "2025-09-16"]]
        }
    })
}

fn timestamp(value: &str) -> i64 {
    DateTime::parse_from_rfc3339(value).unwrap().timestamp()
}

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2025, 9, 16).unwrap()
}

#[test]
fn published_sample_flows_through_history_availability_and_metrics() {
    let family = Family::new("Si").unwrap();
    let input = serde_json::to_vec(&sample()).unwrap();
    let published = timestamp("2025-09-16T20:50:10Z");
    let delayed = published + 15 * 86_400;
    let range = DateRange {
        from: day(),
        till: day(),
    };
    let result = history(&family, day(), day(), 1, |_, query| {
        assert_eq!(query, Query::History(range));
        parse(&input, Access::PublicDelayed, published)
    })
    .unwrap();
    assert!(result.gaps.is_empty(), "{:?}", result.gaps);
    assert_eq!(result.rows.len(), 2);
    assert_eq!(
        as_known(&result.rows, &family, delayed - 1, u64::MAX, &[]),
        Err(Quality::Missing)
    );
    let pair = as_known(&result.rows, &family, delayed, u64::MAX, &[]).unwrap();
    assert_eq!(
        pair.physical.session_date,
        Some(TradingDate::new("2025-09-17").unwrap())
    );
    assert_eq!(pair.physical.session_date, pair.legal.session_date);
    assert_eq!(pair.physical.traded_at, timestamp("2025-09-16T20:50:00Z"));
    assert_eq!(pair.physical.available_at, delayed);
    assert_eq!(pair.legal.position.net(), -1_242_123);
    let physical = metrics(&pair.physical.position);
    assert_eq!(physical.net, 1_242_123);
    assert_eq!(physical.gross, 1_442_993);
    assert_eq!(physical.long_persons, 17_231);
    assert_eq!(physical.short_persons, 2_251);
    assert_eq!(
        physical.imbalance,
        Ok(Ratio {
            numerator: 1_242_123,
            denominator: 1_442_993,
        })
    );
    assert_eq!(
        physical.average_short,
        Ok(Ratio {
            numerator: 100_435,
            denominator: 2_251,
        })
    );
    assert_eq!(
        as_known(&result.rows, &family, delayed, 60, &[]),
        Err(Quality::Stale)
    );

    // Archive download after the public delay must not be visible before receipt.
    let received = delayed + 3_600;
    let late = history(&family, day(), day(), 1, |_, _| {
        parse(&input, Access::PublicDelayed, received)
    })
    .unwrap();
    assert_eq!(
        as_known(&late.rows, &family, received - 1, u64::MAX, &[]),
        Err(Quality::Missing)
    );
    assert!(as_known(&late.rows, &family, received, u64::MAX, &[]).is_ok());
}

#[test]
fn session_mismatch_and_missing_denominator_survive_parsing_and_history() {
    let family = Family::new("Si").unwrap();
    let published = timestamp("2025-09-16T20:50:10Z");
    let mut synthetic = sample();
    synthetic["futoi"]["data"][0][9] = json!(0);
    let input = serde_json::to_vec(&synthetic).unwrap();
    let result = history(&family, day(), day(), 1, |_, _| {
        parse(&input, Access::Authorized, published)
    })
    .unwrap();
    let pair = as_known(&result.rows, &family, published, 60, &[]).unwrap();
    assert_eq!(
        metrics(&pair.physical.position).average_long,
        Err(MissingReason::ZeroDenominator)
    );

    synthetic["futoi"]["data"][1][12] = json!("2025-09-16");
    let input = serde_json::to_vec(&synthetic).unwrap();
    let result = history(&family, day(), day(), 1, |_, _| {
        parse(&input, Access::Authorized, published)
    })
    .unwrap();
    assert_eq!(
        as_known(&result.rows, &family, published, 60, &[]),
        Err(Quality::Conflict)
    );

    synthetic["futoi"]["data"][1][12] = Value::Null;
    let input = serde_json::to_vec(&synthetic).unwrap();
    let result = history(&family, day(), day(), 1, |_, _| {
        parse(&input, Access::Authorized, published)
    })
    .unwrap();
    assert!(result.rows.iter().any(|row| row.session_date.is_none()));
}

#[test]
fn parsed_latest_and_saturated_single_day_never_imply_completeness() {
    let family = Family::new("Si").unwrap();
    let mut response = sample();
    let originals = response["futoi"]["data"].as_array().unwrap().clone();
    response["futoi"]["data"] =
        Value::Array(originals.into_iter().cycle().take(PAGE_LIMIT).collect());
    let input = serde_json::to_vec(&response).unwrap();
    let received = timestamp("2025-09-16T20:50:10Z");
    let last = latest(&family, |_, query| {
        assert_eq!(query, Query::Latest);
        parse(&input, Access::Authorized, received)
    });
    assert!(last
        .gaps
        .iter()
        .any(|gap| gap.reason == GapReason::LatestIsNotHistory));
    assert_eq!(last.evidence[0].rows, PAGE_LIMIT);

    let history = history(&family, day(), day(), 1, |_, _| {
        parse(&input, Access::Authorized, received)
    })
    .unwrap();
    assert!(history
        .gaps
        .iter()
        .any(|gap| gap.reason == GapReason::SaturatedDay));
    assert_eq!(history.evidence[0].rows, PAGE_LIMIT);
}
