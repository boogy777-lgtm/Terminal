use super::{CoverageError, HistoryRequest};
use crate::{
    identity::{Resolution, SeriesId, TimeRange, Versioned},
    provider::StreamScope,
};
use std::num::NonZeroUsize;
use terminal_domain::multiscale::{Interval, Source};

/// One uninterrupted trading interval in a completed session, in UTC Unix seconds.
#[derive(Debug, Clone, Copy)]
pub struct SessionSlice {
    pub range: TimeRange,
    /// Absolute UTC Unix second defining the bucket grid, even outside the slice.
    pub anchor: i64,
}

/// An independently versioned archive cut, not inferred from provider candles.
#[derive(Debug, Clone, Copy)]
pub struct SessionSchedule<'a> {
    pub calendar: &'a Versioned,
    /// Entire period for which the archive is exhaustive, including closures.
    pub covered: TimeRange,
    /// Ordered, non-overlapping slices within `covered`. Omitted time is known
    /// closed (e.g. a break or holiday), not missing calendar data.
    pub slices: &'a [SessionSlice],
}

impl HistoryRequest {
    /// Builds expected slots on each slice's fixed elapsed-time grid, clipping
    /// the first and last slots only at session slice edges (including breaks).
    /// The request must be fully covered by the archive and must not cut a slot.
    ///
    /// `resolution.id` names a catalog timeframe with `Interval::Minutes`; the
    /// series must declare the same calendar and `Resolution::Calendar` identity
    /// as the supplied archive and resolution rule. `Resolution::Seconds` retains
    /// its separate exact-length contract. No local-time or clock lookup is done.
    pub fn from_clipped_sessions(
        series: SeriesId,
        scope: StreamScope,
        range: TimeRange,
        schedule: SessionSchedule<'_>,
        resolution: &Versioned,
        max_slots: NonZeroUsize,
    ) -> Result<Self, CoverageError> {
        use CoverageError::{InvalidSchedule, LimitsExceeded};

        if series.shape.calendar.as_ref() != Some(schedule.calendar)
            || !matches!(&series.shape.resolution, Resolution::Calendar(rule) if rule == resolution)
            || !schedule.covered.contains(range)
        {
            return Err(InvalidSchedule);
        }

        // The catalog's zero local anchor is only for lookup. The archive's UTC
        // anchor sets the actual grid independently for each trading slice.
        let (_, timeframe) =
            Source::for_target(resolution.id.as_str(), 0).map_err(|_| InvalidSchedule)?;
        let Interval::Minutes(minutes) = timeframe.interval() else {
            return Err(InvalidSchedule);
        };
        let step = i64::from(minutes) * 60;

        let mut slots = Vec::new();
        let mut previous_end = schedule.covered.start();
        for &SessionSlice {
            range: session,
            anchor,
        } in schedule.slices
        {
            if session.start() < previous_end || session.end() > schedule.covered.end() {
                return Err(InvalidSchedule);
            }
            previous_end = session.end();

            let mut start = session.start().max(range.start());
            let end = session.end().min(range.end());
            if start >= end {
                continue;
            }
            // Reduce both operands first: UTC instants can span the i64 domain.
            let origin = anchor.rem_euclid(step);
            let phase = |at: i64| (at.rem_euclid(step) - origin).rem_euclid(step);
            let start_phase = phase(start);
            if (start != session.start() && start_phase != 0)
                || (end != session.end() && phase(end) != 0)
            {
                return Err(InvalidSchedule);
            }

            let mut span = step - start_phase;
            while start < end {
                if slots.len() == max_slots.get() {
                    return Err(LimitsExceeded);
                }
                // If the next grid edge exceeds i64::MAX, the slice ends first.
                let next = start.checked_add(span).unwrap_or(end).min(end);
                slots.try_reserve(1).map_err(|_| LimitsExceeded)?;
                slots.push(TimeRange::new(start, next).map_err(|_| InvalidSchedule)?);
                start = next;
                span = step;
            }
        }

        Self::new(series, scope, range, slots)
    }
}
