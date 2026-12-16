use terminal_data::coverage::GapKind;
use terminal_provider_tradingview::{
    Error, History, Limits, Quote, Range, Recovery, ScannerQuality, ScannerSnapshot, StopReason,
    STATUS,
};

fn limits() -> Limits {
    Limits {
        frame_bytes: 4096,
        message_bytes: 4096,
        batch: 4,
        slots: 4,
        label_bytes: 32,
        subscriptions: 2,
    }
}

fn range(start: i64, end: i64) -> Range {
    Range { start, end }
}

fn history() -> History {
    History::new(
        range(0, 30),
        vec![range(0, 10), range(10, 20), range(20, 30)],
        100,
        limits(),
    )
    .unwrap()
}

fn apply(history: &mut History, json: &str, now: u64) -> Result<(), Error> {
    history.apply_fragment(json.as_bytes(), json.len(), now)
}

#[test]
fn at_88_partial_quote_retains_presence_and_rejects_malformed_atomically() {
    let mut quote = Quote::default();
    let fragment = br#"{"open":10,"high":12}"#;
    quote
        .apply_fragment(fragment, fragment.len(), limits())
        .unwrap();
    let fragment = br#"{"low":9,"close":11}"#;
    quote
        .apply_fragment(fragment, fragment.len(), limits())
        .unwrap();
    assert_eq!(quote.open, Some(10.0));
    assert_eq!(quote.high, Some(12.0));
    assert_eq!(quote.close, Some(11.0));
    assert_eq!(quote.exchange_time, None);
    assert_eq!(quote.volume, None);
    let original = quote.clone();
    for bad in [
        r#"{"volume":"bad"}"#,
        r#"{"volume":-1}"#,
        r#"{"close":13}"#,
        r#"{"open":0}"#,
        // Positional struct alias in Quote's declared field order, with valid OHLCV.
        r#"[123,10,12,9,11,0,-1]"#,
    ] {
        assert!(quote
            .apply_fragment(bad.as_bytes(), bad.len(), limits())
            .is_err());
        assert_eq!(quote, original);
    }
    let fragment = br#"{"volume":0,"exchange_time":123}"#;
    quote
        .apply_fragment(fragment, fragment.len(), limits())
        .unwrap();
    assert_eq!(quote.volume, Some(0.0));
    assert_eq!(quote.exchange_time, Some(123));
    assert_eq!(STATUS, "EXPERIMENTAL/ACCESS_UNCONFIRMED");
}

#[test]
fn tv_04_history_bounds_finality_continuation_and_explicit_gaps() {
    let mut h = history();
    apply(&mut h, r#"{"rows":[{"slot":{"start":0,"end":10},"finality":"final"},{"slot":{"start":10,"end":20},"finality":"provisional"}]}"#, 1).unwrap();
    let result = h
        .finish(StopReason::SocketClosed, Some("next-page".into()))
        .unwrap();
    assert_eq!(result.requested, range(0, 30));
    assert_eq!(result.final_slots, vec![range(0, 10)]);
    assert_eq!(
        result.gaps,
        vec![
            (range(10, 20), GapKind::ProvisionalBar),
            (range(20, 30), GapKind::MissingBar)
        ]
    );
    assert_eq!(result.reason, StopReason::SocketClosed);
    assert_eq!(result.continuation.as_deref(), Some("next-page"));
    assert!(result.partial);
    assert_eq!(apply(&mut h, r#"{"rows":[]}"#, 2), Err(Error::Stopped));

    assert!(matches!(
        History::new(range(0, 10), vec![range(0, 11)], 100, limits()),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        History::new(
            range(0, 30),
            vec![range(0, 20), range(10, 30)],
            100,
            limits()
        ),
        Err(Error::Invalid)
    ));
    let mut h = history();
    assert_eq!(
        apply(
            &mut h,
            r#"{"rows":[{"slot":{"start":30,"end":40},"finality":"final"}]}"#,
            1
        ),
        Err(Error::Invalid)
    );
    assert_eq!(h.finish(StopReason::Exhausted, None).unwrap().gaps.len(), 3);
}

#[test]
fn at_89_heartbeat_timeout_and_channel_close_are_partial_even_with_rows() {
    let mut h = history();
    apply(
        &mut h,
        r#"{"rows":[{"slot":{"start":0,"end":10},"finality":"final"}]}"#,
        1,
    )
    .unwrap();
    h.heartbeat(99).unwrap();
    assert_eq!(h.heartbeat(100), Err(Error::Stopped));
    let result = h.finish(StopReason::Exhausted, None).unwrap();
    assert_eq!(result.reason, StopReason::Timeout);
    assert!(result.partial);
    assert_eq!(result.gaps.len(), 2);
    let mut h = history();
    let result = h.finish(StopReason::SocketClosed, None).unwrap();
    assert!(result.partial);
    assert_eq!(result.gaps.len(), 3);
}

#[test]
fn at_89_metadata_plan_retains_subscriptions_and_requests_all_unverified_rows() {
    let mut h = history();
    let first = r#"{"rows":[{"slot":{"start":0,"end":10},"finality":"final"}]}"#;
    apply(&mut h, first, 1).unwrap();
    apply(&mut h, first, 2).unwrap();
    let result = h
        .finish(StopReason::Interrupted, Some("cursor".into()))
        .unwrap();
    assert_eq!(result.final_slots, vec![range(0, 10)]);
    let mut recovery = Recovery::new(limits());
    recovery.subscribe("quotes/synthetic").unwrap();
    recovery.subscribe("quotes/synthetic").unwrap();
    recovery.subscribe("history/synthetic").unwrap();
    assert_eq!(recovery.subscribe("third"), Err(Error::Bounds));
    let plan = recovery.plan(&result);
    assert_eq!(
        plan.subscriptions,
        vec!["history/synthetic", "quotes/synthetic"]
    );
    assert_eq!(
        plan.backfill,
        vec![range(0, 10), range(10, 20), range(20, 30)]
    );
    assert_eq!(plan.continuation.as_deref(), Some("cursor"));
    assert!(plan.partial);
    assert_eq!(plan.reason, StopReason::Interrupted);
    // A caller reconstructs the offline evidence; replayed rows remain one slot.
    let mut resumed = history();
    apply(&mut resumed, first, 3).unwrap();
    apply(&mut resumed, first, 4).unwrap();
    apply(&mut resumed, r#"{"rows":[{"slot":{"start":10,"end":20},"finality":"final"},{"slot":{"start":20,"end":30},"finality":"final"}]}"#, 5).unwrap();
    let completed = resumed.finish(StopReason::Exhausted, None).unwrap();
    assert!(completed.partial);
    assert_eq!(completed.final_slots.len(), 3);
}

#[test]
fn tv_04_limits_and_metadata_cannot_prove_complete() {
    let mut h = history();
    let mut small = limits();
    small.frame_bytes = 2;
    let mut limited = History::new(range(0, 10), vec![range(0, 10)], 100, small).unwrap();
    assert_eq!(limited.apply_fragment(b"{}", 3, 1), Err(Error::Bounds));
    assert_eq!(
        limited.finish(StopReason::Exhausted, None).unwrap().reason,
        StopReason::Limit
    );
    small = limits();
    small.message_bytes = 2;
    let mut limited = History::new(range(0, 10), vec![range(0, 10)], 100, small).unwrap();
    assert_eq!(limited.apply_fragment(b"{  }", 2, 1), Err(Error::Bounds));
    small = limits();
    small.batch = 0;
    let mut limited = History::new(range(0, 10), vec![range(0, 10)], 100, small).unwrap();
    assert_eq!(
        apply(
            &mut limited,
            r#"{"rows":[{"slot":{"start":0,"end":10},"finality":"final"}]}"#,
            1
        ),
        Err(Error::Bounds)
    );
    assert_eq!(
        limited.finish(StopReason::Exhausted, None).unwrap().reason,
        StopReason::Limit
    );
    apply(&mut h, r#"{"rows":[{"slot":{"start":0,"end":10},"finality":"final"},{"slot":{"start":10,"end":20},"finality":"final"},{"slot":{"start":20,"end":30},"finality":"final"}]}"#, 1).unwrap();
    assert!(h.finish(StopReason::Exhausted, None).unwrap().partial);
}

#[test]
fn tv_04_continuation_and_nonempty_exhaustion_do_not_prove_coverage() {
    let mut h = history();
    apply(
        &mut h,
        r#"{"rows":[{"slot":{"start":0,"end":10},"finality":"final"}]}"#,
        1,
    )
    .unwrap();
    assert!(matches!(
        h.finish(StopReason::Exhausted, Some("cursor".into())),
        Err(Error::Invalid)
    ));
    assert!(matches!(
        h.finish(StopReason::Interrupted, Some("x".repeat(33))),
        Err(Error::Invalid)
    ));
    let result = h.finish(StopReason::Exhausted, None).unwrap();
    assert!(result.partial);
    assert_eq!(result.gaps.len(), 2);
}

#[test]
fn at_89_conflicting_replay_does_not_change_previous_coverage() {
    let mut h = history();
    let first = r#"{"rows":[{"slot":{"start":0,"end":10},"finality":"final"}]}"#;
    apply(&mut h, first, 1).unwrap();
    let conflict = r#"{"rows":[{"slot":{"start":10,"end":20},"finality":"final"},{"slot":{"start":0,"end":10},"finality":"provisional"}]}"#;
    assert_eq!(apply(&mut h, conflict, 2), Err(Error::Conflict));
    let result = h.finish(StopReason::Interrupted, None).unwrap();
    assert_eq!(result.final_slots, vec![range(0, 10)]);
    assert_eq!(result.gaps.len(), 2);
}

#[test]
fn at_90_scanner_snapshot_retains_synthetic_provenance_not_local_approval() {
    let data = br#"{"source":"synthetic-scanner","source_version":"fixture-1","instrument":"SYNTH:ONE","observed_at":1700000000,"unit":"percent","quality":"indicative","value":12.5}"#;
    let result = ScannerSnapshot::from_fragment(data, data.len(), limits()).unwrap();
    assert_eq!(result.source(), "synthetic-scanner");
    assert_eq!(result.source_version(), "fixture-1");
    assert_eq!(result.instrument(), "SYNTH:ONE");
    assert_eq!(result.observed_at(), 1700000000);
    assert_eq!(result.unit(), "percent");
    assert_eq!(result.quality(), ScannerQuality::Indicative);
    assert_eq!(result.value(), 12.5);
    let bad = br#"{"source":"  ","source_version":"fixture-1","instrument":"SYNTH:ONE","observed_at":1,"unit":"percent","quality":"unverified","value":1}"#;
    assert_eq!(
        ScannerSnapshot::from_fragment(bad, bad.len(), limits()),
        Err(Error::Invalid)
    );
    for field in ["source", "source_version", "instrument", "unit"] {
        let mut fragment: serde_json::Value = serde_json::from_slice(data).unwrap();
        fragment[field] = " \t".into();
        let bytes = serde_json::to_vec(&fragment).unwrap();
        assert_eq!(
            ScannerSnapshot::from_fragment(&bytes, bytes.len(), limits()),
            Err(Error::Invalid),
            "{field}"
        );
    }
    let mut fragment: serde_json::Value = serde_json::from_slice(data).unwrap();
    fragment["quality"] = "approved".into();
    let bytes = serde_json::to_vec(&fragment).unwrap();
    assert_eq!(
        ScannerSnapshot::from_fragment(&bytes, bytes.len(), limits()),
        Err(Error::Malformed)
    );
}
