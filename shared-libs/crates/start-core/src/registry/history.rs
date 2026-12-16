use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use patch_db::json_ptr::ROOT;
use patch_db::{DiffPatch, Dump, PatchDb, Revision};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::prelude::*;
use crate::rpc_continuations::Guid;
use crate::util::future::NonDetachingJoinHandle;

const HISTORY_FILE: &str = "index-history";
const RETAINED_REVISIONS: usize = 4096;
const RETAINED_BYTES: usize = 64 << 20;

#[derive(Deserialize, Serialize)]
struct Header {
    lineage: InternedString,
    id: u64,
    root: String,
}

#[derive(Deserialize, Serialize)]
struct Record {
    id: u64,
    /// Turns the database at `id` into the database at the revision before it.
    inverse: DiffPatch,
    root: String,
}

/// The registry database's recent revisions, undoable, under a lineage that survives restarts.
///
/// The lineage names one sequence of database contents: it changes whenever the database opened
/// is not the one the history file last recorded.
pub struct IndexHistory {
    lineage: InternedString,
    state: Arc<Mutex<State>>,
    _writer: NonDetachingJoinHandle<()>,
}

struct State {
    path: PathBuf,
    lineage: InternedString,
    root: Value,
    revision: u64,
    /// Inverses cover every revision after this one.
    floor: u64,
    records: VecDeque<(Arc<Record>, usize)>,
    bytes: usize,
    file: Option<std::fs::File>,
    written_bytes: usize,
    lines: usize,
}

fn root_hash(root: &Value) -> Result<String, Error> {
    let mut hasher = blake3::Hasher::new();
    serde_json::to_writer(&mut hasher, root).with_kind(ErrorKind::Serialization)?;
    Ok(hasher.finalize().to_hex().to_string())
}

fn read_history(path: &Path) -> Option<(Header, Vec<(Record, usize)>)> {
    let mut lines = BufReader::new(std::fs::File::open(path).ok()?).lines();
    let header: Header = serde_json::from_str(&lines.next()?.ok()?).ok()?;
    let mut records: Vec<(Record, usize)> = Vec::new();
    for line in lines.map_while(Result::ok) {
        let Ok(record) = serde_json::from_str::<Record>(&line) else {
            break;
        };
        if records
            .last()
            .is_some_and(|(last, _)| last.id + 1 != record.id)
        {
            records.clear();
        }
        records.push((record, line.len() + 1));
    }
    Some((header, records))
}

impl State {
    fn load(path: PathBuf, dump: Dump) -> Result<Self, Error> {
        let hash = root_hash(&dump.value)?;
        let (lineage, records) = match read_history(&path) {
            Some((header, records))
                if records
                    .last()
                    .map_or((header.id, &header.root), |(r, _)| (r.id, &r.root))
                    == (dump.id, &hash) =>
            {
                (header.lineage, records)
            }
            _ => (InternedString::intern(Guid::new().as_ref()), Vec::new()),
        };
        let mut state = Self {
            path,
            lineage,
            root: dump.value,
            revision: dump.id,
            floor: records.first().map_or(dump.id, |(r, _)| r.id - 1),
            records: VecDeque::new(),
            bytes: 0,
            file: None,
            written_bytes: 0,
            lines: 0,
        };
        for (record, len) in records {
            state.retain(record, len);
        }
        state.rewrite(&hash)?;
        Ok(state)
    }

    fn retain(&mut self, record: Record, len: usize) {
        self.records.push_back((Arc::new(record), len));
        self.bytes += len;
        while self.records.len() > RETAINED_REVISIONS || self.bytes > RETAINED_BYTES {
            let (dropped, len) = self.records.pop_front().unwrap();
            self.bytes -= len;
            self.floor = dropped.id;
        }
    }

    fn covers(&self, id: u64) -> bool {
        (self.floor..=self.revision).contains(&id)
    }

    fn rewrite(&mut self, hash: &str) -> Result<(), Error> {
        let path = &self.path;
        let dir = path.parent().unwrap();
        // Inverses carry the same private data as registry.db.
        let tmp = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o600))
            .tempfile_in(dir)
            .with_ctx(|_| {
                (
                    ErrorKind::Filesystem,
                    lazy_format!("create history in {dir:?}"),
                )
            })?;
        let mut file = std::io::BufWriter::new(tmp);
        let mut written_bytes = 0;
        let mut write = |line: Vec<u8>| {
            file.write_all(&line)
                .and_then(|()| file.write_all(b"\n"))
                .with_ctx(|_| {
                    (
                        ErrorKind::Filesystem,
                        lazy_format!("write history for {path:?}"),
                    )
                })?;
            written_bytes += line.len() + 1;
            Ok::<_, Error>(())
        };
        let header = Header {
            lineage: self.lineage.clone(),
            id: self.revision,
            root: hash.to_owned(),
        };
        write(serde_json::to_vec(&header).with_kind(ErrorKind::Serialization)?)?;
        for (record, _) in &self.records {
            write(serde_json::to_vec(record.as_ref()).with_kind(ErrorKind::Serialization)?)?;
        }
        let file = file
            .into_inner()
            .map_err(|e| e.into_error())
            .with_ctx(|_| {
                (
                    ErrorKind::Filesystem,
                    lazy_format!("flush history for {path:?}"),
                )
            })?;
        file.as_file().sync_all().with_ctx(|_| {
            (
                ErrorKind::Filesystem,
                lazy_format!("sync history for {path:?}"),
            )
        })?;
        self.file = Some(file.persist(path).map_err(|e| e.error).with_ctx(|_| {
            (
                ErrorKind::Filesystem,
                lazy_format!("publish history to {path:?}"),
            )
        })?);
        self.written_bytes = written_bytes;
        self.lines = self.records.len();
        Ok(())
    }

    fn record(&mut self, revision: &Revision) -> Result<(), Error> {
        let before = self.root.clone();
        patch_db::json_patch::patch(&mut self.root, &revision.patch)
            .with_kind(ErrorKind::Database)?;
        self.revision = revision.id;
        let record = Record {
            id: revision.id,
            inverse: patch_db::diff(&self.root, &before),
            root: root_hash(&self.root)?,
        };
        let mut line = serde_json::to_vec(&record).with_kind(ErrorKind::Serialization)?;
        line.push(b'\n');
        let hash = record.root.clone();
        self.retain(record, line.len());
        if self.lines >= 2 * self.records.len() + 64
            || self.written_bytes + line.len() > 2 * RETAINED_BYTES
        {
            return self.rewrite(&hash);
        }
        let path = &self.path;
        let Some(file) = &mut self.file else {
            return Ok(());
        };
        file.write_all(&line)
            .with_ctx(|_| (ErrorKind::Filesystem, lazy_format!("write {path:?}")))?;
        self.lines += 1;
        self.written_bytes += line.len();
        Ok(())
    }

    /// Restarts the history at the database as dumped.
    fn reset(&mut self, dump: Dump) -> Result<(), Error> {
        let hash = root_hash(&dump.value)?;
        self.root = dump.value;
        self.revision = dump.id;
        self.floor = dump.id;
        self.records.clear();
        self.bytes = 0;
        self.rewrite(&hash)
    }
}

impl IndexHistory {
    pub async fn spawn(db: &PatchDb, datadir: &Path) -> Result<Self, Error> {
        let (dump, mut sub) = db.dump_and_sub(ROOT.to_owned()).await;
        let path = datadir.join(HISTORY_FILE);
        let state = tokio::task::spawn_blocking(move || State::load(path, dump))
            .await
            .with_kind(ErrorKind::Unknown)??;
        let lineage = state.lineage.clone();
        let state = Arc::new(Mutex::new(state));
        let writer = state.clone();
        let db = db.clone();
        let task = tokio::spawn(async move {
            while let Some(revision) = sub.recv().await {
                let state = writer.clone();
                let current = state.lock().await.revision;
                if revision.id <= current {
                    continue;
                }
                let dump = if revision.id == current + 1 {
                    None
                } else {
                    Some(db.dump(&ROOT).await)
                };
                let res = tokio::task::spawn_blocking(move || {
                    let mut state = state.blocking_lock();
                    match dump {
                        Some(dump) => state.reset(dump),
                        None => state.record(&revision),
                    }
                })
                .await
                .with_kind(ErrorKind::Unknown)
                .and_then(|res| res);
                if let Err(e) = res {
                    tracing::error!("Error recording registry index history: {e}");
                    tracing::debug!("{e:?}");
                    let dump = db.dump(&ROOT).await;
                    let state = writer.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let mut state = state.blocking_lock();
                        state.file = None;
                        state.reset(dump)
                    })
                    .await;
                }
            }
        });
        Ok(Self {
            lineage,
            state,
            _writer: task.into(),
        })
    }

    pub fn lineage(&self) -> &InternedString {
        &self.lineage
    }

    /// The oldest revision a cursor can resume from, and the newest recorded.
    pub async fn reach(&self) -> (u64, u64) {
        let state = self.state.lock().await;
        (state.floor, state.revision)
    }

    /// Whether this revision is in the recorded window at the time of the check.
    pub async fn covers(&self, id: u64) -> bool {
        self.state.lock().await.covers(id)
    }

    /// The database as of revision `id`, while the retained history reaches back to it.
    pub async fn state_at(&self, id: u64) -> Option<Value> {
        let state = self.state.lock().await;
        if !state.covers(id) {
            return None;
        }
        let mut root = state.root.clone();
        let newer = state
            .records
            .iter()
            .rev()
            .take_while(|(r, _)| r.id > id)
            .map(|(r, _)| r.clone())
            .collect::<Vec<_>>();
        drop(state);
        tokio::task::spawn_blocking(move || {
            for record in newer {
                patch_db::json_patch::patch(&mut root, &record.inverse).ok()?;
            }
            Some(root)
        })
        .await
        .ok()?
    }
}

#[cfg(test)]
mod tests {
    use imbl_value::json;

    use super::*;

    async fn settled(history: &IndexHistory, id: u64) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while history.state.lock().await.revision < id {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn rebuilds_past_states_and_keeps_its_lineage_across_reopens() {
        let datadir = tempfile::tempdir().unwrap();
        let db = PatchDb::open(datadir.path().join("registry.db"))
            .await
            .unwrap();
        db.put(&ROOT, &json!({ "index": { "n": 0, "list": [1, 2] } }))
            .await
            .unwrap();
        let history = IndexHistory::spawn(&db, datadir.path()).await.unwrap();
        let lineage = history.lineage().clone();
        let start = db.sequence().await;
        let mut states = vec![(start, db.dump(&ROOT).await.value)];
        for n in 1..=3 {
            db.put(
                &ROOT,
                &json!({ "index": { "n": n, "list": (0..n).collect::<Vec<_>>() } }),
            )
            .await
            .unwrap();
            states.push((db.sequence().await, db.dump(&ROOT).await.value));
        }
        settled(&history, start + 3).await;
        for (id, value) in &states {
            assert_eq!(history.state_at(*id).await.as_ref(), Some(value));
        }
        assert_eq!(history.state_at(start - 1).await, None);
        assert_eq!(history.state_at(start + 4).await, None);

        drop(history);
        let reopened = IndexHistory::spawn(&db, datadir.path()).await.unwrap();
        assert_eq!(reopened.lineage(), &lineage);
        for (id, value) in &states {
            assert_eq!(reopened.state_at(*id).await.as_ref(), Some(value));
        }

        drop(reopened);
        db.put(&ROOT, &json!({ "index": { "n": "elsewhere" } }))
            .await
            .unwrap();
        let replaced = IndexHistory::spawn(&db, datadir.path()).await.unwrap();
        assert_ne!(replaced.lineage(), &lineage);
        assert_eq!(replaced.state_at(start + 3).await, None);
    }

    #[tokio::test]
    async fn history_is_private_after_creation_and_replacement() {
        let datadir = tempfile::tempdir().unwrap();
        let db = PatchDb::in_memory();
        let path = datadir.path().join(HISTORY_FILE);

        for replacing in [false, true] {
            if replacing {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
            let _history = IndexHistory::spawn(&db, datadir.path()).await.unwrap();
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
