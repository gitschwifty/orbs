use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use orbs::planning::{ItemKey, PlanningChange};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{BoardClient, CachedSnapshot, ClientError, Snapshot};

pub(super) const MAX_FRAME: usize = 16 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
const CACHE_FILE: &str = "board.json";
const MAX_CACHE: usize = MAX_FRAME + 64 * 1024;

#[derive(Serialize, Deserialize)]
struct CacheEntry<T> {
    version: u32,
    socket: Vec<u8>,
    saved_at: chrono::DateTime<chrono::Utc>,
    snapshot: T,
}

fn private_metadata(path: &std::path::Path, directory: bool) -> Result<fs::Metadata, ClientError> {
    let metadata = fs::symlink_metadata(path)?;
    let expected = if directory {
        metadata.is_dir() && metadata.mode() & 0o7777 == 0o700
    } else {
        metadata.is_file() && metadata.mode() & 0o7777 == 0o600
    };
    if !expected {
        return Err(ClientError::Protocol(
            "unsafe snapshot cache path or permissions",
        ));
    }
    Ok(metadata)
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request<'a> {
    ReadBoardV1,
    ReadBoardIfChangedV1 {
        revision: u64,
        stores: &'a std::collections::BTreeMap<String, u64>,
    },
    CreateBacklogV1 {
        space: &'a str,
        operation_id: Uuid,
        base_revision: u64,
        store_revision: u64,
        store: &'a str,
        title: &'a str,
    },
    ChangePlanning {
        operation_id: Uuid,
        base_revision: u64,
        change: &'a PlanningChange,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Response {
    BoardV1(Snapshot),
    BoardUnchangedV1,
    BacklogCreatedV1 { operation_id: Uuid, key: ItemKey },
    Accepted { receipt: Receipt },
    Rejected { code: String, detail: String },
}

#[derive(Deserialize)]
struct Receipt {
    revision: u64,
    operation: Operation,
}

#[derive(Deserialize)]
struct Operation {
    operation_id: Uuid,
    base_revision: u64,
    kind: String,
    payload: Event,
}

#[derive(Deserialize)]
struct Event {
    change: PlanningChange,
}

/// Blocking Unix socket adapter. Each live call uses a fresh connection.
#[derive(Clone, Debug)]
pub struct LocalClient {
    socket: PathBuf,
    cache: Option<PathBuf>,
}

impl LocalClient {
    #[must_use]
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            cache: None,
        }
    }

    /// Enable best-effort snapshot persistence in a dedicated private directory.
    #[must_use]
    pub fn with_cache(mut self, directory: PathBuf) -> Self {
        self.cache = Some(directory);
        self
    }

    fn socket_key(&self) -> std::io::Result<Vec<u8>> {
        Ok(std::path::absolute(&self.socket)?
            .as_os_str()
            .as_bytes()
            .to_vec())
    }

    fn save_snapshot(&self, snapshot: &Snapshot) -> Result<(), ClientError> {
        let Some(directory) = &self.cache else {
            return Ok(());
        };
        let bytes = serde_json::to_vec(&CacheEntry {
            version: 1,
            socket: self.socket_key()?,
            saved_at: chrono::Utc::now(),
            snapshot,
        })?;
        if bytes.len() > MAX_CACHE {
            return Err(ClientError::Protocol("snapshot cache exceeds size limit"));
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        let parent = private_metadata(directory, true)?;
        let temporary = directory.join(format!(".{}.tmp", Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let result = (|| {
            if file.metadata()?.uid() != parent.uid() {
                return Err(ClientError::Protocol("unexpected snapshot cache owner"));
            }
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temporary, directory.join(CACHE_FILE))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    }

    fn load_snapshot(
        &self,
        directory: &std::path::Path,
    ) -> Result<Option<CachedSnapshot>, ClientError> {
        let parent = private_metadata(directory, true)?;
        let path = directory.join(CACHE_FILE);
        let metadata = private_metadata(&path, false)?;
        if metadata.uid() != parent.uid() {
            return Err(ClientError::Protocol("unexpected snapshot cache owner"));
        }
        let mut bytes = Vec::new();
        File::open(path)?
            .take((MAX_CACHE + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_CACHE {
            return Err(ClientError::Protocol("snapshot cache exceeds size limit"));
        }
        let entry: CacheEntry<Snapshot> = serde_json::from_slice(&bytes)?;
        if entry.version != 1 || entry.socket != self.socket_key()? {
            return Ok(None);
        }
        Ok(Some(CachedSnapshot {
            snapshot: entry.snapshot,
            saved_at: entry.saved_at,
        }))
    }

    fn request(&self, request: &Request<'_>) -> Result<Response, ClientError> {
        let mut bytes = serde_json::to_vec(request)?;
        bytes.push(b'\n');
        let mut stream = UnixStream::connect(&self.socket)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        stream.write_all(&bytes)?;

        let mut frame = Vec::new();
        BufReader::new(stream)
            .take((MAX_FRAME + 1) as u64)
            .read_until(b'\n', &mut frame)?;
        if frame.len() > MAX_FRAME {
            return Err(ClientError::Protocol("response exceeds 16 MiB"));
        }
        if !frame.ends_with(b"\n") {
            return Err(ClientError::Protocol("incomplete response"));
        }
        match serde_json::from_slice(&frame)? {
            Response::Rejected { code, detail } => Err(match code.as_str() {
                "invalid_request" if matches!(request, Request::ReadBoardV1) => {
                    ClientError::Protocol("the supervisor rejected read_board_v1. Use a version with board snapshot support")
                }
                "revision_conflict" => ClientError::RevisionConflict(detail),
                "operation_conflict" => ClientError::OperationConflict(detail),
                "planning_error" | "supervisor_error"
                    if matches!(request, Request::CreateBacklogV1 { .. } | Request::ChangePlanning { .. }) =>
                {
                    ClientError::Uncertain { code, detail }
                }
                _ => ClientError::Rejected { code, detail },
            }),
            response => Ok(response),
        }
    }
}

impl BoardClient for LocalClient {
    fn snapshot(&self) -> Result<Snapshot, ClientError> {
        match self.request(&Request::ReadBoardV1)? {
            Response::BoardV1(snapshot) => {
                let _ = self.save_snapshot(&snapshot);
                Ok(snapshot)
            }
            _ => Err(ClientError::Protocol("expected board_v1")),
        }
    }

    fn snapshot_if_changed(
        &self,
        revision: u64,
        stores: &std::collections::BTreeMap<String, u64>,
    ) -> Result<Option<Snapshot>, ClientError> {
        match self.request(&Request::ReadBoardIfChangedV1 { revision, stores }) {
            Ok(Response::BoardUnchangedV1) => Ok(None),
            Ok(Response::BoardV1(snapshot)) => {
                let _ = self.save_snapshot(&snapshot);
                Ok(Some(snapshot))
            }
            Ok(_) => Err(ClientError::Protocol("expected conditional board reply")),
            Err(ClientError::Rejected { code, .. }) if code == "invalid_request" => {
                self.snapshot().map(Some)
            }
            Err(error) => Err(error),
        }
    }

    fn cached_snapshot(&self) -> Result<Option<CachedSnapshot>, ClientError> {
        let Some(directory) = &self.cache else {
            return Ok(None);
        };
        match self.load_snapshot(directory) {
            Err(ClientError::Io(error)) if error.kind() == ErrorKind::NotFound => Ok(None),
            result => result,
        }
    }

    fn create_backlog(
        &self,
        operation_id: Uuid,
        base_revision: u64,
        store_revision: u64,
        store: String,
        title: String,
        space: String,
    ) -> Result<ItemKey, ClientError> {
        let response = self.request(&Request::CreateBacklogV1 {
            space: &space,
            operation_id,
            base_revision,
            store_revision,
            store: &store,
            title: &title,
        })?;
        match response {
            Response::BacklogCreatedV1 {
                operation_id: id,
                key,
            } if id == operation_id && key.store == store && !key.orb_id.as_str().is_empty() => {
                Ok(key)
            }
            _ => Err(ClientError::Protocol("mismatched backlog receipt")),
        }
    }

    fn change(
        &self,
        operation_id: Uuid,
        base_revision: u64,
        change: PlanningChange,
    ) -> Result<u64, ClientError> {
        let Response::Accepted { receipt } = self.request(&Request::ChangePlanning {
            operation_id,
            base_revision,
            change: &change,
        })?
        else {
            return Err(ClientError::Protocol("expected planning receipt"));
        };
        let op = receipt.operation;
        if op.operation_id != operation_id
            || op.base_revision != base_revision
            || op.kind != "planning"
            || op.payload.change != change
            || receipt.revision <= base_revision
        {
            return Err(ClientError::Protocol("mismatched planning receipt"));
        }
        Ok(receipt.revision)
    }
}
