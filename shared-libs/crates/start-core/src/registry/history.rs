use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use patch_db::json_ptr::ROOT;
use patch_db::{DiffPatch, Dump, PatchDb, Revision};
use serde::{Deserialize, Serialize};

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

#[derive(Clone, Deserialize, Serialize)]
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
    records: VecDeque<(Record, usize)>,
    bytes: usize,
    file: Option<std::fs::File>,
    lines: usize,
}

fn root_hash(root: &Value) -> Result<String, Error> {
    let mut hasher = blake3::Hasher::new();
    serde_json::to_writer(&mut hasher, root).with_kind(ErrorKind::Serialization)?;
    Ok(hasher.finalize().to_hex().to_string())
}

fn read_history(path: &Path) -> Option<(Header, Vec<Record>)> {
    let mut lines = BufReader::new(std::fs::File::open(path).ok()?).lines();
    let header: Header = serde_json::from_str(&lines.next()?.ok()?).ok()?;
    let mut records: Vec<Record> = Vec::new();
    for line in lines {
        let Some(record) = line
            .ok()
            .and_then(|line| serde_json::from_str::<Record>(&line).ok())
        else {
            break;
        };
        if records.last().is_some_and(|last| last.id + 1 != record.id) {
            records.clear();
        }
        records.push(record);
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
                    .map_or((header.id, &header.root), |r| (r.id, &r.root))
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
            floor: records.first().map_or(dump.id, |r| r.id - 1),
            records: VecDeque::new(),
            bytes: 0,
            file: None,
            lines: 0,
        };
        for record in records {
            state.retain(record)?;
        }
        state.rewrite(&hash)?;
        Ok(state)
    }

    fn retain(&mut self, record: Record) -> Result<usize, Error> {
        let len = serde_json::to_vec(&record)
            .with_kind(ErrorKind::Serialization)?
            .len();
        self.records.push_back((record, len));
        self.bytes += len;
        while self.records.len() > RETAINED_REVISIONS || self.bytes > RETAINED_BYTES {
            let Some((dropped, len)) = self.records.pop_front() else {
                break;
            };
            self.bytes -= len;
            self.floor = dropped.id;
        }
        Ok(len)
    }

    fn rewrite(&mut self, hash: &str) -> Result<(), Error> {
        let path = &self.path;
        let tmp = &path.with_extension("tmp");
        let mut file = std::io::BufWriter::new(
            std::fs::File::create(&tmp)
                .with_ctx(|_| (ErrorKind::Filesystem, lazy_format!("create {tmp:?}")))?,
        );
        let mut write = |line: Vec<u8>| {
            file.write_all(&line)?;
            file.write_all(b"\n")
        };
        let header = Header {
            lineage: self.lineage.clone(),
            id: self.revision,
            root: hash.to_owned(),
        };
        write(serde_json::to_vec(&header).with_kind(ErrorKind::Serialization)?)
            .with_ctx(|_| (ErrorKind::Filesystem, lazy_format!("write {tmp:?}")))?;
        for (record, _) in &self.records {
            write(serde_json::to_vec(record).with_kind(ErrorKind::Serialization)?)
                .with_ctx(|_| (ErrorKind::Filesystem, lazy_format!("write {tmp:?}")))?;
        }
        let file = file
            .into_inner()
            .map_err(|e| e.into_error())
            .with_ctx(|_| (ErrorKind::Filesystem, lazy_format!("write {tmp:?}")))?;
        file.sync_all()
            .with_ctx(|_| (ErrorKind::Filesystem, lazy_format!("sync {tmp:?}")))?;
        std::fs::rename(tmp, path).with_ctx(|_| {
            (
                ErrorKind::Filesystem,
                lazy_format!("mv {tmp:?} -> {path:?}"),
            )
        })?;
        self.file = Some(
            std::fs::OpenOptions::new()
                .append(true)
                .open(path)
                .with_ctx(|_| (ErrorKind::Filesystem, lazy_format!("open {path:?}")))?,
        );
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
        self.retain(record)?;
        if self.lines >= 2 * self.records.len() + 64 {
            return self.rewrite(&hash);
        }
        let path = &self.path;
        let Some(file) = &mut self.file else {
            return Ok(());
        };
        file.write_all(&line)
            .with_ctx(|_| (ErrorKind::Filesystem, lazy_format!("write {path:?}")))?;
        self.lines += 1;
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
                let current = state.lock().unwrap().revision;
                if revision.id <= current {
                    continue;
                }
                let dump = (revision.id != current + 1).then_some(db.dump(&ROOT));
                let dump = match dump {
                    Some(dump) => Some(dump.await),
                    None => None,
                };
                let res = tokio::task::spawn_blocking(move || {
                    let mut state = state.lock().unwrap();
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
                        let mut state = state.lock().unwrap();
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

    /// The database as of revision `id`, while the retained history reaches back to it.
    pub fn state_at(&self, id: u64) -> Option<Value> {
        let state = self.state.lock().unwrap();
        if id < state.floor || id > state.revision {
            return None;
        }
        let mut root = state.root.clone();
        let inverses = state
            .records
            .iter()
            .rev()
            .take_while(|(r, _)| r.id > id)
            .map(|(r, _)| r.inverse.clone())
            .collect::<Vec<_>>();
        drop(state);
        for inverse in &inverses {
            patch_db::json_patch::patch(&mut root, inverse).ok()?;
        }
        Some(root)
    }
}

#[cfg(test)]
mod tests {
    use imbl_value::json;

    use super::*;

    async fn settled(history: &IndexHistory, id: u64) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while history.state.lock().unwrap().revision < id {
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
            assert_eq!(history.state_at(*id).as_ref(), Some(value));
        }
        assert_eq!(history.state_at(start - 1), None);
        assert_eq!(history.state_at(start + 4), None);

        drop(history);
        let reopened = IndexHistory::spawn(&db, datadir.path()).await.unwrap();
        assert_eq!(reopened.lineage(), &lineage);
        for (id, value) in &states {
            assert_eq!(reopened.state_at(*id).as_ref(), Some(value));
        }

        drop(reopened);
        db.put(&ROOT, &json!({ "index": { "n": "elsewhere" } }))
            .await
            .unwrap();
        let replaced = IndexHistory::spawn(&db, datadir.path()).await.unwrap();
        assert_ne!(replaced.lineage(), &lineage);
        assert_eq!(replaced.state_at(start + 3), None);
    }
}
