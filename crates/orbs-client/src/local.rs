use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use orbs::planning::{ItemKey, PlanningChange};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{BoardClient, CachedSnapshot, ClientError, Snapshot};

pub(super) const MAX_FRAME: usize = 16 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
const CACHE_FILE: &str = "board.json";
const MAX_CACHE: usize = MAX_FRAME + 64 * 1024;

#[must_use]
pub fn socket_path(home: &Path) -> PathBuf {
    home.join(".orbs/server.sock")
}

#[must_use]
pub fn store_dir(home: &Path, name: &str) -> PathBuf {
    let readable: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let hash = format!("{:x}", Sha256::digest(name.as_bytes()));
    home.join(".orbs/stores")
        .join(format!("{readable}-{}", &hash[..12]))
}

fn launch_server(home: &Path) -> std::io::Result<()> {
    let binary = std::env::current_exe()
        .ok()
        .map(|path| path.with_file_name("orbs-server"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("orbs-server"));
    let mut child = Command::new(&binary)
        .arg("--home")
        .arg(home)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            std::io::Error::new(
                error.kind(),
                format!("launch {}: {error}", binary.display()),
            )
        })?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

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
    EnsureStore {
        name: &'a str,
    },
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
    StoreReady,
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
    home: Option<PathBuf>,
    cache: Option<PathBuf>,
}

impl LocalClient {
    #[must_use]
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            home: None,
            cache: None,
        }
    }

    /// Start the per-user server on demand before sending a request.
    #[must_use]
    pub fn managed(home: &Path) -> Self {
        Self {
            home: Some(home.to_owned()),
            ..Self::new(socket_path(home))
        }
    }

    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    fn connect_with(
        &self,
        launch: impl FnOnce(&Path) -> std::io::Result<()>,
    ) -> std::io::Result<UnixStream> {
        let Some(home) = &self.home else {
            return UnixStream::connect(&self.socket);
        };
        let unavailable = |error: &std::io::Error| {
            matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            )
        };
        match UnixStream::connect(&self.socket) {
            Err(error) if unavailable(&error) => launch(home)?,
            result => return result,
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match UnixStream::connect(&self.socket) {
                Err(error) if unavailable(&error) && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                result => return result,
            }
        }
    }

    /// Ask the server to provision or attach an existing named store.
    pub fn ensure_store(&self, name: &str) -> Result<(), ClientError> {
        match self.request(&Request::EnsureStore { name })? {
            Response::StoreReady => Ok(()),
            _ => Err(ClientError::Protocol("expected store_ready")),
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

    /// Exchange one JSON line. The caller's response type handles server rejections.
    pub fn exchange<T: Serialize, R: serde::de::DeserializeOwned>(
        &self,
        request: &T,
    ) -> Result<R, ClientError> {
        let mut bytes = serde_json::to_vec(request)?;
        bytes.push(b'\n');
        if bytes.len() > MAX_FRAME {
            return Err(ClientError::Protocol("request exceeds 16 MiB"));
        }
        let mut stream = self.connect_with(launch_server)?;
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
        Ok(serde_json::from_slice(&frame)?)
    }

    fn request(&self, request: &Request<'_>) -> Result<Response, ClientError> {
        match self.exchange(request)? {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    #[test]
    fn managed_paths_match_project_state_keys() {
        let home = Path::new("/tmp/home");
        assert_eq!(socket_path(home), home.join(".orbs/server.sock"));
        assert_eq!(
            store_dir(home, "feature/a b"),
            home.join(".orbs/stores/feature_a_b-13250f2ab119")
        );
    }

    #[test]
    fn only_managed_clients_launch_for_missing_or_refused_sockets() {
        let home = tempfile::tempdir().unwrap();
        let socket = socket_path(home.path());
        fs::create_dir(socket.parent().unwrap()).unwrap();
        for refused in [false, true] {
            if refused {
                drop(UnixListener::bind(&socket).unwrap());
            }
            assert!(LocalClient::new(socket.clone())
                .connect_with(|_| panic!("explicit socket launched"))
                .is_err());
            let mut listener = None;
            LocalClient::managed(home.path())
                .connect_with(|path| {
                    assert_eq!(path, home.path());
                    if refused {
                        fs::rename(&socket, path.join("stale")).unwrap();
                    }
                    listener = Some(UnixListener::bind(&socket)?);
                    Ok(())
                })
                .unwrap();
            assert!(listener.is_some());
            if !refused {
                fs::rename(&socket, home.path().join("first")).unwrap();
            }
        }
    }

    #[test]
    fn ensure_store_requires_ready_reply() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join(".orbs")).unwrap();
        let listener = UnixListener::bind(socket_path(home.path())).unwrap();
        let server = std::thread::spawn(move || {
            for reply in ["store_ready", "board_unchanged_v1"] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&line).unwrap(),
                    serde_json::json!({"type":"ensure_store", "name":"feature/a b"})
                );
                writeln!(stream, "{}", serde_json::json!({"type":reply})).unwrap();
            }
        });
        let client = LocalClient::managed(home.path());
        client.ensure_store("feature/a b").unwrap();
        assert!(matches!(
            client.ensure_store("feature/a b"),
            Err(ClientError::Protocol(_))
        ));
        server.join().unwrap();
    }
}
