//! Supervisor-side optimistic concurrency. A record's version is the last
//! journal position that changed it. The index is rebuilt from accepted events.
use std::collections::HashMap;

use chrono::{DateTime, Utc};

use super::{ItemKey, PlanningBoard, PlanningChange, PlanningError};
use PlanningChange::{
    Authorize, CompleteSprint, CreateSpace, CreateSprint, EditSprint, Hold, MoveToBacklog,
    Schedule, SetMetadata, StartNextSprint, StartSprint, Unassign,
};

#[derive(Default)]
pub struct PlanningVersions {
    items: HashMap<ItemKey, u64>,
    sprints: HashMap<String, u64>,
    spaces: HashMap<String, u64>,
    selection: HashMap<String, u64>,
}

impl PlanningVersions {
    /// Membership belongs to the issue. Starting a sprint and adding an issue
    /// commute. The board still rejects moves into a completed sprint.
    pub fn required_version(&self, board: &PlanningBoard, change: &PlanningChange) -> u64 {
        let item = change
            .item_key()
            .and_then(|k| self.items.get(k))
            .copied()
            .unwrap_or(0);
        let target = match change {
            CreateSpace { space } | MoveToBacklog { space, .. } => {
                self.spaces.get(space).copied().unwrap_or(0)
            }
            CreateSprint { space, id, .. } => self
                .spaces
                .get(space)
                .copied()
                .unwrap_or(0)
                .max(self.sprints.get(id).copied().unwrap_or(0)),
            EditSprint { id, .. } | StartSprint { id } | CompleteSprint { id } => {
                self.sprints.get(id).copied().unwrap_or(0)
            }
            StartNextSprint { space } => self.selection.get(space).copied().unwrap_or(0).max(
                board
                    .next_planned_in(space)
                    .and_then(|s| self.sprints.get(&s.id))
                    .copied()
                    .unwrap_or(0),
            ),
            Schedule { .. }
            | Unassign { .. }
            | Authorize { .. }
            | Hold { .. }
            | SetMetadata { .. } => 0,
        };
        item.max(target)
    }

    /// Apply an accepted event to a board and advance only affected versions.
    ///
    /// # Errors
    /// Invalid transitions leave both the board and the index unchanged.
    pub fn apply(
        &mut self,
        board: &mut PlanningBoard,
        change: PlanningChange,
        at: DateTime<Utc>,
        revision: u64,
    ) -> Result<(), PlanningError> {
        let sprint_id = match &change {
            CreateSprint { id, .. }
            | EditSprint { id, .. }
            | StartSprint { id }
            | CompleteSprint { id } => Some(id.clone()),
            StartNextSprint { space } => board.next_planned_in(space).map(|s| s.id.clone()),
            _ => None,
        };
        let space = match &change {
            CreateSprint { space, .. } | StartNextSprint { space } => Some(space.clone()),
            _ => sprint_id.as_ref().and_then(|id| {
                board
                    .sprints
                    .iter()
                    .find(|s| &s.id == id)
                    .map(|s| s.space.clone())
            }),
        };
        let next = space
            .as_deref()
            .and_then(|name| board.next_planned_in(name))
            .map(|s| s.id.clone());
        board.apply(change.clone(), at)?;
        if let Some(key) = change.item_key() {
            self.items.insert(key.clone(), revision);
        }
        if let Some(id) = sprint_id {
            self.sprints.insert(id, revision);
        }
        if let Some(name) = space {
            if matches!(
                change,
                StartSprint { .. } | StartNextSprint { .. } | CompleteSprint { .. }
            ) || board.next_planned_in(&name).map(|s| s.id.as_str()) != next.as_deref()
            {
                self.selection.insert(name, revision);
            }
        }
        if let CreateSpace { space } = change {
            self.spaces.insert(space, revision);
        }
        Ok(())
    }
}
