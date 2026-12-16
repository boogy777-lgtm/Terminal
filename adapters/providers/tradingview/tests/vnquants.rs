#![cfg(feature = "vnquants")]

use terminal_provider_tradingview::{vnquants::QuoteFeed, Limits};
use tv_vnquants::{quote::models::QuoteValue, utils::parse_packet, SocketMessage};

const SESSION: &str = "qs_demo";
const SYMBOL: &str = "MOEX:SBER";
// Synthetic fixture, not a recording from a network feed.
const QUOTE: &str = r#"{"m":"qsd","p":["qs_demo",{"n":"MOEX:SBER","s":"ok","v":{"lp":103,"ch":-1,"volume":0,"lp_time":100,"open_price":99,"high_price":105,"low_price":91}}]}"#;

fn limits() -> Limits {
    Limits {
        frame_bytes: 4096,
        message_bytes: 2048,
        batch: 4,
        slots: 4,
        label_bytes: 32,
        subscriptions: 2,
    }
}

fn frame(payload: &str) -> String {
    format!("~m~{}~m~{payload}", payload.encode_utf16().count())
}

fn update(values: &str) -> String {
    format!(r#"{{"m":"qsd","p":["qs_demo",{{"n":"MOEX:SBER","s":"ok","v":{values}}}]}}"#)
}

fn feed() -> QuoteFeed {
    QuoteFeed::new(SESSION, SYMBOL, limits()).unwrap()
}

fn apply(feed: &mut QuoteFeed, payload: &str) -> usize {
    feed.apply_frame(frame(payload).as_bytes()).unwrap()
}

#[test]
fn sdk_fixture_and_adapter_agree_on_raw_optional_values() {
    let wire = frame(QUOTE);
    let packets = parse_packet(&wire);
    let message = match packets.as_slice() {
        [SocketMessage::SocketMessage(message)] => message,
        other => panic!("unexpected SDK packets: {other:?}"),
    };
    assert_eq!(message.m.as_str(), "qsd");
    let raw: QuoteValue = serde_json::from_value(message.p[1]["v"].clone()).unwrap();

    let mut feed = feed();
    assert_eq!(feed.apply_frame(wire.as_bytes()).unwrap(), 1);
    let quote = feed.quote();
    assert_eq!(quote.close, raw.price);
    assert_eq!(quote.change, raw.change);
    assert_eq!(quote.volume, raw.volume);
    assert_eq!(quote.open, raw.open);
    assert_eq!(quote.high, raw.high);
    assert_eq!(quote.low, raw.low);
    assert_eq!(raw.timestamp, Some(100.0));
    assert_eq!(quote.exchange_time, Some(100));
    assert_eq!(quote.volume, Some(0.0));
}

#[test]
fn partial_updates_keep_presence_and_do_not_use_envelope_time() {
    let mut feed = feed();
    assert_eq!(
        apply(
            &mut feed,
            r#"{"m":"qsd","p":["qs_demo",{"n":"MOEX:SBER","s":"ok","v":{"lp":103}}],"t":456,"t_ms":456789}"#
        ),
        1
    );
    assert_eq!(feed.quote().close, Some(103.0));
    assert_eq!(feed.quote().change, None);
    assert_eq!(feed.quote().open, None);
    assert_eq!(feed.quote().high, None);
    assert_eq!(feed.quote().low, None);
    assert_eq!(feed.quote().volume, None);
    assert_eq!(feed.quote().exchange_time, None);

    assert_eq!(apply(&mut feed, &update(r#"{"ch":-0.125}"#)), 1);
    assert_eq!(feed.quote().close, Some(103.0));
    assert_eq!(feed.quote().change, Some(-0.125));
    assert_eq!(feed.quote().volume, None);
    assert_eq!(apply(&mut feed, &update(r#"{"volume":0}"#)), 1);
    assert_eq!(feed.quote().volume, Some(0.0));
    assert_eq!(feed.quote().exchange_time, None);

    assert_eq!(
        apply(
            &mut feed,
            &update(r#"{"lp":null,"ch":null,"volume":null,"lp_time":null}"#)
        ),
        1
    );
    assert_eq!(feed.quote().close, Some(103.0));
    assert_eq!(feed.quote().change, Some(-0.125));
    assert_eq!(feed.quote().volume, Some(0.0));
    assert_eq!(feed.quote().exchange_time, None);

    assert_eq!(apply(&mut feed, QUOTE), 1);
    let before = feed.quote();
    assert_eq!(
        apply(
            &mut feed,
            &update(
                r#"{"lp":null,"ch":null,"volume":null,"lp_time":null,"open_price":null,"high_price":null,"low_price":null}"#
            )
        ),
        1
    );
    assert_eq!(feed.quote(), before);
}

#[test]
fn utf16_lengths_heartbeat_and_multiple_messages() {
    let symbol = "MOEX:СБЕР😀";
    let mut feed = QuoteFeed::new(SESSION, symbol, limits()).unwrap();
    let first =
        format!(r#"{{"m":"qsd","p":["qs_demo",{{"n":"{symbol}","s":"ok","v":{{"lp":100}}}}]}}"#);
    let second =
        format!(r#"{{"m":"qsd","p":["qs_demo",{{"n":"{symbol}","s":"ok","v":{{"ch":0.25}}}}]}}"#);
    let wire = format!("{}{}{}", frame(&first), frame("~h~42"), frame(&second));
    assert_eq!(feed.apply_frame(wire.as_bytes()).unwrap(), 2);
    assert_eq!(feed.quote().close, Some(100.0));
    assert_eq!(feed.quote().change, Some(0.25));
    let before = feed.quote();
    assert_eq!(feed.apply_frame(frame("~h~42").as_bytes()).unwrap(), 0);
    assert_eq!(feed.quote(), before);
    let byte_length = format!("~m~{}~m~{first}", first.len());
    assert!(feed.apply_frame(byte_length.as_bytes()).is_err());
    assert_eq!(feed.quote(), before);
}

#[test]
fn sdk_accepts_oversized_advertised_length_but_adapter_rejects_it() {
    let wire = format!("~m~{}~m~{QUOTE}", QUOTE.encode_utf16().count() + 1);
    assert!(matches!(
        parse_packet(&wire).as_slice(),
        [SocketMessage::SocketMessage(_)]
    ));
    let mut feed = feed();
    let before = feed.quote();
    assert!(feed.apply_frame(wire.as_bytes()).is_err());
    assert_eq!(feed.quote(), before);
}

#[test]
fn malformed_frames_and_updates_never_partially_commit() {
    let mut feed = feed();
    assert_eq!(apply(&mut feed, QUOTE), 1);
    let before = feed.quote();
    let good = frame(&update(r#"{"lp":104}"#));
    let malformed = [
        "not framed".to_string(),
        "~m~x~m~{}".to_string(),
        "~m~3~m~{}".to_string(),
        "~m~1~m~😀".to_string(),
        format!("{good}~m~5~m~{{"),
        format!("{good}{}", frame(&update(r#"{"lp":102,"lp":103}"#))),
        format!("{good}{}", frame(&update(r#"{"lp":102,"\u006cp":103}"#))),
        format!("{good}{}", frame("~h~42x")),
        // Positional struct aliases are not records; the p array itself is valid.
        format!(
            "{good}{}",
            frame(r#"["qsd",["qs_demo",{"n":"MOEX:SBER","s":"ok","v":{"lp":103}}]]"#)
        ),
        format!(
            "{good}{}",
            frame(r#"{"m":"qsd","p":["qs_demo",["MOEX:SBER","ok",{"lp":103}]]}"#)
        ),
        format!(
            "{good}{}",
            frame(
                r#"{"m":"qsd","p":["qs_demo",{"n":"MOEX:SBER","s":"ok","v":[103,0,1,100,105,90,100]}]}"#
            )
        ),
        format!(
            "{good}{}",
            frame(r#"{"m":"qsd_other","p":["qs_demo",{"n":"MOEX:SBER","s":"ok","v":{"lp":102}}]}"#)
        ),
        format!(
            "{good}{}",
            frame(r#"{"m":"qsd","p":["qs_demo",{"n":"MOEX:SBER","s":"error","v":{"lp":102}}]}"#)
        ),
        format!(
            "{good}{}",
            frame(r#"{"m":"qsd","p":["qs_other",{"n":"MOEX:SBER","s":"ok","v":{"lp":102}}]}"#)
        ),
        format!(
            "{good}{}",
            frame(r#"{"m":"qsd","p":["qs_demo",{"n":"MOEX:GAZP","s":"ok","v":{"lp":102}}]}"#)
        ),
    ];
    for wire in malformed {
        assert!(feed.apply_frame(wire.as_bytes()).is_err(), "{wire}");
        assert_eq!(feed.quote(), before, "{wire}");
    }
    assert!(feed.apply_frame(b"~m~1~m~\xff").is_err());
    assert_eq!(feed.quote(), before);
    for values in [
        r#"{"lp":0}"#,
        r#"{"open_price":0}"#,
        r#"{"high_price":0}"#,
        r#"{"low_price":0}"#,
        r#"{"volume":-1}"#,
        r#"{"lp":"103"}"#,
        r#"{"open_price":"99"}"#,
        r#"{"high_price":false}"#,
        r#"{"low_price":[]}"#,
        r#"{"volume":{}}"#,
        r#"{"lp_time":-1}"#,
        r#"{"lp_time":100.5}"#,
        r#"{"lp_time":100.00000000000000000001}"#,
        r#"{"lp_time":100.0}"#,
        r#"{"lp_time":1e2}"#,
        r#"{"lp_time":9007199254740992}"#,
        r#"{"lp_time":9007199254740993}"#,
    ] {
        let wire = format!("{good}{}", frame(&update(values)));
        assert!(feed.apply_frame(wire.as_bytes()).is_err(), "{values}");
        assert_eq!(feed.quote(), before, "{values}");
    }
}

#[test]
fn timestamp_accepts_unsigned_seconds_at_exact_boundaries() {
    let mut feed = feed();
    assert_eq!(apply(&mut feed, &update(r#"{"lp_time":0}"#)), 1);
    assert_eq!(feed.quote().exchange_time, Some(0));
    assert_eq!(
        apply(&mut feed, &update(r#"{"lp_time":9007199254740991}"#)),
        1
    );
    assert_eq!(feed.quote().exchange_time, Some(9007199254740991));
}

#[test]
fn partial_ohlc_bounds_are_checked_across_updates() {
    for (initial, contradictory) in [
        (r#"{"lp":100}"#, r#"{"high_price":99}"#),
        (r#"{"open_price":100}"#, r#"{"high_price":99}"#),
        (r#"{"lp":100}"#, r#"{"low_price":101}"#),
        (r#"{"open_price":100}"#, r#"{"low_price":101}"#),
        (r#"{"high_price":99}"#, r#"{"lp":100}"#),
        (r#"{"high_price":99}"#, r#"{"open_price":100}"#),
        (r#"{"low_price":101}"#, r#"{"lp":100}"#),
        (r#"{"low_price":101}"#, r#"{"open_price":100}"#),
    ] {
        let mut feed = feed();
        assert_eq!(apply(&mut feed, &update(initial)), 1);
        let before = feed.quote();
        assert!(
            feed.apply_frame(frame(&update(contradictory)).as_bytes())
                .is_err(),
            "{initial} then {contradictory}"
        );
        assert_eq!(feed.quote(), before, "{initial} then {contradictory}");
    }
}

#[test]
fn frame_message_batch_and_label_limits_are_enforced() {
    let payload = update(r#"{"lp":103}"#);
    let wire = frame(&payload);

    let mut bounded = limits();
    bounded.frame_bytes = wire.len() - 1;
    let mut feed = QuoteFeed::new(SESSION, SYMBOL, bounded).unwrap();
    assert!(feed.apply_frame(wire.as_bytes()).is_err());
    assert_eq!(feed.quote().close, None);

    bounded = limits();
    bounded.message_bytes = payload.len() - 1;
    let mut feed = QuoteFeed::new(SESSION, SYMBOL, bounded).unwrap();
    assert!(feed.apply_frame(wire.as_bytes()).is_err());
    assert_eq!(feed.quote().close, None);

    bounded = limits();
    bounded.batch = 1;
    let mut feed = QuoteFeed::new(SESSION, SYMBOL, bounded).unwrap();
    assert!(feed
        .apply_frame(format!("{wire}{wire}").as_bytes())
        .is_err());
    assert_eq!(feed.quote().close, None);

    bounded = limits();
    bounded.label_bytes = SYMBOL.len() - 1;
    assert!(QuoteFeed::new(SESSION, SYMBOL, bounded).is_err());
    bounded.label_bytes = SESSION.len() - 1;
    assert!(QuoteFeed::new(SESSION, "X", bounded).is_err());
}
