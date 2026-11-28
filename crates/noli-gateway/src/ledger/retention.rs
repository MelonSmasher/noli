//! Finalized requests become bounded hourly aggregates, then permanent daily totals.
use super::{
    aggregate::{Bucket, Machines, Query, Resolution, Totals, load_requests},
    store::GatewayStore,
};
use crate::{
    pricing::card::{db, invalid},
    store::StoreError,
};
use rusqlite::{Connection, OptionalExtension, params};

pub const RAW_RETENTION_MS: i64 = 90 * 86_400_000;
pub const HOURLY_RETENTION_MS: i64 = 365 * 86_400_000;
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionReport {
    pub requests: u64,
    pub attempts: u64,
    pub hours: u64,
}
impl GatewayStore {
    /// Each transaction compacts at most `limit` requests and hourly rows.
    /// Raw task/project/component detail expires; durable caller thread totals do not.
    pub async fn retain_usage(
        &self,
        now_ms: i64,
        limit: u32,
    ) -> Result<RetentionReport, StoreError> {
        if limit == 0 || limit > 1000 {
            return Err(invalid("Retention chunks must contain 1 to 1000 requests."));
        }
        let cutoff = now_ms.saturating_sub(RAW_RETENTION_MS);
        // Whole UTC days change resolution together: never split a day's hourly data.
        let hourly_cutoff = Bucket::Day.start(now_ms.saturating_sub(HOURLY_RETENTION_MS));
        self.write(move |conn| {
            let tx = conn.transaction().map_err(db)?;
            let ids = {
                let mut stmt = tx.prepare("SELECT id FROM requests WHERE finished_ms<?1 AND status!='open' AND NOT EXISTS(SELECT 1 FROM attempts a WHERE a.request_id=requests.id AND a.status='open') ORDER BY finished_ms,id LIMIT ?2").map_err(db)?;
                stmt.query_map(params![cutoff,limit], |r| r.get::<_,String>(0)).map_err(db)?.collect::<Result<Vec<_>,_>>().map_err(db)?
            };
            let mut report = RetentionReport::default();
            for id in ids {
                crate::replica::usage::snapshot_request(&tx, &id)?;
                super::aggregate::refresh_caller_request(&tx, &id)?;
                let created: i64 = tx.query_row("SELECT created_ms FROM requests WHERE id=?1", [&id], |r| r.get(0)).map_err(db)?;
                let query = Query { from_ms: created, to_ms: created.saturating_add(1), machines: Machines::Fleet, accounts: None, models: None, thread_id: None, component: None };
                let request = load_requests(&tx, &query, None)?.into_iter().find(|r| r.cursor.request_id == id).ok_or_else(|| invalid("Retention request disappeared."))?;
                let resolution = if created < hourly_cutoff { Resolution::Day } else { Resolution::Hour };
                let start = resolution.bucket().start(created);
                for group in request.bundle.groups {
                    let key = serde_json::to_string(&(&request.bundle.dimensions.machine, &group.dimensions.account, &group.dimensions.provider, &group.dimensions.model)).map_err(db)?;
                    save(&tx, resolution, start, &key, &group.totals, false)?;
                }
                report.attempts += tx.execute("DELETE FROM attempts WHERE request_id=?1", [&id]).map_err(db)? as u64;
                report.requests += tx.execute("DELETE FROM requests WHERE id=?1", [id]).map_err(db)? as u64;
            }
            let remote = {
                let mut stmt = tx.prepare("SELECT origin,request_id FROM fleet_requests r WHERE compacted=0 AND usage_finished_ms<?1 AND usage_attempts=(SELECT COUNT(*) FROM fleet_attempts a WHERE a.origin=r.origin AND a.usage_request_id=r.request_id) ORDER BY usage_finished_ms,origin,request_id LIMIT ?2").map_err(db)?;
                stmt.query_map(params![cutoff,i64::from(limit).saturating_sub(report.requests as i64)], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?))).map_err(db)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?
            };
            for (origin,id) in remote {
                super::aggregate::refresh_caller_request(&tx, &id)?;
                let query = Query { from_ms:i64::MIN,to_ms:i64::MAX,machines:Machines::Fleet,accounts:None,models:None,thread_id:None,component:None };
                let request = crate::replica::usage::load_requests(&tx, &query, None, Some((&origin,&id)), None)?.pop().ok_or_else(||invalid("Fleet retention request disappeared."))?;
                let created = request.bundle.at_ms;
                let resolution = if created < hourly_cutoff { Resolution::Day } else { Resolution::Hour };
                let start = resolution.bucket().start(created);
                for group in request.bundle.groups {
                    let key = serde_json::to_string(&(&origin,&group.dimensions.account,&group.dimensions.provider,&group.dimensions.model,&group.dimensions.account_label)).map_err(db)?;
                    save(&tx,resolution,start,&key,&group.totals,true)?;
                }
                report.attempts += tx.execute("DELETE FROM fleet_attempts WHERE origin=?1 AND usage_request_id=?2",params![origin,id]).map_err(db)? as u64;
                tx.execute("INSERT INTO fleet_requests(origin,request_id,seq,payload_json,compacted) VALUES (?1,?2,0,NULL,1) ON CONFLICT(origin,request_id) DO UPDATE SET payload_json=NULL,op_author=NULL,op_seq=NULL,usage_created_ms=NULL,usage_thread=NULL,usage_caller=NULL,usage_finished_ms=NULL,usage_attempts=NULL,usage_component=NULL,compacted=1",params![origin,id]).map_err(db)?;
                report.requests += 1;
            }
            let hours = {
                let mut stmt = tx.prepare("SELECT hour_ms,dimensions,totals,0 FROM usage_hourly WHERE hour_ms<?1 UNION ALL SELECT hour_ms,dimensions,totals,1 FROM fleet_usage_hourly WHERE hour_ms<?1 ORDER BY hour_ms,dimensions LIMIT ?2").map_err(db)?;
                stmt.query_map(params![hourly_cutoff,limit], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,bool>(3)?))).map_err(db)?.collect::<Result<Vec<_>,_>>().map_err(db)?
            };
            for (hour, key, json, fleet) in hours {
                let totals = serde_json::from_str(&json).map_err(db)?;
                save(&tx, Resolution::Day, Bucket::Day.start(hour), &key, &totals, fleet)?;
                let delete = if fleet { "DELETE FROM fleet_usage_hourly WHERE hour_ms=?1 AND dimensions=?2" } else { "DELETE FROM usage_hourly WHERE hour_ms=?1 AND dimensions=?2" };
                tx.execute(delete, params![hour,key]).map_err(db)?;
                report.hours += 1;
            }
            tx.commit().map_err(db)?;
            Ok(report)
        }).await
    }
}
pub(crate) fn save(
    conn: &Connection,
    resolution: Resolution,
    start: i64,
    key: &str,
    totals: &Totals,
    fleet: bool,
) -> Result<(), StoreError> {
    let (select, upsert) = match (resolution, fleet) {
        (Resolution::Hour, false) => (
            "SELECT totals FROM usage_hourly WHERE hour_ms=?1 AND dimensions=?2",
            "INSERT INTO usage_hourly(hour_ms,dimensions,totals) VALUES (?1,?2,?3) ON CONFLICT(hour_ms,dimensions) DO UPDATE SET totals=excluded.totals",
        ),
        (Resolution::Day, false) => (
            "SELECT totals FROM usage_daily WHERE day_ms=?1 AND dimensions=?2",
            "INSERT INTO usage_daily(day_ms,dimensions,totals) VALUES (?1,?2,?3) ON CONFLICT(day_ms,dimensions) DO UPDATE SET totals=excluded.totals",
        ),
        (Resolution::Hour, true) => (
            "SELECT totals FROM fleet_usage_hourly WHERE hour_ms=?1 AND dimensions=?2",
            "INSERT INTO fleet_usage_hourly(hour_ms,dimensions,totals) VALUES (?1,?2,?3) ON CONFLICT(hour_ms,dimensions) DO UPDATE SET totals=excluded.totals",
        ),
        (Resolution::Day, true) => (
            "SELECT totals FROM fleet_usage_daily WHERE day_ms=?1 AND dimensions=?2",
            "INSERT INTO fleet_usage_daily(day_ms,dimensions,totals) VALUES (?1,?2,?3) ON CONFLICT(day_ms,dimensions) DO UPDATE SET totals=excluded.totals",
        ),
    };
    let old: Option<String> = conn
        .query_row(select, params![start, key], |r| r.get(0))
        .optional()
        .map_err(db)?;
    let mut aggregate: Totals = old
        .map(|s| serde_json::from_str(&s).map_err(db))
        .transpose()?
        .unwrap_or_default();
    aggregate.merge(totals);
    conn.execute(
        upsert,
        params![start, key, serde_json::to_string(&aggregate).map_err(db)?],
    )
    .map_err(db)?;
    Ok(())
}
