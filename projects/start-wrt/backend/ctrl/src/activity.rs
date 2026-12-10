use std::ops::Deref;
use std::sync::{Mutex, MutexGuard};

use clap::Parser;
use rpc_toolkit::{from_fn_async, HandlerExt as _, ParentHandler};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tracing::instrument;

use crate::access_points::{
    AccessPoint, Interruption, InterruptionCause, InterruptionMark, InterruptionReport,
};
use crate::prelude::*;
use crate::utils::HandlerExtSerde;
use crate::{CliContext, ServerContext};

pub const ACTIVITY_DB: &str = "/var/lib/startwrt/activity.db";
/// Opens each entry's syslog line.
pub const SYSLOG_TAG: &str = "startwrt-activity";
pub(crate) const MAX_ENTRIES: usize = 500;

const ACTIVITY_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS activity (
    id INTEGER PRIMARY KEY,
    timestamp TEXT NOT NULL,
    category TEXT NOT NULL,
    action TEXT NOT NULL,
    success INTEGER NOT NULL,
    summary TEXT NOT NULL,
    error TEXT
);
CREATE TABLE IF NOT EXISTS ap_interruption_cursor (
    name TEXT PRIMARY KEY,
    public_key TEXT NOT NULL,
    instance TEXT NOT NULL,
    seq INTEGER NOT NULL
);";

static DB: Mutex<Option<Connection>> = Mutex::new(None);

struct Db(MutexGuard<'static, Option<Connection>>);

impl Deref for Db {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.0.as_ref().expect("opened by db()")
    }
}

fn db() -> Result<Db, Error> {
    #[cfg(test)]
    let path = ":memory:";
    #[cfg(not(test))]
    let path = ACTIVITY_DB;
    let mut slot = DB
        .lock()
        .map_err(|e| Error::new(eyre!("lock poisoned: {e}"), ErrorKind::Incoherent))?;
    ensure_open(&mut slot, path)?;
    Ok(Db(slot))
}

fn ensure_open(slot: &mut Option<Connection>, path: &str) -> Result<(), Error> {
    if slot.is_none() {
        *slot = Some(open_db(path).map_err(|e| {
            Error::new(
                eyre!("failed to open activity database: {e}"),
                ErrorKind::Filesystem,
            )
        })?);
    }
    Ok(())
}

fn open_db(path: &str) -> Result<Connection, Box<dyn std::error::Error>> {
    if let Some(parent) = std::path::Path::new(path).parent() {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(path)?;
    conn.execute_batch(ACTIVITY_SCHEMA)?;
    Ok(conn)
}

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct ActivityEntry {
    pub id: i64,
    pub timestamp: String,
    pub category: String,
    pub action: String,
    pub success: bool,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
rpc_toolkit::reflect_ts!(ActivityEntry);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct ActivityListResponse {
    pub entries: Vec<ActivityEntry>,
    pub total: usize,
}
rpc_toolkit::reflect_ts!(ActivityListResponse);

#[derive(Debug, Deserialize, Serialize, Default, Parser, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct ActivityListParams {
    #[serde(default)]
    #[clap(long)]
    pub offset: Option<usize>,
    #[serde(default)]
    #[clap(long)]
    pub limit: Option<usize>,
}
rpc_toolkit::reflect_ts!(ActivityListParams);

#[derive(Debug, Deserialize, Serialize, Parser, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
#[command(rename_all = "kebab-case")]
pub struct ActivityDeleteParams {
    #[clap(long)]
    pub id: i64,
}
rpc_toolkit::reflect_ts!(ActivityDeleteParams);

/// Log an activity entry. Best-effort — never propagates errors.
pub fn log(category: &str, action: &str, success: bool, summary: &str, error: Option<&str>) {
    let _ = log_inner(category, action, success, summary, error);
}

fn log_inner(
    category: &str,
    action: &str,
    success: bool,
    summary: &str,
    error: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    emit(category, action, success, summary, error);
    let conn = db().map_err(|e| e.to_string())?;
    insert_entry(&conn, category, action, success, summary, error)?;
    Ok(())
}

fn emit(category: &str, action: &str, success: bool, summary: &str, error: Option<&str>) {
    let status = if success { "OK" } else { "FAIL" };
    let err_suffix = error.map(|e| format!(": {e}")).unwrap_or_default();
    tracing::info!(target: "activity", "{SYSLOG_TAG} [{category}.{action}] {status} {summary}{err_suffix}");
}

/// Caps the database at MAX_ENTRIES.
fn insert_entry(
    conn: &Connection,
    category: &str,
    action: &str,
    success: bool,
    summary: &str,
    error: Option<&str>,
) -> rusqlite::Result<()> {
    let timestamp = chrono::Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO activity (timestamp, category, action, success, summary, error)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![timestamp, category, action, success, summary, error],
    )?;

    conn.execute(
        "DELETE FROM activity WHERE id <= (
            SELECT id FROM activity ORDER BY id DESC LIMIT 1 OFFSET ?1
        )",
        [MAX_ENTRIES],
    )?;

    Ok(())
}

const AP_CATEGORY: &str = "access-point";
const INTERRUPTION_ACTION: &str = "interrupted";

/// Commits the Activity entries and their cursor together. The registry's
/// checkpoint is used only when Activity has no record for this adoption.
pub(crate) fn record_ap_interruptions(
    ap: &AccessPoint,
    report: &InterruptionReport,
) -> Result<Option<InterruptionMark>, Error> {
    let Some(last) = report.items.last().filter(|_| !report.instance.is_empty()) else {
        return Ok(None);
    };
    if ap
        .interruptions_seen
        .as_ref()
        .is_some_and(|mark| mark.instance == report.instance && mark.seq >= last.seq)
    {
        return Ok(None);
    }
    let (mark, summaries) = {
        let conn = db()?;
        append_ap_interruptions(&conn, ap, report, last.seq).map_err(|e| {
            Error::new(
                eyre!("record access point interruptions: {e}"),
                ErrorKind::Filesystem,
            )
        })?
    };
    for summary in summaries {
        emit(AP_CATEGORY, INTERRUPTION_ACTION, false, &summary, None);
    }
    Ok(Some(mark))
}

fn append_ap_interruptions(
    conn: &Connection,
    ap: &AccessPoint,
    report: &InterruptionReport,
    last: u64,
) -> rusqlite::Result<(InterruptionMark, Vec<String>)> {
    let tx = conn.unchecked_transaction()?;
    let recorded: Option<InterruptionMark> = tx
        .query_row(
            "SELECT instance, seq FROM ap_interruption_cursor WHERE name = ?1 AND public_key = ?2",
            rusqlite::params![ap.name, ap.public_key],
            |row| {
                Ok(InterruptionMark {
                    instance: row.get(0)?,
                    seq: row.get(1)?,
                })
            },
        )
        .optional()?;
    let seen = recorded
        .as_ref()
        .or(ap.interruptions_seen.as_ref())
        .filter(|mark| mark.instance == report.instance)
        .map_or(0, |mark| mark.seq);
    let mut summaries = Vec::new();
    for item in report.items.iter().filter(|item| item.seq > seen) {
        let summary = interruption_text(&ap.name, item);
        insert_entry(&tx, AP_CATEGORY, INTERRUPTION_ACTION, false, &summary, None)?;
        summaries.push(summary);
    }
    let mark = InterruptionMark {
        instance: report.instance.clone(),
        seq: last.max(seen),
    };
    tx.execute(
        "INSERT INTO ap_interruption_cursor (name, public_key, instance, seq) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(name) DO UPDATE SET public_key = excluded.public_key,
         instance = excluded.instance, seq = excluded.seq",
        rusqlite::params![ap.name, ap.public_key, mark.instance, mark.seq],
    )?;
    tx.commit()?;
    Ok((mark, summaries))
}

/// An access point's own report of this interval does not survive its update.
pub(crate) fn record_ap_needs_update(name: &str) {
    log(
        AP_CATEGORY,
        INTERRUPTION_ACTION,
        false,
        &format!(
            "Access point '{name}' needs a firmware update and is not serving until it is updated"
        ),
        None,
    );
}

pub(crate) fn forget_ap_cursor(name: &str) {
    if let Ok(conn) = db() {
        let _ = conn.execute("DELETE FROM ap_interruption_cursor WHERE name = ?1", [name]);
    }
}

fn duration_text(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min {} s", secs / 60, secs % 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

fn interruption_text(name: &str, i: &Interruption) -> String {
    let cause = match i.cause {
        InterruptionCause::Restart => "it restarted",
        InterruptionCause::SoftwareRestart => "its software restarted",
        InterruptionCause::LostMainRouter => "it lost contact with the main router",
        InterruptionCause::NotApplied => "it had not applied the main router's configuration",
        InterruptionCause::NeedsUpdate => "it needed a firmware update",
    };
    let mut text = format!(
        "Access point '{name}' was not serving for {}: {cause}",
        duration_text(i.duration_secs)
    );
    if i.ended_secs_ago >= 60 {
        text += &format!(" (serving again {} ago)", duration_text(i.ended_secs_ago));
    }
    text
}

/// Records an entry in the database at an arbitrary path, creating it as
/// needed. Best-effort.
pub fn log_to(
    db_path: &str,
    category: &str,
    action: &str,
    success: bool,
    summary: &str,
    error: Option<&str>,
) {
    let _ = log_to_inner(db_path, category, action, success, summary, error);
}

fn log_to_inner(
    db_path: &str,
    category: &str,
    action: &str,
    success: bool,
    summary: &str,
    error: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let status = if success { "OK" } else { "FAIL" };
    let err_suffix = error.map(|e| format!(": {e}")).unwrap_or_default();
    tracing::info!(target: "activity", "{SYSLOG_TAG}(eMMC) [{category}.{action}] {status} {summary}{err_suffix}");

    let conn = open_db(db_path)?;
    insert_entry(&conn, category, action, success, summary, error)?;
    Ok(())
}

/// Convenience: log success or failure from a Result, return it unchanged.
pub fn log_result<T, E: std::fmt::Display>(
    category: &str,
    action: &str,
    subject: &str,
    result: Result<T, E>,
) -> Result<T, E> {
    match &result {
        Ok(_) => log(
            category,
            action,
            true,
            &capitalize_action_summary(action, subject),
            None,
        ),
        Err(e) => log(
            category,
            action,
            false,
            &format!("Failed to {} {}", action.replace('-', " "), subject),
            Some(&e.to_string()),
        ),
    }
    result
}

fn capitalize_action_summary(action: &str, subject: &str) -> String {
    let verb = match action {
        "created" => "Created",
        "updated" => "Updated",
        "deleted" => "Deleted",
        "configured" => "Configured",
        "enabled" => "Enabled",
        "disabled" => "Disabled",
        "blocked" => "Blocked",
        "unblocked" => "Unblocked",
        "forgotten" => "Forgot",
        "added" => "Added",
        "peer-added" => "Added",
        "peer-deleted" => "Deleted",
        "downloaded" => "Downloaded",
        "restored" => "Restored",
        "recovered" => "Recovered",
        _ => action,
    };
    format!("{verb} {subject}")
}

// ── RPC Handlers ────────────────────────────────────────────────

#[instrument(skip_all)]
pub(crate) async fn list(
    _ctx: ServerContext,
    params: ActivityListParams,
) -> Result<ActivityListResponse, Error> {
    let offset = params.offset.unwrap_or(0);
    let limit = params.limit.unwrap_or(50);

    let conn = db()?;

    let total: usize = conn
        .query_row("SELECT COUNT(*) FROM activity", [], |row| row.get(0))
        .map_err(|e| {
            Error::new(
                eyre!("failed to count activity: {e}"),
                ErrorKind::Filesystem,
            )
        })?;

    let mut stmt = conn
        .prepare(
            "SELECT id, timestamp, category, action, success, summary, error
             FROM activity ORDER BY id DESC LIMIT ?1 OFFSET ?2",
        )
        .map_err(|e| Error::new(eyre!("failed to prepare query: {e}"), ErrorKind::Filesystem))?;

    let entries = stmt
        .query_map(rusqlite::params![limit, offset], |row| {
            Ok(ActivityEntry {
                id: row.get(0)?,
                timestamp: row.get(1)?,
                category: row.get(2)?,
                action: row.get(3)?,
                success: row.get::<_, i32>(4)? != 0,
                summary: row.get(5)?,
                error: row.get(6)?,
            })
        })
        .map_err(|e| {
            Error::new(
                eyre!("failed to query activity: {e}"),
                ErrorKind::Filesystem,
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| {
            Error::new(
                eyre!("failed to read activity row: {e}"),
                ErrorKind::Filesystem,
            )
        })?;

    Ok(ActivityListResponse { entries, total })
}

#[instrument(skip_all)]
async fn delete(
    _ctx: ServerContext,
    ActivityDeleteParams { id }: ActivityDeleteParams,
) -> Result<(), Error> {
    let conn = db()?;
    conn.execute("DELETE FROM activity WHERE id = ?1", [id])
        .map_err(|e| {
            Error::new(
                eyre!("failed to delete activity: {e}"),
                ErrorKind::Filesystem,
            )
        })?;
    if conn.changes() == 0 {
        return Err(Error::new(
            eyre!("Activity entry not found"),
            ErrorKind::NotFound,
        ));
    }
    Ok(())
}

#[instrument(skip_all)]
async fn clear(_ctx: ServerContext) -> Result<(), Error> {
    let conn = db()?;
    conn.execute("DELETE FROM activity", []).map_err(|e| {
        Error::new(
            eyre!("failed to clear activity: {e}"),
            ErrorKind::Filesystem,
        )
    })?;
    Ok(())
}

pub fn activity<C: rpc_toolkit::Context>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "list",
            from_fn_async(list)
                .with_display_serializable()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "delete",
            from_fn_async(delete)
                .no_display()
                .with_call_remote::<CliContext>(),
        )
        .subcommand(
            "clear",
            from_fn_async(clear)
                .no_display()
                .with_call_remote::<CliContext>(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interruption(seq: u64) -> Interruption {
        Interruption {
            seq,
            ended_secs_ago: 5,
            duration_secs: 37,
            cause: InterruptionCause::Restart,
        }
    }

    fn access_point() -> AccessPoint {
        AccessPoint {
            name: "garage".into(),
            public_key: "peer".into(),
            ..Default::default()
        }
    }

    fn activity_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT count(*) FROM activity", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn interruption_entries_survive_replays_without_a_registry_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity.db");
        let path = path.to_str().unwrap();
        let ap = access_point();
        let mut report = InterruptionReport {
            instance: "boot-one".into(),
            items: vec![interruption(1)],
        };
        let (mark, first) =
            append_ap_interruptions(&open_db(path).unwrap(), &ap, &report, 1).unwrap();
        assert_eq!(mark.seq, 1);
        assert_eq!(
            first,
            ["Access point 'garage' was not serving for 37 s: it restarted"]
        );
        let conn = open_db(path).unwrap();
        assert!(append_ap_interruptions(&conn, &ap, &report, 1)
            .unwrap()
            .1
            .is_empty());
        report.items.push(interruption(2));
        append_ap_interruptions(&conn, &ap, &report, 2).unwrap();
        assert_eq!(activity_count(&conn), 2);
        report.instance = "boot-two".into();
        report.items.truncate(1);
        append_ap_interruptions(&conn, &ap, &report, 1).unwrap();
        assert_eq!(activity_count(&conn), 3);
    }

    #[test]
    fn failed_checkpoint_rolls_back_its_activity_entries() {
        let conn = open_db(":memory:").unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_checkpoint BEFORE INSERT ON ap_interruption_cursor
             BEGIN SELECT RAISE(ABORT, 'failed'); END;",
        )
        .unwrap();
        let ap = access_point();
        let report = InterruptionReport {
            instance: "boot".into(),
            items: vec![interruption(1)],
        };
        assert!(append_ap_interruptions(&conn, &ap, &report, 1).is_err());
        assert_eq!(activity_count(&conn), 0);
        conn.execute_batch("DROP TRIGGER fail_checkpoint;").unwrap();
        append_ap_interruptions(&conn, &ap, &report, 1).unwrap();
        assert_eq!(activity_count(&conn), 1);
    }

    #[test]
    fn an_interruption_reports_its_cause_duration_and_age() {
        let earlier = Interruption {
            ended_secs_ago: 3725,
            duration_secs: 95,
            cause: InterruptionCause::LostMainRouter,
            ..interruption(2)
        };
        assert_eq!(
            interruption_text("garage", &earlier),
            "Access point 'garage' was not serving for 1 min 35 s: it lost contact with the main router (serving again 1 h 2 min ago)"
        );
    }

    #[test]
    fn a_failed_open_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        let blocked = file.join("activity.db");
        let mut slot = None;
        assert!(ensure_open(&mut slot, blocked.to_str().unwrap()).is_err());
        assert!(slot.is_none());
        let path = dir.path().join("activity.db");
        ensure_open(&mut slot, path.to_str().unwrap()).unwrap();
        assert!(slot.is_some());
    }

    #[test]
    fn open_db_creates_the_directory_and_schema() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/activity.db");
        let conn = open_db(path.to_str().unwrap()).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM activity", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }
}
