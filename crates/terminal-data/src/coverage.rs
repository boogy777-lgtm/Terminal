use crate::{identity::*, provider::*};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroUsize,
};

mod sessions;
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
            job = job.stage(page)?;
        }
        if applied_cursor != 0 && (applied_cursor != job.ingested || !job.coverage().complete()) {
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
        let next = self.stage(page).map_err(CommitError::Evidence)?;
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
        if !self.coverage().complete() {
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

    fn stage(&self, page: HistoryPage) -> Result<Self, CoverageError> {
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
        let mut next = self.clone();
        match &page.end {
            PageEnd::Next(cursor) => {
                if !next.cursors.insert(cursor.clone()) {
                    return Err(RepeatedCursor);
                }
                next.next = Some(cursor.clone());
            }
            PageEnd::End(terminator) => {
                next.position = Position::Ended(Some(*terminator));
                next.next = None;
            }
            PageEnd::Unknown => {
                next.position = Position::Ended(None);
                next.next = None;
            }
        }
        let mut inserted = false;
        for candle in &page.candles {
            let at = candle.slot.start();
            if self.request.slot_at(at) != Some(candle.slot)
                || candle.provenance.scope != page.scope
                || !candle.values.valid()
            {
                return Err(UnexpectedCandle);
            }
            match next.bars.entry(at) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(candle.clone());
                    inserted = true;
                }
                std::collections::btree_map::Entry::Occupied(slot)
                    if slot.get().same_delivery(candle) => {}
                std::collections::btree_map::Entry::Occupied(_) => return Err(ConflictingCandle),
            }
        }
        if !page.candles.is_empty() && !inserted {
            return Err(NoPageProgress);
        }
        next.ingested += 1;
        next.last_page = Some(page);
        Ok(next)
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
