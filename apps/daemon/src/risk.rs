//! Trusted local import and an independently parsed, untrusted tool proposal.
use crate::{
    input::{read_limited, Object},
    Failure,
};
use clap::Args;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use terminal_analytics::risk::{
    Assessment, Field, Money, Observed, Origin, Portfolio, Reason, RiskPolicy,
};
use terminal_application::journal::Journal;
use terminal_runtime::risk::{
    Book, Capability, Context, Dispatcher, PolicyVersion, Proposal, Revisions,
};
use terminal_storage::SqliteJournal;

#[derive(Args)]
pub struct Options {
    /// Host-owned portfolio snapshot, immutable limits and permissions.
    #[arg(long)]
    context: PathBuf,
    /// One strict JSON request. Cannot supply permissions, prices or limits.
    #[arg(long)]
    proposal: PathBuf,
    /// Use the owner's active policy and durable receipts. Omit for an isolated calculation.
    #[arg(long)]
    store: Option<PathBuf>,
    #[arg(long, requires = "store")]
    namespace: Option<String>,
}

#[derive(Args)]
pub struct PolicyOptions {
    #[arg(long)]
    context: PathBuf,
    #[arg(long)]
    store: PathBuf,
    #[arg(long, default_value = "main")]
    namespace: String,
    /// Exact UTF-8 output of the previous review. Without this option, only show the diff.
    #[arg(long)]
    approve: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    snapshot: String,
    config: u64,
    instrument: String,
    allow_evaluation: bool,
    policy: Object<Limits>,
    portfolio: Option<Object<Holdings>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    revision: u64,
    max_age_seconds: u64,
    currency: String,
    max_gross_minor: i64,
    max_equity_bps: u32,
    min_available_margin_minor: Option<i64>,
}

// A single synchronous local snapshot; do not restamp old fields at import.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Holdings {
    as_of: i64,
    currency: String,
    contracts: Option<i64>,
    price_minor: Option<i64>,
    multiplier: Option<i64>,
    equity_minor: Option<i64>,
    available_margin_minor: Option<i64>,
}

fn currency(code: &str) -> Result<[u8; 3], Failure> {
    code.as_bytes()
        .try_into()
        .map_err(|_| "expected a three-letter currency".into())
}

fn observed<T>(value: T, as_of: i64) -> Observed<T> {
    Observed {
        value,
        as_of,
        origin: Origin::LocalImport,
    }
}

fn unknown(reason: Reason) -> Value {
    let (reason, field) = match reason {
        Reason::Missing(field) => ("missing", Some(field)),
        Reason::Stale(field) => ("stale", Some(field)),
        Reason::Future(field) => ("future", Some(field)),
        Reason::Invalid(field) => ("invalid", Some(field)),
        Reason::MixedUnits(field) => ("mixed_units", Some(field)),
        Reason::Overflow => ("overflow", None),
    };
    let field = field.map(|field| match field {
        Field::Contracts => "contracts",
        Field::Instrument => "instrument",
        Field::Price => "price_minor",
        Field::Equity => "equity_minor",
        Field::Multiplier => "multiplier",
        Field::AvailableMargin => "available_margin_minor",
        Field::MaxGross => "max_gross_minor",
        Field::MinAvailableMargin => "min_available_margin_minor",
        Field::PolicyRevision => "policy_revision",
    });
    json!({"status":"RISK_UNKNOWN", "reason":reason, "field":field})
}

impl Limits {
    fn policy(&self) -> Result<RiskPolicy, Failure> {
        let currency = currency(&self.currency)?;
        let money = |minor| Money { minor, currency };
        Ok(RiskPolicy {
            revision: self.revision,
            max_age_seconds: self.max_age_seconds,
            max_gross: money(self.max_gross_minor),
            max_equity_bps: self.max_equity_bps,
            min_available_margin: self.min_available_margin_minor.map(money),
        })
    }
}

fn review(version: &PolicyVersion) -> Value {
    let policy = &version.policy;
    json!({
        "config": version.config.to_string(),
        "revision": policy.revision.to_string(),
        "max_age_seconds": policy.max_age_seconds.to_string(),
        "currency": String::from_utf8_lossy(&policy.max_gross.currency),
        "max_gross_minor": policy.max_gross.minor.to_string(),
        "max_equity_bps": policy.max_equity_bps.to_string(),
        "min_available_margin_minor": policy.min_available_margin.map(|m| m.minor.to_string()),
    })
}

fn now() -> Result<i64, Failure> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_secs()
        .try_into()?)
}

pub fn policy(options: PolicyOptions) -> Result<(), Failure> {
    let bytes = read_limited(&options.context, 16 * 1024, "risk import exceeds 16 KiB")?;
    let Object(host): Object<Import> = serde_json::from_slice(&bytes)?;
    let candidate = PolicyVersion {
        config: host.config,
        policy: host.policy.0.policy()?,
    };
    let journal = SqliteJournal::open(&options.store)?;
    let mut book = Book::open(&journal, &options.namespace, &host.instrument)?;
    let change = book.config_diff(candidate)?;
    let diff = json!({
        "schema": "risk.policy.v1", "namespace": options.namespace, "instrument": host.instrument,
        "before": change.before().map(review), "after": review(change.after()),
    });
    let document = serde_json::to_string(&diff)?;
    if let Some(path) = options.approve {
        // Compare the entire displayed document, including the old limits. Never
        // decode a permission from a candidate, a model reply or a review file.
        let approved = read_limited(&path, 8192, "risk review exceeds 8 KiB")?;
        if std::str::from_utf8(&approved)?
            .trim_start_matches('\u{feff}')
            .trim()
            != document
        {
            return Err("policy review differs from the current diff".into());
        }
        book.activate(change, now()?)?;
        println!("{}", json!({"activated":diff["after"]}));
    } else {
        println!("{document}");
    }
    Ok(())
}

fn report(
    host: &[u8],
    request: &[u8],
    now: i64,
    owner: Option<(&dyn Journal, &str)>,
) -> Result<Value, Failure> {
    let Object(host): Object<Import> = serde_json::from_slice(host)?;
    let proposal = Proposal::decode(request)?;
    let Object(limits) = host.policy;
    let revisions = Revisions {
        snapshot: host.snapshot,
        config: host.config,
        policy: limits.revision,
    };
    let policy = limits.policy()?;
    let holdings = host.portfolio.map(|Object(value)| value);
    let account = holdings.as_ref();
    let observed_currency = account.map(|p| currency(&p.currency)).transpose()?;
    let amount = |minor| observed_currency.map(|currency| Money { minor, currency });
    let portfolio = Portfolio {
        instrument: host.instrument,
        contracts: account.and_then(|p| Some(observed(p.contracts?, p.as_of))),
        price: account.and_then(|p| Some(observed(amount(p.price_minor?)?, p.as_of))),
        multiplier: account.and_then(|p| Some(observed(p.multiplier?, p.as_of))),
        equity: account.and_then(|p| Some(observed(amount(p.equity_minor?)?, p.as_of))),
        available_margin: account
            .and_then(|p| Some(observed(amount(p.available_margin_minor?)?, p.as_of))),
    };
    let context = Context {
        revisions: &revisions,
        portfolio: &portfolio,
        policy: &policy,
        now,
        capability: if host.allow_evaluation {
            Capability::EvaluateRisk
        } else {
            Capability::ReadOnly
        },
    };
    let receipt = match owner {
        Some((journal, namespace)) => {
            Book::open(journal, namespace, &portfolio.instrument)?.dispatch(&proposal, context)?
        }
        None => Dispatcher::new(1)
            .and_then(|mut dispatcher| dispatcher.dispatch(&proposal, context))
            .map_err(|err| format!("risk rejected: {err:?}"))?,
    };
    let assessment = match receipt.assessment {
        Assessment::Unknown(reason) => unknown(reason),
        Assessment::Evaluated(value) => json!({
            "status": if value.exceeds_limit { "EXCEEDS_LIMIT" } else { "WITHIN_LIMIT" },
            "signed_contracts":value.signed_contracts.to_string(),
            "currency":limits.currency,
            "gross_minor":value.gross.minor.to_string(),
            "equity_bps":value.equity_bps.to_string(),
        }),
    };
    Ok(json!({
        "result_id":receipt.result_id, "tool_id":proposal.tool_id, "tool_version":receipt.tool_version,
        "algorithm_version":receipt.algorithm_version,
        "snapshot":revisions.snapshot, "config_revision":revisions.config.to_string(),
        "policy_revision":policy.revision.to_string(), "instrument":portfolio.instrument,
        "source":"local_import", "as_of":account.map(|p| p.as_of.to_string()),
        "evaluated_at":receipt.evaluated_at.to_string(), "change_contracts":proposal.change_contracts.to_string(),
        "assessment":assessment, "replayed":receipt.replayed,
        "namespace": owner.map(|(_, namespace)| namespace),
    }))
}

pub fn run(options: Options) -> Result<(), Failure> {
    let host = read_limited(&options.context, 16 * 1024, "risk import exceeds 16 KiB")?;
    let proposal = read_limited(
        &options.proposal,
        Proposal::MAX_BYTES,
        "risk proposal exceeds 4 KiB",
    )?;
    let journal = options.store.map(SqliteJournal::open).transpose()?;
    let owner = journal.as_ref().map(|j| {
        (
            j as &dyn Journal,
            options.namespace.as_deref().unwrap_or("main"),
        )
    });
    println!("{}", report(&host, &proposal, now()?, owner)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> Value {
        json!({
            "snapshot":"account-1", "config":3, "instrument":"RFUD:SiZ6",
            "allow_evaluation":true,
            "portfolio":{"as_of":990,"currency":"RUB","contracts":-3,"price_minor":101,
                         "multiplier":5,"equity_minor":3000},
            "policy":{"revision":7,"max_age_seconds":10,"currency":"RUB",
                      "max_gross_minor":1010,"max_equity_bps":3367}
        })
    }

    fn request() -> Value {
        json!({
            "tool_id":"risk.evaluate","unit":"contracts","change_contracts":1,
            "expected":{"snapshot":"account-1","config":3,"policy":7},
            "deadline":1010,"key":"case-1"
        })
    }

    fn run(host: &Value, request: &Value) -> Result<Value, Failure> {
        report(
            host.to_string().as_bytes(),
            request.to_string().as_bytes(),
            1000,
            None,
        )
    }

    #[test]
    fn imported_risk_is_referenced_and_unknown_is_not_a_zero_limit_pass() {
        let host = host();
        let result = run(&host, &request()).unwrap();
        assert_eq!(result, run(&host, &request()).unwrap());
        assert!(!result["result_id"].as_str().unwrap().is_empty());
        assert_eq!(
            result["assessment"],
            json!({
                "status":"WITHIN_LIMIT","signed_contracts":"-2","currency":"RUB",
                "gross_minor":"1010","equity_bps":"3367"
            })
        );
        let mut larger = request();
        larger["change_contracts"] = json!(0);
        assert_ne!(
            result["result_id"],
            run(&host, &larger).unwrap()["result_id"]
        );
        assert_eq!(
            run(&host, &larger).unwrap()["assessment"]["status"],
            "EXCEEDS_LIMIT"
        );
        for (field, invalid) in [
            ("as_of", json!(989)),
            ("equity_minor", Value::Null),
            ("contracts", Value::Null),
            ("currency", json!("USD")),
        ] {
            let mut context = host.clone();
            context["portfolio"][field] = invalid;
            let assessment = &run(&context, &request()).unwrap()["assessment"];
            assert_eq!(assessment["status"], "RISK_UNKNOWN");
            assert!(assessment["reason"].is_string());
            assert!(assessment.get("gross_minor").is_none());
        }
        let mut empty = host;
        empty.as_object_mut().unwrap().remove("portfolio");
        assert_eq!(
            run(&empty, &request()).unwrap()["assessment"]["status"],
            "RISK_UNKNOWN"
        );
    }

    #[test]
    fn proposals_cannot_supply_policy_authority_or_floating_point_contracts() {
        for (field, value) in [
            ("tool_id", json!("risk.disable")),
            ("unit", json!("RUB")),
            ("capability", json!("EvaluateRisk")),
            ("policy", json!({"revision":8})),
            ("allow_evaluation", json!(true)),
            ("confidence", json!(1)),
            ("change_contracts", json!(1.5)),
            ("change_contracts", json!("2")),
            ("expected", json!(["account-1", 3, 7])),
            ("deadline", json!(999)),
        ] {
            let mut input = request();
            input[field] = value;
            assert!(run(&host(), &input).is_err(), "{field}");
        }
        for field in ["snapshot", "config", "policy"] {
            let mut input = request();
            input["expected"][field] = if field == "snapshot" {
                json!("account-2")
            } else {
                json!(2)
            };
            assert!(run(&host(), &input).is_err(), "{field}");
        }
        let mut denied = host();
        denied["allow_evaluation"] = json!(false);
        assert!(run(&denied, &request()).is_err());
        let context = host().to_string();
        for token in [
            "NaN",
            "1e9999",
            "9223372036854775808",
            "1,\"change_contracts\":2",
        ] {
            let text = request().to_string().replace(
                "\"change_contracts\":1",
                &format!("\"change_contracts\":{token}"),
            );
            assert!(report(context.as_bytes(), text.as_bytes(), 1000, None).is_err());
        }
    }
}
