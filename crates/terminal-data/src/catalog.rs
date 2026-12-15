//! Catalog-backed admission and model compatibility for provider inputs.
use crate::{
    coverage::Backfill,
    identity::{
        catalog::{Catalog, Transformation},
        *,
    },
    provider::{CapabilitySnapshot, InputRequirement, InputStatus, StreamScope},
    route::{Binding, CurrentReplacement, DataRoute, RouteError, RoutedSeries, Transition},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionError {
    NotProvider,
    UnknownInstrument,
    InvalidSeries,
    MappingNotValidForRange,
    SymbolMismatch,
    IncompatibleModel,
    Unavailable(InputStatus),
    UnknownTransform,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogProvenance {
    pub series: SeriesId,
    pub scope: StreamScope,
    pub mapping: ProviderSymbolMapping,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogRouteError {
    Admission(AdmissionError),
    Route(RouteError),
    ProvenanceMismatch,
}

fn backfill_provenance(
    catalog: &Catalog,
    backfill: &Backfill,
) -> Result<CatalogProvenance, AdmissionError> {
    let request = backfill.request();
    let SeriesSource::Provider(provider) = &request.series().source else {
        return Err(AdmissionError::NotProvider);
    };
    let mapping = catalog
        .mapping_for_range(
            provider,
            &request.series().shape.instrument,
            request.scope().mapping_version,
            request.range(),
        )
        .ok_or(AdmissionError::MappingNotValidForRange)?;
    let admitted = admit_provider_range(
        catalog,
        request.series(),
        request.scope(),
        &mapping.symbol,
        request.range(),
    )?;
    Ok(CatalogProvenance {
        series: request.series().clone(),
        scope: request.scope().clone(),
        mapping: admitted.clone(),
    })
}

/// Catalog-aware entry point to the existing route/handoff machinery. The
/// catalog is an owned snapshot: callers cannot mutate the mapping underneath
/// an active route. Provenance records include the complete mapping and scope.
#[derive(Debug, Clone)]
pub struct CatalogRoutedSeries {
    catalog: Catalog,
    model: InputRequirement,
    inner: RoutedSeries,
    provenance: Vec<CatalogProvenance>,
}

pub struct CatalogActivation<'a> {
    pub route: DataRoute,
    pub current: &'a CapabilitySnapshot,
    pub history: &'a Backfill,
    pub live: &'a Backfill,
    pub overlap: TimeRange,
    pub model_evidence: ModelEvidence,
}

impl CatalogRoutedSeries {
    pub fn activate(
        catalog: Catalog,
        model: InputRequirement,
        activation: CatalogActivation<'_>,
    ) -> Result<Self, CatalogRouteError> {
        let history_provenance = backfill_provenance(&catalog, activation.history)
            .map_err(CatalogRouteError::Admission)?;
        let live_provenance =
            backfill_provenance(&catalog, activation.live).map_err(CatalogRouteError::Admission)?;
        check_model(&model, activation.current, activation.model_evidence)
            .map_err(CatalogRouteError::Admission)?;
        let inner = RoutedSeries::activate(
            activation.route,
            activation.current,
            activation.history,
            activation.live,
            activation.overlap,
        )
        .map_err(CatalogRouteError::Route)?;
        Ok(Self {
            catalog,
            model,
            inner,
            provenance: vec![history_provenance, live_provenance],
        })
    }

    pub fn route(&self) -> &RoutedSeries {
        &self.inner
    }
    pub fn provenance(&self) -> &[CatalogProvenance] {
        &self.provenance
    }

    /// Validate both complete historical ranges and the replacement's model
    /// capability before invoking the existing atomic overlap handoff.
    pub fn replace_current(
        &mut self,
        candidate: Binding,
        change: CurrentReplacement<'_>,
        model_evidence: ModelEvidence,
    ) -> Result<&Transition, CatalogRouteError> {
        let previous = backfill_provenance(&self.catalog, change.previous)
            .map_err(CatalogRouteError::Admission)?;
        if self.provenance.last() != Some(&previous) {
            return Err(CatalogRouteError::ProvenanceMismatch);
        }
        let replacement = backfill_provenance(&self.catalog, change.replacement)
            .map_err(CatalogRouteError::Admission)?;
        check_model(&self.model, change.capability, model_evidence)
            .map_err(CatalogRouteError::Admission)?;
        self.inner
            .replace_current(candidate, change)
            .map_err(CatalogRouteError::Route)?;
        self.provenance.push(replacement);
        Ok(self
            .inner
            .lineage()
            .last()
            .expect("successful replacement records a transition"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelEvidence {
    pub verified_bars: usize,
    pub compatible_checkpoint: bool,
}

fn check_model(
    model: &InputRequirement,
    snapshot: &CapabilitySnapshot,
    evidence: ModelEvidence,
) -> Result<(), AdmissionError> {
    if !model.shape.is_explicit() || model.shape != snapshot.series.shape {
        return Err(AdmissionError::IncompatibleModel);
    }
    let status = model.assess(
        snapshot,
        evidence.verified_bars,
        evidence.compatible_checkpoint,
    );
    if status != InputStatus::Ready {
        return Err(AdmissionError::Unavailable(status));
    }
    Ok(())
}

/// Bind a series to the exact provider mapping snapshot and historical range.
/// A symbol change within the range requires splitting the request.
pub fn admit_provider_range<'a>(
    catalog: &'a Catalog,
    series: &SeriesId,
    scope: &StreamScope,
    symbol: &Label,
    range: TimeRange,
) -> Result<&'a ProviderSymbolMapping, AdmissionError> {
    let SeriesSource::Provider(provider) = &series.source else {
        return Err(AdmissionError::NotProvider);
    };
    catalog.validate_series(series).map_err(|error| {
        if error == crate::identity::catalog::CatalogError::UnknownInstrument {
            AdmissionError::UnknownInstrument
        } else {
            AdmissionError::InvalidSeries
        }
    })?;
    let mapping = catalog
        .mapping_for_range(
            provider,
            &series.shape.instrument,
            scope.mapping_version,
            range,
        )
        .ok_or(AdmissionError::MappingNotValidForRange)?;
    if &mapping.symbol != symbol {
        return Err(AdmissionError::SymbolMismatch);
    }
    Ok(mapping)
}

/// Assess a registered derived output against the model without erasing its
/// composite identity. The caller supplies the output's own capability;
/// the source's access rights do not imply rights to the transformed output.
pub fn assess_transformed_input(
    catalog: &Catalog,
    model: &InputRequirement,
    transform: &Transformation,
    output: &CapabilitySnapshot,
    verified_bars: usize,
    compatible_checkpoint: bool,
) -> Result<InputStatus, AdmissionError> {
    if catalog.transform(&transform.output) != Some(transform) || output.series != transform.output
    {
        return Err(AdmissionError::UnknownTransform);
    }
    if model.shape != transform.output.shape || !model.shape.is_explicit() {
        return Err(AdmissionError::IncompatibleModel);
    }
    Ok(model.assess(output, verified_bars, compatible_checkpoint))
}

/// Preserve both source identities in the decision, rather than relabelling
/// one provider's observations as another's. This checks model compatibility,
/// not overlap equivalence or coverage; route handoff verifies those separately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSwitch {
    pub previous: SeriesId,
    pub replacement: SeriesId,
    pub previous_connection: Label,
    pub replacement_connection: Label,
}

impl ModelSwitch {
    pub fn assess(
        model: &InputRequirement,
        previous: &CapabilitySnapshot,
        replacement: &CapabilitySnapshot,
        verified_bars: usize,
        compatible_checkpoint: bool,
    ) -> Result<Self, AdmissionError> {
        if !matches!(previous.series.source, SeriesSource::Provider(_))
            || !matches!(replacement.series.source, SeriesSource::Provider(_))
            || !model.shape.is_explicit()
            || previous.series.shape != model.shape
            || replacement.series.shape != model.shape
        {
            return Err(AdmissionError::IncompatibleModel);
        }
        let status = model.assess(replacement, verified_bars, compatible_checkpoint);
        if status != InputStatus::Ready {
            return Err(AdmissionError::Unavailable(status));
        }
        Ok(Self {
            previous: previous.series.clone(),
            replacement: replacement.series.clone(),
            previous_connection: previous.connection.clone(),
            replacement_connection: replacement.connection.clone(),
        })
    }
}
