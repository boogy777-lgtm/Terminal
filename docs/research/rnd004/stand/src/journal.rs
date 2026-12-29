//! Local research revision journal: append immutable observation versions. No production migration.
use super::{plan, Check, ContractOi, Row, Stored};
use diesel::{
    sql_query,
    sql_types::{BigInt, Text},
    sqlite::SqliteConnection,
    Connection, RunQueryDsl,
};
use serde::{Deserialize, Serialize};

use std::sync::atomic::{AtomicU64, Ordering};
static INSTANCE: AtomicU64 = AtomicU64::new(0);
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scope {
    pub profile: String,
    pub source: String,
    pub venue: String,
    pub calendar: String,
    pub family: String,
    pub channel: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    Futoi,
    Oi,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    scope: Scope,
    instance: u64,
    generation: u64,
    lane: Lane,
    ordinal: u64,
}
#[derive(diesel::QueryableByName)]
struct Record {
    #[diesel(sql_type=Text)]
    data: String,
    #[diesel(sql_type=BigInt)]
    revision: i64,
}
pub struct Lab {
    conn: SqliteConnection,
    scope: Scope,
    instance: u64,
    generation: u64,
    ord: u64,
    latest: [u64; 2],
    enabled: [bool; 2],
    online: bool,
}
impl Lab {
    pub fn open(path: &str, scope: Scope) -> Check<Self> {
        let mut conn = SqliteConnection::establish(path).map_err(|_| "storage")?;
        sql_query("CREATE TABLE IF NOT EXISTS futoi(profile TEXT NOT NULL,source TEXT NOT NULL,venue TEXT NOT NULL,calendar TEXT NOT NULL,channel TEXT NOT NULL,family TEXT NOT NULL,clgroup TEXT NOT NULL,trade_session_date TEXT NOT NULL,exchange_time INTEGER NOT NULL,sess_id INTEGER NOT NULL,revision INTEGER NOT NULL,publication INTEGER NOT NULL,known_at INTEGER NOT NULL,data TEXT NOT NULL,PRIMARY KEY(profile,source,venue,calendar,channel,family,clgroup,trade_session_date,exchange_time,sess_id,revision))").execute(&mut conn).map_err(|_|"storage")?;
        sql_query("CREATE TABLE IF NOT EXISTS oi(profile TEXT NOT NULL,source TEXT NOT NULL,venue TEXT NOT NULL,calendar TEXT NOT NULL,channel TEXT NOT NULL,family TEXT NOT NULL,contract TEXT NOT NULL,expiry TEXT NOT NULL,received_at INTEGER NOT NULL,oi INTEGER NOT NULL,PRIMARY KEY(profile,source,venue,calendar,channel,family,contract,expiry,received_at))").execute(&mut conn).map_err(|_|"storage")?;
        let instance = INSTANCE
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |x| x.checked_add(1))
            .map_err(|_| "context")?;
        Ok(Self {
            conn,
            scope,
            instance,
            generation: 0,
            ord: 0,
            latest: [0; 2],
            enabled: [false; 2],
            online: false,
        })
    }
    pub fn change(&mut self, scope: Scope, online: bool, futoi: bool, oi: bool) -> Check<()> {
        self.generation = self.generation.checked_add(1).ok_or("context")?;
        self.scope = scope;
        self.online = online;
        self.enabled = [futoi, oi];
        self.latest = [0; 2];
        Ok(())
    }
    pub fn issue(&mut self, lane: Lane) -> Check<Ticket> {
        if !self.online {
            return Err("offline");
        }
        if !self.enabled[lane as usize] {
            return Err("denied");
        }
        match lane {
            Lane::Futoi
                if self.scope.source != "MOEX/FUTOI"
                    || !matches!(self.scope.channel.as_str(), "apim" | "iss") =>
            {
                return Err("scope")
            }
            Lane::Oi if self.scope.source != "SYNTHETIC/OI" || self.scope.channel != "fixture" => {
                return Err("scope")
            }
            _ => {}
        }
        self.ord = self.ord.checked_add(1).ok_or("context")?;
        self.latest[lane as usize] = self.ord;
        Ok(Ticket {
            scope: self.scope.clone(),
            instance: self.instance,
            generation: self.generation,
            lane,
            ordinal: self.ord,
        })
    }
    fn accept(&self, t: &Ticket, lane: Lane) -> Check<()> {
        if t.scope != self.scope
            || t.instance != self.instance
            || t.generation != self.generation
            || t.ordinal != self.latest[t.lane as usize]
        {
            return Err("late");
        }
        if !self.online || !self.enabled[t.lane as usize] {
            return Err("denied");
        }
        if t.lane != lane {
            return Err("lane");
        }
        Ok(())
    }
    pub fn read_as_of(&mut self, at: i64) -> Check<Vec<Stored>> {
        read(&mut self.conn, &self.scope, at).map_err(|_| "storage")
    }
    pub fn history(&mut self) -> Check<Vec<Stored>> {
        read_all(&mut self.conn, &self.scope).map_err(|_| "storage")
    }
    pub fn apply(
        &mut self,
        t: &Ticket,
        rows: &[Row],
        fail_after: Option<usize>,
    ) -> Check<Vec<Stored>> {
        self.accept(t, Lane::Futoi)?;
        if rows.iter().any(|r| r.family != self.scope.family) {
            return Err("wrong_scope");
        }
        let history = read_all(&mut self.conn, &self.scope).map_err(|_| "storage")?;
        let planned = plan(&history, rows)?;
        let k = &self.scope;
        let changed = self
            .conn
            .transaction::<_, diesel::result::Error, _>(|db| {
                let mut changed = Vec::new();
                for (i, stored) in planned.iter().enumerate() {
                    if fail_after == Some(i) {
                        return Err(diesel::result::Error::RollbackTransaction);
                    }
                    let r = &stored.row;
                    let revision = stored.revision;
                    sql_query("INSERT INTO futoi VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
                        .bind::<Text, _>(&k.profile)
                        .bind::<Text, _>(&k.source)
                        .bind::<Text, _>(&k.venue)
                        .bind::<Text, _>(&k.calendar)
                        .bind::<Text, _>(&k.channel)
                        .bind::<Text, _>(&r.family)
                        .bind::<Text, _>(&r.group)
                        .bind::<Text, _>(&r.trade_session_date)
                        .bind::<BigInt, _>(r.exchange_time)
                        .bind::<BigInt, _>(r.sess_id)
                        .bind::<BigInt, _>(revision)
                        .bind::<BigInt, _>(r.publication)
                        .bind::<BigInt, _>(r.known_at)
                        .bind::<Text, _>(serde_json::to_string(r).unwrap())
                        .execute(db)?;
                    changed.push(stored.clone());
                }
                Ok(changed)
            })
            .map_err(|_| "storage")?;
        self.latest[Lane::Futoi as usize] = 0;
        Ok(changed)
    }
    pub fn store_oi(&mut self, t: &Ticket, oi: &ContractOi) -> Check<()> {
        self.accept(t, Lane::Oi)?;
        if oi.family != self.scope.family
            || oi.contract == oi.family
            || oi.oi < 0
            || oi.received_at < 0
        {
            return Err("oi");
        }
        let k = &self.scope;
        sql_query("INSERT INTO oi VALUES (?,?,?,?,?,?,?,?,?,?)")
            .bind::<Text, _>(&k.profile)
            .bind::<Text, _>(&k.source)
            .bind::<Text, _>(&k.venue)
            .bind::<Text, _>(&k.calendar)
            .bind::<Text, _>(&k.channel)
            .bind::<Text, _>(&oi.family)
            .bind::<Text, _>(&oi.contract)
            .bind::<Text, _>(&oi.expiry)
            .bind::<BigInt, _>(oi.received_at)
            .bind::<BigInt, _>(oi.oi)
            .execute(&mut self.conn)
            .map_err(|_| "storage")?;
        self.latest[Lane::Oi as usize] = 0;
        Ok(())
    }
}
fn read(db: &mut SqliteConnection, k: &Scope, at: i64) -> diesel::QueryResult<Vec<Stored>> {
    let rows=sql_query("SELECT data,revision FROM (SELECT *,row_number() OVER (PARTITION BY family,clgroup,trade_session_date,exchange_time,sess_id ORDER BY revision DESC) AS rn FROM futoi WHERE profile=? AND source=? AND venue=? AND calendar=? AND channel=? AND family=? AND known_at<=?) WHERE rn=1 ORDER BY family,clgroup,trade_session_date,exchange_time")
 .bind::<Text,_>(&k.profile).bind::<Text,_>(&k.source).bind::<Text,_>(&k.venue).bind::<Text,_>(&k.calendar).bind::<Text,_>(&k.channel).bind::<Text,_>(&k.family).bind::<BigInt,_>(at).load::<Record>(db)?;
    rows.into_iter()
        .map(|r| {
            serde_json::from_str(&r.data)
                .map(|row| Stored {
                    row,
                    revision: r.revision,
                })
                .map_err(|e| diesel::result::Error::DeserializationError(Box::new(e)))
        })
        .collect()
}

fn read_all(db: &mut SqliteConnection, k: &Scope) -> diesel::QueryResult<Vec<Stored>> {
    let rows=sql_query("SELECT data,revision FROM futoi WHERE profile=? AND source=? AND venue=? AND calendar=? AND channel=? AND family=? ORDER BY family,clgroup,trade_session_date,exchange_time,sess_id,revision")
 .bind::<Text,_>(&k.profile).bind::<Text,_>(&k.source).bind::<Text,_>(&k.venue).bind::<Text,_>(&k.calendar).bind::<Text,_>(&k.channel).bind::<Text,_>(&k.family).load::<Record>(db)?;
    rows.into_iter()
        .map(|r| {
            serde_json::from_str(&r.data)
                .map(|row| Stored {
                    row,
                    revision: r.revision,
                })
                .map_err(|e| diesel::result::Error::DeserializationError(Box::new(e)))
        })
        .collect()
}
