//! ISS addresses are identified by engine and market as well as board and SECID.
use crate::IssListing;
use terminal_data::{coverage::HistoryRequest, identity::*, provider::*};

pub(crate) struct Listings(Vec<HistoryListing<IssListing>>);

impl Listings {
    pub(crate) fn new(listings: &[HistoryListing<IssListing>]) -> Self {
        Self(listings.to_vec())
    }

    pub(crate) fn resolve(
        &self,
        symbol: &Label,
        at: i64,
    ) -> Result<ProviderSymbolMapping, ProviderError> {
        let mut candidates: Vec<&HistoryListing<IssListing>> = Vec::new();
        for listing in self.0.iter().filter(|listing| {
            listing.mapping.symbol == *symbol && listing.mapping.valid.contains_time(at)
        }) {
            // One address may be configured for several candle resolutions.
            if !candidates.iter().any(|other| {
                other.mapping == listing.mapping
                    && other.native.engine == listing.native.engine
                    && other.native.market == listing.native.market
            }) {
                candidates.push(listing);
            }
        }
        match candidates.as_slice() {
            [] => Err(ProviderError::NotFound),
            [only] => Ok(only.mapping.clone()),
            _ => Err(ProviderError::Ambiguous(
                candidates.iter().map(|l| l.mapping.clone()).collect(),
            )),
        }
    }

    pub(crate) fn check_history(&self, request: &HistoryRequest) -> Result<(), ProviderError> {
        let range = request.range();
        let candidates: Vec<_> = self
            .0
            .iter()
            .filter(|listing| {
                let valid = listing.mapping.valid;
                listing.shape == request.series().shape
                    && listing.mapping.version == request.scope().mapping_version
                    && valid.start() < range.end()
                    && range.start() < valid.end()
            })
            .map(|listing| listing.mapping.clone())
            .collect();
        if candidates.len() > 1 {
            return Err(ProviderError::Ambiguous(candidates));
        }
        Ok(())
    }

    pub(crate) fn capability_range(
        &self,
        listing: &HistoryListing<IssListing>,
    ) -> Option<TimeRange> {
        let available = listing.capability.available_range?;
        let valid = listing.mapping.valid;
        let range = TimeRange::new(
            available.start().max(valid.start()),
            available.end().min(valid.end()),
        )
        .ok()?;
        // A point-in-time capability must not advertise an interval that another
        // listing makes ambiguous, even if the overlap is away from `at`.
        if self.0.iter().any(|other| {
            other.shape == listing.shape
                && !(other.mapping == listing.mapping
                    && other.native.engine == listing.native.engine
                    && other.native.market == listing.native.market)
                && other.mapping.valid.start() < range.end()
                && range.start() < other.mapping.valid.end()
        }) {
            return None;
        }
        Some(range)
    }
}
