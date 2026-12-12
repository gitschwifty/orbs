//! Shared local service protocol. Kept independent of execution and dispatch.
use orbs::{dep::DepEdge, orb::Orb};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
/// A client mutation accepted by the project state authority.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateOperation {
    pub operation_id: uuid::Uuid,
    pub base_revision: u64,
    pub kind: String,
    pub payload: serde_json::Value,
}

/// Durable outcome of an accepted mutation request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateReceipt {
    pub operation: StateOperation,
    pub revision: u64,
}

/// A state change understood by the shared-state projection.
///
/// The operation journal is the durable source of truth.  The JSONL stores
/// are materialized projections, kept in the existing format so workers and
/// read-only tooling can consume them without a second storage API.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SharedStateMutation {
    /// Create or replace the latest record for one orb.
    UpsertOrb { orb: Orb },
    /// Operator retry intent, including the full failed snapshot in the audit event.
    ResetOrb {
        orb: Orb,
        event: orbs::audit::AuditEvent,
    },
    /// Create or replace the latest record for one dependency edge.
    UpsertDependency { edge: DepEdge },
    /// Apply several related changes as one authoritative operation. This is
    /// used for composite intents such as creating a decomposed plan, so a
    /// reader never observes only part of that intent.
    Batch { mutations: Vec<SharedStateMutation> },
}

impl StateOperation {
    /// Builds an operation carrying one typed shared-state mutation.
    #[must_use]
    pub fn mutation(
        operation_id: uuid::Uuid,
        base_revision: u64,
        mutation: SharedStateMutation,
    ) -> Self {
        let payload =
            serde_json::to_value(mutation).expect("shared state mutation is serializable");
        let kind = payload
            .get("kind")
            .and_then(serde_json::Value::as_str)
            .expect("tagged shared state mutation has a kind")
            .to_owned();
        Self {
            operation_id,
            base_revision,
            kind,
            payload,
        }
    }
}
/// A request accepted by the user-level supervisor control plane.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SupervisorRequest {
    ReadPlanning,
    ReadBoardV1,
    ReadBoardIfChangedV1 {
        revision: u64,
        stores: BTreeMap<String, u64>,
    },
    CreateBacklogV1 {
        #[serde(default = "orbs::planning::default_space")]
        space: String,
        operation_id: uuid::Uuid,
        base_revision: u64,
        store_revision: u64,
        store: String,
        title: String,
    },
    ChangePlanning {
        operation_id: uuid::Uuid,
        base_revision: u64,
        change: orbs::planning::PlanningChange,
    },
    EnsureStore {
        name: String,
    },
    ImportStore {
        name: String,
        mutations: Vec<SharedStateMutation>,
    },
    Status {
        project_name: String,
    },
    Mutate {
        project_name: String,
        operation: StateOperation,
    },
}

pub use crate::BoardCard;
/// A typed response returned by the supervisor control plane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SupervisorResponse {
    BoardUnchangedV1,
    BacklogCreatedV1 {
        operation_id: uuid::Uuid,
        key: orbs::planning::ItemKey,
    },
    BoardV1 {
        revision: u64,
        board: orbs::planning::PlanningBoard,
        stores: BTreeMap<String, u64>,
        cards: Vec<BoardCard>,
    },
    Planning {
        revision: u64,
        board: orbs::planning::PlanningBoard,
    },
    StoreReady,
    Imported {
        count: usize,
    },
    Status {
        revision: u64,
    },
    Accepted {
        receipt: StateReceipt,
    },
    Rejected {
        code: String,
        detail: String,
    },
}
