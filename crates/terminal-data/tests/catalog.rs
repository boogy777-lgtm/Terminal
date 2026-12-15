//! INS-01..05; Windows/Rust workspace toolchain; no network.
//! cargo test --offline --locked -j2 -p terminal-data --test catalog
use std::collections::HashMap;
use terminal_data::{
    catalog::*,
    coverage::{Backfill, HistoryRequest},
    identity::{catalog::*, *},
    provider::*,
    route::*,
};

fn l(s: &str) -> Label {
    Label::new(s).unwrap()
}

fn covered(series: &SeriesId, epoch: u64) -> Backfill {
    let scope = StreamScope {
        connection: l("free"),
        stream: l("candles"),
        epoch,
        mapping_version: 1,
    };
    let request =
        HistoryRequest::new(series.clone(), scope.clone(), r(0, 60), vec![r(0, 60)]).unwrap();
    let page = HistoryPage {
        series: series.clone(),
        scope: scope.clone(),
        requested: r(0, 60),
        cursor: None,
        end: PageEnd::End(Terminator::UnpaginatedResponse),
        candles: vec![Candle {
            slot: r(0, 60),
            values: Ohlcv {
                open: "10".parse().unwrap(),
                high: "11".parse().unwrap(),
                low: "9".parse().unwrap(),
                close: "10".parse().unwrap(),
                volume: "3".parse().unwrap(),
            },
            finality: Finality::Final,
            provenance: Provenance {
                scope,
                native_id: l("0"),
                native_revision: None,
                observed_at: 61,
                source_time: Some(0),
                source_end: Some(59),
                freshness: Freshness::Realtime,
            },
        }],
    };
    Backfill::restore(
        request,
        1.try_into().unwrap(),
        1.try_into().unwrap(),
        [page],
        1,
    )
    .unwrap()
}

fn poll(series: &SeriesId) -> CapabilitySnapshot {
    CapabilitySnapshot {
        series: series.clone(),
        connection: l("free"),
        checked_at: 61,
        capabilities: vec![Capability {
            operation: Operation::Poll,
            entitlement: Entitlement::Granted,
            freshness: Freshness::Realtime,
            storage: Entitlement::Granted,
            available_range: Some(r(0, 60)),
            basis: l("fixture"),
        }],
    }
}

fn binding(series: &SeriesId) -> Binding {
    Binding {
        series: series.clone(),
        connection: l("free"),
    }
}

#[test]
fn catalogued_route_rechecks_ranges_models_overlap_and_provenance_before_handoff() {
    let mut history_id = series("p0");
    history_id.shape.adjustment = Adjustment::CorporateActions(v("splits", 4));
    let mut live_id = history_id.clone();
    live_id.source = SeriesSource::Provider(l("p1"));
    let mut next_id = history_id.clone();
    next_id.source = SeriesSource::Provider(l("p2"));
    let mut expired_id = history_id.clone();
    expired_id.source = SeriesSource::Provider(l("p3"));
    let mut c = Catalog::default();
    let mut instrument = setup(&series("moex.iss"))
        .instrument(&history_id.shape.instrument)
        .unwrap()
        .clone();
    instrument.terms.display_symbol = l("SBER");
    c.insert_instrument(instrument).unwrap();
    for (provider, valid) in [
        ("p0", r(0, 60)),
        ("p1", r(0, 60)),
        ("p2", r(0, 60)),
        ("p3", r(0, 30)),
    ] {
        c.insert_mapping(ProviderSymbolMapping {
            provider: l(provider),
            instrument: history_id.shape.instrument.clone(),
            symbol: l("native"),
            version: 1,
            valid,
        })
        .unwrap();
    }
    let history = covered(&history_id, 1);
    let live = covered(&live_id, 2);
    let next = covered(&next_id, 3);
    let model = InputRequirement {
        shape: history_id.shape.clone(),
        operation: Operation::Poll,
        history: None,
        warmup_bars: 1,
        required: true,
        require_realtime: true,
    };
    let route = DataRoute {
        name: l("fixture"),
        composition: v("join", 1),
        metadata: None,
        history: binding(&history_id),
        current: binding(&live_id),
        context: None,
        require_realtime: true,
    };
    let evidence = ModelEvidence {
        verified_bars: 1,
        compatible_checkpoint: false,
    };
    let mut active = CatalogRoutedSeries::activate(
        c,
        model,
        CatalogActivation {
            route,
            current: &poll(&live_id),
            history: &history,
            live: &live,
            overlap: r(0, 60),
            model_evidence: evidence,
        },
    )
    .unwrap();
    let expired = covered(&expired_id, 4);
    let expired_cap = poll(&expired_id);
    let change = |previous, replacement, capability| CurrentReplacement {
        capability,
        previous,
        replacement,
        overlap: r(0, 60),
        reason: l("switch"),
        changed_at: 62,
    };
    assert_eq!(
        active.replace_current(
            binding(&expired_id),
            change(&live, &expired, &expired_cap),
            evidence
        ),
        Err(CatalogRouteError::Admission(
            AdmissionError::MappingNotValidForRange
        ))
    );
    let spoof = covered(&live_id, 99);
    let next_cap = poll(&next_id);
    assert_eq!(
        active.replace_current(
            binding(&next_id),
            change(&spoof, &next, &next_cap),
            evidence
        ),
        Err(CatalogRouteError::ProvenanceMismatch)
    );
    let mut bad_id = next_id.clone();
    bad_id.shape.adjustment = Adjustment::CorporateActions(v("splits", 5));
    let bad = covered(&bad_id, 3);
    let bad_cap = poll(&bad_id);
    assert_eq!(
        active.replace_current(binding(&bad_id), change(&live, &bad, &bad_cap), evidence),
        Err(CatalogRouteError::Admission(
            AdmissionError::IncompatibleModel
        ))
    );
    let mut conflicting_page = next.last_page().unwrap().clone();
    conflicting_page.candles[0].values.close = "10.5".parse().unwrap();
    let conflicting = Backfill::restore(
        next.request().clone(),
        1.try_into().unwrap(),
        1.try_into().unwrap(),
        [conflicting_page],
        1,
    )
    .unwrap();
    assert_eq!(
        active.replace_current(
            binding(&next_id),
            change(&live, &conflicting, &next_cap),
            evidence,
        ),
        Err(CatalogRouteError::Route(RouteError::SourceConflict {
            at: 0
        }))
    );
    assert_eq!(active.route().epoch(), 0);
    assert_eq!(active.provenance().len(), 2);
    let transition = active
        .replace_current(binding(&next_id), change(&live, &next, &next_cap), evidence)
        .unwrap();
    assert_eq!(transition.from.series, live_id);
    assert_eq!(transition.to.series, next_id);
    assert_eq!(active.route().epoch(), 1);
    assert_eq!(
        active.provenance().last().unwrap().mapping.provider,
        l("p2")
    );
    assert_eq!(active.provenance().last().unwrap().scope.epoch, 3);
}
fn v(s: &str, version: u32) -> Versioned {
    Versioned { id: l(s), version }
}
fn r(a: i64, b: i64) -> TimeRange {
    TimeRange::new(a, b).unwrap()
}
fn series(provider: &str) -> SeriesId {
    let mut s = SeriesId::stock("MOEX", "TQBR", "SBER", provider).unwrap();
    s.shape.price_unit = PriceUnit::Currency(l("RUB"));
    s.shape.quantity_unit = QuantityUnit::Shares;
    s.shape.calendar = Some(v("moscow", 1));
    s.shape.adjustment = Adjustment::Raw;
    s
}
fn setup(s: &SeriesId) -> Catalog {
    let mut c = Catalog::default();
    c.insert_instrument(CatalogInstrument {
        terms: InstrumentTerms {
            instrument: s.shape.instrument.clone(),
            display_symbol: l("SBER"),
            base: None,
            quote: l("RUB"),
            calendar: v("moscow", 1),
            price_step: "0.01".parse().unwrap(),
            quantity_step: "1".parse().unwrap(),
            contract_size: None,
        },
        price_unit: PriceUnit::Currency(l("RUB")),
        quantity_unit: QuantityUnit::Shares,
        fields: HashMap::new(),
    })
    .unwrap();
    for (symbol, valid) in [("OLD", r(0, 10)), ("SBER", r(10, 20))] {
        c.insert_mapping(ProviderSymbolMapping {
            provider: l("moex.iss"),
            instrument: s.shape.instrument.clone(),
            symbol: l(symbol),
            version: 1,
            valid,
        })
        .unwrap();
    }
    c
}
fn scope() -> StreamScope {
    StreamScope {
        connection: l("free"),
        stream: l("day"),
        epoch: 1,
        mapping_version: 1,
    }
}
fn snapshot(series: SeriesId) -> CapabilitySnapshot {
    CapabilitySnapshot {
        series,
        connection: l("conn"),
        checked_at: 20,
        capabilities: vec![Capability {
            operation: Operation::History,
            entitlement: Entitlement::Granted,
            freshness: Freshness::Historical,
            storage: Entitlement::Granted,
            available_range: Some(r(0, 20)),
            basis: l("fixture"),
        }],
    }
}

#[test]
fn catalog_admission_respects_history_versions_price_and_oi_units() {
    let s = series("moex.iss");
    let c = setup(&s);
    assert_eq!(
        admit_provider_range(&c, &s, &scope(), &l("OLD"), r(0, 10))
            .unwrap()
            .symbol,
        l("OLD")
    );
    assert_eq!(
        admit_provider_range(&c, &s, &scope(), &l("SBER"), r(9, 11)),
        Err(AdmissionError::MappingNotValidForRange)
    );
    assert_eq!(
        admit_provider_range(&c, &s, &scope(), &l("OLD"), r(10, 20)),
        Err(AdmissionError::SymbolMismatch)
    );
    let mut wrong = s.clone();
    wrong.shape.price_unit = PriceUnit::Currency(l("USD"));
    assert_eq!(
        admit_provider_range(&c, &wrong, &scope(), &l("SBER"), r(10, 20)),
        Err(AdmissionError::InvalidSeries)
    );
    wrong = s.clone();
    wrong.shape.channel = Channel::OpenInterest;
    assert_eq!(
        admit_provider_range(&c, &wrong, &scope(), &l("SBER"), r(10, 20)),
        Err(AdmissionError::InvalidSeries)
    );
    wrong.shape.quantity_unit = QuantityUnit::OpenInterestContracts;
    assert!(admit_provider_range(&c, &wrong, &scope(), &l("SBER"), r(10, 20)).is_ok());
}

#[test]
fn ins04_port_admits_declared_volume_units_without_equating_contract_quantity() {
    let mut s = series("moex.iss");
    let mut item = setup(&s).instrument(&s.shape.instrument).unwrap().clone();
    item.terms.base = Some(l("ASSET"));
    assert_eq!(item.quantity_unit, QuantityUnit::Shares);
    let mut c = Catalog::default();
    c.insert_instrument(item).unwrap();
    c.insert_mapping(ProviderSymbolMapping {
        provider: l("moex.iss"),
        instrument: s.shape.instrument.clone(),
        symbol: l("SECID"),
        version: 1,
        valid: r(0, 20),
    })
    .unwrap();
    let mut keys = std::collections::HashSet::new();
    for unit in [
        QuantityUnit::TradeCount,
        QuantityUnit::TickVolume,
        QuantityUnit::BaseCurrency(l("ASSET")),
        QuantityUnit::QuoteCurrency(l("RUB")),
        QuantityUnit::Contracts,
        QuantityUnit::Shares,
    ] {
        s.shape.quantity_unit = unit;
        assert!(admit_provider_range(&c, &s, &scope(), &l("SECID"), r(0, 20)).is_ok());
        assert!(keys.insert(s.key()));
    }
    for unit in [
        QuantityUnit::BaseCurrency(l("OTHER")),
        QuantityUnit::QuoteCurrency(l("USD")),
        QuantityUnit::OpenInterestContracts,
    ] {
        s.shape.quantity_unit = unit;
        assert_eq!(
            admit_provider_range(&c, &s, &scope(), &l("SECID"), r(0, 20)),
            Err(AdmissionError::InvalidSeries)
        );
    }
    s.shape.channel = Channel::OpenInterest;
    s.shape.quantity_unit = QuantityUnit::OpenInterestContracts;
    s.shape.price_basis = PriceBasis::NotApplicable;
    s.shape.price_unit = PriceUnit::NotApplicable;
    assert!(admit_provider_range(&c, &s, &scope(), &l("SECID"), r(0, 20)).is_ok());
    s.shape.quantity_unit = QuantityUnit::Contracts;
    assert_eq!(
        admit_provider_range(&c, &s, &scope(), &l("SECID"), r(0, 20)),
        Err(AdmissionError::InvalidSeries)
    );
}

#[test]
fn transformed_model_switch_requires_same_shape_and_retains_source() {
    let mut old = series("p1");
    old.shape.adjustment = Adjustment::CorporateActions(v("splits", 1));
    let mut next = old.clone();
    next.source = SeriesSource::Provider(l("p2"));
    let model = InputRequirement {
        shape: old.shape.clone(),
        operation: Operation::History,
        history: Some(r(0, 10)),
        warmup_bars: 2,
        required: true,
        require_realtime: false,
    };
    let decision = ModelSwitch::assess(
        &model,
        &snapshot(old.clone()),
        &snapshot(next.clone()),
        2,
        false,
    )
    .unwrap();
    assert_eq!(decision.previous, old);
    assert_eq!(decision.replacement, next);
    next.shape.adjustment = Adjustment::CorporateActions(v("splits", 2));
    assert_eq!(
        ModelSwitch::assess(&model, &snapshot(old.clone()), &snapshot(next), 2, false),
        Err(AdmissionError::IncompatibleModel)
    );
    let mut denied = snapshot(old.clone());
    denied.capabilities[0].entitlement = Entitlement::Denied;
    assert_eq!(
        ModelSwitch::assess(&model, &snapshot(old), &denied, 2, false),
        Err(AdmissionError::Unavailable(InputStatus::NotEntitled))
    );
}

#[test]
fn registered_composite_output_assesses_against_its_own_model_and_capability() {
    let input = series("moex.iss");
    let mut catalog = setup(&input);
    let recipe = v("splits", 1);
    let mut shape = input.shape.clone();
    shape.adjustment = Adjustment::CorporateActions(recipe.clone());
    let transform = Transformation::new(recipe, vec![input.clone()], shape.clone()).unwrap();
    catalog.register_transform(transform.clone()).unwrap();
    let model = InputRequirement {
        shape,
        operation: Operation::History,
        history: Some(r(0, 10)),
        warmup_bars: 2,
        required: true,
        require_realtime: false,
    };
    assert_eq!(
        assess_transformed_input(
            &catalog,
            &model,
            &transform,
            &snapshot(transform.output.clone()),
            2,
            false
        ),
        Ok(InputStatus::Ready)
    );
    assert_eq!(
        assess_transformed_input(&catalog, &model, &transform, &snapshot(input), 2, false),
        Err(AdmissionError::UnknownTransform)
    );
}
