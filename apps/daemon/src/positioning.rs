use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use chrono::NaiveDate;
use clap::Args;
use serde_json::{json, Value};
use terminal_analytics::positioning::{
    as_known, latest_run, metrics, Measurement, MissingReason, Pair, Quality, METRICS_VERSION,
};
use terminal_domain::positioning::{Family, PositionRow};
use terminal_provider_moex::{
    futoi::{self, Access, Page},
    futoi_history::{self, GapReason, Query, ResultSet},
    PublicIss,
};

use crate::{indicators, Failure};

const REQUEST_BUDGET: usize = 12;

#[derive(Args)]
pub struct Options {
    /// MOEX futures family, aggregated across all active expiries.
    #[arg(long)]
    family: String,
    /// Inclusive first Moscow calendar date; omit both dates for latest.
    #[arg(long, requires = "till")]
    from: Option<String>,
    /// Inclusive last Moscow calendar date.
    #[arg(long, requires = "from")]
    till: Option<String>,
    /// Maximum age from market time, including the public delay.
    #[arg(long)]
    max_age_seconds: u64,
    /// Apply a FerroChart chain to each cohort's signed net contracts.
    #[arg(long, requires = "from", conflicts_with = "study")]
    step: Vec<String>,
    /// Versioned JSON definition of a signed-net indicator chain.
    #[arg(long, requires = "from")]
    study: Option<PathBuf>,
}

pub fn run(options: Options) -> Result<(), Failure> {
    let family = Family::new(&options.family)?;
    let steps = match options.study {
        Some(path) => indicators::definition(&path)?,
        None if !options.step.is_empty() => indicators::steps(&options.step)?,
        None => vec![],
    };
    if !steps.is_empty() {
        terminal_chart::validate_count_steps(&steps)?;
    }
    let range = match (options.from, options.till) {
        (Some(from), Some(till)) => Some((
            NaiveDate::parse_from_str(&from, "%Y-%m-%d")?,
            NaiveDate::parse_from_str(&till, "%Y-%m-%d")?,
        )),
        (None, None) => None,
        _ => return Err("--from and --till must be supplied together".into()),
    };
    let iss = PublicIss::new()?;
    let mut first_error = None;
    let mut fetch = |family: &Family, query: Query| -> Result<Page, String> {
        let result = (|| -> Result<Page, Failure> {
            let range = match query {
                Query::History(range) => Some((range.from, range.till)),
                Query::Latest => None,
            };
            let response = iss.futoi(family, range)?;
            response.require_success()?;
            Ok(futoi::parse(
                response.body.as_bytes(),
                Access::PublicDelayed,
                response.received_at,
            )?)
        })()
        .map_err(|error| error.to_string());
        if let Err(error) = &result {
            if first_error.is_none() {
                // Do not accidentally print an unbounded provider diagnostic.
                first_error = Some(error.chars().take(512).collect::<String>());
            }
        }
        result
    };
    let mut result = match range {
        Some((from, till)) => {
            futoi_history::history(&family, from, till, REQUEST_BUDGET, &mut fetch)
                .map_err(|error| format!("invalid FUTOI history request: {error:?}"))?
        }
        None => futoi_history::latest(&family, &mut fetch),
    };
    if result.rows.is_empty() {
        return Err(format!(
            "no usable FUTOI rows ({} requests, {} pages; gaps: {}): {}",
            result.requests,
            result.evidence.len(),
            result
                .gaps
                .iter()
                .map(|gap| gap_reason(gap.reason))
                .collect::<Vec<_>>()
                .join(", "),
            first_error
                .as_deref()
                .unwrap_or("response contained no usable rows")
        )
        .into());
    }
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
    let report = report(
        &family,
        range,
        options.max_age_seconds,
        now,
        &mut result,
        &steps,
    )?;
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}

fn gap_reason(reason: GapReason) -> &'static str {
    match reason {
        GapReason::FetchFailed => "fetch_failed",
        GapReason::BudgetExhausted => "budget_exhausted",
        GapReason::RowLimit => "row_limit",
        GapReason::SaturatedDay => "saturated_day",
        GapReason::EmptyPage => "empty_page",
        GapReason::MissingDates => "missing_dates",
        GapReason::InvalidDates => "invalid_dates",
        GapReason::OutsideDates => "outside_dates",
        GapReason::WrongFamily => "wrong_family",
        GapReason::OutsideRequest => "outside_request",
        GapReason::ConflictingRow => "conflicting_row",
        GapReason::LatestIsNotHistory => "latest_is_not_history",
    }
}

fn quality(reason: Quality) -> &'static str {
    match reason {
        Quality::Missing => "missing",
        Quality::Conflict => "conflict",
        Quality::Gap => "gap",
        Quality::Stale => "stale",
    }
}

fn ratio(value: Measurement) -> Value {
    match value {
        Ok(value) => json!({
            "numerator": value.numerator.to_string(),
            "denominator": value.denominator.to_string(),
            "missing": null
        }),
        Err(MissingReason::ZeroDenominator) => json!({
            "numerator": null,
            "denominator": null,
            "missing": "zero_denominator"
        }),
    }
}

fn cohort(row: &PositionRow) -> Value {
    let m = metrics(&row.position);
    json!({
        "provenance": {
            "as_of": row.traded_at.to_string(),
            "published": row.published_at.to_string(),
            "received": row.received_at.to_string(),
            "available": row.available_at.to_string(),
            "session_date": row.session_date.as_ref().map(|date| date.as_str()),
            "session": row.session.to_string(),
            "sequence": row.sequence.to_string()
        },
        "long": m.long.to_string(),
        "short_magnitude": m.short.to_string(),
        "signed_short": row.position.signed_short().to_string(),
        "net": m.net.to_string(),
        "gross": m.gross.to_string(),
        "long_persons": m.long_persons.to_string(),
        "short_persons": m.short_persons.to_string(),
        "ratios": {
            "imbalance": ratio(m.imbalance),
            "long_share": ratio(m.long_share),
            "average_long": ratio(m.average_long),
            "average_short": ratio(m.average_short)
        }
    })
}

fn report(
    family: &Family,
    range: Option<(NaiveDate, NaiveDate)>,
    max_age: u64,
    now: i64,
    result: &mut ResultSet,
    steps: &[terminal_chart::Step],
) -> Result<Value, Failure> {
    let unresolved = result
        .gaps
        .iter()
        .any(|gap| gap.reason != GapReason::LatestIsNotHistory);
    let selected = if unresolved {
        Err(Quality::Gap)
    } else {
        as_known(&result.rows, family, now, max_age, &[])
    };
    let (status, physical, legal) = match selected {
        Ok(pair) => ("ok", Some(cohort(pair.physical)), Some(cohort(pair.legal))),
        Err(reason) => (quality(reason), None, None),
    };
    let gaps: Vec<_> = result
        .gaps
        .iter()
        .map(|gap| {
            let (from, till) = match gap.query {
                Query::History(range) => {
                    (Some(range.from.to_string()), Some(range.till.to_string()))
                }
                Query::Latest => (None, None),
            };
            json!({"reason": gap_reason(gap.reason), "from": from, "till": till})
        })
        .collect();
    let mut output = json!({
        "family": family.as_str(),
        "unit": "contracts",
        "scope": "all_active_expiries",
        "source": "moex_iss_public_delayed",
        "metrics_version": METRICS_VERSION,
        "public_delay_seconds": Access::PublicDelayed.delay_seconds().to_string(),
        "time_unit": "unix_seconds_utc",
        "known_at": now.to_string(),
        "max_age_seconds": max_age.to_string(),
        "query": match range {
            Some((from, till)) => json!({"mode": "history", "from": from.to_string(), "till": till.to_string()}),
            None => json!({"mode": "latest", "history_coverage": false}),
        },
        "requests": result.requests.to_string(),
        "pages": result.evidence.len().to_string(),
        "received_rows": result.evidence.iter().map(|page| page.rows).sum::<usize>().to_string(),
        "retained_rows": result.rows.len().to_string(),
        "missing_session_dates": result.rows.iter().filter(|row| row.session_date.is_none()).count().to_string(),
        "coverage": "not_asserted",
        "quality": status,
        "gaps": gaps,
        "physical": physical,
        "legal": legal
    });
    if !steps.is_empty() && selected.is_ok() {
        let run = latest_run(&mut result.rows, family, now);
        let study = |net: fn(&Pair<'_>) -> i64| {
            terminal_chart::study_counts(steps, run.iter().map(|p| (p.physical.traded_at, net(p))))
        };
        let physical = study(|p| p.physical.position.net())?;
        let legal = study(|p| p.legal.position.net())?;
        output["net_study"] = json!({
            "algorithm": terminal_chart::ALGORITHM, "steps": steps, "warmup": physical.warmup,
            "gap_policy": "latest_contiguous_session", "observations": run.len(),
            "physical": indicators::readings(&physical), "legal": indicators::readings(&legal)
        });
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use terminal_domain::{
        identity::TradingDate,
        positioning::{Cohort, Position},
    };
    use terminal_provider_moex::futoi_history::{DateRange, Gap};

    fn rows() -> Vec<PositionRow> {
        [Cohort::PhysicalPerson, Cohort::LegalEntity]
            .into_iter()
            .map(|cohort| PositionRow {
                family: Family::new("Si").unwrap(),
                cohort,
                session: 1,
                sequence: 2,
                traded_at: 100,
                published_at: 110,
                session_date: Some(TradingDate::new("2026-01-09").unwrap()),
                received_at: 120,
                available_at: 130,
                position: Position::new(6, 10, -4, 2, 0).unwrap(),
            })
            .collect()
    }

    fn result(gaps: Vec<Gap>) -> ResultSet {
        ResultSet {
            rows: rows(),
            gaps,
            evidence: vec![],
            requests: 1,
        }
    }

    #[test]
    fn signed_net_studies_use_only_the_visible_contiguous_session() {
        let family = Family::new("Si").unwrap();
        let steps = indicators::steps(&[
            r#"{"name":"ema","period":2}"#.into(),
            r#"{"name":"sma","period":2,"input":"ema"}"#.into(),
        ])
        .unwrap();
        let mut history = result(vec![]);
        history.rows.clear();
        for i in [3_i64, 0, 4, 1, 2] {
            for mut r in rows() {
                let net = if r.cohort == Cohort::PhysicalPerson {
                    4 * i - 6
                } else {
                    6 - 4 * i
                };
                r.position = Position::new(net, 20, net - 20, 2, 1).unwrap();
                r.traded_at += i * 300;
                r.published_at += i * 300;
                r.received_at += i * 300;
                r.available_at += i * 300;
                history.rows.push(r);
            }
        }
        let current = |h: &mut ResultSet| report(&family, None, 100, 1030, h, &steps).unwrap();
        let out = current(&mut history);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("study.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&json!({"algorithm": terminal_chart::ALGORITHM, "steps": steps}))
                .unwrap(),
        )
        .unwrap();
        let saved = indicators::definition(&path).unwrap();
        assert_eq!(
            out["net_study"],
            report(&family, None, 100, 1030, &mut history, &saved).unwrap()["net_study"]
        );
        assert_eq!(out["net_study"]["observations"], 4);
        assert_eq!(out["net_study"]["physical"][0]["value"], 2.);
        assert_eq!(out["net_study"]["legal"][0]["value"], -2.);
        for r in history.rows.iter_mut().filter(|r| r.traded_at < 700) {
            r.session = 0;
        }
        let out = current(&mut history);
        assert_eq!(out["net_study"]["observations"], 2);
        assert!(out["net_study"]["legal"][0]["value"].is_null());
        history
            .rows
            .retain(|r| r.traded_at != 700 || r.cohort == Cohort::PhysicalPerson);
        assert_eq!(current(&mut history)["net_study"]["observations"], 1);
        history.rows.retain(|r| r.traded_at != 700);
        for r in &mut history.rows {
            r.session = 1;
        }
        assert_eq!(current(&mut history)["net_study"]["observations"], 1);
        let stale = report(&family, None, 29, 1030, &mut history, &steps).unwrap();
        assert!(stale.get("net_study").is_none());
    }

    #[test]
    fn latest_is_not_history_but_has_exact_metrics() {
        let family = Family::new("Si").unwrap();
        let mut result = result(vec![Gap {
            query: Query::Latest,
            reason: GapReason::LatestIsNotHistory,
        }]);
        let output = report(&family, None, 100, 130, &mut result, &[]).unwrap();
        assert_eq!(output["quality"], "ok");
        assert_eq!(output["query"]["history_coverage"], false);
        assert_eq!(output["physical"]["signed_short"], "-4");
        assert_eq!(
            output["physical"]["ratios"]["average_short"]["missing"],
            "zero_denominator"
        );
        assert_eq!(output["physical"]["provenance"]["received"], "120");
    }

    #[test]
    fn gap_stale_and_future_receipt_suppress_metrics() {
        let family = Family::new("Si").unwrap();
        let mut complete = result(vec![]);
        assert_eq!(
            report(&family, None, 100, 129, &mut complete, &[]).unwrap()["quality"],
            "missing"
        );
        assert_eq!(
            report(&family, None, 29, 130, &mut complete, &[]).unwrap()["quality"],
            "stale"
        );
        let day = NaiveDate::from_ymd_opt(2026, 1, 9).unwrap();
        let mut partial = result(vec![Gap {
            query: Query::History(DateRange {
                from: day,
                till: day,
            }),
            reason: GapReason::FetchFailed,
        }]);
        let steps = indicators::steps(&[r#"{"name":"ema","period":2}"#.into()]).unwrap();
        let output = report(&family, Some((day, day)), 100, 130, &mut partial, &steps).unwrap();
        assert!(output.get("net_study").is_none());
        assert_eq!(output["quality"], "gap");
        assert!(output["physical"].is_null());
        assert!(output["legal"].is_null());
    }

    #[test]
    fn missing_session_date_is_counted_and_never_filled() {
        let family = Family::new("Si").unwrap();
        let mut incomplete = result(vec![]);
        incomplete.rows[0].session_date = None;
        let output = report(&family, None, 100, 130, &mut incomplete, &[]).unwrap();
        assert_eq!(output["missing_session_dates"], "1");
        assert_ne!(output["quality"], "ok");
        assert!(output["physical"].is_null());
    }
}
