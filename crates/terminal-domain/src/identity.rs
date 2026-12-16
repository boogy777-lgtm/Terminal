//! Portable instrument and series identity. No wire format or provider names.
pub mod catalog;

use std::{cmp::Ordering, fmt, str::FromStr};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityError {
    InvalidLabel,
    InvalidDate,
    InvalidRange,
    InvalidDecimal,
    DecimalOutOfRange,
    InvalidTerms,
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidLabel => {
                "expected a nonempty label without surrounding whitespace or controls"
            }
            Self::InvalidDate => "expected a valid YYYY-MM-DD",
            Self::InvalidRange => "expected a nonempty half-open range",
            Self::InvalidDecimal => "invalid decimal",
            Self::DecimalOutOfRange => "decimal exceeds the exact supported precision",
            Self::InvalidTerms => "invalid instrument terms",
        })
    }
}
impl std::error::Error for IdentityError {}

/// Opaque, case-sensitive identifier; native punctuation has no special meaning.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Label(String);

impl Label {
    pub fn new(value: &str) -> Result<Self, IdentityError> {
        if value.is_empty() || value.trim() != value || value.chars().any(char::is_control) {
            return Err(IdentityError::InvalidLabel);
        }
        Ok(Self(value.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Normalized exact base-10 amount (signed 128-bit coefficient, scale 0..=38).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Decimal {
    coefficient: i128,
    scale: u8,
}

impl Decimal {
    pub const ZERO: Self = Self {
        coefficient: 0,
        scale: 0,
    };
    pub fn coefficient(self) -> i128 {
        self.coefficient
    }
    pub fn scale(self) -> u8 {
        self.scale
    }
}

impl FromStr for Decimal {
    type Err = IdentityError;
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        use IdentityError::{DecimalOutOfRange, InvalidDecimal};
        let (mantissa, exponent) = match raw.split_once(['e', 'E']) {
            Some((m, e)) => (m, e.parse::<i32>().map_err(|_| InvalidDecimal)?),
            None => (raw, 0),
        };
        let (negative, mantissa) = match mantissa.as_bytes().first() {
            Some(b'-') => (true, &mantissa[1..]),
            Some(b'+') => (false, &mantissa[1..]),
            _ => (false, mantissa),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        if (whole.is_empty() && fraction.is_empty())
            || !whole
                .bytes()
                .chain(fraction.bytes())
                .all(|b| b.is_ascii_digit())
        {
            return Err(InvalidDecimal);
        }
        let digits = format!("{whole}{fraction}");
        let digits = digits.trim_start_matches('0');
        if digits.is_empty() {
            return Ok(Self::ZERO);
        }
        let unpadded = digits.trim_end_matches('0');
        let scale = i64::try_from(fraction.len()).map_err(|_| DecimalOutOfRange)?
            - i64::from(exponent)
            - (digits.len() - unpadded.len()) as i64;
        if !(-38..=38).contains(&scale) || unpadded.len() > 39 {
            return Err(DecimalOutOfRange);
        }
        let sign = if negative { "-" } else { "" };
        let zeros = "0".repeat((-scale).max(0) as usize);
        let coefficient = format!("{sign}{unpadded}{zeros}")
            .parse()
            .map_err(|_| DecimalOutOfRange)?;
        Ok(Self {
            coefficient,
            scale: scale.max(0) as u8,
        })
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        if self.scale > other.scale {
            return other.cmp(self).reverse();
        }
        self.coefficient
            .checked_mul(10_i128.pow(u32::from(other.scale - self.scale)))
            .map_or_else(
                || {
                    if self.coefficient < 0 {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    }
                },
                |left| left.cmp(&other.coefficient),
            )
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimeRange {
    start: i64,
    end: i64,
}

impl TimeRange {
    /// UTC Unix seconds; `[start, end)`. Calendar slots are supplied separately.
    pub fn new(start: i64, end: i64) -> Result<Self, IdentityError> {
        if start >= end {
            return Err(IdentityError::InvalidRange);
        }
        Ok(Self { start, end })
    }
    pub fn start(self) -> i64 {
        self.start
    }
    pub fn end(self) -> i64 {
        self.end
    }
    pub fn contains_time(self, at: i64) -> bool {
        self.start <= at && at < self.end
    }
    pub fn contains(self, other: Self) -> bool {
        self.start <= other.start && other.end <= self.end
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TradingDate(String);

impl TradingDate {
    pub fn new(date: &str) -> Result<Self, IdentityError> {
        if !super::valid_date(date) {
            return Err(IdentityError::InvalidDate);
        }
        Ok(Self(date.to_owned()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Settlement {
    Cash,
    Physical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptionSide {
    Call,
    Put,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Product {
    Stock,
    Etf,
    Fx {
        base: Label,
        quote: Label,
    },
    CryptoSpot {
        base: Label,
        quote: Label,
    },
    Future {
        underlying: Box<InstrumentId>,
        expiry: TradingDate,
        settlement: Settlement,
    },
    Perpetual {
        underlying: Box<InstrumentId>,
        settlement: Settlement,
    },
    Option {
        underlying: Box<InstrumentId>,
        expiry: TradingDate,
        strike: Decimal,
        side: OptionSide,
        settlement: Settlement,
    },
    Index,
    Cfd {
        underlying: Box<InstrumentId>,
    },
    Synthetic {
        formula: Label,
        version: u32,
    },
    /// Additional registered product schema; its key is an opaque canonical ID.
    Registered {
        schema: Label,
        version: u32,
        key: Label,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InstrumentId {
    pub venue: Label,
    pub board: Label,
    /// Venue's stable instrument code, not a mutable UI display ticker.
    pub code: Label,
    pub product: Product,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstrumentTerms {
    pub instrument: InstrumentId,
    pub display_symbol: Label,
    pub base: Option<Label>,
    pub quote: Label,
    pub calendar: Versioned,
    pub price_step: Decimal,
    pub quantity_step: Decimal,
    pub contract_size: Option<Decimal>,
}

impl InstrumentTerms {
    pub fn validate(&self) -> Result<(), IdentityError> {
        let derivative = matches!(
            self.instrument.product,
            Product::Future { .. }
                | Product::Perpetual { .. }
                | Product::Option { .. }
                | Product::Cfd { .. }
        );
        if self.price_step <= Decimal::ZERO
            || self.quantity_step <= Decimal::ZERO
            || self.contract_size.is_some_and(|size| size <= Decimal::ZERO)
            || (derivative && self.contract_size.is_none())
        {
            return Err(IdentityError::InvalidTerms);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Versioned {
    pub id: Label,
    pub version: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    Candles,
    Trades,
    Quotes,
    OrderBook,
    OpenInterest,
    Metadata,
    Context,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PriceBasis {
    LastTrade,
    Bid,
    Ask,
    Mid,
    Mark,
    Index,
    Settlement,
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PriceUnit {
    Currency(Label),
    IndexPoints,
    QuotedPercent,
    NotApplicable,
    Unspecified,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum QuantityUnit {
    NotApplicable,
    Unspecified,
    Shares,
    Lots,
    Contracts,
    OpenInterestContracts,
    TradeCount,
    TickVolume,
    BaseCurrency(Label),
    QuoteCurrency(Label),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Adjustment {
    Raw,
    CorporateActions(Versioned),
    ContinuousFuture(Versioned),
    Transformed(Versioned),
    Unspecified,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Resolution {
    Event,
    Seconds(std::num::NonZeroU32),
    Calendar(Versioned),
}

/// Source-independent contract. The calendar version includes session/anchor rules.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SeriesShape {
    pub instrument: InstrumentId,
    pub channel: Channel,
    pub price_basis: PriceBasis,
    pub price_unit: PriceUnit,
    pub quantity_unit: QuantityUnit,
    pub adjustment: Adjustment,
    pub resolution: Resolution,
    pub calendar: Option<Versioned>,
}

impl SeriesShape {
    pub fn is_explicit(&self) -> bool {
        self.calendar.is_some()
            && self.price_unit != PriceUnit::Unspecified
            && self.quantity_unit != QuantityUnit::Unspecified
            && self.adjustment != Adjustment::Unspecified
            // A candle always has a price; its volume can be inapplicable (e.g. an index).
            && (self.channel != Channel::Candles
                || (self.price_basis != PriceBasis::NotApplicable
                    && self.price_unit != PriceUnit::NotApplicable))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SeriesSource {
    Provider(Label),
    /// Recipe ID/version identifies a composed output, never a provider input.
    Composite(Versioned),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SeriesId {
    pub shape: SeriesShape,
    pub source: SeriesSource,
}

impl SeriesId {
    /// Whether this identity has all semantics and nonzero versions required
    /// for binding. Catalog and calendar rule validity remain caller-owned.
    pub fn is_explicit(&self) -> bool {
        fn instrument_is_explicit(instrument: &InstrumentId) -> bool {
            match &instrument.product {
                Product::Future { underlying, .. }
                | Product::Perpetual { underlying, .. }
                | Product::Option { underlying, .. }
                | Product::Cfd { underlying } => instrument_is_explicit(underlying),
                Product::Synthetic { version, .. } | Product::Registered { version, .. } => {
                    *version != 0
                }
                Product::Stock
                | Product::Etf
                | Product::Fx { .. }
                | Product::CryptoSpot { .. }
                | Product::Index => true,
            }
        }

        let shape = &self.shape;
        shape.is_explicit()
            && instrument_is_explicit(&shape.instrument)
            && shape.calendar.as_ref().is_some_and(|v| v.version != 0)
            && match &shape.resolution {
                Resolution::Calendar(v) => v.version != 0,
                Resolution::Event | Resolution::Seconds(_) => true,
            }
            && match &shape.adjustment {
                Adjustment::CorporateActions(v)
                | Adjustment::ContinuousFuture(v)
                | Adjustment::Transformed(v) => v.version != 0,
                Adjustment::Raw => true,
                Adjustment::Unspecified => false,
            }
            && match &self.source {
                SeriesSource::Composite(v) => v.version != 0,
                SeriesSource::Provider(_) => true,
            }
    }

    /// Identity for an equity stub whose currency, adjustment and calendar are not
    /// verified yet. Use a fully specified shape for ingestion or route handoff.
    pub fn stock(
        venue: &str,
        board: &str,
        symbol: &str,
        provider: &str,
    ) -> Result<Self, IdentityError> {
        Ok(Self {
            shape: SeriesShape {
                instrument: InstrumentId {
                    venue: Label::new(venue)?,
                    board: Label::new(board)?,
                    code: Label::new(symbol)?,
                    product: Product::Stock,
                },
                channel: Channel::Candles,
                price_basis: PriceBasis::LastTrade,
                price_unit: PriceUnit::Unspecified,
                quantity_unit: QuantityUnit::Unspecified,
                adjustment: Adjustment::Unspecified,
                resolution: Resolution::Calendar(Versioned {
                    id: Label::new("day")?,
                    version: 1,
                }),
                calendar: None,
            },
            source: SeriesSource::Provider(Label::new(provider)?),
        })
    }

    /// Versioned canonical key: fixed variant codes, followed by byte-length
    /// framed values. Do not compare native ticker strings or Rust hashes.
    pub fn key(&self) -> String {
        let mut key = Key("series/1/".into());
        key.instrument(&self.shape.instrument);
        key.put(match self.shape.channel {
            Channel::Candles => "candles",
            Channel::Trades => "trades",
            Channel::Quotes => "quotes",
            Channel::OrderBook => "book",
            Channel::OpenInterest => "oi",
            Channel::Metadata => "meta",
            Channel::Context => "context",
        });
        key.put(match self.shape.price_basis {
            PriceBasis::LastTrade => "trade",
            PriceBasis::Bid => "bid",
            PriceBasis::Ask => "ask",
            PriceBasis::Mid => "mid",
            PriceBasis::Mark => "mark",
            PriceBasis::Index => "index",
            PriceBasis::Settlement => "settlement",
            PriceBasis::NotApplicable => "na",
        });
        match &self.shape.price_unit {
            PriceUnit::Currency(currency) => {
                key.put("currency");
                key.label(currency);
            }
            PriceUnit::IndexPoints => key.put("points"),
            PriceUnit::QuotedPercent => key.put("percent"),
            PriceUnit::NotApplicable => key.put("na"),
            PriceUnit::Unspecified => key.put("?"),
        }
        match &self.shape.quantity_unit {
            QuantityUnit::BaseCurrency(currency) => {
                key.put("base");
                key.label(currency);
            }
            QuantityUnit::QuoteCurrency(currency) => {
                key.put("quote");
                key.label(currency);
            }
            QuantityUnit::NotApplicable => key.put("na"),
            QuantityUnit::Unspecified => key.put("?"),
            QuantityUnit::Shares => key.put("share"),
            QuantityUnit::Lots => key.put("lot"),
            QuantityUnit::Contracts => key.put("contract"),
            QuantityUnit::OpenInterestContracts => key.put("oi-contract"),
            QuantityUnit::TradeCount => key.put("trade-count"),
            QuantityUnit::TickVolume => key.put("tick-volume"),
        }
        match &self.shape.adjustment {
            Adjustment::Raw => key.put("raw"),
            Adjustment::CorporateActions(v) => {
                key.put("corp");
                key.versioned(v);
            }
            Adjustment::ContinuousFuture(v) => {
                key.put("roll");
                key.versioned(v);
            }
            Adjustment::Transformed(v) => {
                key.put("transform");
                key.versioned(v);
            }
            Adjustment::Unspecified => key.put("?"),
        }
        match &self.shape.resolution {
            Resolution::Event => key.put("event"),
            Resolution::Seconds(v) => {
                key.put("seconds");
                key.number(v.get());
            }
            Resolution::Calendar(v) => {
                key.put("calendar");
                key.versioned(v);
            }
        }
        if let Some(calendar) = &self.shape.calendar {
            key.put("calendar");
            key.versioned(calendar);
        } else {
            key.put("?");
        }
        match &self.source {
            SeriesSource::Provider(v) => {
                key.put("provider");
                key.label(v);
            }
            SeriesSource::Composite(v) => {
                key.put("composite");
                key.versioned(v);
            }
        }
        key.0
    }
}

struct Key(String);
impl Key {
    fn put(&mut self, value: &str) {
        use fmt::Write;
        write!(&mut self.0, "{}:{value}", value.len()).expect("writing to String cannot fail");
    }
    fn number(&mut self, n: impl fmt::Display) {
        self.put(&n.to_string());
    }
    fn label(&mut self, v: &Label) {
        self.put(v.as_str());
    }
    fn versioned(&mut self, v: &Versioned) {
        self.label(&v.id);
        self.number(v.version);
    }
    fn settlement(&mut self, v: Settlement) {
        self.put(match v {
            Settlement::Cash => "cash",
            Settlement::Physical => "physical",
        });
    }
    fn instrument(&mut self, id: &InstrumentId) {
        self.label(&id.venue);
        self.label(&id.board);
        self.label(&id.code);
        match &id.product {
            Product::Stock => self.put("stock"),
            Product::Etf => self.put("etf"),
            Product::Fx { base, quote } => {
                self.put("fx");
                self.label(base);
                self.label(quote);
            }
            Product::CryptoSpot { base, quote } => {
                self.put("crypto");
                self.label(base);
                self.label(quote);
            }
            Product::Future {
                underlying,
                expiry,
                settlement,
            } => {
                self.put("future");
                self.instrument(underlying);
                self.put(expiry.as_str());
                self.settlement(*settlement);
            }
            Product::Perpetual {
                underlying,
                settlement,
            } => {
                self.put("perpetual");
                self.instrument(underlying);
                self.settlement(*settlement);
            }
            Product::Option {
                underlying,
                expiry,
                strike,
                side,
                settlement,
            } => {
                self.put("option");
                self.instrument(underlying);
                self.put(expiry.as_str());
                self.number(strike.coefficient());
                self.number(strike.scale());
                self.put(match side {
                    OptionSide::Call => "call",
                    OptionSide::Put => "put",
                });
                self.settlement(*settlement);
            }
            Product::Index => self.put("index"),
            Product::Cfd { underlying } => {
                self.put("cfd");
                self.instrument(underlying);
            }
            Product::Synthetic { formula, version } => {
                self.put("synthetic");
                self.label(formula);
                self.number(version);
            }
            Product::Registered {
                schema,
                version,
                key,
            } => {
                self.put("registered");
                self.label(schema);
                self.number(version);
                self.label(key);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSymbolMapping {
    pub provider: Label,
    pub instrument: InstrumentId,
    pub symbol: Label,
    pub version: u32,
    pub valid: TimeRange,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_handles_market_basis_and_product_without_delimiter_collisions() {
        let a = SeriesId::stock("AB:C", "D", "СБЕР", "p").unwrap();
        let b = SeriesId::stock("AB", "C:D", "СБЕР", "p").unwrap();
        assert_ne!(a.key(), b.key());
        let mut ids = std::collections::BTreeSet::from([a.key(), b.key()]);
        let underlying = Box::new(a.shape.instrument.clone());
        let expiry = TradingDate::new("2028-02-29").unwrap();
        for product in [
            Product::Fx {
                base: Label::new("USD").unwrap(),
                quote: Label::new("RUB").unwrap(),
            },
            Product::CryptoSpot {
                base: Label::new("BTC").unwrap(),
                quote: Label::new("USDT").unwrap(),
            },
            Product::Future {
                underlying: underlying.clone(),
                expiry: expiry.clone(),
                settlement: Settlement::Cash,
            },
            Product::Option {
                underlying,
                expiry,
                strike: "123.45".parse().unwrap(),
                side: OptionSide::Call,
                settlement: Settlement::Physical,
            },
            Product::Index,
        ] {
            let mut s = a.clone();
            s.shape.instrument.product = product;
            assert!(ids.insert(s.key()));
        }
        let mut s = a.clone();
        s.shape.price_basis = PriceBasis::Mark;
        assert!(ids.insert(s.key()));
        s = a.clone();
        s.shape.channel = Channel::Trades;
        assert!(ids.insert(s.key()));
        s = a.clone();
        s.shape.adjustment = Adjustment::Raw;
        assert!(ids.insert(s.key()));
        assert_ne!(
            a.key(),
            SeriesId::stock("AB:C", "D", "СБЕР", "pp").unwrap().key()
        );
    }

    #[test]
    fn exact_decimal_rejects_loss_and_orders_without_overflow() {
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        assert_eq!(d("0.00123000"), d("123e-5"));
        assert_eq!(d("-0.12e2"), d("-12.00"));
        assert!(d("170141183460469231731687303715884105727") > d("0.1"));
        assert!(d("-170141183460469231731687303715884105728") < d("-0.1"));
        assert!(d("0.00000000000000000000000000000000000001") > Decimal::ZERO);
        assert!("1e-39".parse::<Decimal>().is_err());
        assert!("12.3.4".parse::<Decimal>().is_err());
    }
}
