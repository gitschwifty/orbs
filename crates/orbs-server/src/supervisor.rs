//! Local supervisor ownership primitives.
//!
//! Shared project state has one authoritative writer.  The owner is established
//! with an OS-held lease rather than a PID file, which is only diagnostic and
//! can be stale after a crash.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, Write};
use std::os::fd::AsRawFd;

use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use crate::journal::{OperationJournal, OperationJournalError};
use orbs::dep::{DepEdge, EdgeType};
use orbs::id::OrbId;
pub use orbs_client::wire::*;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as AsyncBufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex;

#[derive(Debug, Clone)]
pub struct ProjectEntry {
    pub name: String,
}
impl ProjectEntry {
    pub fn shared_state_dir(&self, home: &Path) -> PathBuf {
        orbs_client::store_dir(home, &self.name)
    }
}
trait MutationExt {
    fn shared_mutation(&self) -> Result<SharedStateMutation, StateProjectionError>;
    fn write_set(&self) -> Result<WriteSet, StateProjectionError>;
}
impl MutationExt for StateOperation {
    fn shared_mutation(&self) -> Result<SharedStateMutation, StateProjectionError> {
        serde_json::from_value(self.payload.clone()).map_err(|source| {
            StateProjectionError::InvalidMutation {
                operation_id: self.operation_id,
                kind: self.kind.clone(),
                source,
            }
        })
    }
    fn write_set(&self) -> Result<WriteSet, StateProjectionError> {
        let mut writes = WriteSet::default();
        writes.collect(self.shared_mutation()?);
        Ok(writes)
    }
}
/// Metadata written by the process that currently owns a project state lease.
///
/// This is diagnostic information only. The held file descriptor is the source
/// of authority, so callers must never infer that a listed PID may be killed or
/// that a lease may be stolen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectLeaseMetadata {
    pub project_id: String,
    pub pid: u32,
    pub epoch: u64,
}

/// Failures while acquiring or maintaining a project state writer lease.
#[derive(Debug, Error)]
pub enum ProjectLeaseError {
    #[error("failed to create shared state directory {path}: {source}")]
    CreateStateDir {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to open project state lease {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("project state is already owned ({path})")]
    Busy {
        path: PathBuf,
        owner: Option<ProjectLeaseMetadata>,
    },
    #[error("failed to lock project state lease {path}: {source}")]
    Lock {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to write project state lease metadata {path}: {source}")]
    WriteMetadata {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to serialize project state lease metadata {path}: {source}")]
    SerializeMetadata {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Failures while rebuilding the materialized JSONL state from the journal.
#[derive(Debug, Error)]
pub enum StateProjectionError {
    #[error("failed to read legacy orb projection: {0}")]
    ReadLegacyOrb(#[source] io::Error),
    #[error("failed to read legacy dependency projection: {0}")]
    ReadLegacy(String),
    #[error("operation {operation_id} has invalid {kind} mutation payload: {source}")]
    InvalidMutation {
        operation_id: uuid::Uuid,
        kind: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("failed to serialize materialized state record in {path}: {source}")]
    Serialize {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("failed to write materialized state record in {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("failed to read projection watermark {path}: {source}")]
    ReadWatermark {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("invalid projection watermark {path}: {source}")]
    ParseWatermark {
        path: PathBuf,
        #[source]
        source: std::num::ParseIntError,
    },
}

/// Failures exposed by the project state authority.
#[derive(Debug, Error)]
pub enum ProjectAuthorityError {
    #[error("invalid blocking dependency: {0}")]
    DependencyCycle(orbs::dep_store::DepError),
    #[error("supervisor is stopping")]
    Stopping,
    #[error(transparent)]
    Lease(#[from] ProjectLeaseError),
    #[error(transparent)]
    Journal(#[from] OperationJournalError),
    #[error(transparent)]
    Projection(#[from] StateProjectionError),
    #[error("operation {operation_id} is based on revision {base_revision}, but current revision is {current_revision}")]
    RevisionConflict {
        operation_id: uuid::Uuid,
        base_revision: u64,
        current_revision: u64,
    },
}

#[derive(Debug)]
pub struct ProjectStateLease {
    file: File,
    path: PathBuf,
    metadata: ProjectLeaseMetadata,
}

/// A short-lived exclusive lease for a standalone CLI mutation.
///
/// Shared-state projects always submit mutations to the daemon's authoritative
/// writer. This lease covers the remaining local-store case: it is held across
/// a whole mutating `orb` command so two CLI processes cannot interleave their
/// read/modify/write sequences or append competing JSONL projections.
#[derive(Debug)]
pub struct LocalMutationLease {
    file: File,
    path: PathBuf,
}

impl LocalMutationLease {
    /// Acquires the standalone mutation lease without waiting.
    pub fn try_acquire(state_dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(state_dir)?;
        let path = state_dir.join("cli-mutation.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::WouldBlock {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!(
                        "project state is being modified by another CLI ({}) — retry when it finishes",
                        path.display()
                    ),
                ));
            }
            return Err(error);
        }
        Ok(Self { file, path })
    }

    /// Returns the lock path for diagnostics and tests.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for LocalMutationLease {
    fn drop(&mut self) {
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

type EdgeKey = (OrbId, OrbId, EdgeType);

#[derive(Default)]
struct WriteSet {
    orbs: Vec<OrbId>,
    edges: HashMap<EdgeKey, DepEdge>,
}

impl WriteSet {
    fn collect(&mut self, mutation: SharedStateMutation) {
        match mutation {
            SharedStateMutation::UpsertOrb { orb } | SharedStateMutation::ResetOrb { orb, .. } => {
                self.orbs.push(orb.id);
            }
            SharedStateMutation::UpsertDependency { edge } => {
                self.edges
                    .insert((edge.from.clone(), edge.to.clone(), edge.edge_type), edge);
            }
            SharedStateMutation::Batch { mutations } => {
                for child in mutations {
                    self.collect(child);
                }
            }
        }
    }
}

#[derive(Debug)]
pub struct ProjectStateAuthority {
    project: ProjectEntry,
    state_dir: PathBuf,
    lease: ProjectStateLease,
    journal: OperationJournal,
    orb_versions: HashMap<OrbId, u64>,
    // Retain tombstones so a stale upsert cannot resurrect a removed edge.
    edge_versions: HashMap<EdgeKey, (u64, DepEdge)>,
}

/// The project registry owned by one user-level supervisor process.
pub struct LocalSupervisor {
    planning: Option<crate::planning::State>,
    home: PathBuf,
    next_epoch: u64,
    projects: HashMap<String, ProjectStateAuthority>,
}
/// Result of an idempotent project attachment request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachOutcome {
    Attached,
    AlreadyAttached,
}
/// Serves newline-delimited JSON supervisor requests on a local Unix socket.
pub async fn serve_local_socket(
    listener: UnixListener,
    supervisor: Arc<Mutex<LocalSupervisor>>,
) -> io::Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let supervisor = Arc::clone(&supervisor);
        tokio::spawn(async move {
            if let Err(error) = serve_connection(stream, supervisor).await {
                tracing::warn!(%error, "supervisor client connection failed");
            }
        });
    }
}

async fn serve_connection(
    stream: UnixStream,
    supervisor: Arc<Mutex<LocalSupervisor>>,
) -> io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    use tokio::io::AsyncReadExt;
    const MAX: usize = 16 * 1024 * 1024;
    let mut bytes = Vec::new();
    let mut input = AsyncBufReader::new(reader).take((MAX + 1) as u64);
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        input.read_until(b'\n', &mut bytes),
    )
    .await??;
    if bytes.len() > MAX || !bytes.ends_with(b"\n") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid Orbs frame",
        ));
    }
    let response = match serde_json::from_slice::<SupervisorRequest>(&bytes) {
        Ok(request) => {
            tokio::task::spawn_blocking(move || supervisor.blocking_lock().handle(request))
                .await
                .map_err(io::Error::other)?
        }
        Err(error) => SupervisorResponse::Rejected {
            code: "invalid_request".into(),
            detail: error.to_string(),
        },
    };
    let mut encoded = serde_json::to_vec(&response).map_err(io::Error::other)?;
    encoded.push(b'\n');
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        writer.write_all(&encoded),
    )
    .await??;
    Ok(())
}

impl LocalSupervisor {
    /// Creates an empty local supervisor registry rooted at this user's home.
    #[must_use]
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            next_epoch: 1,
            planning: None,
            projects: HashMap::new(),
        }
    }
    /// Restore every store independently of any execution client.
    pub fn open(home: PathBuf) -> anyhow::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let root = home.join(".orbs");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
        let mut service = Self::new(home);
        let db = service.catalog()?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS stores (name TEXT PRIMARY KEY NOT NULL)")?;
        let mut stmt = db.prepare("SELECT name FROM stores ORDER BY name")?;
        for name in stmt.query_map([], |row| row.get::<_, String>(0))? {
            service.attach(ProjectEntry { name: name? })?;
        }
        service.ensure_store("local")?;
        Ok(service)
    }
    fn catalog(&self) -> rusqlite::Result<rusqlite::Connection> {
        rusqlite::Connection::open(self.home.join(".orbs/catalog.sqlite3"))
    }
    pub fn ensure_store(&mut self, name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            !name.trim().is_empty() && name.len() <= 180 && !name.chars().any(char::is_control),
            "invalid store name"
        );
        if self.projects.contains_key(name) {
            return Ok(());
        }
        self.catalog()?
            .execute("INSERT OR IGNORE INTO stores(name) VALUES (?1)", [name])?;
        self.attach(ProjectEntry { name: name.into() })?;
        Ok(())
    }
    /// Idempotently attaches a project and acquires its writer lease.
    pub fn attach(
        &mut self,
        project: ProjectEntry,
    ) -> Result<AttachOutcome, ProjectAuthorityError> {
        if self.projects.contains_key(&project.name) {
            return Ok(AttachOutcome::AlreadyAttached);
        }
        let authority =
            ProjectStateAuthority::attach(&self.home, project.clone(), self.next_epoch)?;
        self.next_epoch += 1;
        self.projects.insert(project.name, authority);
        Ok(AttachOutcome::Attached)
    }

    /// Detaches a project and releases its writer lease.
    pub fn detach(&mut self, project_name: &str) -> Option<ProjectStateAuthority> {
        let detached = self.projects.remove(project_name);
        if let Some(authority) = &detached {
            tracing::info!(
                project = project_name,
                state_dir = %authority.state_dir().display(),
                "shared supervisor project detached"
            );
        }
        detached
    }

    /// Returns an attached project authority by registered project name.
    pub fn project(&self, project_name: &str) -> Option<&ProjectStateAuthority> {
        self.projects.get(project_name)
    }

    /// Returns mutable access to an attached project authority for supervisor
    /// startup recovery and migration work.
    pub fn project_mut(&mut self, project_name: &str) -> Option<&mut ProjectStateAuthority> {
        self.projects.get_mut(project_name)
    }

    pub(crate) fn attached_projects(
        &self,
    ) -> impl Iterator<Item = (&String, &ProjectStateAuthority)> {
        self.projects.iter()
    }

    /// Handles one typed supervisor request synchronously.
    pub fn handle(&mut self, request: SupervisorRequest) -> SupervisorResponse {
        match request {
            SupervisorRequest::EnsureStore { name } => match self.ensure_store(&name) {
                Ok(()) => SupervisorResponse::StoreReady,
                Err(e) => SupervisorResponse::Rejected {
                    code: "store_error".into(),
                    detail: e.to_string(),
                },
            },
            SupervisorRequest::ImportStore { name, mutations } => {
                let Some(store) = self.project_mut(&name) else {
                    return SupervisorResponse::Rejected {
                        code: "project_not_attached".into(),
                        detail: name,
                    };
                };
                if store.revision() != 0 || mutations.is_empty() {
                    return SupervisorResponse::Imported { count: 0 };
                }
                let count = mutations.len();
                match store.accept(StateOperation::mutation(
                    uuid::Uuid::new_v4(),
                    0,
                    SharedStateMutation::Batch { mutations },
                )) {
                    Ok(_) => SupervisorResponse::Imported { count },
                    Err(e) => rejected(&e),
                }
            }
            SupervisorRequest::ReadPlanning
            | SupervisorRequest::CreateBacklogV1 { .. }
            | SupervisorRequest::ReadBoardV1
            | SupervisorRequest::ReadBoardIfChangedV1 { .. }
            | SupervisorRequest::ChangePlanning { .. } => {
                let result = (|| -> anyhow::Result<_> {
                    if matches!(
                        request,
                        SupervisorRequest::ReadBoardV1
                            | SupervisorRequest::ReadBoardIfChangedV1 { .. }
                    ) {
                        for store in self.projects.values_mut() {
                            store.project_pending_operations()?;
                        }
                    }
                    let mut state = match self.planning.take() {
                        Some(current) => current,
                        None => crate::planning::State::open(&self.home)?,
                    };
                    let response = crate::planning::handle(self, &mut state, request)?;
                    self.planning = Some(state);
                    Ok(response)
                })();
                result.unwrap_or_else(|error| SupervisorResponse::Rejected {
                    code: "planning_error".into(),
                    detail: error.to_string(),
                })
            }
            SupervisorRequest::Status { project_name } => {
                self.project_mut(&project_name).map_or_else(
                    || SupervisorResponse::Rejected {
                        code: "project_not_attached".into(),
                        detail: project_name,
                    },
                    |authority| match authority.project_pending_operations() {
                        Ok(()) => SupervisorResponse::Status {
                            revision: authority.revision(),
                        },
                        Err(error) => rejected(&error.into()),
                    },
                )
            }
            SupervisorRequest::Mutate {
                project_name,
                operation,
            } => match self.projects.get_mut(&project_name) {
                Some(authority) => match authority.accept(operation) {
                    Ok(receipt) => SupervisorResponse::Accepted { receipt },
                    Err(error) => rejected(&error),
                },
                None => SupervisorResponse::Rejected {
                    code: "project_not_attached".into(),
                    detail: project_name,
                },
            },
        }
    }

    /// Returns the number of currently attached projects.
    #[must_use]
    pub fn project_count(&self) -> usize {
        self.projects.len()
    }
}

pub(crate) fn rejected(error: &ProjectAuthorityError) -> SupervisorResponse {
    let code = match error {
        ProjectAuthorityError::Stopping => "supervisor_stopping",
        ProjectAuthorityError::Journal(OperationJournalError::OperationMismatch(_)) => {
            "operation_mismatch"
        }
        ProjectAuthorityError::DependencyCycle(_) => "dependency_cycle",
        ProjectAuthorityError::RevisionConflict { .. } => "revision_conflict",
        ProjectAuthorityError::Lease(ProjectLeaseError::Busy { .. }) => "project_busy",
        ProjectAuthorityError::Lease(_)
        | ProjectAuthorityError::Journal(_)
        | ProjectAuthorityError::Projection(_) => "supervisor_error",
    };
    SupervisorResponse::Rejected {
        code: code.into(),
        detail: error.to_string(),
    }
}

impl ProjectStateAuthority {
    /// Attaches a registered project to the local supervisor.
    ///
    /// The caller supplies a monotonically increasing supervisor epoch. The
    /// epoch is diagnostic; exclusive lease ownership remains authoritative.
    pub fn attach(
        home: &Path,
        project: ProjectEntry,
        epoch: u64,
    ) -> Result<Self, ProjectAuthorityError> {
        let state_dir = project.shared_state_dir(home);
        let lease = ProjectStateLease::try_acquire(
            &state_dir,
            ProjectLeaseMetadata {
                project_id: project.name.clone(),
                pid: std::process::id(),
                epoch,
            },
        )?;
        let journal = OperationJournal::open(&state_dir)?;
        let mut authority = Self {
            project,
            state_dir,
            lease,
            journal,
            orb_versions: HashMap::new(),
            edge_versions: HashMap::new(),
        };
        for receipt in authority.journal.receipts_after(0) {
            authority.record_versions(receipt.operation.write_set()?, receipt.revision);
        }
        authority.project_pending_operations()?;
        Ok(authority)
    }

    /// Returns the registered project attached to this authority.
    pub fn project(&self) -> &ProjectEntry {
        &self.project
    }

    /// Returns the authority's user-local state directory.
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Returns the exclusive writer lease held for this project.
    pub fn lease(&self) -> &ProjectStateLease {
        &self.lease
    }

    /// Returns the currently durable state revision.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.journal.revision()
    }

    pub(crate) fn orb_version(&self, id: &OrbId) -> u64 {
        self.orb_versions.get(id).copied().unwrap_or(0)
    }

    fn record_versions(&mut self, writes: WriteSet, revision: u64) {
        for id in writes.orbs {
            self.orb_versions.insert(id, revision);
        }
        for (key, edge) in writes.edges {
            self.edge_versions.insert(key, (revision, edge));
        }
    }

    fn validate_dependencies(&self, writes: &WriteSet) -> Result<(), ProjectAuthorityError> {
        let mut added = writes
            .edges
            .values()
            .filter(|edge| edge.edge_type.is_blocking() && !edge.is_removed())
            .peekable();
        if added.peek().is_none() {
            return Ok(());
        }
        // Evaluate final batch contents against the latest committed graph,
        // including removals and other additions in the same operation.
        let mut active: Vec<_> = self
            .edge_versions
            .iter()
            .filter(|(key, (_, edge))| {
                !writes.edges.contains_key(*key)
                    && edge.edge_type.is_blocking()
                    && !edge.is_removed()
            })
            .map(|(_, (_, edge))| edge.clone())
            .collect();
        for edge in added {
            orbs::dep_store::detect_cycle_with_new_edge(&active, edge)
                .map_err(ProjectAuthorityError::DependencyCycle)?;
            active.push(edge.clone());
        }
        Ok(())
    }

    /// Accepts a new operation once, rejecting stale state-dependent writes.
    pub fn accept(
        &mut self,
        operation: StateOperation,
    ) -> Result<StateReceipt, ProjectAuthorityError> {
        if self.journal.receipt(&operation.operation_id).is_some() {
            let receipt = self.journal.accept(operation)?;
            self.project_pending_operations()?;
            return Ok(receipt);
        }
        let writes = operation.write_set()?;
        let current_revision = self.journal.revision();
        let base = operation.base_revision;
        if base > current_revision
            || writes.orbs.iter().any(|id| self.orb_version(id) > base)
            || writes.edges.keys().any(|key| {
                self.edge_versions
                    .get(key)
                    .is_some_and(|(revision, _)| *revision > base)
            })
        {
            return Err(ProjectAuthorityError::RevisionConflict {
                operation_id: operation.operation_id,
                base_revision: base,
                current_revision,
            });
        }
        self.validate_dependencies(&writes)?;
        let receipt = self.journal.accept(operation)?;
        // The WAL is authoritative even if projecting this receipt fails.
        self.record_versions(writes, receipt.revision);
        self.project_pending_operations()?;
        Ok(receipt)
    }

    pub(crate) fn receipt(&self, id: &uuid::Uuid) -> Option<&StateReceipt> {
        self.journal.receipt(id)
    }

    pub(crate) fn project_pending_operations(&mut self) -> Result<(), StateProjectionError> {
        let mut applied_revision = StateProjection::applied_revision(&self.state_dir)?;
        if (!self.orb_versions.is_empty() && !self.state_dir.join("orbs.jsonl").exists())
            || (!self.edge_versions.is_empty() && !self.state_dir.join("deps.jsonl").exists())
        {
            applied_revision = 0;
        }
        if applied_revision > self.journal.revision() {
            tracing::warn!(
                applied_revision,
                journal_revision = self.journal.revision(),
                "projection watermark exceeds journal; replaying from the beginning"
            );
            applied_revision = 0;
        }
        for receipt in self.journal.receipts_after(applied_revision) {
            StateProjection::apply(&self.state_dir, &receipt)?;
        }
        Ok(())
    }

    /// Imports an existing isolated `.orbs` projection exactly once.
    ///
    /// Migration is deliberately allowed only before this authority has
    /// accepted any operation. All imported latest-value records enter the
    /// journal as one batch, so replay can finish an interrupted projection
    /// without mistaking a partially imported graph for a completed import.
    pub fn import_legacy_projection(
        &mut self,
        legacy_dir: &Path,
    ) -> Result<usize, ProjectAuthorityError> {
        if self.revision() != 0 {
            return Ok(0);
        }
        let orbs = orbs::orb_store::OrbStore::new(legacy_dir.join("orbs.jsonl"))
            .load_all_including_tombstoned()
            .map_err(StateProjectionError::ReadLegacyOrb)?;
        let edges = orbs::dep_store::DepStore::new(legacy_dir.join("deps.jsonl"))
            .all_edges()
            .map_err(|error| StateProjectionError::ReadLegacy(error.to_string()))?;
        let mutations: Vec<_> = orbs
            .into_iter()
            .map(|orb| SharedStateMutation::UpsertOrb { orb })
            .chain(
                edges
                    .into_iter()
                    .map(|edge| SharedStateMutation::UpsertDependency { edge }),
            )
            .collect();
        let imported = mutations.len();
        if imported != 0 {
            self.accept(StateOperation::mutation(
                uuid::Uuid::new_v4(),
                self.revision(),
                SharedStateMutation::Batch { mutations },
            ))?;
        }
        Ok(imported)
    }
}

/// Materializes journal entries into the legacy JSONL files.
///
/// The projection watermark advances only after an individual record is
/// flushed. A crash between the record and watermark writes repeats a complete
/// latest-value record, which is semantically idempotent under the JSONL
/// stores' normal replay rules. A crash cannot advance the watermark ahead of
/// durable state.
#[derive(Debug, Default)]
struct StateProjection;

impl StateProjection {
    fn watermark_path(state_dir: &Path) -> PathBuf {
        state_dir.join("projection-revision")
    }

    fn applied_revision(state_dir: &Path) -> Result<u64, StateProjectionError> {
        let path = Self::watermark_path(state_dir);
        match std::fs::read_to_string(&path) {
            Ok(value) => match value.trim().parse() {
                Ok(revision) => Ok(revision),
                Err(source) => {
                    tracing::warn!(path = %path.display(), %source, "invalid projection watermark; replaying journal from the beginning");
                    Ok(0)
                }
            },
            Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(source) if source.kind() == io::ErrorKind::InvalidData => {
                tracing::warn!(path = %path.display(), %source, "unreadable projection watermark; replaying journal from the beginning");
                Ok(0)
            }
            Err(source) => Err(StateProjectionError::ReadWatermark { path, source }),
        }
    }

    fn apply(state_dir: &Path, receipt: &StateReceipt) -> Result<(), StateProjectionError> {
        Self::apply_mutation(state_dir, receipt.operation.shared_mutation()?)?;
        // Newly created projection files must be discoverable durably before
        // publishing a watermark that says their records have been applied.
        File::open(state_dir)
            .and_then(|directory| directory.sync_all())
            .map_err(|source| StateProjectionError::Write {
                path: state_dir.to_path_buf(),
                source,
            })?;
        Self::write_watermark(state_dir, receipt.revision)
    }

    fn write_watermark(state_dir: &Path, revision: u64) -> Result<(), StateProjectionError> {
        let path = Self::watermark_path(state_dir);
        // A fixed staging path is safe under the exclusive writer lease. A
        // crashed replacement leaves only a disposable staging file, which the
        // next replacement overwrites without damaging the current watermark.
        let staging_path = state_dir.join("projection-revision.pending");
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&staging_path)
            .map_err(|source| StateProjectionError::Write {
                path: path.clone(),
                source,
            })?;
        file.write_all(revision.to_string().as_bytes())
            .and_then(|()| file.write_all(b"\n"))
            .and_then(|()| file.sync_all())
            .and_then(|()| std::fs::rename(&staging_path, &path))
            .and_then(|()| File::open(state_dir)?.sync_all())
            .map_err(|source| StateProjectionError::Write { path, source })
    }

    fn apply_mutation(
        state_dir: &Path,
        mutation: SharedStateMutation,
    ) -> Result<(), StateProjectionError> {
        match mutation {
            SharedStateMutation::UpsertOrb { orb } => {
                append_materialized(&state_dir.join("orbs.jsonl"), &orb)?;
            }
            SharedStateMutation::ResetOrb { orb, event } => {
                orbs::reset::persist_reset(state_dir, &orb, &event).map_err(|source| {
                    StateProjectionError::Write {
                        path: state_dir.to_path_buf(),
                        source,
                    }
                })?;
            }
            SharedStateMutation::UpsertDependency { edge } => {
                append_materialized(&state_dir.join("deps.jsonl"), &edge)?;
            }
            SharedStateMutation::Batch { mutations } => {
                for mutation in mutations {
                    Self::apply_mutation(state_dir, mutation)?;
                }
            }
        }
        Ok(())
    }
}

fn append_materialized<T: Serialize>(path: &Path, value: &T) -> Result<(), StateProjectionError> {
    let row = serde_json::to_vec(value).map_err(|source| StateProjectionError::Serialize {
        path: path.to_path_buf(),
        source,
    })?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|source| StateProjectionError::Write {
            path: path.to_path_buf(),
            source,
        })?;
    file.write_all(&row)
        .and_then(|()| file.write_all(b"\n"))
        .and_then(|()| file.sync_data())
        .map_err(|source| StateProjectionError::Write {
            path: path.to_path_buf(),
            source,
        })
}

impl ProjectStateLease {
    /// Acquires the exclusive writer lease for `state_home`.
    ///
    /// The lock is non-blocking so a second supervisor can report a typed busy
    /// condition immediately instead of hanging during startup.
    pub fn try_acquire(
        state_home: &Path,
        metadata: ProjectLeaseMetadata,
    ) -> Result<Self, ProjectLeaseError> {
        std::fs::create_dir_all(state_home).map_err(|source| {
            ProjectLeaseError::CreateStateDir {
                path: state_home.to_path_buf(),
                source,
            }
        })?;
        let path = state_home.join("supervisor.lock");
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|source| ProjectLeaseError::Open {
                path: path.clone(),
                source,
            })?;

        let lock_result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if lock_result != 0 {
            let source = io::Error::last_os_error();
            if matches!(source.kind(), io::ErrorKind::WouldBlock) {
                return Err(ProjectLeaseError::Busy {
                    path,
                    owner: read_metadata(&mut file),
                });
            }
            return Err(ProjectLeaseError::Lock { path, source });
        }

        write_metadata(&mut file, &path, &metadata)?;
        Ok(Self {
            file,
            path,
            metadata,
        })
    }

    /// Returns the path of the held lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns this lease's diagnostic ownership metadata.
    pub fn metadata(&self) -> &ProjectLeaseMetadata {
        &self.metadata
    }
}

impl Drop for ProjectStateLease {
    fn drop(&mut self) {
        // Releasing an already-released advisory lock is harmless. Drop cannot
        // report failures, and process exit releases the lock as a backstop.
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn read_metadata(file: &mut File) -> Option<ProjectLeaseMetadata> {
    file.rewind().ok()?;
    serde_json::from_reader(file).ok()
}

fn write_metadata(
    file: &mut File,
    path: &Path,
    metadata: &ProjectLeaseMetadata,
) -> Result<(), ProjectLeaseError> {
    let encoded =
        serde_json::to_vec(metadata).map_err(|source| ProjectLeaseError::SerializeMetadata {
            path: path.to_path_buf(),
            source,
        })?;
    file.set_len(0)
        .and_then(|()| file.rewind())
        .and_then(|()| file.write_all(&encoded))
        .and_then(|()| file.sync_all())
        .map_err(|source| ProjectLeaseError::WriteMetadata {
            path: path.to_path_buf(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use orbs::{dep_store::DepStore, orb::Orb, orb_store::OrbStore};
    #[test]
    fn reset_projection_replay_preserves_audit_identity_and_diagnostics() {
        let dir = tempfile::tempdir().unwrap();
        let store = OrbStore::new(dir.path().join("orbs.jsonl"));
        let mut orb = Orb::new("Failed", "specification");
        orb.status = Some(orbs::orb::OrbStatus::Failed);
        orb.result = Some("setup failure".into());
        store.append(&orb).unwrap();
        let mut reset = orb.clone();
        reset.status = Some(orbs::orb::OrbStatus::Pending);
        let event = orbs::audit::AuditEvent::new(
            orb.id.clone(),
            orbs::audit::EventType::StatusChanged,
            "reset",
            orb.result.clone(),
        );
        let mutation = SharedStateMutation::ResetOrb { orb: reset, event };
        StateProjection::apply_mutation(dir.path(), mutation.clone()).unwrap();
        StateProjection::apply_mutation(dir.path(), mutation).unwrap();
        let events = orbs::audit_store::AuditStore::new(dir.path().join("events.jsonl"))
            .events_for_orb(&orb.id)
            .unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0]
            .details
            .as_ref()
            .unwrap()
            .contains("setup failure"));
        assert_eq!(
            store.load_by_id(&orb.id).unwrap().unwrap().status,
            Some(orbs::orb::OrbStatus::Pending)
        );
    }

    fn metadata(project_id: &str, epoch: u64) -> ProjectLeaseMetadata {
        ProjectLeaseMetadata {
            project_id: project_id.into(),
            pid: std::process::id(),
            epoch,
        }
    }

    fn project(name: &str) -> ProjectEntry {
        ProjectEntry { name: name.into() }
    }
    fn operation(id: uuid::Uuid) -> StateOperation {
        StateOperation::mutation(
            id,
            0,
            SharedStateMutation::UpsertOrb {
                orb: Orb::new("example", "example description"),
            },
        )
    }

    #[test]
    fn backlog_create_is_one_store_write_and_idempotent() {
        let home = tempfile::tempdir().unwrap();
        let mut supervisor = LocalSupervisor::new(home.path().to_path_buf());
        supervisor.attach(project("alpha")).unwrap();
        let operation_id = uuid::Uuid::new_v4();
        let request = |title: &str| SupervisorRequest::CreateBacklogV1 {
            space: "default".into(),
            operation_id,
            base_revision: 0,
            store_revision: 0,
            store: "alpha".into(),
            title: title.into(),
        };
        let result = supervisor.handle(request("task"));
        let SupervisorResponse::BacklogCreatedV1 { key, .. } = &result else {
            panic!("{result:?}");
        };
        let board = crate::planning::load_board(home.path()).unwrap();
        assert!(board.items.is_empty());
        assert!(!board.execution_allowed("alpha", &key.orb_id));
        assert_eq!(supervisor.handle(request("task")), result);
        assert!(
            matches!(supervisor.handle(request("changed")), SupervisorResponse::Rejected { code, .. } if code == "operation_conflict")
        );
        assert_eq!(supervisor.project("alpha").unwrap().revision(), 1);
    }

    #[test]
    fn project_state_lease_rejects_a_second_writer() {
        let directory = tempfile::tempdir().unwrap();
        let first = ProjectStateLease::try_acquire(directory.path(), metadata("demo", 1)).unwrap();

        let error = ProjectStateLease::try_acquire(directory.path(), metadata("demo", 2))
            .expect_err("a second supervisor must not acquire the same project state");

        match error {
            ProjectLeaseError::Busy { owner, .. } => {
                assert_eq!(owner, Some(metadata("demo", 1)));
            }
            other => panic!("expected busy lease error, got {other:?}"),
        }
        assert!(first.path().ends_with("supervisor.lock"));
    }

    #[test]
    fn project_state_lease_is_available_after_owner_drops() {
        let directory = tempfile::tempdir().unwrap();
        let first = ProjectStateLease::try_acquire(directory.path(), metadata("demo", 1)).unwrap();
        drop(first);

        let second = ProjectStateLease::try_acquire(directory.path(), metadata("demo", 2)).unwrap();
        assert_eq!(second.metadata(), &metadata("demo", 2));
    }

    #[test]
    fn local_mutation_lease_rejects_a_concurrent_cli_writer() {
        let directory = tempfile::tempdir().unwrap();
        let first = LocalMutationLease::try_acquire(directory.path()).unwrap();
        let error = LocalMutationLease::try_acquire(directory.path()).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(error.to_string().contains("another CLI"));
        assert!(first.path().ends_with("cli-mutation.lock"));
    }

    #[test]
    fn project_authority_owns_the_registered_projects_local_state_home() {
        let home = tempfile::tempdir().unwrap();
        let authority = ProjectStateAuthority::attach(home.path(), project("alpha"), 7).unwrap();

        assert_eq!(authority.project().name, "alpha");
        assert_eq!(
            authority.state_dir(),
            home.path().join(".orbs/stores/alpha-8ed3f6ad685b")
        );
        assert_eq!(authority.lease().metadata(), &metadata("alpha", 7));
    }

    #[test]
    fn project_authority_rejects_a_second_supervisor_for_one_project() {
        let home = tempfile::tempdir().unwrap();
        let first = ProjectStateAuthority::attach(home.path(), project("alpha"), 1).unwrap();

        let error = ProjectStateAuthority::attach(home.path(), project("alpha"), 2)
            .expect_err("the project already has an authoritative writer");

        assert!(matches!(
            error,
            ProjectAuthorityError::Lease(ProjectLeaseError::Busy { .. })
        ));
        drop(first);
    }

    #[test]
    fn local_supervisor_attaches_multiple_projects_and_deduplicates_retries() {
        let home = tempfile::tempdir().unwrap();
        let mut supervisor = LocalSupervisor::new(home.path().to_path_buf());

        assert_eq!(
            supervisor.attach(project("alpha")).unwrap(),
            AttachOutcome::Attached
        );
        assert_eq!(
            supervisor.attach(project("beta")).unwrap(),
            AttachOutcome::Attached
        );
        assert_eq!(
            supervisor.attach(project("alpha")).unwrap(),
            AttachOutcome::AlreadyAttached
        );
        assert_eq!(supervisor.project_count(), 2);
        assert_eq!(
            supervisor.project("beta").unwrap().lease().metadata().epoch,
            2
        );

        drop(supervisor.detach("alpha"));
        assert_eq!(supervisor.project_count(), 1);
        assert!(supervisor.project("alpha").is_none());
    }

    #[test]
    fn operation_journal_deduplicates_retries_and_replays_revisions() {
        let state_dir = tempfile::tempdir().unwrap();
        let first_id = uuid::Uuid::new_v4();
        let second_id = uuid::Uuid::new_v4();
        let mut journal = OperationJournal::open(state_dir.path()).unwrap();

        let first = journal.accept(operation(first_id)).unwrap();
        let retry = journal.accept(first.operation.clone()).unwrap();
        let mut changed = first.operation.clone();
        changed.base_revision = 1;
        assert!(journal.accept(changed).is_err());
        let second = journal.accept(operation(second_id)).unwrap();

        assert_eq!(first.revision, 1);
        assert_eq!(retry, first);
        assert_eq!(second.revision, 2);

        let reopened = OperationJournal::open(state_dir.path()).unwrap();
        assert_eq!(reopened.revision(), 2);
    }

    #[test]
    fn project_authority_rejects_stale_operations_but_replays_a_retry() {
        let home = tempfile::tempdir().unwrap();
        let mut authority =
            ProjectStateAuthority::attach(home.path(), project("alpha"), 1).unwrap();
        let accepted = authority.accept(operation(uuid::Uuid::new_v4())).unwrap();

        let mut stale = accepted.operation.clone();
        stale.operation_id = uuid::Uuid::new_v4();
        let stale = authority.accept(stale).unwrap_err();
        assert!(matches!(
            stale,
            ProjectAuthorityError::RevisionConflict {
                current_revision: 1,
                ..
            }
        ));
        let mut changed = accepted.operation.clone();
        changed.base_revision = 1;
        assert!(authority.accept(changed).is_err());
        assert_eq!(authority.accept(accepted.operation).unwrap().revision, 1);
        let mut future = operation(uuid::Uuid::new_v4());
        future.base_revision = 2;
        assert!(matches!(
            authority.accept(future),
            Err(ProjectAuthorityError::RevisionConflict { .. })
        ));
    }

    #[test]
    fn nested_batch_versions_survive_restart_and_protect_removed_edges() {
        let home = tempfile::tempdir().unwrap();
        let mut authority =
            ProjectStateAuthority::attach(home.path(), project("alpha"), 1).unwrap();
        let a = OrbId::from_raw("orb-aaa");
        let b = OrbId::from_raw("orb-bbb");
        let mut edge = DepEdge::new(a.clone(), b.clone(), EdgeType::Blocks);
        let write = |edge: DepEdge, base| {
            StateOperation::mutation(
                uuid::Uuid::new_v4(),
                base,
                SharedStateMutation::UpsertDependency { edge },
            )
        };
        authority.accept(write(edge.clone(), 0)).unwrap();
        authority
            .accept(write(
                DepEdge::new(a.clone(), b.clone(), EdgeType::Related),
                0,
            ))
            .unwrap();
        assert!(authority
            .accept(write(DepEdge::new(a, b, EdgeType::DependsOn), 0))
            .is_err());
        let stale = write(edge.clone(), 2);
        edge.remove();
        let orb = Orb::new("batch", "test");
        let batch = SharedStateMutation::Batch {
            mutations: vec![
                SharedStateMutation::UpsertOrb { orb: orb.clone() },
                SharedStateMutation::UpsertDependency { edge },
            ],
        };
        authority
            .accept(StateOperation::mutation(
                uuid::Uuid::new_v4(),
                2,
                SharedStateMutation::Batch {
                    mutations: vec![batch],
                },
            ))
            .unwrap();
        drop(authority);
        let mut reopened = ProjectStateAuthority::attach(home.path(), project("alpha"), 2).unwrap();
        assert_eq!(reopened.orb_version(&orb.id), 3);
        assert!(matches!(
            reopened.accept(stale),
            Err(ProjectAuthorityError::RevisionConflict { .. })
        ));
        let mut unrelated = Orb::new("unrelated", "can commit from the same snapshot");
        unrelated.id = OrbId::from_raw("orb-ccc");
        reopened
            .accept(StateOperation::mutation(
                uuid::Uuid::new_v4(),
                0,
                SharedStateMutation::UpsertOrb { orb: unrelated },
            ))
            .unwrap();
    }

    #[test]
    fn authority_materializes_and_recovers_a_durable_orb_operation() {
        let home = tempfile::tempdir().unwrap();
        let orb = Orb::new("shared orb", "written through the supervisor");
        let operation = StateOperation::mutation(
            uuid::Uuid::new_v4(),
            0,
            SharedStateMutation::UpsertOrb { orb: orb.clone() },
        );

        let state_dir = {
            let mut authority =
                ProjectStateAuthority::attach(home.path(), project("alpha"), 1).unwrap();
            let receipt = authority.accept(operation.clone()).unwrap();
            assert_eq!(receipt.revision, 1);
            assert_eq!(
                std::fs::read_to_string(authority.state_dir().join("projection-revision"))
                    .unwrap()
                    .trim(),
                "1"
            );
            authority.state_dir().to_path_buf()
        };

        let reopened = ProjectStateAuthority::attach(home.path(), project("alpha"), 2).unwrap();
        assert_eq!(reopened.revision(), 1);
        let materialized: Orb = serde_json::from_str(
            std::fs::read_to_string(state_dir.join("orbs.jsonl"))
                .unwrap()
                .trim(),
        )
        .unwrap();
        assert_eq!(materialized.id, orb.id);
        assert_eq!(materialized.title, "shared orb");
    }

    #[test]
    fn authority_rejects_invalid_operations_before_journaling_them() {
        let home = tempfile::tempdir().unwrap();
        let mut authority =
            ProjectStateAuthority::attach(home.path(), project("alpha"), 1).unwrap();
        let error = authority
            .accept(StateOperation {
                operation_id: uuid::Uuid::new_v4(),
                base_revision: 0,
                kind: "unknown".into(),
                payload: serde_json::json!({"kind": "unknown"}),
            })
            .unwrap_err();
        assert!(matches!(error, ProjectAuthorityError::Projection(_)));
        assert_eq!(authority.revision(), 0);
        assert!(!authority.state_dir().join("projection-revision").exists());
    }

    #[test]
    fn authority_imports_complete_legacy_graph_in_one_durable_operation() {
        let home = tempfile::tempdir().unwrap();
        let legacy = tempfile::tempdir().unwrap();
        let first = Orb::new("first", "prerequisite");
        let second = Orb::new("second", "dependent");
        let source = OrbStore::new(legacy.path().join("orbs.jsonl"));
        source.append(&first).unwrap();
        source.append(&second).unwrap();
        let edge = DepEdge::new(
            second.id.clone(),
            first.id.clone(),
            orbs::dep::EdgeType::DependsOn,
        );
        DepStore::new(legacy.path().join("deps.jsonl"))
            .add_edge(edge)
            .unwrap();
        let mut authority =
            ProjectStateAuthority::attach(home.path(), project("alpha"), 1).unwrap();
        assert_eq!(
            authority.import_legacy_projection(legacy.path()).unwrap(),
            3
        );
        assert_eq!(authority.revision(), 1);
        let receipts = authority.journal.receipts_after(0);
        assert_eq!(receipts.len(), 1);
        assert!(matches!(
            receipts[0].operation.shared_mutation().unwrap(),
            SharedStateMutation::Batch { mutations } if mutations.len() == 3
        ));
        // Model interruption after the durable import but before projection.
        std::fs::write(authority.state_dir().join("orbs.jsonl"), b"").unwrap();
        std::fs::write(authority.state_dir().join("deps.jsonl"), b"").unwrap();
        std::fs::write(authority.state_dir().join("projection-revision"), b"0\n").unwrap();
        drop(authority);
        let mut reopened = ProjectStateAuthority::attach(home.path(), project("alpha"), 2).unwrap();
        assert_eq!(reopened.import_legacy_projection(legacy.path()).unwrap(), 0);
        assert_eq!(
            OrbStore::new(reopened.state_dir().join("orbs.jsonl"))
                .load_all()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            DepStore::new(reopened.state_dir().join("deps.jsonl"))
                .all_edges()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(reopened.revision(), 1);
    }

    #[test]
    fn authority_imports_an_isolated_projection_once() {
        let home = tempfile::tempdir().unwrap();
        let legacy = tempfile::tempdir().unwrap();
        let orb = Orb::new("legacy orb", "preserve this state");
        orbs::orb_store::OrbStore::new(legacy.path().join("orbs.jsonl"))
            .append(&orb)
            .unwrap();

        let mut authority =
            ProjectStateAuthority::attach(home.path(), project("alpha"), 1).unwrap();
        assert_eq!(
            authority.import_legacy_projection(legacy.path()).unwrap(),
            1
        );
        assert_eq!(authority.revision(), 1);
        assert_eq!(
            authority.import_legacy_projection(legacy.path()).unwrap(),
            0
        );
        let shared = orbs::orb_store::OrbStore::new(authority.state_dir().join("orbs.jsonl"));
        assert_eq!(shared.load_all().unwrap()[0].id, orb.id);
    }

    #[test]
    fn batch_projection_replays_all_records_as_one_revision() {
        let home = tempfile::tempdir().unwrap();
        let mut supervisor = LocalSupervisor::new(home.path().to_path_buf());
        supervisor.attach(project("batch")).unwrap();
        let parent = Orb::new("parent", "parent");
        let child = Orb::new("child", "child");
        let edge = DepEdge::new(
            parent.id.clone(),
            child.id.clone(),
            orbs::dep::EdgeType::Parent,
        );
        let response = supervisor.handle(SupervisorRequest::Mutate {
            project_name: "batch".into(),
            operation: StateOperation::mutation(
                uuid::Uuid::new_v4(),
                0,
                SharedStateMutation::Batch {
                    mutations: vec![
                        SharedStateMutation::UpsertOrb {
                            orb: parent.clone(),
                        },
                        SharedStateMutation::UpsertOrb { orb: child.clone() },
                        SharedStateMutation::UpsertDependency { edge: edge.clone() },
                    ],
                },
            ),
        });
        assert!(
            matches!(response, SupervisorResponse::Accepted { ref receipt } if receipt.revision == 1)
        );

        let state_dir = supervisor
            .project("batch")
            .unwrap()
            .state_dir()
            .to_path_buf();
        assert_eq!(
            OrbStore::new(state_dir.join("orbs.jsonl"))
                .load_all()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            DepStore::new(state_dir.join("deps.jsonl"))
                .all_edges()
                .unwrap(),
            vec![edge]
        );
        assert_eq!(
            std::fs::read_to_string(state_dir.join("projection-revision"))
                .unwrap()
                .trim(),
            "1"
        );
    }
}
