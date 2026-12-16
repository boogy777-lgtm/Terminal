use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use terminal_application::snapshot::Snapshot;

use crate::{PendingAlertsV1, RemoteSnapshotV1, SnapshotReadingV1, SnapshotV1Error};

static NEXT_CURSOR: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct OwnerBatchV1 {
    pub cursor: u64,
    pub update: OwnerUpdateV1,
}

#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum OwnerUpdateV1 {
    Full {
        snapshot: RemoteSnapshotV1,
    },
    Unchanged,
    Delta {
        seq: u64,
        as_of: String,
        available_at: i64,
        close: i64,
        atr: Option<f64>,
        rsi: Option<f64>,
        ema: Vec<SnapshotReadingV1>,
    },
}

struct Current {
    cursor: u64,
    snapshot: Snapshot,
}

#[derive(uniffi::Object)]
pub struct OwnerFeedV1 {
    current: Mutex<Option<Current>>,
}

fn invalid(field: &str) -> SnapshotV1Error {
    SnapshotV1Error::Invalid {
        field: field.into(),
    }
}

fn allocate_cursor(counter: &AtomicU64) -> Result<u64, SnapshotV1Error> {
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_add(1)
        })
        .map_err(|_| invalid("owner cursor exhausted"))
}

// Kotlin's boxed Double equality distinguishes positive and negative zero.
fn same_snapshot(a: &Snapshot, b: &Snapshot) -> bool {
    a == b
        && a.atr.map(f64::to_bits) == b.atr.map(f64::to_bits)
        && a.rsi.map(f64::to_bits) == b.rsi.map(f64::to_bits)
}

#[uniffi::export]
impl OwnerFeedV1 {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            current: Mutex::new(None),
        })
    }

    pub fn next_batch(
        &self,
        cursor: Option<u64>,
        snapshot: Vec<u8>,
    ) -> Result<OwnerBatchV1, SnapshotV1Error> {
        let next = terminal_protocol::decode(&snapshot)?;
        let mut current = self
            .current
            .lock()
            .map_err(|_| invalid("owner feed lock"))?;

        if let Some(previous) = current.as_ref() {
            let old = &previous.snapshot;
            if old.binding == next.binding
                && old.config_revision == next.config_revision
                && old.seq == next.seq
            {
                if !same_snapshot(old, &next) {
                    return Err(invalid("snapshot changed at same sequence"));
                }
                if cursor == Some(previous.cursor) {
                    return Ok(OwnerBatchV1 {
                        cursor: previous.cursor,
                        update: OwnerUpdateV1::Unchanged,
                    });
                }
            }
        }

        let update = match current.as_ref() {
            Some(previous)
                if cursor == Some(previous.cursor)
                    && previous.snapshot.binding == next.binding
                    && previous.snapshot.quality == next.quality
                    && previous.snapshot.config_revision == next.config_revision
                    && previous.snapshot.seq.checked_add(1) == Some(next.seq)
                    && previous
                        .snapshot
                        .ema
                        .iter()
                        .map(|(period, _)| period)
                        .eq(next.ema.iter().map(|(period, _)| period)) =>
            {
                // Exhaustive destructuring makes new snapshot fields a compile-time
                // prompt to classify them as identity or delta data.
                let Snapshot {
                    binding: _,
                    seq,
                    config_revision: _,
                    as_of,
                    available_at,
                    quality: _,
                    close,
                    ema: _,
                    atr,
                    rsi,
                } = &next;
                let ema = next
                    .ema
                    .iter()
                    .zip(&previous.snapshot.ema)
                    .filter(|(new, old)| new != old)
                    .map(|(&reading, _)| reading.into())
                    .collect();
                OwnerUpdateV1::Delta {
                    seq: *seq,
                    as_of: as_of.clone(),
                    available_at: *available_at,
                    close: *close,
                    atr: *atr,
                    rsi: *rsi,
                    ema,
                }
            }
            _ => OwnerUpdateV1::Full {
                snapshot: next.clone().into(),
            },
        };
        let new_cursor = allocate_cursor(&NEXT_CURSOR)?;
        *current = Some(Current {
            cursor: new_cursor,
            snapshot: next,
        });
        Ok(OwnerBatchV1 {
            cursor: new_cursor,
            update,
        })
    }

    pub fn alerts(&self, cursor: u64, bytes: Vec<u8>) -> Result<PendingAlertsV1, SnapshotV1Error> {
        let current = self
            .current
            .lock()
            .map_err(|_| invalid("owner feed lock"))?;
        let current = current
            .as_ref()
            .filter(|current| current.cursor == cursor)
            .ok_or_else(|| invalid("owner cursor"))?;
        Ok(terminal_protocol::alerts::decode(&bytes, &current.snapshot)?.into())
    }
}

// C07 / round 14: native Rust, locked offline workspace and UniFFI RustBuffer.
#[cfg(test)]
mod tests {
    use super::*;
    use terminal_application::snapshot::{Binding, Quality};
    use terminal_protocol::{alerts, encode};

    fn sample() -> Snapshot {
        Snapshot {
            binding: Binding {
                namespace: "demo".into(),
                instance: "main".into(),
                instrument: "SBER".into(),
                series: "fixture.daily.v1:1".into(),
                timeframe: "d1".into(),
            },
            seq: 1,
            config_revision: 1,
            as_of: "2024-09-16".into(),
            available_at: 123,
            quality: Quality::Demo,
            close: 10000,
            ema: vec![(9, Some(99.0)), (21, None), (50, Some(105.0))],
            atr: Some(0.0),
            rsi: None,
        }
    }

    fn send(feed: &OwnerFeedV1, cursor: Option<u64>, snapshot: &Snapshot) -> OwnerBatchV1 {
        feed.next_batch(cursor, encode(snapshot).unwrap()).unwrap()
    }

    fn full(batch: &OwnerBatchV1) {
        assert!(
            matches!(batch.update, OwnerUpdateV1::Full { .. }),
            "{batch:?}"
        );
        assert_ne!(batch.cursor, 0);
    }

    #[test]
    fn owner_feed_ack_delta_reconstruction_and_duplicate_delivery() {
        let feed = OwnerFeedV1::new();
        let first = sample();
        let initial = send(&feed, None, &first);
        full(&initial);
        assert_eq!(
            send(&feed, Some(initial.cursor), &first).update,
            OwnerUpdateV1::Unchanged
        );

        let mut next = first.clone();
        next.seq += 1;
        next.as_of = "2024-09-17".into();
        next.available_at += 1;
        next.close += 1;
        next.atr = None;
        next.rsi = Some(42.0);
        next.ema[0].1 = None;
        next.ema[1].1 = Some(100.0);
        let batch = send(&feed, Some(initial.cursor), &next);
        assert_ne!(batch.cursor, initial.cursor);
        let OwnerUpdateV1::Delta {
            seq,
            as_of,
            available_at,
            close,
            atr,
            rsi,
            ema,
        } = &batch.update
        else {
            panic!("expected delta: {batch:?}");
        };
        assert_eq!(
            (*seq, as_of, *available_at, *close, *atr, *rsi),
            (
                next.seq,
                &next.as_of,
                next.available_at,
                next.close,
                next.atr,
                next.rsi
            )
        );
        assert_eq!(ema.len(), 2);
        let mut reconstructed: RemoteSnapshotV1 = first.into();
        reconstructed.seq = *seq;
        reconstructed.as_of = as_of.clone();
        reconstructed.available_at = *available_at;
        reconstructed.close = *close;
        reconstructed.atr = *atr;
        reconstructed.rsi = *rsi;
        for reading in ema {
            let slot = reconstructed
                .ema
                .iter_mut()
                .find(|r| r.period == reading.period)
                .unwrap();
            *slot = reading.clone();
        }
        assert_eq!(reconstructed, RemoteSnapshotV1::from(next.clone()));
        assert_eq!(
            send(&feed, Some(batch.cursor), &next).update,
            OwnerUpdateV1::Unchanged
        );
        let redelivery = send(&feed, Some(initial.cursor), &next);
        full(&redelivery);
        assert_ne!(redelivery.cursor, batch.cursor);
    }

    #[test]
    fn owner_feed_resync_matrix_and_process_unique_cursor() {
        let first = sample();
        let reset_feed = OwnerFeedV1::new();
        let before_reset = send(&reset_feed, None, &first);
        let after_reset = send(&reset_feed, None, &first);
        full(&after_reset);
        assert_ne!(before_reset.cursor, after_reset.cursor);
        for mutation in 0..9 {
            let feed = OwnerFeedV1::new();
            let initial = send(&feed, None, &first);
            let mut next = first.clone();
            next.seq += 1;
            let mut ack = Some(initial.cursor);
            match mutation {
                0 => ack = None,
                1 => ack = Some(initial.cursor.wrapping_add(1)),
                2 => next.seq += 1,
                3 => {
                    next.seq = 1;
                    next.binding.instrument = "GAZP".into();
                }
                4 => next.config_revision += 1,
                5 => next.quality = Quality::Historical,
                6 => next.ema.swap(0, 1),
                7 => {
                    next.ema.pop();
                }
                8 => {
                    next.seq = u64::MAX;
                }
                _ => unreachable!(),
            }
            full(&send(&feed, ack, &next));
        }
        let feed = OwnerFeedV1::new();
        let mut high = first.clone();
        high.seq = u64::MAX;
        let a = send(&feed, None, &high);
        full(&send(&feed, Some(a.cursor), &first));
        let other = OwnerFeedV1::new();
        let b = send(&other, None, &first);
        assert_ne!(a.cursor, b.cursor);
        full(&send(&other, Some(a.cursor), &first));
    }

    #[test]
    fn owner_feed_invalid_never_commits_including_signed_zero_and_missing_ack() {
        let feed = OwnerFeedV1::new();
        let first = sample();
        let a = send(&feed, None, &first);
        for cursor in [None, Some(a.cursor), Some(0)] {
            for mutation in 0..5 {
                let mut changed = first.clone();
                match mutation {
                    0 => changed.close += 1,
                    1 => changed.atr = Some(-0.0),
                    2 => changed.rsi = Some(-0.0),
                    3 => changed.quality = Quality::Historical,
                    4 => changed.ema.swap(0, 1),
                    _ => unreachable!(),
                }
                assert!(matches!(
                    feed.next_batch(cursor, encode(&changed).unwrap()),
                    Err(SnapshotV1Error::Invalid { .. })
                ));
                assert_eq!(
                    send(&feed, Some(a.cursor), &first).update,
                    OwnerUpdateV1::Unchanged
                );
            }
        }
        assert!(feed.next_batch(Some(a.cursor), b"bad".to_vec()).is_err());
        assert!(matches!(
            feed.next_batch(Some(a.cursor), vec![0; terminal_protocol::MAX_RESPONSE + 1]),
            Err(SnapshotV1Error::TooLarge)
        ));
        assert_eq!(
            send(&feed, Some(a.cursor), &first).update,
            OwnerUpdateV1::Unchanged
        );
        let mut next = first.clone();
        next.seq += 1;
        assert!(matches!(
            send(&feed, Some(a.cursor), &next).update,
            OwnerUpdateV1::Delta { .. }
        ));

        let zero_feed = OwnerFeedV1::new();
        let mut zero = first.clone();
        zero.rsi = Some(0.0);
        let original = send(&zero_feed, None, &zero);
        zero.rsi = Some(-0.0);
        assert!(zero_feed.next_batch(None, encode(&zero).unwrap()).is_err());
        zero.rsi = Some(0.0);
        assert_eq!(
            send(&zero_feed, Some(original.cursor), &zero).update,
            OwnerUpdateV1::Unchanged
        );
    }

    #[test]
    fn owner_feed_alerts_are_bound_to_current_snapshot_and_cursor() {
        let feed = OwnerFeedV1::new();
        let first = sample();
        let bytes = alerts::encode(&first, &[]).unwrap();
        assert!(feed.alerts(0, bytes.clone()).is_err());
        let a = send(&feed, None, &first);
        assert_eq!(
            feed.alerts(a.cursor, bytes.clone()).unwrap().snapshot_id,
            first.id()
        );
        let with_alert = String::from_utf8(bytes.clone()).unwrap().replace(
            "\"alerts\":[]",
            r#""alerts":[{"id":"alert-1","cursor":"1","instrument":"SBER","date":"2024-09-16","kind":"EMA21_UP","detected_at":"1000"}]"#,
        );
        let page = feed
            .alerts(a.cursor, with_alert.as_bytes().to_vec())
            .unwrap();
        assert_eq!(page.alerts.len(), 1);
        assert_eq!(page.alerts[0].id, "alert-1");
        assert_eq!(page.alerts[0].cursor, 1);
        assert_eq!(page.alerts[0].detected_at, 1000);
        assert!(feed
            .alerts(a.cursor, with_alert.replace("SBER", "GAZP").into_bytes())
            .is_err());
        assert!(feed.alerts(a.cursor, b"bad".to_vec()).is_err());
        assert!(matches!(
            feed.alerts(a.cursor, vec![0; terminal_protocol::MAX_RESPONSE + 1]),
            Err(SnapshotV1Error::TooLarge)
        ));
        let mut next = first.clone();
        next.seq += 1;
        let b = send(&feed, Some(a.cursor), &next);
        assert!(feed.alerts(a.cursor, bytes.clone()).is_err());
        assert!(feed.alerts(b.cursor, bytes).is_err());
        assert_eq!(
            feed.alerts(b.cursor, alerts::encode(&next, &[]).unwrap())
                .unwrap()
                .snapshot_id,
            next.id()
        );
    }

    #[test]
    fn owner_feed_uniffi_buffer_sizes() {
        let feed = OwnerFeedV1::new();
        let mut first = sample();
        first.ema = (1..=16).map(|p| (p, Some(100.0 + f64::from(p)))).collect();
        let full = send(&feed, None, &first);
        let unchanged = send(&feed, Some(full.cursor), &first);
        let mut next = first.clone();
        next.seq += 1;
        next.ema[0].1 = None;
        let delta = send(&feed, Some(full.cursor), &next);
        let mut lengths = Vec::new();
        let mut capacities = Vec::new();
        for batch in [full, delta, unchanged] {
            let expected = batch.clone();
            let buffer = <OwnerBatchV1 as uniffi::FfiConverter<crate::UniFfiTag>>::lower(batch);
            lengths.push(buffer.len());
            capacities.push(buffer.capacity());
            let recovered =
                <OwnerBatchV1 as uniffi::FfiConverter<crate::UniFfiTag>>::try_lift(buffer).unwrap();
            assert_eq!(recovered, expected);
        }
        assert!(lengths[2] < lengths[1] && lengths[1] < lengths[0]);
        println!("OWNER-FEED UniFFI RustBuffer periods=16 changed=1 full/delta/unchanged bytes={lengths:?} capacities={capacities:?}; excludes DTO, allocator overhead and Kotlin");
    }

    #[test]
    fn owner_feed_concurrent_cursors_and_exhaustion() {
        let handles: Vec<_> = (0..16)
            .map(|_| {
                std::thread::spawn(|| {
                    let feed = OwnerFeedV1::new();
                    send(&feed, None, &sample()).cursor
                })
            })
            .collect();
        let cursors: std::collections::HashSet<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(cursors.len(), 16);
        assert!(!cursors.contains(&0));

        let counter = AtomicU64::new(u64::MAX - 1);
        assert_eq!(allocate_cursor(&counter), Ok(u64::MAX - 1));
        assert!(allocate_cursor(&counter).is_err());
        assert_eq!(counter.load(Ordering::Relaxed), u64::MAX);
    }
}
