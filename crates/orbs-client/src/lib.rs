//! Synchronous access to the local Orbs service.

use std::collections::BTreeMap;

pub use orbs;
pub mod wire;
use orbs::id::OrbId;
use orbs::planning::{ItemKey, PlanningBoard, PlanningChange};
use orbs::task::TaskStatus;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[cfg(unix)]
mod local;
#[cfg(unix)]
pub use local::{socket_path, store_dir, LocalClient};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Planning revision used for optimistic concurrency.
    pub revision: u64,
    pub board: PlanningBoard,
    pub stores: BTreeMap<String, u64>,
    pub cards: Vec<BoardCard>,
}

/// A historical board for offline display.
#[derive(Clone, Debug, PartialEq)]
pub struct CachedSnapshot {
    pub snapshot: Snapshot,
    pub saved_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BoardCard {
    #[serde(default = "orbs::planning::default_space")]
    pub space: String,
    pub key: ItemKey,
    pub title: String,
    pub status: TaskStatus,
    pub priority: u8,
    pub blocked: bool,
    pub parent_id: Option<OrbId>,
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("record version conflict: {0}")]
    RevisionConflict(String),
    #[error("operation ID conflict: {0}")]
    OperationConflict(String),
    /// The authority may have journaled the write before reporting a failure.
    #[error("{code}: {detail}")]
    Uncertain { code: String, detail: String },
    #[error("{code}: {detail}")]
    Rejected { code: String, detail: String },
    #[error("board transport failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid board JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("board protocol error: {0}")]
    Protocol(&'static str),
}

pub trait BoardClient: Send + Sync {
    /// # Errors
    /// Returns transport, protocol or authority errors.
    fn snapshot(&self) -> Result<Snapshot, ClientError>;

    /// Compare both revision domains, including stores attached or detached.
    /// A remote transport can replace this with a conditional request.
    ///
    /// # Errors
    /// Returns transport, protocol or authority errors.
    fn snapshot_if_changed(
        &self,
        revision: u64,
        stores: &BTreeMap<String, u64>,
    ) -> Result<Option<Snapshot>, ClientError> {
        let next = self.snapshot()?;
        Ok((revision != next.revision || stores != &next.stores).then_some(next))
    }

    /// Returns a historical snapshot if available, without contacting the supervisor.
    ///
    /// # Errors
    /// Returns errors reading or decoding the cache.
    fn cached_snapshot(&self) -> Result<Option<CachedSnapshot>, ClientError> {
        Ok(None)
    }

    /// Create unscheduled backlog work in one explicitly chosen store.
    ///
    /// # Errors
    /// Use the planning and store cursors from one snapshot. Reuse
    /// the entire request, including the operation ID, after uncertain delivery.
    fn create_backlog(
        &self,
        operation_id: Uuid,
        base_revision: u64,
        store_revision: u64,
        store: String,
        title: String,
        space: String,
    ) -> Result<ItemKey, ClientError>;

    /// Returns the accepted planning revision. Retry an uncertain outcome
    /// with the same operation ID, base revision and change.
    ///
    /// # Errors
    /// Returns conflicts, authority rejections, transport or protocol errors.
    fn change(
        &self,
        operation_id: Uuid,
        base_revision: u64,
        change: PlanningChange,
    ) -> Result<u64, ClientError>;
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::thread;

    fn exchange<T>(
        request: Value,
        response: Vec<u8>,
        call: impl FnOnce(&dyn BoardClient) -> T,
    ) -> T {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("board.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            assert!(line.ends_with('\n'));
            assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), request);
            stream.write_all(&response).unwrap();
        });
        let result = call(&LocalClient::new(path));
        server.join().unwrap();
        result
    }

    fn read(response: Vec<u8>) -> Result<Snapshot, ClientError> {
        exchange(json!({"type":"read_board_v1"}), response, |c| c.snapshot())
    }

    #[test]
    fn reads_flat_board_with_distinct_store_and_planning_revisions() {
        let reply = json!({
            "type":"board_v1", "revision":42, "board":PlanningBoard::default(),
            "stores":{"alpha":7}, "cards":[{
                "key":{"store":"alpha","orb_id":"orb-a"}, "title":"Ship\nit",
                "status":"pending","priority":2,"blocked":true,"parent_id":"orb-b"
            }]
        });
        let snapshot = read(format!("{reply}\n").into_bytes()).unwrap();
        assert_eq!(snapshot.revision, 42);
        assert_eq!(snapshot.stores["alpha"], 7);
        assert_eq!(snapshot.cards[0].space, "default");
        assert_eq!(snapshot.cards[0].title, "Ship\nit");
        assert!(snapshot.cards[0].blocked);
        assert_eq!(snapshot.cards[0].parent_id, Some(OrbId::from_raw("orb-b")));
    }

    #[test]
    fn matches_receipt_to_submitted_operation() {
        let id = Uuid::new_v4();
        let change = PlanningChange::StartSprint { id: "one".into() };
        let request = json!({"type":"change_planning", "operation_id":id,
                             "base_revision":4, "change":change});
        let submit = |receipt_id: Uuid| {
            let response = json!({"type":"accepted","receipt":{"revision":8,"operation":{
                "operation_id":receipt_id, "base_revision":4, "kind":"planning",
                "payload":{"change":change}
            }}});
            exchange(request.clone(), format!("{response}\n").into_bytes(), |c| {
                c.change(id, 4, change.clone())
            })
        };
        assert_eq!(submit(id).unwrap(), 8);
        assert!(matches!(
            submit(Uuid::new_v4()),
            Err(ClientError::Protocol(_))
        ));
    }

    #[test]
    fn preserves_rejections_without_retry() {
        let reject = |code: &str| {
            let reply = json!({"type":"rejected","code":code,"detail":"reason"});
            read(format!("{reply}\n").into_bytes()).unwrap_err()
        };
        assert!(matches!(
            reject("revision_conflict"),
            ClientError::RevisionConflict(_)
        ));
        assert!(matches!(
            reject("operation_conflict"),
            ClientError::OperationConflict(_)
        ));
        assert!(
            matches!(reject("unknown"), ClientError::Rejected { code, detail }
                         if code == "unknown" && detail == "reason")
        );
    }

    #[test]
    fn rejects_truncated_oversized_and_malformed_frames() {
        assert!(matches!(
            read(b"{}".to_vec()),
            Err(ClientError::Protocol(_))
        ));
        assert!(matches!(
            read(vec![b' '; local::MAX_FRAME + 1]),
            Err(ClientError::Protocol(_))
        ));
        assert!(matches!(read(b"{\n".to_vec()), Err(ClientError::Json(_))));
    }
}
