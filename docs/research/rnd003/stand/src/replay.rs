//! SQLite research adapter, not production repository/migration. All writes are atomic.
use super::{expectation, Bar, Check, Session};
use diesel::{
    sql_query,
    sql_types::{BigInt, Text},
    sqlite::SqliteConnection,
    Connection, RunQueryDsl,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(0);
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub profile: String,
    pub source: String,
    pub symbol: String,
    pub board: String,
    pub interval: i64,
    pub price_basis: String,
    pub currency: String,
    pub calendar: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    History,
    Stream,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    instance: u64,
    key: Key,
    generation: u64,
    lane: Lane,
    ordinal: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    pub bar: Bar,
    pub revision: i64,
    pub known_at: i64,
}
#[derive(diesel::QueryableByName)]
struct Row {
    #[diesel(sql_type=BigInt)]
    start: i64,
    #[diesel(sql_type=BigInt)]
    end: i64,
    #[diesel(sql_type=BigInt)]
    open: i64,
    #[diesel(sql_type=BigInt)]
    high: i64,
    #[diesel(sql_type=BigInt)]
    low: i64,
    #[diesel(sql_type=BigInt)]
    close: i64,
    #[diesel(sql_type=BigInt)]
    volume: i64,
    #[diesel(sql_type=BigInt)]
    revision: i64,
    #[diesel(sql_type=BigInt)]
    known_at: i64,
}
impl From<Row> for Stored {
    fn from(r: Row) -> Self {
        Self {
            bar: Bar {
                start: r.start,
                end: r.end,
                open: r.open,
                high: r.high,
                low: r.low,
                close: r.close,
                volume: r.volume,
            },
            revision: r.revision,
            known_at: r.known_at,
        }
    }
}
pub struct Lab {
    instance: u64,
    db: SqliteConnection,
    key: Key,
    gen: u64,
    ord: i64,
    latest_history: i64,
    history: bool,
    stream: bool,
    online: bool,
    pub provisional: BTreeMap<i64, Bar>,
    pub signals: Vec<Stored>,
}
impl Lab {
    pub fn open(path: &str, key: Key) -> Check<Self> {
        let mut db = SqliteConnection::establish(path).map_err(|_| "storage")?;
        sql_query("CREATE TABLE IF NOT EXISTS bars(profile TEXT NOT NULL,source TEXT NOT NULL,symbol TEXT NOT NULL,board TEXT NOT NULL,interval INTEGER NOT NULL,price_basis TEXT NOT NULL,currency TEXT NOT NULL,calendar TEXT NOT NULL,start INTEGER NOT NULL,end INTEGER NOT NULL,open INTEGER NOT NULL,high INTEGER NOT NULL,low INTEGER NOT NULL,close INTEGER NOT NULL,volume INTEGER NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),known_at INTEGER NOT NULL,PRIMARY KEY(profile,source,symbol,board,interval,price_basis,currency,calendar,start,revision))").execute(&mut db).map_err(|_|"storage")?;
        let instance = NEXT_INSTANCE
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |x| x.checked_add(1))
            .map_err(|_| "context")?;
        Ok(Self {
            instance,
            db,
            key,
            gen: 0,
            ord: 0,
            latest_history: 0,
            history: false,
            stream: false,
            online: false,
            provisional: BTreeMap::new(),
            signals: vec![],
        })
    }
    pub fn change(&mut self, key: Key, online: bool, history: bool, stream: bool) -> Check<()> {
        self.gen = self.gen.checked_add(1).ok_or("context")?;
        self.key = key;
        self.online = online;
        self.history = history;
        self.stream = stream;
        self.provisional.clear();
        self.signals.clear();
        self.latest_history = 0;
        Ok(())
    }
    pub fn issue(&mut self, lane: Lane) -> Check<Ticket> {
        if !self.online {
            return Err("offline");
        }
        if !(match lane {
            Lane::History => self.history,
            Lane::Stream => self.stream,
        }) {
            return Err("denied");
        }
        self.ord = self.ord.checked_add(1).ok_or("context")?;
        if lane == Lane::History {
            self.latest_history = self.ord
        }
        Ok(Ticket {
            instance: self.instance,
            key: self.key.clone(),
            generation: self.gen,
            lane,
            ordinal: self.ord,
        })
    }
    fn accept(&self, t: &Ticket) -> Check<()> {
        if t.instance != self.instance || t.key != self.key || t.generation != self.gen {
            return Err("late");
        }
        if !self.online {
            return Err("offline");
        }
        if !(match t.lane {
            Lane::History => self.history,
            Lane::Stream => self.stream,
        }) {
            return Err("denied");
        }
        if t.lane == Lane::History && t.ordinal != self.latest_history {
            return Err("late");
        }
        Ok(())
    }
    pub fn read(&mut self) -> Check<Vec<Stored>> {
        self.read_as_of(i64::MAX)
    }
    pub fn read_as_of(&mut self, as_of: i64) -> Check<Vec<Stored>> {
        read(&mut self.db, &self.key, as_of).map_err(|_| "storage")
    }
    /// WS bars are provisional hints only, even when message snapshot=true.
    /// Replay reconciles a deliberately bounded overlap through the authoritative REST lane.
    pub fn push(&mut self, t: &Ticket, bars: &[Bar]) -> Check<()> {
        self.accept(t)?;
        if t.lane != Lane::Stream {
            return Err("lane");
        }
        for b in bars {
            self.provisional.insert(b.start, b.clone());
        }
        Ok(())
    }
    /// Return exact missing keys. Incomplete batch never writes or signals; partial storage not permitted.
    pub fn missing(
        sessions: &[Session],
        interval: i64,
        start: i64,
        end: i64,
        as_of: i64,
        delay: i64,
        bars: &[Bar],
    ) -> Check<Vec<i64>> {
        let wanted = expectation(sessions, interval, start, end, as_of, delay)?;
        let got = bars.iter().map(|b| b.start).collect::<BTreeSet<_>>();
        Ok(wanted.into_iter().filter(|x| !got.contains(x)).collect())
    }
    #[allow(clippy::too_many_arguments)]
    pub fn reconcile(
        &mut self,
        t: &Ticket,
        bars: &[Bar],
        sessions: &[Session],
        start: i64,
        end: i64,
        as_of: i64,
        delay: i64,
        fail_after: Option<usize>,
    ) -> Check<Vec<Stored>> {
        self.accept(t)?;
        if t.lane != Lane::History {
            return Err("lane");
        }
        let expected = expectation(sessions, t.key.interval, start, end, as_of, delay)?;
        if expected.is_empty() {
            return Err("not-ready");
        }
        let keys = bars.iter().map(|b| b.start).collect::<BTreeSet<_>>();
        if keys.len() != bars.len() {
            return Err("duplicate");
        }
        if bars.iter().any(|b| {
            b.start.checked_add(t.key.interval) != Some(b.end)
                || b.high < b.open.max(b.close)
                || b.low > b.open.min(b.close)
                || b.volume < 0
        }) {
            return Err("range");
        }
        if expected.iter().any(|x| !keys.contains(x)) {
            return Err("gap");
        }
        if keys.len() != expected.len() {
            return Err("unexpected");
        }
        let key = &self.key;
        let changed = self
            .db
            .transaction::<_, diesel::result::Error, _>(|db| {
                let old = read(db, key, i64::MAX)?
                    .into_iter()
                    .map(|s| (s.bar.start, s))
                    .collect::<BTreeMap<_, _>>();
                let mut changed = Vec::new();
                for (index, b) in bars.iter().enumerate() {
                    if old.get(&b.start).is_some_and(|s| as_of < s.known_at) {
                        return Err(diesel::result::Error::RollbackTransaction);
                    }
                    if fail_after == Some(index) {
                        return Err(diesel::result::Error::RollbackTransaction);
                    }
                    let revision = match old.get(&b.start) {
                        None => 1,
                        Some(s) if s.bar == *b => continue,
                        Some(s) => s
                            .revision
                            .checked_add(1)
                            .ok_or(diesel::result::Error::RollbackTransaction)?,
                    };
                    sql_query("INSERT INTO bars VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
                        .bind::<Text, _>(&key.profile)
                        .bind::<Text, _>(&key.source)
                        .bind::<Text, _>(&key.symbol)
                        .bind::<Text, _>(&key.board)
                        .bind::<BigInt, _>(key.interval)
                        .bind::<Text, _>(&key.price_basis)
                        .bind::<Text, _>(&key.currency)
                        .bind::<Text, _>(&key.calendar)
                        .bind::<BigInt, _>(b.start)
                        .bind::<BigInt, _>(b.end)
                        .bind::<BigInt, _>(b.open)
                        .bind::<BigInt, _>(b.high)
                        .bind::<BigInt, _>(b.low)
                        .bind::<BigInt, _>(b.close)
                        .bind::<BigInt, _>(b.volume)
                        .bind::<BigInt, _>(revision)
                        .bind::<BigInt, _>(as_of)
                        .execute(db)?;
                    changed.push(Stored {
                        bar: b.clone(),
                        revision,
                        known_at: as_of,
                    });
                }
                Ok(changed)
            })
            .map_err(|_| "storage")?;
        // Only after transaction success. Test signals denote changed *closed bars*, not trading alerts.
        for b in bars {
            self.provisional.remove(&b.start);
        }
        self.latest_history = 0;
        self.signals.extend(changed.iter().cloned());
        Ok(changed)
    }
}
fn read(db: &mut SqliteConnection, k: &Key, as_of: i64) -> diesel::QueryResult<Vec<Stored>> {
    let r=sql_query("SELECT start,end,open,high,low,close,volume,revision,known_at FROM (SELECT *,row_number() OVER (PARTITION BY start ORDER BY revision DESC) AS rn FROM bars WHERE profile=? AND source=? AND symbol=? AND board=? AND interval=? AND price_basis=? AND currency=? AND calendar=? AND known_at<=?) WHERE rn=1 ORDER BY start")
 .bind::<Text,_>(&k.profile).bind::<Text,_>(&k.source).bind::<Text,_>(&k.symbol).bind::<Text,_>(&k.board).bind::<BigInt,_>(k.interval).bind::<Text,_>(&k.price_basis).bind::<Text,_>(&k.currency).bind::<Text,_>(&k.calendar).bind::<BigInt,_>(as_of).load::<Row>(db)?;
    Ok(r.into_iter().map(Stored::from).collect())
}
