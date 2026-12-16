use crate::{identity::*, provider::*};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroUsize,
};

mod recorded;
mod sessions;
pub use recorded::{
    CurrentRefreshError, CurrentStatus, PullPause, PullStatus, PullWait, RecordedBackfill,
    RecordedCatchUp, RecordedError, RecordedPull,
};
pub use sessions::{SessionSchedule, SessionSlice};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageError {
    InvalidSchedule,
    InvalidSource,
    WrongPage,
    WrongCursor,
    RepeatedCursor,
    NoPageProgress,
    AlreadyEnded,
    LimitsExceeded,
    UnexpectedCandle,
    ConflictingCandle,
    InvalidAppliedCursor,
}

/// Expected candle slots from an independently checked, exhaustive calendar/
/// availability plan. Slots left out are known not to require a bar. Do not
/// construct the plan by enumerating the rows returned by the endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRequest {
    series: SeriesId,
    scope: StreamScope,
    range: TimeRange,
    slots: Vec<TimeRange>,
}

impl HistoryRequest {
    pub fn new(
        series: SeriesId,
        scope: StreamScope,
        range: TimeRange,
        slots: Vec<TimeRange>,
    ) -> Result<Self, CoverageError> {
        if !matches!(series.source, SeriesSource::Provider(_))
            || series.shape.channel != Channel::Candles
            || !series.shape.is_explicit()
            || series.shape.resolution == Resolution::Event
        {
            return Err(CoverageError::InvalidSource);
        }
        if slots.iter().any(|slot| {
            !range.contains(*slot)
                || match series.shape.resolution {
                    Resolution::Seconds(step) => {
                        slot.end().checked_sub(slot.start()) != Some(i64::from(step.get()))
                    }
                    _ => false,
                }
        }) || slots.windows(2).any(|p| p[0].end() > p[1].start())
        {
            return Err(CoverageError::InvalidSchedule);
        }
        Ok(Self {
            series,
            scope,
            range,
            slots,
        })
    }

    pub fn series(&self) -> &SeriesId {
        &self.series
    }
    pub fn scope(&self) -> &StreamScope {
        &self.scope
    }
    pub fn range(&self) -> TimeRange {
        self.range
    }
    pub fn slots(&self) -> &[TimeRange] {
        &self.slots
    }
    pub fn slot_at(&self, start: i64) -> Option<TimeRange> {
        self.slots
            .binary_search_by_key(&start, |slot| slot.start())
            .ok()
            .map(|i| self.slots[i])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapKind {
    MissingBar,
    ProvisionalBar,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryCoverage {
    pub series: SeriesId,
    pub scope: StreamScope,
    pub requested: TimeRange,
    pub pagination: Option<Terminator>,
    pub verified_slots: Vec<TimeRange>,
    pub gaps: Vec<(TimeRange, GapKind)>,
}

impl HistoryCoverage {
    pub fn complete(&self) -> bool {
        self.pagination.is_some() && self.gaps.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Position {
    First,
    Ended(Option<Terminator>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backfill {
    request: HistoryRequest,
    max_pages: NonZeroUsize,
    max_page_rows: NonZeroUsize,
    position: Position,
    next: Option<Label>,
    cursors: BTreeSet<Label>,
    last_page: Option<HistoryPage>,
    bars: BTreeMap<i64, Candle>,
    native_slots: BTreeMap<Label, i64>,
    ingested: usize,
    applied: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitError<E> {
    Evidence(CoverageError),
    Store(E),
}

/// The caller binds this to one durable job. Implementations must atomically
/// compare the expectation and persist the replacement cursor with
/// `next.last_page()` (the normalized input). On restart pass the durable
/// pages in order to `Backfill::restore`.
/// For `commit_applied`, also write the consumer's state and outbox atomically.
pub trait BackfillStore {
    type Error;
    fn commit_ingested(&mut self, previous: &Backfill, next: &Backfill) -> Result<(), Self::Error>;
    fn commit_applied(&mut self, previous: &Backfill, next: &Backfill) -> Result<(), Self::Error>;
}

impl Backfill {
    pub fn new(
        request: HistoryRequest,
        max_pages: NonZeroUsize,
        max_page_rows: NonZeroUsize,
    ) -> Self {
        Self {
            request,
            max_pages,
            max_page_rows,
            position: Position::First,
            next: None,
            cursors: BTreeSet::new(),
            last_page: None,
            bars: BTreeMap::new(),
            native_slots: BTreeMap::new(),
            ingested: 0,
            applied: 0,
        }
    }
    pub fn request(&self) -> &HistoryRequest {
        &self.request
    }
    pub fn last_page(&self) -> Option<&HistoryPage> {
        self.last_page.as_ref()
    }

    pub fn restore(
        request: HistoryRequest,
        max_pages: NonZeroUsize,
        max_page_rows: NonZeroUsize,
        durable_pages: impl IntoIterator<Item = HistoryPage>,
        applied_cursor: usize,
    ) -> Result<Self, CoverageError> {
        let mut job = Self::new(request, max_pages, max_page_rows);
        for page in durable_pages {
            job.validate_page(&page)?;
            job.publish_page(page);
        }
        if applied_cursor != 0 && (applied_cursor != job.ingested || !job.complete()) {
            return Err(CoverageError::InvalidAppliedCursor);
        }
        job.applied = applied_cursor;
        Ok(job)
    }
    pub fn next_cursor(&self) -> Option<&Label> {
        self.next.as_ref()
    }
    pub fn ended(&self) -> bool {
        matches!(self.position, Position::Ended(_))
    }
    pub fn ingested_cursor(&self) -> usize {
        self.ingested
    }
    pub fn applied_cursor(&self) -> usize {
        self.applied
    }
    pub fn candles(&self) -> impl Iterator<Item = &Candle> {
        self.bars.values()
    }

    /// False means retransmission of the most recently committed page. No
    /// change becomes externally visible until the store acknowledges it.
    pub fn ingest<S: BackfillStore>(
        &mut self,
        store: &mut S,
        page: HistoryPage,
    ) -> Result<bool, CommitError<S::Error>> {
        if self
            .last_page
            .as_ref()
            .is_some_and(|last| same_page(last, &page))
        {
            return Ok(false);
        }
        self.validate_page(&page).map_err(CommitError::Evidence)?;
        let mut next = self.clone();
        next.publish_page(page);
        store
            .commit_ingested(self, &next)
            .map_err(CommitError::Store)?;
        *self = next;
        Ok(true)
    }

    /// Called only with a store that commits applied effects and the cursor in
    /// the same transaction. An unvalidated batch isn't an analytical input.
    pub fn apply<S: BackfillStore>(
        &mut self,
        store: &mut S,
    ) -> Result<bool, CommitError<S::Error>> {
        if self.applied == self.ingested {
            return Ok(false);
        }
        if !self.complete() {
            return Err(CommitError::Evidence(CoverageError::InvalidAppliedCursor));
        }
        let mut next = self.clone();
        next.applied = next.ingested;
        store
            .commit_applied(self, &next)
            .map_err(CommitError::Store)?;
        *self = next;
        Ok(true)
    }

    pub fn coverage(&self) -> HistoryCoverage {
        let pagination = match self.position {
            Position::Ended(p) => p,
            _ => None,
        };
        let mut verified_slots = Vec::new();
        let mut gaps = Vec::new();
        for &slot in &self.request.slots {
            match self.bars.get(&slot.start()) {
                Some(bar) if bar.finality == Finality::Final => {
                    if pagination.is_some() {
                        verified_slots.push(slot);
                    }
                }
                Some(_) => gaps.push((slot, GapKind::ProvisionalBar)),
                None => gaps.push((slot, GapKind::MissingBar)),
            }
        }
        HistoryCoverage {
            series: self.request.series.clone(),
            scope: self.request.scope.clone(),
            requested: self.request.range,
            pagination,
            verified_slots,
            gaps,
        }
    }

    // All stored bars occupy distinct scheduled slots. Callers that need
    // only completeness can avoid materializing the two evidence vectors.
    pub(crate) fn complete(&self) -> bool {
        matches!(self.position, Position::Ended(Some(_)))
            && self.bars.len() == self.request.slots.len()
            && self
                .bars
                .values()
                .all(|bar| bar.finality == Finality::Final)
    }

    /// Return the number of new distinct scheduled slots, excluding repeats.
    fn validate_page(&self, page: &HistoryPage) -> Result<usize, CoverageError> {
        use CoverageError::*;
        if self.ended() {
            return Err(AlreadyEnded);
        }
        if page.series != self.request.series
            || page.scope != self.request.scope
            || page.requested != self.request.range
        {
            return Err(WrongPage);
        }
        if page.cursor != self.next {
            return Err(WrongCursor);
        }
        if self.ingested >= self.max_pages.get() || page.candles.len() > self.max_page_rows.get() {
            return Err(LimitsExceeded);
        }
        match &page.end {
            PageEnd::Next(cursor) => {
                if self.cursors.contains(cursor) {
                    return Err(RepeatedCursor);
                }
            }
            PageEnd::End(_) | PageEnd::Unknown => {}
        }
        let mut page_bars = BTreeMap::new();
        let mut page_native = BTreeMap::new();
        for candle in &page.candles {
            let at = candle.slot.start();
            if self.request.slot_at(at) != Some(candle.slot)
                || candle.provenance.scope != page.scope
                || !candle.values.valid()
            {
                return Err(UnexpectedCandle);
            }
            if self
                .native_slots
                .get(&candle.provenance.native_id)
                .is_some_and(|&slot| slot != at)
                || page_native
                    .get(&candle.provenance.native_id)
                    .is_some_and(|&slot| slot != at)
            {
                return Err(ConflictingCandle);
            }
            match self.bars.get(&at).or_else(|| page_bars.get(&at).copied()) {
                None => {
                    page_native.insert(&candle.provenance.native_id, at);
                    page_bars.insert(at, candle);
                }
                Some(existing) if existing.same_delivery(candle) => {}
                Some(_) => return Err(ConflictingCandle),
            }
        }
        if !page.candles.is_empty() && page_bars.is_empty() {
            return Err(NoPageProgress);
        }
        Ok(page_bars.len())
    }

    fn publish_page(&mut self, page: HistoryPage) {
        match &page.end {
            PageEnd::Next(cursor) => {
                self.cursors.insert(cursor.clone());
                self.next = Some(cursor.clone());
            }
            PageEnd::End(terminator) => {
                self.position = Position::Ended(Some(*terminator));
                self.next = None;
            }
            PageEnd::Unknown => {
                self.position = Position::Ended(None);
                self.next = None;
            }
        }
        for candle in &page.candles {
            if let std::collections::btree_map::Entry::Vacant(slot) =
                self.bars.entry(candle.slot.start())
            {
                self.native_slots
                    .insert(candle.provenance.native_id.clone(), candle.slot.start());
                slot.insert(candle.clone());
            }
        }
        self.ingested += 1;
        self.last_page = Some(page);
    }
}

fn same_page(a: &HistoryPage, b: &HistoryPage) -> bool {
    a.series == b.series
        && a.scope == b.scope
        && a.requested == b.requested
        && a.cursor == b.cursor
        && a.end == b.end
        && a.candles.len() == b.candles.len()
        && a.candles
            .iter()
            .zip(&b.candles)
            .all(|(a, b)| a.same_delivery(b))
}
