//! INS-01..05; Windows/Rust workspace toolchain; no network.
//! cargo test --offline --locked -j2 -p terminal-domain --test catalog
use std::collections::HashMap;
use terminal_domain::identity::{catalog::*, *};

fn l(s: &str) -> Label {
    Label::new(s).unwrap()
}
fn v(s: &str, version: u32) -> Versioned {
    Versioned { id: l(s), version }
}
fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}
fn r(a: i64, b: i64) -> TimeRange {
    TimeRange::new(a, b).unwrap()
}
fn series(board: &str, provider: &str) -> SeriesId {
    let mut s = SeriesId::stock("X", board, "ABC", provider).unwrap();
    s.shape.price_unit = PriceUnit::Currency(l("USD"));
    s.shape.quantity_unit = QuantityUnit::Shares;
    s.shape.calendar = Some(v("session", 1));
    s.shape.adjustment = Adjustment::Raw;
    s
}
fn item(id: InstrumentId) -> CatalogInstrument {
    CatalogInstrument {
        terms: InstrumentTerms {
            instrument: id,
            display_symbol: l("ABC"),
            base: None,
            quote: l("USD"),
            calendar: v("session", 1),
            price_step: d("0.000000000000000001"),
            quantity_step: d("0.01"),
            contract_size: None,
        },
        price_unit: PriceUnit::Currency(l("USD")),
        quantity_unit: QuantityUnit::Shares,
        fields: HashMap::new(),
    }
}
fn mapping(
    id: &InstrumentId,
    symbol: &str,
    version: u32,
    valid: TimeRange,
) -> ProviderSymbolMapping {
    ProviderSymbolMapping {
        provider: l("p"),
        instrument: id.clone(),
        symbol: l(symbol),
        version,
        valid,
    }
}

#[test]
fn ins01_mapping_snapshot_and_venue_are_explicit_and_half_open() {
    let a = series("A", "p").shape.instrument;
    let b = series("B", "p").shape.instrument;
    let mut c = Catalog::default();
    c.insert_instrument(item(a.clone())).unwrap();
    c.insert_instrument(item(b.clone())).unwrap();
    c.insert_mapping(mapping(&a, "OLD", 1, r(0, 10))).unwrap();
    c.insert_mapping(mapping(&a, "ABC", 1, r(10, 20))).unwrap();
    c.insert_mapping(mapping(&b, "ABC", 1, r(10, 20))).unwrap();
    c.insert_mapping(mapping(&a, "FIXED", 2, r(0, 20))).unwrap();
    assert_eq!(c.resolve(&l("p"), &l("ABC"), 1, 10).len(), 2);
    assert_eq!(c.resolve(&l("p"), &l("OLD"), 1, 10).len(), 0);
    assert_eq!(c.resolve(&l("p"), &l("FIXED"), 1, 10).len(), 0);
    assert_eq!(c.resolve(&l("p"), &l("FIXED"), 2, 10).len(), 1);
    assert!(c.mapping_for_range(&l("p"), &a, 1, r(9, 11)).is_none());
    assert_eq!(
        c.insert_mapping(mapping(&a, "X", 1, r(9, 11))),
        Err(CatalogError::ConflictingMapping)
    );
}

#[test]
fn ins02_registered_schema_and_exact_derivative_terms_are_checked() {
    let mut c = Catalog::default();
    let mut id = series("A", "p").shape.instrument;
    id.product = Product::Registered {
        schema: l("bond"),
        version: 1,
        key: l("ISIN"),
    };
    assert_eq!(
        c.insert_instrument(item(id.clone())),
        Err(CatalogError::UnknownSchema)
    );
    c.register_schema(ProductSchema {
        id: v("bond", 1),
        fields: vec![SchemaField {
            name: l("nominal"),
            kind: FieldType::Decimal,
            required: true,
        }],
    })
    .unwrap();
    let mut bond = item(id.clone());
    assert_eq!(
        c.insert_instrument(bond.clone()),
        Err(CatalogError::InvalidFields)
    );
    bond.fields.insert(
        l("nominal"),
        FieldValue::Decimal(d("1000.000000000000000001")),
    );
    c.insert_instrument(bond.clone()).unwrap();
    assert_eq!(c.instrument(&id), Some(&bond));
    let underlying = Box::new(series("A", "p").shape.instrument);
    let mut derivative = item(id);
    derivative.terms.instrument.product = Product::Option {
        underlying: underlying.clone(),
        expiry: TradingDate::new("2028-02-29").unwrap(),
        strike: d("1.234567890123456789"),
        side: OptionSide::Put,
        settlement: Settlement::Cash,
    };
    assert_eq!(
        c.insert_instrument(derivative.clone()),
        Err(CatalogError::InvalidTerms)
    );
    derivative.terms.contract_size = Some(d("100.01"));
    assert_eq!(
        c.insert_instrument(derivative.clone()),
        Err(CatalogError::UnknownInstrument)
    );
    c.insert_instrument(item(*underlying)).unwrap();
    c.insert_instrument(derivative.clone()).unwrap();
    assert_eq!(
        c.instrument(&derivative.terms.instrument),
        Some(&derivative)
    );
}

#[test]
fn ins02_builtin_products_have_distinct_catalog_identities() {
    let spot = series("A", "p").shape.instrument;
    let mut c = Catalog::default();
    let products = [
        Product::Stock,
        Product::Etf,
        Product::Fx {
            base: l("EUR"),
            quote: l("USD"),
        },
        Product::CryptoSpot {
            base: l("BTC"),
            quote: l("USD"),
        },
        Product::Future {
            underlying: Box::new(spot.clone()),
            expiry: TradingDate::new("2028-03-01").unwrap(),
            settlement: Settlement::Cash,
        },
        Product::Perpetual {
            underlying: Box::new(spot.clone()),
            settlement: Settlement::Cash,
        },
        Product::Option {
            underlying: Box::new(spot.clone()),
            expiry: TradingDate::new("2028-03-01").unwrap(),
            strike: d("100.01"),
            side: OptionSide::Call,
            settlement: Settlement::Cash,
        },
        Product::Index,
        Product::Synthetic {
            formula: l("basket"),
            version: 1,
        },
        Product::Cfd {
            underlying: Box::new(spot.clone()),
        },
    ];
    let count = products.len();
    let mut ids = Vec::new();
    for product in products {
        let mut id = spot.clone();
        id.product = product;
        let mut entry = item(id.clone());
        if matches!(
            id.product,
            Product::Future { .. }
                | Product::Perpetual { .. }
                | Product::Option { .. }
                | Product::Cfd { .. }
        ) {
            entry.terms.contract_size = Some(d("1"));
        }
        c.insert_instrument(entry).unwrap();
        ids.push(id);
    }
    assert_eq!(
        ids.iter().collect::<std::collections::HashSet<_>>().len(),
        count
    );
    assert!(ids.iter().all(|id| c.instrument(id).is_some()));
}

#[test]
fn ins03_transform_lineage_is_versioned_immutable_and_lookupable() {
    let source = series("A", "p");
    let mut c = Catalog::default();
    c.insert_instrument(item(source.shape.instrument.clone()))
        .unwrap();
    let recipe = v("splits", 1);
    let mut shape = source.shape.clone();
    shape.adjustment = Adjustment::CorporateActions(recipe.clone());
    let t = Transformation::new(recipe.clone(), vec![source.clone()], shape.clone()).unwrap();
    c.register_transform(t.clone()).unwrap();
    assert_eq!(c.transform(&t.output), Some(&t));
    let mut other = source.clone();
    other.source = SeriesSource::Provider(l("other"));
    let collision = Transformation::new(recipe, vec![other], shape.clone()).unwrap();
    assert_eq!(
        c.register_transform(collision),
        Err(CatalogError::Duplicate)
    );
    shape.adjustment = Adjustment::CorporateActions(v("splits", 2));
    let next = Transformation::new(v("splits", 2), vec![source], shape).unwrap();
    assert_ne!(t.output.key(), next.output.key());
}

#[test]
fn ins04_exact_quantity_semantics_are_distinct_series_keys() {
    let mut s = series("A", "p");
    let units = [
        QuantityUnit::TradeCount,
        QuantityUnit::TickVolume,
        QuantityUnit::BaseCurrency(l("BTC")),
        QuantityUnit::QuoteCurrency(l("USD")),
        QuantityUnit::Contracts,
        QuantityUnit::OpenInterestContracts,
    ];
    let mut keys = std::collections::HashSet::new();
    for unit in units {
        s.shape.quantity_unit = unit;
        assert!(keys.insert(s.key()));
    }
    assert_eq!(d("0.0000000000000000010"), d("1e-18"));
}

#[test]
fn ins05_derivative_relation_keeps_spot_identity_and_proxy_is_visibly_distinct() {
    let spot = series("A", "p");
    let mut future = spot.shape.instrument.clone();
    future.product = Product::Future {
        underlying: Box::new(spot.shape.instrument.clone()),
        expiry: TradingDate::new("2029-03-01").unwrap(),
        settlement: Settlement::Cash,
    };
    let mut future_terms = item(future.clone());
    future_terms.terms.contract_size = Some(d("10"));
    let proxy_series = series("B", "p");
    let mut c = Catalog::default();
    c.insert_instrument(item(spot.shape.instrument.clone()))
        .unwrap();
    c.insert_instrument(future_terms).unwrap();
    c.insert_instrument(item(proxy_series.shape.instrument.clone()))
        .unwrap();
    c.add_relation(
        &spot.shape.instrument,
        Relation::Future(Box::new(future.clone())),
    )
    .unwrap();
    assert_eq!(
        c.relations(&spot.shape.instrument),
        &[Relation::Future(Box::new(future))]
    );
    assert!(matches!(
        c.instrument(&spot.shape.instrument)
            .unwrap()
            .terms
            .instrument
            .product,
        Product::Stock
    ));
    assert_eq!(
        Proxy::new(spot.clone(), spot.clone(), l("DXY substitute")),
        Err(CatalogError::InvalidProxy)
    );
    let proxy = Proxy::new(spot.clone(), proxy_series.clone(), l("DXY substitute")).unwrap();
    assert!(proxy.display_label().contains("Proxy"));
    assert_ne!(proxy.series().key(), spot.key());
    c.register_proxy(proxy.clone()).unwrap();
    assert_eq!(c.proxy(&proxy_series), Some(&proxy));
}

#[test]
fn ins04_registered_series_keep_price_and_each_volume_dimension_independent() {
    let mut s = series("A", "p");
    let mut terms = item(s.shape.instrument.clone());
    terms.terms.base = Some(l("BTC"));
    // Contract size is in shares; a provider can nevertheless publish trade
    // counts, ticks, currency volumes or contract counts for the same shape.
    assert_eq!(terms.quantity_unit, QuantityUnit::Shares);
    let mut c = Catalog::default();
    c.insert_instrument(terms).unwrap();
    let mut keys = std::collections::HashSet::new();
    for unit in [
        QuantityUnit::TradeCount,
        QuantityUnit::TickVolume,
        QuantityUnit::BaseCurrency(l("BTC")),
        QuantityUnit::QuoteCurrency(l("USD")),
        QuantityUnit::Contracts,
        QuantityUnit::Shares,
    ] {
        s.shape.quantity_unit = unit;
        c.register_series(s.clone()).unwrap();
        assert!(c.contains_series(&s));
        assert!(keys.insert(s.key()));
    }
    assert_eq!(c.register_series(s.clone()), Err(CatalogError::Duplicate));
    for wrong in [
        QuantityUnit::BaseCurrency(l("ETH")),
        QuantityUnit::QuoteCurrency(l("EUR")),
        QuantityUnit::OpenInterestContracts,
        QuantityUnit::Unspecified,
    ] {
        s.shape.quantity_unit = wrong;
        assert_eq!(
            c.register_series(s.clone()),
            Err(CatalogError::InvalidSeries)
        );
    }
    s.shape.channel = Channel::OpenInterest;
    s.shape.quantity_unit = QuantityUnit::OpenInterestContracts;
    // Price may be attached to OI if separately and consistently declared.
    c.register_series(s.clone()).unwrap();
    s.shape.price_basis = PriceBasis::NotApplicable;
    assert_eq!(c.validate_series(&s), Err(CatalogError::InvalidSeries));
    s.shape.price_unit = PriceUnit::NotApplicable;
    c.register_series(s.clone()).unwrap();
    s.shape.quantity_unit = QuantityUnit::Contracts;
    assert_eq!(c.validate_series(&s), Err(CatalogError::InvalidSeries));
    s.shape.quantity_unit = QuantityUnit::OpenInterestContracts;
    s.shape.calendar = Some(v("session", 0));
    assert_eq!(c.validate_series(&s), Err(CatalogError::InvalidSeries));
}

#[test]
fn ins04_currency_pair_terms_cannot_contradict_typed_series_units() {
    let mut s = series("A", "p");
    s.shape.instrument.product = Product::CryptoSpot {
        base: l("BTC"),
        quote: l("USD"),
    };
    let mut contract = item(s.shape.instrument.clone());
    contract.terms.base = Some(l("ETH"));
    let mut c = Catalog::default();
    assert_eq!(
        c.insert_instrument(contract.clone()),
        Err(CatalogError::InvalidTerms)
    );
    contract.terms.base = Some(l("BTC"));
    contract.quantity_unit = QuantityUnit::BaseCurrency(l("ETH"));
    assert_eq!(
        c.insert_instrument(contract.clone()),
        Err(CatalogError::InvalidTerms)
    );
    contract.quantity_unit = QuantityUnit::QuoteCurrency(l("EUR"));
    assert_eq!(
        c.insert_instrument(contract.clone()),
        Err(CatalogError::InvalidTerms)
    );
    contract.quantity_unit = QuantityUnit::BaseCurrency(l("BTC"));
    c.insert_instrument(contract).unwrap();
    s.shape.quantity_unit = QuantityUnit::BaseCurrency(l("BTC"));
    assert!(c.validate_series(&s).is_ok());
    s.shape.quantity_unit = QuantityUnit::QuoteCurrency(l("USD"));
    assert!(c.validate_series(&s).is_ok());
    s.shape.price_unit = PriceUnit::Currency(l("EUR"));
    assert_eq!(c.validate_series(&s), Err(CatalogError::InvalidSeries));
}

#[test]
fn ins05_registered_instrument_fields_cannot_reference_missing_instruments() {
    let target = series("TARGET", "p").shape.instrument;
    let mut id = series("A", "p").shape.instrument;
    id.product = Product::Registered {
        schema: l("linked"),
        version: 1,
        key: l("key"),
    };
    let mut catalog = Catalog::default();
    catalog
        .register_schema(ProductSchema {
            id: v("linked", 1),
            fields: vec![SchemaField {
                name: l("underlying"),
                kind: FieldType::Instrument,
                required: true,
            }],
        })
        .unwrap();
    let mut linked = item(id);
    linked
        .fields
        .insert(l("underlying"), FieldValue::Instrument(target.clone()));
    assert_eq!(
        catalog.insert_instrument(linked.clone()),
        Err(CatalogError::UnknownInstrument)
    );
    catalog.insert_instrument(item(target)).unwrap();
    catalog.insert_instrument(linked).unwrap();
}

#[test]
fn ins05_relations_require_registered_targets_and_keep_spot_calendar_external() {
    let spot = series("SPOT", "p");
    let other = series("OTHER", "p");
    let factor = series("FACTOR", "p");
    let mut future = spot.shape.instrument.clone();
    future.product = Product::Future {
        underlying: Box::new(spot.shape.instrument.clone()),
        expiry: TradingDate::new("2028-03-01").unwrap(),
        settlement: Settlement::Cash,
    };
    let mut option = spot.shape.instrument.clone();
    option.product = Product::Option {
        underlying: Box::new(spot.shape.instrument.clone()),
        expiry: TradingDate::new("2028-03-01").unwrap(),
        strike: d("0.000000000000000001"),
        side: OptionSide::Call,
        settlement: Settlement::Physical,
    };
    let mut future_terms = item(future.clone());
    future_terms.terms.contract_size = Some(d("0.01"));
    future_terms.terms.calendar = v("derivative-calendar", 2);
    let mut option_terms = item(option.clone());
    option_terms.terms.contract_size = Some(d("100.01"));
    let mut c = Catalog::default();
    c.insert_instrument(item(spot.shape.instrument.clone()))
        .unwrap();
    c.insert_instrument(item(other.shape.instrument.clone()))
        .unwrap();
    let original = c.instrument(&spot.shape.instrument).unwrap().clone();
    assert_eq!(
        c.add_relation(
            &spot.shape.instrument,
            Relation::Future(Box::new(future.clone()))
        ),
        Err(CatalogError::UnknownInstrument)
    );
    c.insert_instrument(future_terms.clone()).unwrap();
    c.insert_instrument(option_terms).unwrap();
    assert_eq!(
        c.add_relation(
            &other.shape.instrument,
            Relation::Future(Box::new(future.clone()))
        ),
        Err(CatalogError::InvalidRelation)
    );
    assert_eq!(
        c.add_relation(
            &other.shape.instrument,
            Relation::Option(Box::new(option.clone()))
        ),
        Err(CatalogError::InvalidRelation)
    );
    assert_eq!(
        c.add_relation(
            &spot.shape.instrument,
            Relation::Option(Box::new(future.clone()))
        ),
        Err(CatalogError::InvalidRelation)
    );
    c.add_relation(
        &spot.shape.instrument,
        Relation::Future(Box::new(future.clone())),
    )
    .unwrap();
    c.add_relation(
        &spot.shape.instrument,
        Relation::Option(Box::new(option.clone())),
    )
    .unwrap();
    assert_eq!(
        c.add_relation(&spot.shape.instrument, Relation::Option(Box::new(option))),
        Err(CatalogError::Duplicate)
    );
    assert_eq!(c.instrument(&spot.shape.instrument), Some(&original));
    assert_ne!(original.terms.calendar, future_terms.terms.calendar);
    assert_eq!(
        c.add_relation(
            &spot.shape.instrument,
            Relation::ConversionCurrency(l("EUR"))
        ),
        Err(CatalogError::InvalidRelation)
    );
    c.register_currency(l("EUR")).unwrap();
    c.add_relation(
        &spot.shape.instrument,
        Relation::ConversionCurrency(l("EUR")),
    )
    .unwrap();
    assert_eq!(
        c.add_relation(
            &spot.shape.instrument,
            Relation::ConversionCurrency(l("EUR"))
        ),
        Err(CatalogError::Duplicate)
    );
    assert_eq!(
        c.add_relation(
            &spot.shape.instrument,
            Relation::Metafactor(Box::new(factor.clone()))
        ),
        Err(CatalogError::UnknownInstrument)
    );
    c.insert_instrument(item(factor.shape.instrument.clone()))
        .unwrap();
    assert_eq!(
        c.add_relation(
            &spot.shape.instrument,
            Relation::Metafactor(Box::new(factor.clone()))
        ),
        Err(CatalogError::InvalidRelation)
    );
    c.register_series(factor.clone()).unwrap();
    let mut invalid_factor = factor.clone();
    invalid_factor.shape.price_unit = PriceUnit::Currency(l("EUR"));
    assert_eq!(
        c.add_relation(
            &spot.shape.instrument,
            Relation::Metafactor(Box::new(invalid_factor))
        ),
        Err(CatalogError::InvalidSeries)
    );
    c.register_series(spot.clone()).unwrap();
    assert_eq!(
        c.add_relation(
            &spot.shape.instrument,
            Relation::Metafactor(Box::new(spot.clone()))
        ),
        Err(CatalogError::InvalidRelation)
    );
    c.add_relation(
        &spot.shape.instrument,
        Relation::Metafactor(Box::new(factor.clone())),
    )
    .unwrap();
    assert!(c
        .relations(&spot.shape.instrument)
        .contains(&Relation::Metafactor(Box::new(factor))));
}

#[test]
fn ins05_proxy_requires_registered_instruments_valid_units_and_visible_marker() {
    let target = series("INDEX", "p");
    let mut proxy = series("PROXY", "p");
    let mut c = Catalog::default();
    c.insert_instrument(item(target.shape.instrument.clone()))
        .unwrap();
    let link = Proxy::new(target.clone(), proxy.clone(), l("DXY substitute")).unwrap();
    assert_eq!(
        c.register_proxy(link.clone()),
        Err(CatalogError::UnknownInstrument)
    );
    c.insert_instrument(item(proxy.shape.instrument.clone()))
        .unwrap();
    proxy.shape.price_unit = PriceUnit::Currency(l("EUR"));
    let invalid = Proxy::new(target.clone(), proxy, l("oil substitute")).unwrap();
    assert_eq!(c.register_proxy(invalid), Err(CatalogError::InvalidSeries));
    assert!(link.display_label().contains("Proxy"));
    assert_ne!(link.target().key(), link.series().key());
    c.register_proxy(link.clone()).unwrap();
    assert_eq!(c.proxy(link.series()), Some(&link));
    assert_eq!(c.register_proxy(link), Err(CatalogError::Duplicate));
}
