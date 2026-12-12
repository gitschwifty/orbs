//! One planning journal per local supervisor home. Orb state remains in the
//! owning store. A planning mutation never rewrites an orb snapshot.
use chrono::{DateTime, Utc};
use orbs::dep_store::DepStore;
use orbs::id::OrbId;
use orbs::orb_store::OrbStore;
use orbs::planning::{ItemKey, PlanningBoard, PlanningChange, PlanningVersions};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use uuid::Uuid;

use crate::supervisor::{
    BoardCard, LocalMutationLease, LocalSupervisor, OperationJournal, StateOperation, StateReceipt,
    SupervisorRequest, SupervisorResponse,
};

#[derive(Serialize, Deserialize)]
struct Event {
    at: DateTime<Utc>,
    change: PlanningChange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    create: Option<CreateIntent>,
}

#[derive(PartialEq, Serialize, Deserialize)]
struct CreateIntent {
    #[serde(default = "orbs::planning::default_space")]
    space: String,
    store_revision: u64,
    title: String,
}

fn directory(home: &Path) -> PathBuf {
    home.join(".orbs").join("planning")
}

fn decode(receipt: &StateReceipt) -> io::Result<Event> {
    if receipt.operation.kind != "planning" || receipt.operation.base_revision >= receipt.revision {
        return Err(io::Error::other("invalid planning receipt"));
    }
    serde_json::from_value(receipt.operation.payload.clone()).map_err(io::Error::other)
}

pub fn load_board(home: &Path) -> io::Result<PlanningBoard> {
    let journal = OperationJournal::open(&directory(home)).map_err(io::Error::other)?;
    replay(&journal, None)
}
fn replay(
    journal: &OperationJournal,
    mut versions: Option<&mut PlanningVersions>,
) -> io::Result<PlanningBoard> {
    let mut board = PlanningBoard::default();
    for receipt in journal.ordered() {
        let event = decode(&receipt)?;
        if let Some(index) = versions.as_deref_mut() {
            index.apply(&mut board, event.change, event.at, receipt.revision)
        } else {
            board.apply(event.change, event.at)
        }
        .map_err(io::Error::other)?;
    }
    Ok(board)
}
fn reject(code: &str, detail: impl Into<String>) -> SupervisorResponse {
    SupervisorResponse::Rejected {
        code: code.into(),
        detail: detail.into(),
    }
}

fn board_snapshot(
    supervisor: &LocalSupervisor,
    revision: u64,
    board: PlanningBoard,
) -> anyhow::Result<SupervisorResponse> {
    let mut stores = std::collections::BTreeMap::new();
    let mut cards = Vec::new();
    for (store, project) in supervisor.attached_projects() {
        stores.insert(store.clone(), project.revision());
        let dir = project.state_dir();
        let orbs = OrbStore::new(dir.join("orbs.jsonl")).load_all()?;
        let blocked: HashSet<_> = DepStore::new(dir.join("deps.jsonl"))
            .waiting(&orbs)?
            .into_iter()
            .collect();
        let mut spaces = board.card_spaces(
            store,
            orbs.iter().map(|orb| {
                (
                    orb.id.clone(),
                    orb.parent_id.clone(),
                    orb.initial_space.clone(),
                )
            }),
        );
        cards.extend(orbs.into_iter().map(|orb| {
            BoardCard {
                space: spaces
                    .remove(&orb.id)
                    .unwrap_or_else(orbs::planning::default_space),
                status: orb.effective_status(),
                blocked: blocked.contains(&orb.id),
                key: ItemKey {
                    store: store.clone(),
                    orb_id: orb.id,
                },
                title: orb.title,
                priority: orb.priority,
                parent_id: orb.parent_id,
            }
        }));
    }
    cards.sort_unstable_by(|a, b| {
        a.key
            .store
            .cmp(&b.key.store)
            .then_with(|| a.key.orb_id.as_str().cmp(b.key.orb_id.as_str()))
    });
    Ok(SupervisorResponse::BoardV1 {
        revision,
        board,
        stores,
        cards,
    })
}

// Absence of a sprint is sufficient to park a root. Store the request identity
// alongside the upsert so an exact retry never needs a second journal entry.
fn create_backlog(
    supervisor: &mut LocalSupervisor,
    journal: &OperationJournal,
    board: &PlanningBoard,
    operation_id: Uuid,
    base_revision: u64,
    store: String,
    intent: CreateIntent,
) -> anyhow::Result<SupervisorResponse> {
    let key = ItemKey {
        store,
        orb_id: OrbId::from_raw(format!("orb-{}", operation_id.simple())),
    };
    let conflict = || {
        reject(
            "operation_conflict",
            "operation id reused with a different request",
        )
    };
    if journal.receipt(&operation_id).is_some() {
        return Ok(conflict());
    }
    if intent.title.trim().is_empty()
        || intent.title.len() > 1024
        || intent.title.contains(['\r', '\n'])
    {
        return Ok(reject(
            "invalid_title",
            "use a single-line title up to 1024 bytes",
        ));
    }
    let Some(project) = supervisor.project_mut(&key.store) else {
        return Ok(reject("project_not_attached", &key.store));
    };
    let mut request = serde_json::json!({
        "planning_revision": base_revision, "store": &key.store, "title": &intent.title,
    });
    // Keep pre-space receipts comparable for retries in the default space.
    if intent.space != orbs::planning::DEFAULT_SPACE {
        request["space"] = serde_json::json!(&intent.space);
    }
    let operation = if let Some(receipt) = project.receipt(&operation_id) {
        if receipt.operation.base_revision != intent.store_revision
            || receipt.operation.payload.get("backlog_request") != Some(&request)
        {
            return Ok(conflict());
        }
        receipt.operation.clone()
    } else {
        if base_revision > journal.revision() || intent.store_revision > project.revision() {
            return Ok(reject(
                "revision_conflict",
                "snapshot is newer than this supervisor",
            ));
        }
        if !board.spaces.contains(&intent.space) {
            return Ok(reject("unknown_space", &intent.space));
        }
        project.project_pending_operations()?;
        let orbs = OrbStore::new(project.state_dir().join("orbs.jsonl"));
        if orbs.existing_ids()?.contains(key.orb_id.as_str())
            || board.items.iter().any(|item| item.key == key)
        {
            return Ok(reject("orb_conflict", key.orb_id.to_string()));
        }
        let mut orb = orbs::orb::Orb::new(&intent.title, &intent.title);
        orb.id = key.orb_id.clone();
        if intent.space != orbs::planning::DEFAULT_SPACE {
            orb.initial_space = Some(intent.space);
        }
        let mut operation = StateOperation::mutation(
            operation_id,
            intent.store_revision,
            crate::supervisor::SharedStateMutation::UpsertOrb { orb },
        );
        operation.payload["backlog_request"] = request;
        operation
    };
    Ok(match project.accept(operation) {
        Ok(_) => SupervisorResponse::BacklogCreatedV1 { operation_id, key },
        Err(error) => crate::supervisor::rejected(&error),
    })
}

/// Keep the projection warm across polls and worker admission checks.
/// An uncertain commit drops the cache so the next request reopens SQLite.
pub(crate) struct State {
    journal: OperationJournal,
    board: PlanningBoard,
    versions: PlanningVersions,
    _lease: LocalMutationLease,
}
impl State {
    pub(crate) fn open(home: &Path) -> anyhow::Result<Self> {
        let dir = directory(home);
        let lease = LocalMutationLease::try_acquire(&dir)?;
        let journal = OperationJournal::open(&dir)?;
        let mut versions = PlanningVersions::default();
        let board = replay(&journal, Some(&mut versions))?;
        Ok(Self {
            journal,
            board,
            versions,
            _lease: lease,
        })
    }
}

pub(crate) fn handle(
    supervisor: &mut LocalSupervisor,
    state: &mut State,
    request: SupervisorRequest,
) -> anyhow::Result<SupervisorResponse> {
    let journal = &mut state.journal;
    let revision = journal.revision();
    if let SupervisorRequest::ReadBoardIfChangedV1 {
        revision: previous,
        stores,
    } = &request
    {
        if *previous == revision
            && stores.len() == supervisor.project_count()
            && supervisor
                .attached_projects()
                .all(|(name, project)| stores.get(name) == Some(&project.revision()))
        {
            return Ok(SupervisorResponse::BoardUnchangedV1);
        }
    }
    let mut board = state.board.clone();
    let (operation_id, base_revision, change) = match request {
        SupervisorRequest::ReadPlanning => {
            return Ok(SupervisorResponse::Planning { revision, board })
        }
        SupervisorRequest::ReadBoardV1 | SupervisorRequest::ReadBoardIfChangedV1 { .. } => {
            return board_snapshot(supervisor, revision, board)
        }
        SupervisorRequest::CreateBacklogV1 {
            operation_id,
            base_revision,
            store_revision,
            store,
            title,
            space,
        } => {
            return create_backlog(
                supervisor,
                journal,
                &board,
                operation_id,
                base_revision,
                store,
                CreateIntent {
                    store_revision,
                    title,
                    space,
                },
            );
        }
        SupervisorRequest::ChangePlanning {
            operation_id,
            base_revision,
            change,
        } => (operation_id, base_revision, change),
        _ => anyhow::bail!("expected a planning request"),
    };
    if let Some(receipt) = journal.receipt(&operation_id) {
        let event = decode(receipt)?;
        if receipt.operation.base_revision != base_revision
            || event.create.is_some()
            || event.change != change
        {
            return Ok(reject(
                "operation_conflict",
                "operation id reused with a different request",
            ));
        }
        return Ok(SupervisorResponse::Accepted {
            receipt: receipt.clone(),
        });
    }
    let required = state.versions.required_version(&board, &change);
    if base_revision > revision || base_revision < required {
        return Ok(reject(
            "revision_conflict",
            format!(
                "record version {required}, observed at {base_revision}, journal at {revision}"
            ),
        ));
    }
    if let Some(key) = change.item_key() {
        let Some(source) = supervisor.project_mut(&key.store) else {
            return Ok(reject("project_not_attached", &key.store));
        };
        source.project_pending_operations()?;
        if OrbStore::new(source.state_dir().join("orbs.jsonl"))
            .load_by_id(&key.orb_id)?
            .is_none()
        {
            return Ok(reject("orb_not_found", key.orb_id.to_string()));
        }
    }
    let event = Event {
        at: Utc::now(),
        change,
        create: None,
    };
    if let Err(error) = board.apply(event.change.clone(), event.at) {
        return Ok(reject("invalid_planning_change", error.to_string()));
    }
    let receipt = journal.accept(StateOperation {
        operation_id,
        base_revision,
        kind: "planning".into(),
        payload: serde_json::to_value(&event)?,
    })?;
    state
        .versions
        .apply(&mut state.board, event.change, event.at, receipt.revision)?;
    Ok(SupervisorResponse::Accepted { receipt })
}
