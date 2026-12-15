//! Catalog binding for the ISS history adapter.
use crate::{HistoryRequest, IssListing};
use terminal_data::{
    catalog::admit_provider_range,
    identity::{catalog::Catalog, *},
    provider::{HistoryListing, ProviderError},
};

fn invalid(reason: &str) -> ProviderError {
    ProviderError::InvalidRequest(format!("catalog: {reason}"))
}

pub(crate) fn check_addresses(
    listings: &[HistoryListing<IssListing>],
) -> Result<(), ProviderError> {
    for (index, left) in listings.iter().enumerate() {
        for right in &listings[index + 1..] {
            if left.mapping.version == right.mapping.version
                && left.native.engine == right.native.engine
                && left.native.market == right.native.market
                && left.mapping.instrument.board == right.mapping.instrument.board
                && left.mapping.symbol == right.mapping.symbol
                && left.mapping.instrument != right.mapping.instrument
                && left.mapping.valid.start() < right.mapping.valid.end()
                && right.mapping.valid.start() < left.mapping.valid.end()
            {
                return Err(ProviderError::Ambiguous(vec![
                    left.mapping.clone(),
                    right.mapping.clone(),
                ]));
            }
        }
    }
    Ok(())
}

pub(crate) fn admit(
    catalog: &Catalog,
    request: &HistoryRequest,
    listing: &HistoryListing<IssListing>,
) -> Result<(), ProviderError> {
    let mapping = admit_provider_range(
        catalog,
        request.series(),
        request.scope(),
        &listing.mapping.symbol,
        request.range(),
    )
    .map_err(|error| invalid(&format!("{error:?}")))?;
    if mapping != &listing.mapping {
        return Err(invalid("listing and catalog mapping differ"));
    }
    let terms = catalog
        .instrument(&mapping.instrument)
        .ok_or_else(|| invalid("missing instrument"))?;
    // The adapter does not convert ISS volume. The configured unit must be
    // explicit and agree with the catalog's native quantity unit.
    if request.series().shape.quantity_unit != terms.quantity_unit
        || request.series().shape.quantity_unit == QuantityUnit::NotApplicable
        || request.series().shape.calendar.as_ref() != Some(&terms.terms.calendar)
    {
        return Err(invalid("volume unit or calendar differs from catalog"));
    }
    Ok(())
}
