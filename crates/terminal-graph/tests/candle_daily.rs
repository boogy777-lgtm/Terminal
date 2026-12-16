use std::num::NonZeroU32;
use terminal_domain::identity::{
    Adjustment, Channel, Label, PriceUnit, Product, QuantityUnit, Resolution, SeriesId,
    SeriesSource, Versioned,
};
use terminal_graph::*;

fn version(id: &str, version: u32) -> Versioned {
    Versioned {
        id: Label::new(id).unwrap(),
        version,
    }
}

fn series() -> SeriesId {
    let mut series = SeriesId::stock("venue", "board", "symbol", "provider").unwrap();
    series.shape.price_unit = PriceUnit::Currency(Label::new("RUB").unwrap());
    series.shape.quantity_unit = QuantityUnit::Shares;
    series.shape.adjustment = Adjustment::Raw;
    series.shape.calendar = Some(version("calendar", 1));
    series
}

fn owner(instance: &str) -> BoundIdentity<'_> {
    BoundIdentity {
        namespace: "workspace",
        instance,
    }
}

fn plan(series: &SeriesId, instance: &str, generation: u64, periods: &[i32]) -> CandlePlan {
    CandlePlan::for_daily_series(periods, 1_000_000, generation, owner(instance), series).unwrap()
}

#[test]
fn daily_binding_requires_complete_calendar_day_candles_and_rub() {
    let original = series();
    let mut invalid = Vec::new();
    let mut s = original.clone();
    s.shape.calendar = None;
    invalid.push(s);
    let mut s = original.clone();
    s.shape.calendar = Some(version("calendar", 0));
    invalid.push(s);
    let mut s = original.clone();
    s.shape.adjustment = Adjustment::Unspecified;
    invalid.push(s);
    let mut s = original.clone();
    s.shape.channel = Channel::Trades;
    invalid.push(s);
    let mut s = original.clone();
    s.shape.resolution = Resolution::Calendar(version("day", 2));
    invalid.push(s);
    let mut s = original.clone();
    s.shape.resolution = Resolution::Calendar(version("week", 1));
    invalid.push(s);
    let mut s = original.clone();
    s.shape.resolution = Resolution::Seconds(NonZeroU32::new(86_400).unwrap());
    invalid.push(s);
    let mut s = original.clone();
    s.shape.price_unit = PriceUnit::Currency(Label::new("USD").unwrap());
    invalid.push(s);
    for candidate in invalid {
        assert!(CandlePlan::for_daily_series(&[2], 1_000_000, 1, owner("a"), &candidate).is_err());
    }
    let mut alternative = original.clone();
    alternative.shape.calendar = Some(version("other-calendar", 3));
    assert!(CandlePlan::for_daily_series(&[2], 1_000_000, 1, owner("a"), &alternative).is_ok());
}

#[test]
fn generic_bound_graph_rejects_all_zero_identity_versions() {
    let original = series();
    let mut invalid = Vec::new();
    let mut candidate = original.clone();
    candidate.shape.calendar.as_mut().unwrap().version = 0;
    invalid.push(candidate);
    let mut candidate = original.clone();
    candidate.shape.resolution = Resolution::Calendar(version("day", 0));
    invalid.push(candidate);
    for adjustment in [
        Adjustment::CorporateActions(version("adjustment", 0)),
        Adjustment::ContinuousFuture(version("adjustment", 0)),
        Adjustment::Transformed(version("adjustment", 0)),
    ] {
        let mut candidate = original.clone();
        candidate.shape.adjustment = adjustment;
        invalid.push(candidate);
    }
    let mut candidate = original.clone();
    candidate.source = SeriesSource::Composite(version("source", 0));
    invalid.push(candidate);
    for product in [
        Product::Synthetic {
            formula: Label::new("formula").unwrap(),
            version: 0,
        },
        Product::Registered {
            schema: Label::new("schema").unwrap(),
            version: 0,
            key: Label::new("key").unwrap(),
        },
    ] {
        let mut underlying = original.shape.instrument.clone();
        underlying.product = product;
        let mut candidate = original.clone();
        candidate.shape.instrument.product = Product::Cfd {
            underlying: Box::new(underlying),
        };
        invalid.push(candidate);
    }
    let ty = PortType {
        scalar: Scalar::I64,
        unit: Unit::FixedPrice {
            currency: *b"RUB",
            scale: 4,
        },
        timeframe: Timeframe::Bars {
            interval: Interval::Day,
            confirmed: true,
        },
    };
    let triggers = [TriggerSpec {
        id: "bar",
        kind: TriggerKind::BarClose,
    }];
    let inputs = [InputSpec {
        id: "close",
        trigger: "bar",
        ty,
    }];
    let parameters = [Parameter {
        name: "period",
        value: Param::Int(2),
    }];
    let bindings = [Binding {
        port: "close",
        source: Source::Input("close"),
    }];
    let nodes = [NodeSpec {
        id: "ema",
        module: EmaFactory::MODULE,
        parameters: &parameters,
        bindings: &bindings,
        trigger: None,
    }];
    let outputs = [Source::Node {
        id: "ema",
        port: "ema",
    }];
    let spec = GraphSpec {
        generation: 1,
        triggers: &triggers,
        inputs: &inputs,
        nodes: &nodes,
        outputs: &outputs,
        capabilities: &[],
    };
    let mut registry = Registry::new();
    registry.register(EmaFactory).unwrap();
    assert!(compile_bound(
        &registry,
        &spec,
        Admission::new(1_000_000),
        owner("a"),
        &[SeriesBinding {
            input: "close",
            series: &original,
            ty,
            calendar_interval: Some(Interval::Day),
            time_policy: "v1",
        }],
    )
    .is_ok());
    for mut candidate in invalid {
        assert!(!candidate.is_explicit());
        let result = compile_bound(
            &registry,
            &spec,
            Admission::new(1_000_000),
            owner("a"),
            &[SeriesBinding {
                input: "close",
                series: &candidate,
                ty,
                calendar_interval: Some(Interval::Day),
                time_policy: "v1",
            }],
        );
        assert!(matches!(
            result,
            Err(CompileError {
                kind: CompileErrorKind::InvalidDefinition("incomplete series semantics"),
                ..
            })
        ));
        candidate.shape.calendar.as_mut().unwrap().version = 1;
        if let Resolution::Calendar(day) = &mut candidate.shape.resolution {
            day.version = 1;
        }
        match &mut candidate.shape.adjustment {
            Adjustment::CorporateActions(v)
            | Adjustment::ContinuousFuture(v)
            | Adjustment::Transformed(v) => v.version = 1,
            _ => {}
        }
        if let SeriesSource::Composite(v) = &mut candidate.source {
            v.version = 1;
        }
        if let Product::Cfd { underlying } = &mut candidate.shape.instrument.product {
            match &mut underlying.product {
                Product::Synthetic { version, .. } | Product::Registered { version, .. } => {
                    *version = 1
                }
                _ => unreachable!(),
            }
        }
        assert!(candidate.is_explicit());
        assert!(CandlePlan::for_daily_series(&[2], 1_000_000, 1, owner("a"), &candidate).is_ok());
    }
}

#[test]
fn compatibility_tracks_actual_bindings_and_positional_is_unknown() {
    let original = series();
    let reference = plan(&original, "a", 7, &[2, 4]);
    assert!(reference.state_compatible(&plan(&original, "a", 7, &[2, 4])));
    assert!(!reference.state_compatible(&plan(&original, "b", 7, &[2, 4])));
    assert!(!reference.state_compatible(&plan(&original, "a", 8, &[2, 4])));
    assert!(!reference.state_compatible(&plan(&original, "a", 7, &[4, 2])));
    let mut changed = original.clone();
    changed.source = SeriesSource::Provider(Label::new("other").unwrap());
    assert!(!reference.state_compatible(&plan(&changed, "a", 7, &[2, 4])));
    changed = original.clone();
    changed.shape.calendar = Some(version("calendar", 2));
    assert!(!reference.state_compatible(&plan(&changed, "a", 7, &[2, 4])));
    changed = original.clone();
    changed.shape.adjustment = Adjustment::CorporateActions(version("adjustment", 1));
    assert!(!reference.state_compatible(&plan(&changed, "a", 7, &[2, 4])));
    let positional = CandlePlan::for_frame(&[2, 4], 1_000_000, Interval::Day, 7).unwrap();
    assert!(!reference.state_compatible(&positional));
    assert!(!positional.state_compatible(&positional));
}

#[test]
fn record_identity_is_independent_of_order_and_revision() {
    let s = series();
    let mut a = plan(&s, "a", 9, &[1, 2]);
    let mut b = plan(&s, "a", 9, &[1, 2]);
    let first = a.step_record(3, 42, 1, 100, Mode::Live).unwrap();
    let shifted = b.step_record(8, 42, 99, 100, Mode::Replay).unwrap();
    assert_eq!(first, shifted);
    assert_eq!(first.sequence, 42);
    assert_eq!(first.generation, 9);
    assert_eq!(a.values(), b.values());
    assert_eq!(
        a.step_record(4, 0, 0, 200, Mode::Replay),
        Err(StepError::InvalidCause)
    );
    assert!(matches!(
        a.step_record(3, 7, 0, 200, Mode::Replay),
        Err(StepError::InvalidSequence { .. })
    ));
    assert_eq!(a.values(), b.values());
    assert_eq!(
        a.step_record(4, 7, 2, 200, Mode::Replay).unwrap().sequence,
        7
    );
}
