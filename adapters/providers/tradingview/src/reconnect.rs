//! Caller-driven, bounded offline recovery over a typed, nonblocking transport.
use crate::{Error, Finality, Range};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub subscriptions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub slot: Range,
    pub exchange_time: Option<i64>,
    pub open: Option<f64>,
    pub high: Option<f64>,
    pub low: Option<f64>,
    pub close: Option<f64>,
    pub volume: Option<f64>,
    pub finality: Finality,
}

impl Bar {
    fn valid(&self) -> bool {
        crate::valid_ohlcv(self.open, self.high, self.low, self.close, self.volume)
    }

    fn covers(&self) -> bool {
        self.finality == Finality::Final
            && self.open.is_some()
            && self.high.is_some()
            && self.low.is_some()
            && self.close.is_some()
            && self.volume.is_some()
    }

    fn enrich(&self, incoming: &Self) -> Result<Self, Error> {
        fn field<T: Copy + PartialEq>(old: Option<T>, new: Option<T>) -> Result<Option<T>, Error> {
            match (old, new) {
                (Some(a), Some(b)) if a != b => Err(Error::Conflict),
                (Some(a), _) => Ok(Some(a)),
                (None, value) => Ok(value),
            }
        }
        let merged = Self {
            slot: self.slot,
            exchange_time: field(self.exchange_time, incoming.exchange_time)?,
            open: field(self.open, incoming.open)?,
            high: field(self.high, incoming.high)?,
            low: field(self.low, incoming.low)?,
            close: field(self.close, incoming.close)?,
            volume: field(self.volume, incoming.volume)?,
            finality: self.finality,
        };
        if !merged.valid() {
            return Err(Error::Conflict);
        }
        Ok(merged)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Budget {
    pub deadline: u64,
    pub frame_bytes: usize,
    pub decoded_bytes: usize,
    pub rows: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct RecoveryLimits {
    pub sessions: usize,
    pub subscriptions: usize,
    pub slots: usize,
    pub label_bytes: usize,
    pub frame_bytes: usize,
    pub decoded_bytes: usize,
    pub rows_per_page: usize,
    pub pages: usize,
    pub polls: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Open {
        session: String,
    },
    Subscribe {
        session: String,
        subscription: String,
    },
    History {
        slots: Vec<Range>,
        cursor: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub rows: Vec<Bar>,
    pub continuation: Option<String>,
    pub exhausted: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Response {
    Opened,
    Subscribed,
    History(Page),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    pub frame_bytes: usize,
    pub decoded_bytes: usize,
    pub response: Response,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    Closed,
    Quota,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TransportPoll {
    Pending,
    Ready(Result<Envelope, TransportError>),
}

/// Implementations must be nonblocking and enforce `budget` before allocation.
/// This crate provides no implementation that contacts a real service.
pub trait OfflineTransport {
    fn poll(&mut self, request: &Request, budget: Budget) -> TransportPoll;
}

/// Must be monotonic and share a time base with the transport's deadline.
pub trait Clock {
    fn now(&self) -> u64;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Complete,
    ExhaustedWithGaps,
    Cancelled,
    Timeout,
    Closed,
    Quota,
    Unavailable,
    Limit,
    Protocol,
    Conflict,
    InvalidClock,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub requested: Range,
    pub covered: Vec<Range>,
    pub gaps: Vec<Range>,
    pub rows: Vec<Bar>,
    pub continuation: Option<String>,
    pub stop: Option<Stop>,
    pub partial: bool,
}

pub struct Controller {
    requested: Range,
    slots: Vec<Range>,
    rows: BTreeMap<Range, Bar>,
    actions: Vec<Request>,
    action: usize,
    history_slots: Option<Vec<Range>>,
    cursor: Option<String>,
    seen_cursors: BTreeSet<String>,
    pages: usize,
    polls: usize,
    last_now: Option<u64>,
    deadline: u64,
    limits: RecoveryLimits,
    stop: Option<Stop>,
}

fn label_ok(label: &str, max: usize) -> bool {
    !label.trim().is_empty() && label.len() <= max
}

impl Controller {
    pub fn new(
        requested: Range,
        slots: Vec<Range>,
        sessions: Vec<Session>,
        known: Vec<Bar>,
        deadline: u64,
        limits: RecoveryLimits,
    ) -> Result<Self, Error> {
        if slots.len() > limits.slots
            || sessions.len() > limits.sessions
            || known.len() > slots.len()
        {
            return Err(Error::Bounds);
        }
        if !requested.valid()
            || slots
                .iter()
                .any(|r| !r.valid() || r.start < requested.start || r.end > requested.end)
            || slots.windows(2).any(|p| p[0].end > p[1].start)
        {
            return Err(Error::Invalid);
        }
        let mut session_ids = BTreeSet::new();
        let mut actions = Vec::new();
        let mut subscriptions = 0usize;
        for session in sessions {
            if !label_ok(&session.id, limits.label_bytes) || !session_ids.insert(session.id.clone())
            {
                return Err(Error::Invalid);
            }
            subscriptions = subscriptions
                .checked_add(session.subscriptions.len())
                .ok_or(Error::Bounds)?;
            if subscriptions > limits.subscriptions {
                return Err(Error::Bounds);
            }
            actions.push(Request::Open {
                session: session.id.clone(),
            });
            let mut ids = BTreeSet::new();
            for subscription in session.subscriptions {
                if !label_ok(&subscription, limits.label_bytes) || !ids.insert(subscription.clone())
                {
                    return Err(Error::Invalid);
                }
                actions.push(Request::Subscribe {
                    session: session.id.clone(),
                    subscription,
                });
            }
        }
        let mut result = Self {
            requested,
            slots,
            rows: BTreeMap::new(),
            actions,
            action: 0,
            history_slots: None,
            cursor: None,
            seen_cursors: BTreeSet::new(),
            pages: 0,
            polls: 0,
            last_now: None,
            deadline,
            limits,
            stop: None,
        };
        result.merge(known)?;
        Ok(result)
    }

    // Validate the entire page before committing any observation.
    fn merge(&mut self, incoming: Vec<Bar>) -> Result<(), Error> {
        let mut staged = BTreeMap::new();
        for row in incoming {
            if self.slots.binary_search(&row.slot).is_err() || !row.valid() {
                return Err(Error::Invalid);
            }
            match staged.get(&row.slot).or_else(|| self.rows.get(&row.slot)) {
                Some(old) if old == &row => {}
                Some(old) => match (old.finality, row.finality) {
                    (Finality::Final, Finality::Final) | (Finality::Unknown, Finality::Unknown) => {
                        staged.insert(row.slot, old.enrich(&row)?);
                    }
                    (Finality::Unknown, Finality::Final) => {
                        let mut merged = old.enrich(&row)?;
                        merged.finality = Finality::Final;
                        staged.insert(row.slot, merged);
                    }
                    (Finality::Provisional, Finality::Final) => {
                        staged.insert(row.slot, row);
                    }
                    (Finality::Unknown, Finality::Provisional)
                    | (Finality::Provisional, Finality::Unknown | Finality::Provisional)
                    | (Finality::Final, Finality::Unknown | Finality::Provisional) => {
                        return Err(Error::Conflict);
                    }
                },
                None => {
                    staged.insert(row.slot, row);
                }
            }
        }
        self.rows.extend(staged);
        Ok(())
    }

    fn gaps(&self) -> Vec<Range> {
        self.slots
            .iter()
            .copied()
            .filter(|slot| !self.rows.get(slot).is_some_and(Bar::covers))
            .collect()
    }

    fn observe_time(&mut self, now: u64) -> bool {
        if self.last_now.is_some_and(|last| now < last) {
            self.stop = Some(Stop::InvalidClock);
            return false;
        }
        self.last_now = Some(now);
        if now >= self.deadline {
            self.stop = Some(Stop::Timeout);
            return false;
        }
        true
    }

    /// Stops future steps without changing observations or an existing terminal reason.
    pub fn cancel(&mut self) {
        self.stop.get_or_insert(Stop::Cancelled);
    }

    /// Performs at most one nonblocking transport poll. No background work is started.
    pub fn step(&mut self, transport: &mut impl OfflineTransport, clock: &impl Clock) {
        if self.stop.is_some() || !self.observe_time(clock.now()) {
            return;
        }
        if self.polls >= self.limits.polls {
            self.stop = Some(Stop::Limit);
            return;
        }
        let request = if self.action < self.actions.len() {
            self.actions[self.action].clone()
        } else {
            if self.pages >= self.limits.pages {
                self.stop = Some(Stop::Limit);
                return;
            }
            let slots = match &self.history_slots {
                Some(slots) => slots.clone(),
                None => {
                    let slots = self.gaps();
                    self.history_slots = Some(slots.clone());
                    slots
                }
            };
            Request::History {
                slots,
                cursor: self.cursor.clone(),
            }
        };
        self.polls += 1;
        let answer = transport.poll(
            &request,
            Budget {
                deadline: self.deadline,
                frame_bytes: self.limits.frame_bytes,
                decoded_bytes: self.limits.decoded_bytes,
                rows: self.limits.rows_per_page,
            },
        );
        if !self.observe_time(clock.now()) {
            return;
        }
        let envelope = match answer {
            TransportPoll::Pending => return,
            TransportPoll::Ready(Err(error)) => {
                self.stop = Some(match error {
                    TransportError::Closed => Stop::Closed,
                    TransportError::Quota => Stop::Quota,
                    TransportError::Unavailable => Stop::Unavailable,
                });
                return;
            }
            TransportPoll::Ready(Ok(envelope)) => envelope,
        };
        if envelope.frame_bytes > self.limits.frame_bytes
            || envelope.decoded_bytes > self.limits.decoded_bytes
        {
            self.stop = Some(Stop::Limit);
            return;
        }
        match (request, envelope.response) {
            (Request::Open { .. }, Response::Opened)
            | (Request::Subscribe { .. }, Response::Subscribed) => self.action += 1,
            (Request::History { .. }, Response::History(page)) => self.accept_page(page),
            _ => self.stop = Some(Stop::Protocol),
        }
    }

    fn accept_page(&mut self, page: Page) {
        if page.rows.len() > self.limits.rows_per_page {
            self.stop = Some(Stop::Limit);
            return;
        }
        if page.exhausted == page.continuation.is_some()
            || page.continuation.as_ref().is_some_and(|cursor| {
                !label_ok(cursor, self.limits.label_bytes) || self.seen_cursors.contains(cursor)
            })
        {
            self.stop = Some(Stop::Protocol);
            return;
        }
        match self.merge(page.rows) {
            Ok(()) => {}
            Err(Error::Conflict) => {
                self.stop = Some(Stop::Conflict);
                return;
            }
            Err(_) => {
                self.stop = Some(Stop::Protocol);
                return;
            }
        }
        self.pages += 1;
        self.cursor = page.continuation;
        if let Some(cursor) = &self.cursor {
            self.seen_cursors.insert(cursor.clone());
        }
        if page.exhausted {
            self.stop = Some(if self.gaps().is_empty() {
                Stop::Complete
            } else {
                Stop::ExhaustedWithGaps
            });
        }
    }

    pub fn report(&self) -> Report {
        let (covered, gaps) = self
            .slots
            .iter()
            .copied()
            .partition(|slot| self.rows.get(slot).is_some_and(Bar::covers));
        Report {
            requested: self.requested,
            covered,
            gaps,
            rows: self.rows.values().cloned().collect(),
            continuation: self.cursor.clone(),
            stop: self.stop,
            partial: self.stop != Some(Stop::Complete),
        }
    }
}
