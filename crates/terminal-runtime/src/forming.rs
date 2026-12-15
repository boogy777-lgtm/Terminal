//! Durable staging for the latest unresolved daily candle. The closed stream
//! alone determines finality; staging never enters the daily projection.

use crate::{
    computation, persistence, storage, ClosedBar, Error, Event, Runtime, BATCH, MAX_RECORD_BYTES,
};
use std::cmp::Ordering;
use terminal_application::journal::{Finality, RecoveryJournal};
use terminal_domain::{validate_daily_bars, Bar};

const EVENT_TYPE: &str = "BarUpdated";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormingBar {
    pub bar: Bar,
    pub revision: u32,
    pub available_at: i64,
}

impl<J: RecoveryJournal> Runtime<J> {
    /// Stage an observation without closing a candle. The next date can be
    /// staged only after this date closes. Repeating the latest bar and revision
    /// returns `false` and preserves its first recorded availability.
    pub fn stage_forming(&mut self, input: &FormingBar) -> Result<bool, Error> {
        if self.recovery_required {
            return Err(Error::Closed);
        }
        let bar = &input.bar;
        validate_daily_bars(std::slice::from_ref(bar)).map_err(computation)?;

        let stream = self.forming_stream();
        let (cursor, latest) = self.forming_tail(&stream)?;
        let revising = latest.as_ref().is_some_and(|old| old.bar.date == bar.date);
        if self.state.lookup(&bar.date).is_ok()
            || (!revising
                && self
                    .state
                    .bars
                    .last()
                    .is_some_and(|last| last.bar.date >= bar.date))
        {
            return Err(Error::Conflict(bar.date.clone()));
        }
        if let Some(old) = latest {
            match bar.date.cmp(&old.bar.date) {
                Ordering::Less => return Err(Error::Conflict(bar.date.clone())),
                Ordering::Equal if input.revision == old.revision && *bar == old.bar => {
                    return Ok(false);
                }
                Ordering::Equal if input.revision <= old.revision => {
                    return Err(Error::Conflict(bar.date.clone()));
                }
                Ordering::Greater if self.state.lookup(&old.bar.date).is_err() => {
                    return Err(Error::Conflict(format!(
                        "{} is still forming",
                        old.bar.date
                    )));
                }
                _ => {}
            }
            if input.available_at < old.available_at {
                return Err(Error::Invalid("forming availability order"));
            }
        }

        let sequence = cursor
            .checked_add(1)
            .ok_or(Error::Capacity("forming sequence"))?;
        // Use the existing daily OHLCV wire body and envelope construction.
        // In this stream the envelope identifies the body as a provisional update.
        let payload = Event::CandleClosed {
            date: bar.date.clone(),
            open: bar.open,
            high: bar.high,
            low: bar.low,
            close: bar.close,
            volume: bar.volume,
            detected_at: None,
        }
        .encode()?;
        let mut entry = persistence::candle(
            &ClosedBar {
                bar: bar.clone(),
                revision: input.revision,
                available_at: input.available_at,
            },
            sequence,
            payload,
            self.profile.quality,
            false,
        )?;
        let meta = entry
            .metadata
            .as_mut()
            .ok_or(Error::Invalid("missing envelope"))?;
        meta.event_type = EVENT_TYPE.into();
        meta.finality = Finality::Forming;
        self.journal
            .append_events(&stream, &[entry])
            .map_err(storage)?;
        Ok(true)
    }

    /// Return the most recent staged observation if no final for its exact date
    /// is durable. A later closed date does not resolve an earlier missing one.
    pub fn pending_forming(&self) -> Result<Option<FormingBar>, Error> {
        let (_, Some(latest)) = self.forming_tail(&self.forming_stream())? else {
            return Ok(None);
        };
        if self.state.lookup(&latest.bar.date).is_ok()
            || (self.recovery_required && self.final_in_unapplied_tail(&latest.bar.date)?)
        {
            return Ok(None);
        }
        Ok(Some(latest))
    }

    fn forming_stream(&self) -> String {
        format!("forming.v1:{}", self.key.stream)
    }

    fn forming_tail(&self, stream: &str) -> Result<(u64, Option<FormingBar>), Error> {
        let cursor = self.journal.cursor(stream).map_err(storage)?;
        let Some(after) = cursor.checked_sub(1) else {
            return Ok((0, None));
        };
        let mut page = Vec::with_capacity(1);
        self.journal
            .read_events_into(stream, after, 1, &mut page)
            .map_err(storage)?;
        let [entry] = page.as_slice() else {
            return Err(Error::Invalid("missing forming journal tail"));
        };
        let record = &entry.record;
        if record.sequence != cursor
            || record.payload.len() > MAX_RECORD_BYTES
            || !entry.metadata.as_ref().is_some_and(|meta| {
                meta.event_type == EVENT_TYPE && meta.finality == Finality::Forming
            })
        {
            return Err(Error::Invalid("forming journal tail"));
        }
        let available_at = persistence::availability(entry)?;
        let Event::CandleClosed {
            date,
            open,
            high,
            low,
            close,
            volume,
            detected_at: None,
        } = serde_json::from_slice(&record.payload)
            .map_err(|_| Error::Invalid("forming event schema"))?
        else {
            return Err(Error::Invalid("forming event schema"));
        };
        let bar = Bar {
            date,
            open,
            high,
            low,
            close,
            volume,
        };
        validate_daily_bars(std::slice::from_ref(&bar)).map_err(computation)?;
        Ok((
            cursor,
            Some(FormingBar {
                bar,
                revision: record.revision,
                available_at,
            }),
        ))
    }

    fn final_in_unapplied_tail(&self, date: &str) -> Result<bool, Error> {
        // A final may have survived a failed apply/publish. In this case only
        // the unapplied suffix of the closed stream needs to be examined.
        let event_id = format!("daily:{date}");
        let mut after = self.state.seq;
        let mut page = Vec::with_capacity(BATCH);
        loop {
            self.journal
                .read_events_into(&self.key.stream, after, BATCH, &mut page)
                .map_err(storage)?;
            let Some(last) = page.last() else {
                return Ok(false);
            };
            if last.record.sequence <= after {
                return Err(Error::Invalid("closed journal tail order"));
            }
            if page.iter().any(|entry| {
                entry.metadata.as_ref().is_some_and(|meta| {
                    meta.finality == Finality::Final && meta.event_id == event_id
                })
            }) {
                return Ok(true);
            }
            after = last.record.sequence;
        }
    }
}
