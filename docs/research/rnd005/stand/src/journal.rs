//! SQLite research adapter, not production migrations or exchange storage authorization.
use crate::{
    revisions::{plan, Observation, Scope},
    Check,
};
use diesel::{
    sql_query,
    sql_types::{BigInt, Text},
    sqlite::SqliteConnection,
    Connection, RunQueryDsl,
};
#[derive(diesel::QueryableByName)]
struct Raw {
    #[diesel(sql_type=Text)]
    data: String,
}
pub struct Journal {
    db: SqliteConnection,
    scope: Scope,
}
impl Journal {
    pub fn open(path: &str, scope: Scope) -> Check<Self> {
        let mut db = SqliteConnection::establish(path).map_err(|_| "storage")?;
        sql_query("CREATE TABLE IF NOT EXISTS funding(profile TEXT NOT NULL,source TEXT NOT NULL,scenario TEXT NOT NULL,instrument TEXT NOT NULL,currency TEXT NOT NULL,period TEXT NOT NULL,stage TEXT NOT NULL,revision INTEGER NOT NULL,event_at INTEGER NOT NULL,published_at INTEGER NOT NULL,known_at INTEGER NOT NULL,data TEXT NOT NULL,PRIMARY KEY(profile,source,scenario,instrument,currency,period,stage,revision))").execute(&mut db).map_err(|_|"storage")?;
        Ok(Self { db, scope })
    }
    pub fn read(&mut self, cutoff: i64) -> Check<Vec<Observation>> {
        read(&mut self.db, &self.scope, cutoff).map_err(|_| "storage")
    }
    pub fn apply(
        &mut self,
        batch: &[Observation],
        fail_after: Option<usize>,
    ) -> Check<Vec<Observation>> {
        if batch.iter().any(|r| r.scope != self.scope) {
            return Err("scope");
        }
        let s = &self.scope;
        self.db
            .transaction::<_, diesel::result::Error, _>(|db| {
                let history = read(db, s, i64::MAX)?;
                // Policy errors are kept distinct; no write on validation error.
                let accepted = match plan(&history, batch) {
                    Ok(v) => v,
                    Err(e) => return Ok(Err(e)),
                };
                for (i, r) in accepted.iter().enumerate() {
                    if fail_after == Some(i) {
                        return Err(diesel::result::Error::RollbackTransaction);
                    }
                    sql_query("INSERT INTO funding VALUES (?,?,?,?,?,?,?,?,?,?,?,?)")
                        .bind::<Text, _>(&s.profile)
                        .bind::<Text, _>(&s.source)
                        .bind::<Text, _>(&s.scenario)
                        .bind::<Text, _>(&s.instrument)
                        .bind::<Text, _>(&s.currency)
                        .bind::<Text, _>(&s.period)
                        .bind::<Text, _>(&r.stage)
                        .bind::<BigInt, _>(r.revision)
                        .bind::<BigInt, _>(r.event_at)
                        .bind::<BigInt, _>(r.published_at)
                        .bind::<BigInt, _>(r.known_at)
                        .bind::<Text, _>(serde_json::to_string(r).unwrap())
                        .execute(db)?;
                }
                Ok(Ok(accepted))
            })
            .map_err(|_| "storage")?
    }
}
fn read(
    db: &mut SqliteConnection,
    s: &Scope,
    cutoff: i64,
) -> diesel::QueryResult<Vec<Observation>> {
    let rows=sql_query("SELECT data FROM funding WHERE profile=? AND source=? AND scenario=? AND instrument=? AND currency=? AND period=? AND known_at<=? ORDER BY known_at,stage,revision")
 .bind::<Text,_>(&s.profile).bind::<Text,_>(&s.source).bind::<Text,_>(&s.scenario).bind::<Text,_>(&s.instrument).bind::<Text,_>(&s.currency).bind::<Text,_>(&s.period).bind::<BigInt,_>(cutoff).load::<Raw>(db)?;
    rows.into_iter()
        .map(|r| {
            serde_json::from_str(&r.data)
                .map_err(|e| diesel::result::Error::DeserializationError(Box::new(e)))
        })
        .collect()
}
