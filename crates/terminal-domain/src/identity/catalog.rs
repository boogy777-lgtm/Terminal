//! Catalog contracts built on the canonical identity types.
//!
//! Mapping versions are snapshots chosen by the caller, not automatically
//! ordered updates. A lookup never guesses a venue from a display symbol.
use super::*;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogError {
    Duplicate,
    UnknownInstrument,
    UnknownSchema,
    InvalidTerms,
    InvalidFields,
    InvalidMapping,
    ConflictingMapping,
    InvalidRelation,
    InvalidSeries,
    InvalidTransform,
    InvalidProxy,
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for CatalogError {}

/// Schema field types for provider-specific instruments. No coercion is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldType {
    Text,
    Decimal,
    Date,
    Instrument,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    Text(Label),
    Decimal(Decimal),
    Date(TradingDate),
    Instrument(InstrumentId),
}

impl FieldValue {
    fn kind(&self) -> FieldType {
        match self {
            Self::Text(_) => FieldType::Text,
            Self::Decimal(_) => FieldType::Decimal,
            Self::Date(_) => FieldType::Date,
            Self::Instrument(_) => FieldType::Instrument,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaField {
    pub name: Label,
    pub kind: FieldType,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductSchema {
    pub id: Versioned,
    pub fields: Vec<SchemaField>,
}

/// Explicit units for the catalog terms, distinct from series volume units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogInstrument {
    pub terms: InstrumentTerms,
    pub price_unit: PriceUnit,
    pub quantity_unit: QuantityUnit,
    pub fields: HashMap<Label, FieldValue>,
}

impl CatalogInstrument {
    fn base_currency(&self) -> Option<&Label> {
        match &self.terms.instrument.product {
            Product::Fx { base, .. } | Product::CryptoSpot { base, .. } => Some(base),
            _ => self.terms.base.as_ref(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Relation {
    Option(Box<InstrumentId>),
    Future(Box<InstrumentId>),
    ConversionCurrency(Label),
    Metafactor(Box<SeriesId>),
}

#[derive(Debug, Clone, Default)]
pub struct Catalog {
    schemas: HashMap<Versioned, ProductSchema>,
    instruments: HashMap<InstrumentId, CatalogInstrument>,
    currencies: HashSet<Label>,
    series: HashSet<SeriesId>,
    mappings: Vec<ProviderSymbolMapping>,
    relations: HashMap<InstrumentId, Vec<Relation>>,
    transforms: HashMap<SeriesId, Transformation>,
    proxies: HashMap<SeriesId, Proxy>,
}

impl Catalog {
    /// Registers a currency identifier; it does not assert an FX rate exists.
    pub fn register_currency(&mut self, currency: Label) -> Result<(), CatalogError> {
        if !self.currencies.insert(currency) {
            return Err(CatalogError::Duplicate);
        }
        Ok(())
    }

    pub fn register_schema(&mut self, schema: ProductSchema) -> Result<(), CatalogError> {
        let mut names = HashSet::new();
        if schema.id.version == 0 || !schema.fields.iter().all(|f| names.insert(&f.name)) {
            return Err(CatalogError::InvalidFields);
        }
        if self.schemas.contains_key(&schema.id) {
            return Err(CatalogError::Duplicate);
        }
        self.schemas.insert(schema.id.clone(), schema);
        Ok(())
    }

    pub fn insert_instrument(&mut self, item: CatalogInstrument) -> Result<(), CatalogError> {
        let instrument = &item.terms.instrument;
        item.terms
            .validate()
            .map_err(|_| CatalogError::InvalidTerms)?;
        if item.terms.calendar.version == 0
            || matches!(
                item.price_unit,
                PriceUnit::Unspecified | PriceUnit::NotApplicable
            )
            || matches!(item.quantity_unit, QuantityUnit::Unspecified)
            || matches!(&item.price_unit, PriceUnit::Currency(currency) if currency != &item.terms.quote)
            || matches!(&instrument.product, Product::Option { strike, .. } if *strike <= Decimal::ZERO)
            || matches!(&instrument.product,
                Product::Fx { base, quote } | Product::CryptoSpot { base, quote }
                if quote != &item.terms.quote || item.terms.base.as_ref().is_some_and(|b| b != base))
            || matches!(&item.quantity_unit, QuantityUnit::BaseCurrency(currency) if item.base_currency() != Some(currency))
            || matches!(&item.quantity_unit, QuantityUnit::QuoteCurrency(currency) if currency != &item.terms.quote)
        {
            return Err(CatalogError::InvalidTerms);
        }
        if let Product::Registered {
            schema, version, ..
        } = &instrument.product
        {
            let schema = self
                .schemas
                .get(&Versioned {
                    id: schema.clone(),
                    version: *version,
                })
                .ok_or(CatalogError::UnknownSchema)?;
            if schema
                .fields
                .iter()
                .any(|f| f.required && !item.fields.contains_key(&f.name))
                || item.fields.iter().any(|(name, value)| {
                    !schema
                        .fields
                        .iter()
                        .any(|f| &f.name == name && f.kind == value.kind())
                })
            {
                return Err(CatalogError::InvalidFields);
            }
        }
        let underlying = match &instrument.product {
            Product::Future { underlying, .. }
            | Product::Perpetual { underlying, .. }
            | Product::Option { underlying, .. }
            | Product::Cfd { underlying } => Some(underlying.as_ref()),
            _ => None,
        };
        if underlying.is_some_and(|id| !self.instruments.contains_key(id))
            || item.fields.values().any(|value| {
                matches!(value, FieldValue::Instrument(id) if !self.instruments.contains_key(id))
            })
        {
            return Err(CatalogError::UnknownInstrument);
        }
        if self.instruments.contains_key(instrument) {
            return Err(CatalogError::Duplicate);
        }
        self.instruments.insert(instrument.clone(), item);
        Ok(())
    }

    pub fn instrument(&self, id: &InstrumentId) -> Option<&CatalogInstrument> {
        self.instruments.get(id)
    }

    /// Validate the semantics of one declared measurement without equating its
    /// volume unit to the instrument's contractual quantity-step unit.
    pub fn validate_series(&self, series: &SeriesId) -> Result<(), CatalogError> {
        let shape = &series.shape;
        let item = self
            .instruments
            .get(&shape.instrument)
            .ok_or(CatalogError::UnknownInstrument)?;
        let base = item.base_currency();
        let missing_price = shape.price_basis == PriceBasis::NotApplicable;
        let unit_missing = shape.price_unit == PriceUnit::NotApplicable;
        let invalid_version = shape.calendar.as_ref().is_some_and(|v| v.version == 0)
            || matches!(&shape.resolution, Resolution::Calendar(v) if v.version == 0)
            || matches!(&shape.adjustment,
                Adjustment::CorporateActions(v) | Adjustment::ContinuousFuture(v) | Adjustment::Transformed(v) if v.version == 0)
            || matches!(&series.source, SeriesSource::Composite(v) if v.version == 0);
        if !shape.is_explicit()
            || invalid_version
            || missing_price != unit_missing
            || (!unit_missing && shape.price_unit != item.price_unit)
            || matches!(
                shape.channel,
                Channel::Candles | Channel::Trades | Channel::Quotes | Channel::OrderBook
            ) && missing_price
            || (shape.channel == Channel::OpenInterest
                && shape.quantity_unit != QuantityUnit::OpenInterestContracts)
            || (shape.channel != Channel::OpenInterest
                && shape.quantity_unit == QuantityUnit::OpenInterestContracts)
            || matches!(&shape.quantity_unit, QuantityUnit::BaseCurrency(currency) if base != Some(currency))
            || matches!(&shape.quantity_unit, QuantityUnit::QuoteCurrency(currency) if currency != &item.terms.quote)
        {
            return Err(CatalogError::InvalidSeries);
        }
        Ok(())
    }

    /// Metafactors are references to independently registered full series IDs.
    pub fn register_series(&mut self, series: SeriesId) -> Result<(), CatalogError> {
        self.validate_series(&series)?;
        if !self.series.insert(series) {
            return Err(CatalogError::Duplicate);
        }
        Ok(())
    }

    pub fn contains_series(&self, series: &SeriesId) -> bool {
        self.series.contains(series)
    }

    /// Within a single snapshot, the same instrument cannot have overlapping
    /// mappings; different instruments may share a symbol (an ambiguous lookup).
    pub fn insert_mapping(&mut self, mapping: ProviderSymbolMapping) -> Result<(), CatalogError> {
        if !self.instruments.contains_key(&mapping.instrument) {
            return Err(CatalogError::UnknownInstrument);
        }
        if mapping.version == 0 {
            return Err(CatalogError::InvalidMapping);
        }
        if self.mappings.iter().any(|m| {
            m.provider == mapping.provider
                && m.version == mapping.version
                && m.instrument == mapping.instrument
                && m.valid.start() < mapping.valid.end()
                && mapping.valid.start() < m.valid.end()
        }) {
            return Err(CatalogError::ConflictingMapping);
        }
        self.mappings.push(mapping);
        Ok(())
    }

    /// Returns every mapping valid at this instant. Empty and ambiguous results
    /// are both intentional; the caller must select by stable identity/venue.
    pub fn resolve<'a>(
        &'a self,
        provider: &Label,
        symbol: &Label,
        version: u32,
        at: i64,
    ) -> Vec<&'a ProviderSymbolMapping> {
        self.mappings
            .iter()
            .filter(|m| {
                &m.provider == provider
                    && &m.symbol == symbol
                    && m.version == version
                    && m.valid.contains_time(at)
            })
            .collect()
    }

    /// A range lookup succeeds only when one mapping covers the *whole* range.
    pub fn mapping_for_range(
        &self,
        provider: &Label,
        instrument: &InstrumentId,
        version: u32,
        range: TimeRange,
    ) -> Option<&ProviderSymbolMapping> {
        self.mappings.iter().find(|m| {
            &m.provider == provider
                && &m.instrument == instrument
                && m.version == version
                && m.valid.contains(range)
        })
    }

    pub fn add_relation(
        &mut self,
        from: &InstrumentId,
        relation: Relation,
    ) -> Result<(), CatalogError> {
        if !self.instruments.contains_key(from) {
            return Err(CatalogError::UnknownInstrument);
        }
        match &relation {
            Relation::Option(id) | Relation::Future(id) => {
                if !self.instruments.contains_key(id.as_ref()) {
                    return Err(CatalogError::UnknownInstrument);
                }
                let matches = match (&relation, &id.product) {
                    (Relation::Option(_), Product::Option { underlying, .. })
                    | (Relation::Future(_), Product::Future { underlying, .. }) => {
                        underlying.as_ref() == from
                    }
                    _ => false,
                };
                if !matches {
                    return Err(CatalogError::InvalidRelation);
                }
            }
            Relation::ConversionCurrency(currency) if !self.currencies.contains(currency) => {
                return Err(CatalogError::InvalidRelation);
            }
            Relation::Metafactor(series) => {
                self.validate_series(series)?;
                if &series.shape.instrument == from || !self.series.contains(series.as_ref()) {
                    return Err(CatalogError::InvalidRelation);
                }
            }
            _ => {}
        }
        let relations = self.relations.entry(from.clone()).or_default();
        if relations.contains(&relation) {
            return Err(CatalogError::Duplicate);
        }
        relations.push(relation);
        Ok(())
    }

    pub fn relations(&self, from: &InstrumentId) -> &[Relation] {
        self.relations.get(from).map_or(&[], Vec::as_slice)
    }

    /// A recipe/version/output identity has one immutable lineage.
    pub fn register_transform(&mut self, transform: Transformation) -> Result<(), CatalogError> {
        let checked = Transformation::new(
            transform.recipe.clone(),
            transform.inputs.clone(),
            transform.output.shape.clone(),
        )?;
        if checked.output != transform.output {
            return Err(CatalogError::InvalidTransform);
        }
        if !self
            .instruments
            .contains_key(&transform.output.shape.instrument)
            || transform
                .inputs
                .iter()
                .any(|s| !self.instruments.contains_key(&s.shape.instrument))
        {
            return Err(CatalogError::UnknownInstrument);
        }
        if self.transforms.contains_key(&transform.output) {
            return Err(CatalogError::Duplicate);
        }
        self.transforms.insert(transform.output.clone(), transform);
        Ok(())
    }

    pub fn transform(&self, output: &SeriesId) -> Option<&Transformation> {
        self.transforms.get(output)
    }

    pub fn register_proxy(&mut self, proxy: Proxy) -> Result<(), CatalogError> {
        self.validate_series(&proxy.target)?;
        self.validate_series(&proxy.series)?;
        if self.proxies.contains_key(&proxy.series) {
            return Err(CatalogError::Duplicate);
        }
        self.proxies.insert(proxy.series.clone(), proxy);
        Ok(())
    }

    pub fn proxy(&self, series: &SeriesId) -> Option<&Proxy> {
        self.proxies.get(series)
    }
}

/// Provenance is part of the output series key, including transform version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transformation {
    pub recipe: Versioned,
    pub inputs: Vec<SeriesId>,
    pub output: SeriesId,
}

impl Transformation {
    pub fn new(
        recipe: Versioned,
        inputs: Vec<SeriesId>,
        shape: SeriesShape,
    ) -> Result<Self, CatalogError> {
        if recipe.version == 0
            || inputs.is_empty()
            || !shape.is_explicit()
            || inputs.iter().any(|s| !s.shape.is_explicit())
            || !matches!(&shape.adjustment,
                Adjustment::CorporateActions(v) | Adjustment::ContinuousFuture(v) | Adjustment::Transformed(v) if v == &recipe)
        {
            return Err(CatalogError::InvalidTransform);
        }
        let output = SeriesId {
            shape,
            source: SeriesSource::Composite(recipe.clone()),
        };
        if inputs.contains(&output) {
            return Err(CatalogError::InvalidTransform);
        }
        Ok(Self {
            recipe,
            inputs,
            output,
        })
    }
}

/// A proxy is always visibly labelled and remains a different canonical series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    target: SeriesId,
    series: SeriesId,
    label: Label,
}

impl Proxy {
    pub fn new(target: SeriesId, series: SeriesId, label: Label) -> Result<Self, CatalogError> {
        if !target.shape.is_explicit()
            || !series.shape.is_explicit()
            || target.shape.instrument == series.shape.instrument
            || target == series
        {
            return Err(CatalogError::InvalidProxy);
        }
        Ok(Self {
            target,
            series,
            label,
        })
    }
    pub fn target(&self) -> &SeriesId {
        &self.target
    }
    pub fn series(&self) -> &SeriesId {
        &self.series
    }
    /// Presentation text unconditionally contains the proxy marker.
    pub fn display_label(&self) -> String {
        format!("Proxy: {}", self.label.as_str())
    }
}
