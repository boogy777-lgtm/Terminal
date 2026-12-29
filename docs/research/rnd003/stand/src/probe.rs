use super::*;
use serde_json::json;
pub fn runner() -> Value {
    serde_json::from_str(include_str!("../fixtures/runner-cases.json")).unwrap()
}
pub fn sessions() -> Vec<Session> {
    serde_json::from_value(runner()["sessions"].clone()).unwrap()
}
/// Oracle stores conventional decimal strings; tested representation is fixed integer quanta.
pub fn expected_bar(v: &Value) -> Bar {
    let n = |k: &str, scale| fixed(v[k].as_str().unwrap(), scale).unwrap();
    let t = |k: &str| {
        v[k].as_i64()
            .unwrap_or_else(|| timestamp(v[k].as_str().unwrap()).unwrap())
    };
    Bar {
        start: t("start"),
        end: if v["end"].is_null() {
            t("end_exclusive")
        } else {
            t("end")
        },
        open: n("open", SCALE),
        high: n("high", SCALE),
        low: n("low", SCALE),
        close: n("close", SCALE),
        volume: n("volume", 0),
    }
}
pub fn wire_results() -> Vec<Value> {
    let s = sessions();
    runner()["cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            let channel = c["channel"].as_str().unwrap();
            let symbol = c["symbol"].as_str().unwrap();
            let when = timestamp(c["received_at"].as_str().unwrap()).unwrap();
            let e = &c["expected"];
            let (pass, observed) = if channel == "quote" {
                let result = quote(
                    symbol,
                    when,
                    &c["payload"],
                    &format!("quote-{}", c["encoding"].as_str().unwrap()),
                );
                let q = &e["quote"];
                let number = |k: &str, scale| q[k].as_str().map(|v| fixed(v, scale).unwrap());
                let time = |k: &str| q[k].as_str().map(|v| timestamp(v).unwrap());
                let expected = Quote {
                    time: timestamp("2027-01-05T20:55:00Z").unwrap(),
                    last: number("last", SCALE).unwrap(),
                    bid: number("bid", SCALE),
                    bid_time: time("bid_time"),
                    ask: number("ask", SCALE),
                    ask_time: time("ask_time"),
                    volume: number("volume", 0).unwrap(),
                    turnover: number("turnover", SCALE).unwrap(),
                };
                (result.as_ref() == Ok(&expected), json!(result))
            } else {
                let result = normalize(
                    channel,
                    symbol,
                    c["interval"].as_i64().unwrap(),
                    when,
                    &s,
                    &c["payload"],
                );
                let pass = if e["status"] == "ok" {
                    let expected = e["bars"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(expected_bar)
                        .collect::<Vec<_>>();
                    result.as_ref() == Ok(&expected)
                } else {
                    let reason = match e["reason"].as_str().unwrap() {
                        "unexpected_decimal_shape" | "missing_required_input" => "shape",
                        "invalid_decimal" => "decimal",
                        "invalid_ohlc" | "negative_volume" => "range",
                        "outside_session" => "calendar",
                        "wrong_symbol" => "symbol",
                        x => x,
                    };
                    result.as_ref().err() == Some(&reason)
                };
                (pass, json!(result))
            };
            json!({"id":c["id"],"pass":pass,"observed":observed})
        })
        .collect()
}
