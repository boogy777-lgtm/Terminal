//! Futures-family positioning is not a contract or a security identifier.

use crate::identity::{IdentityError, Label, TradingDate};
use std::fmt;

/// Earliest defensible observation in UTC seconds. A late retrieval can never
/// backdate a historical row to the end of the provider's delay.
pub fn availability(published_at: i64, received_at: i64, delay_seconds: i64) -> Option<i64> {
    if delay_seconds < 0 {
        return None;
    }
    Some(published_at.checked_add(delay_seconds)?.max(received_at))
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Family(Label);

impl Family {
    pub fn new(value: &str) -> Result<Self, IdentityError> {
        Label::new(value).map(Self)
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Cohort {
    PhysicalPerson,
    LegalEntity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PositionError {
    InvalidSign,
    InconsistentNet,
    NegativePersons,
}

impl fmt::Display for PositionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSign => "long must be nonnegative and signed short nonpositive",
            Self::InconsistentNet => "net must equal long plus signed short",
            Self::NegativePersons => "directional person counts must be nonnegative",
        })
    }
}

impl std::error::Error for PositionError {}

/// Exact contracts and directional person counts; a person can appear in both directions.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Position {
    net: i64,
    long: i64,
    signed_short: i64,
    long_persons: i64,
    short_persons: i64,
}

impl Position {
    pub fn new(
        net: i64,
        long: i64,
        signed_short: i64,
        long_persons: i64,
        short_persons: i64,
    ) -> Result<Self, PositionError> {
        if long < 0 || signed_short > 0 {
            return Err(PositionError::InvalidSign);
        }
        if i128::from(long) + i128::from(signed_short) != i128::from(net) {
            return Err(PositionError::InconsistentNet);
        }
        if long_persons < 0 || short_persons < 0 {
            return Err(PositionError::NegativePersons);
        }
        Ok(Self {
            net,
            long,
            signed_short,
            long_persons,
            short_persons,
        })
    }

    pub fn net(&self) -> i64 {
        self.net
    }
    pub fn long(&self) -> i64 {
        self.long
    }
    pub fn signed_short(&self) -> i64 {
        self.signed_short
    }
    /// Nonnegative short magnitude, including when the raw short is i64::MIN.
    pub fn short(&self) -> i128 {
        -i128::from(self.signed_short)
    }
    pub fn long_persons(&self) -> i64 {
        self.long_persons
    }
    pub fn short_persons(&self) -> i64 {
        self.short_persons
    }
}

/// Timestamps are UTC Unix seconds. Availability policy belongs to the adapter.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct PositionRow {
    pub family: Family,
    pub cohort: Cohort,
    pub session: i64,
    pub sequence: i64,
    pub traded_at: i64,
    pub published_at: i64,
    pub session_date: Option<TradingDate>,
    pub received_at: i64,
    pub available_at: i64,
    pub position: Position,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn families_are_opaque_validated_and_case_sensitive() {
        assert_ne!(Family::new("Si").unwrap(), Family::new("SI").unwrap());
        assert_eq!(Family::new("Si").unwrap().as_str(), "Si");
        for invalid in ["", " Si", "Si\n"] {
            assert!(Family::new(invalid).is_err());
        }
    }

    #[test]
    fn position_validates_and_preserves_extrema() {
        let p = Position::new(-1, i64::MAX, i64::MIN, i64::MAX, 0).unwrap();
        assert_eq!(p.short(), i128::from(i64::MAX) + 1);
        assert_eq!(p.signed_short(), i64::MIN);
        assert_eq!(p.long_persons(), i64::MAX);
        assert_eq!(
            Position::new(0, -1, 0, 0, 0),
            Err(PositionError::InvalidSign)
        );
        assert_eq!(
            Position::new(0, 0, 1, 0, 0),
            Err(PositionError::InvalidSign)
        );
        assert_eq!(
            Position::new(1, 0, 0, 0, 0),
            Err(PositionError::InconsistentNet)
        );
        assert_eq!(
            Position::new(0, 0, 0, -1, 0),
            Err(PositionError::NegativePersons)
        );
        assert_eq!(
            Position::new(0, 0, 0, 0, -1),
            Err(PositionError::NegativePersons)
        );
        assert!(Position::new(i64::MIN, 0, i64::MIN, 0, 0).is_ok());
    }
}
