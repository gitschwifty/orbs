//! Shared sprint planning. The caller resolves store and orb references
//! against its own stores before applying an item change.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::id::OrbId;

mod versions;
pub use versions::PlanningVersions;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ItemKey {
    /// Stable source namespace, independent of editable project labels.
    pub store: String,
    pub orb_id: OrbId,
}

pub const DEFAULT_SPACE: &str = "default";

pub fn default_space() -> String {
    DEFAULT_SPACE.into()
}

fn default_spaces() -> Vec<String> {
    vec![default_space()]
}

impl Default for PlanningBoard {
    fn default() -> Self {
        Self {
            spaces: default_spaces(),
            sprints: vec![],
            items: vec![],
            memberships: vec![],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanningBoard {
    #[serde(default = "default_spaces")]
    pub spaces: Vec<String>,
    pub sprints: Vec<Sprint>,
    pub items: Vec<PlanningItem>,
    pub memberships: Vec<Membership>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SprintStatus {
    Planned,
    Active,
    Completed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sprint {
    #[serde(default = "default_space")]
    pub space: String,
    pub id: String,
    pub name: String,
    pub goal: Option<String>,
    pub start: Option<NaiveDate>,
    pub end: Option<NaiveDate>,
    pub status: SprintStatus,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanningItem {
    /// Explicit scheduling or backlog placement. Otherwise inherit from the
    /// parent or the original store record, falling back to the default space.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    pub key: ItemKey,
    pub project: Option<String>,
    pub rank: Option<i64>,
    pub assignee: Option<String>,
    pub points: Option<u32>,
    /// A manual hold vetoes sprint eligibility. Clearing it never starts work by itself.
    #[serde(default = "default_authorized")]
    pub authorized: bool,
}

fn default_authorized() -> bool {
    true
}

/// Completion retains the final roster. Moving or unassigning closes the
/// membership, leaving the previous interval available for reporting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Membership {
    pub key: ItemKey,
    pub sprint_id: String,
    pub joined_at: DateTime<Utc>,
    pub left_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlanningChange {
    CreateSpace {
        space: String,
    },
    MoveToBacklog {
        key: ItemKey,
        space: String,
    },
    CreateSprint {
        #[serde(default = "default_space")]
        space: String,
        id: String,
        name: String,
        goal: Option<String>,
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
    },
    /// Replaces the editable fields, clearing omitted optional values.
    EditSprint {
        id: String,
        name: String,
        goal: Option<String>,
        start: Option<NaiveDate>,
        end: Option<NaiveDate>,
    },
    StartSprint {
        id: String,
    },
    StartNextSprint {
        #[serde(default = "default_space")]
        space: String,
    },
    CompleteSprint {
        id: String,
    },
    /// Also moves an item between sprints, including from a completed one.
    Schedule {
        key: ItemKey,
        sprint_id: String,
    },
    Unassign {
        key: ItemKey,
    },
    /// Replaces planning fields without affecting identity or authorization.
    SetMetadata {
        key: ItemKey,
        project: Option<String>,
        rank: Option<i64>,
        assignee: Option<String>,
        points: Option<u32>,
    },
    Authorize {
        key: ItemKey,
    },
    Hold {
        key: ItemKey,
    },
}

impl PlanningChange {
    pub fn item_key(&self) -> Option<&ItemKey> {
        match self {
            Self::Schedule { key, .. }
            | Self::MoveToBacklog { key, .. }
            | Self::Unassign { key }
            | Self::SetMetadata { key, .. }
            | Self::Authorize { key }
            | Self::Hold { key } => Some(key),
            Self::CreateSpace { .. }
            | Self::CreateSprint { .. }
            | Self::EditSprint { .. }
            | Self::StartSprint { .. }
            | Self::StartNextSprint { .. }
            | Self::CompleteSprint { .. } => None,
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PlanningError {
    #[error("sprint already exists: {0}")]
    DuplicateSprint(String),
    #[error("unknown sprint: {0}")]
    UnknownSprint(String),
    #[error("invalid planning change: {0}")]
    Invalid(&'static str),
}

fn validate_sprint(
    id: &str,
    name: &str,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
) -> Result<(), PlanningError> {
    if id.trim().is_empty() || name.trim().is_empty() {
        return Err(PlanningError::Invalid("sprint id and name are required"));
    }
    if start.zip(end).is_some_and(|(a, b)| a > b) {
        return Err(PlanningError::Invalid("sprint ends before it starts"));
    }
    Ok(())
}

impl PlanningBoard {
    pub fn active_in(&self, space: &str) -> Option<&Sprint> {
        self.sprints
            .iter()
            .find(|s| s.space == space && s.status == SprintStatus::Active)
    }

    /// Read-only view. Historical memberships stay with their original sprint.
    #[must_use]
    pub fn for_space(&self, space: &str) -> Self {
        let mut view = self.clone();
        view.spaces.retain(|s| s == space);
        view.sprints.retain(|s| s.space == space);
        view.items
            .retain(|i| i.space.as_deref().unwrap_or(DEFAULT_SPACE) == space);
        let ids: HashSet<_> = view.sprints.iter().map(|s| s.id.as_str()).collect();
        view.memberships
            .retain(|m| ids.contains(m.sprint_id.as_str()));
        view
    }

    /// Resolve placement for live cards without writing inherited values back.
    pub fn card_spaces(
        &self,
        store: &str,
        links: impl IntoIterator<Item = (OrbId, Option<OrbId>, Option<String>)>,
    ) -> HashMap<OrbId, String> {
        let mut spaces: HashMap<_, _> = self
            .items
            .iter()
            .filter(|i| i.key.store == store)
            .filter_map(|i| Some((i.key.orb_id.clone(), i.space.clone()?)))
            .collect();
        let mut children: HashMap<OrbId, Vec<OrbId>> = HashMap::new();
        let mut pending = Vec::new();
        for (id, parent, initial) in links {
            if spaces.contains_key(&id) {
                pending.push(id);
            } else if let Some(parent) = parent {
                children.entry(parent).or_default().push(id);
            } else {
                spaces.insert(
                    id.clone(),
                    initial
                        .filter(|s| self.spaces.contains(s))
                        .unwrap_or_else(default_space),
                );
                pending.push(id);
            }
        }
        while let Some(id) = pending.pop() {
            if let Some(descendants) = children.remove(&id) {
                let space = spaces[&id].clone();
                for child in descendants {
                    spaces.insert(child.clone(), space.clone());
                    pending.push(child);
                }
            }
        }
        spaces
    }

    /// Stable ties use creation order. Dates guide selection, never trigger a start.
    pub fn next_planned_in(&self, space: &str) -> Option<&Sprint> {
        self.sprints
            .iter()
            .filter(|s| s.space == space && s.status == SprintStatus::Planned)
            .min_by_key(|s| (s.start.is_none(), s.start))
    }

    /// Direct root eligibility. Use `eligible_ids` when parent links are available.
    pub fn execution_allowed(&self, store: &str, orb_id: &OrbId) -> bool {
        self.eligible_ids(store, [(orb_id.clone(), None)])
            .contains(orb_id)
    }

    /// Walk down from active roots. Unscheduled runtime children inherit eligibility.
    /// Explicitly unassigned children, missing parents and cycles stay parked.
    pub fn eligible_ids(
        &self,
        store: &str,
        links: impl IntoIterator<Item = (OrbId, Option<OrbId>)>,
    ) -> HashSet<OrbId> {
        let active: HashSet<_> = self
            .sprints
            .iter()
            .filter(|s| s.status == SprintStatus::Active)
            .map(|s| s.id.as_str())
            .collect();
        if active.is_empty() {
            return HashSet::new();
        }
        let mut held = HashSet::new();
        let mut membership = HashMap::new();
        for item in self.items.iter().filter(|i| i.key.store == store) {
            if !item.authorized {
                held.insert(item.key.orb_id.clone());
            }
            if item.space.is_some() {
                membership.insert(item.key.orb_id.clone(), None);
            }
        }
        for m in self.memberships.iter().filter(|m| m.key.store == store) {
            let current = m.left_at.is_none() && active.contains(m.sprint_id.as_str());
            membership.insert(
                m.key.orb_id.clone(),
                current.then_some(m.sprint_id.as_str()),
            );
        }
        let mut children: HashMap<OrbId, Vec<OrbId>> = HashMap::new();
        let mut pending = Vec::new();
        for (id, parent) in links {
            if held.contains(&id) {
                continue;
            }
            if let Some(parent) = parent {
                children.entry(parent).or_default().push(id);
            } else if let Some(&Some(sprint)) = membership.get(&id) {
                pending.push((id, sprint));
            }
        }
        let mut allowed = HashSet::new();
        while let Some((id, sprint)) = pending.pop() {
            if let Some(descendants) = children.remove(&id) {
                for child in descendants {
                    if membership.get(&child).is_none_or(|m| *m == Some(sprint)) {
                        pending.push((child, sprint));
                    }
                }
            }
            allowed.insert(id);
        }
        allowed
    }

    fn item_mut(&mut self, key: ItemKey) -> &mut PlanningItem {
        if let Some(i) = self.items.iter().position(|item| item.key == key) {
            return &mut self.items[i];
        }
        let i = self.items.len();
        self.items.push(PlanningItem {
            space: None,
            key,
            project: None,
            rank: None,
            assignee: None,
            points: None,
            authorized: true,
        });
        &mut self.items[i]
    }

    fn sprint_mut(&mut self, id: &str) -> Result<&mut Sprint, PlanningError> {
        self.sprints
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| PlanningError::UnknownSprint(id.into()))
    }

    /// Apply one change using the authority's timestamp for history.
    ///
    /// # Errors
    /// Rejects invalid data, unknown sprints and illegal transitions without
    /// modifying the board.
    #[expect(
        clippy::too_many_lines,
        reason = "Keep each planning change and its validation together in one exhaustive match"
    )]
    pub fn apply(
        &mut self,
        change: PlanningChange,
        at: DateTime<Utc>,
    ) -> Result<(), PlanningError> {
        use PlanningChange::{
            Authorize, CompleteSprint, CreateSpace, CreateSprint, EditSprint, Hold, MoveToBacklog,
            Schedule, SetMetadata, StartNextSprint, StartSprint, Unassign,
        };
        use PlanningError::Invalid;

        if let Some(key) = change.item_key() {
            if key.store.trim().is_empty() || key.orb_id.as_str().trim().is_empty() {
                return Err(Invalid("store and orb id are required"));
            }
        }
        match change {
            CreateSpace { space } => {
                if space.trim().is_empty()
                    || space.trim() != space
                    || space.len() > 128
                    || space.chars().any(char::is_control)
                {
                    return Err(Invalid(
                        "use a nonblank space name up to 128 bytes without surrounding whitespace",
                    ));
                }
                if self.spaces.contains(&space) {
                    return Err(Invalid("space already exists"));
                }
                self.spaces.push(space);
            }
            MoveToBacklog { key, space } => {
                if !self.spaces.contains(&space) {
                    return Err(Invalid("unknown space"));
                }
                if self
                    .memberships
                    .iter()
                    .any(|m| m.key == key && m.left_at.is_none())
                {
                    self.assign(key.clone(), None, at)?;
                }
                self.item_mut(key).space = Some(space);
            }
            CreateSprint {
                space,
                id,
                name,
                goal,
                start,
                end,
            } => {
                validate_sprint(&id, &name, start, end)?;
                if !self.spaces.contains(&space) {
                    return Err(Invalid("unknown space"));
                }
                if self.sprints.iter().any(|s| s.id == id) {
                    return Err(PlanningError::DuplicateSprint(id));
                }
                self.sprints.push(Sprint {
                    space,
                    id,
                    name,
                    goal,
                    start,
                    end,
                    status: SprintStatus::Planned,
                    started_at: None,
                    completed_at: None,
                });
            }
            EditSprint {
                id,
                name,
                goal,
                start,
                end,
            } => {
                validate_sprint(&id, &name, start, end)?;
                let sprint = self.sprint_mut(&id)?;
                if sprint.status == SprintStatus::Completed {
                    return Err(Invalid("cannot edit a completed sprint"));
                }
                sprint.name = name;
                sprint.goal = goal;
                sprint.start = start;
                sprint.end = end;
            }
            StartNextSprint { space } => {
                let id = self
                    .next_planned_in(&space)
                    .ok_or(Invalid("no planned sprint"))?
                    .id
                    .clone();
                return self.apply(StartSprint { id }, at);
            }
            StartSprint { id } => {
                let space = self.sprint_mut(&id)?.space.clone();
                if self.active_in(&space).is_some() {
                    return Err(Invalid(
                        "close the active sprint in this space before starting another",
                    ));
                }
                let sprint = self.sprint_mut(&id)?;
                if sprint.status != SprintStatus::Planned {
                    return Err(Invalid("only planned sprints can start"));
                }
                sprint.status = SprintStatus::Active;
                sprint.started_at = Some(at);
            }
            CompleteSprint { id } => {
                let sprint = self.sprint_mut(&id)?;
                if sprint.status != SprintStatus::Active {
                    return Err(Invalid("only active sprints can complete"));
                }
                if sprint.started_at.is_some_and(|start| at < start) {
                    return Err(Invalid("completion predates sprint start"));
                }
                sprint.status = SprintStatus::Completed;
                sprint.completed_at = Some(at);
            }
            Schedule { key, sprint_id } => self.assign(key, Some(sprint_id), at)?,
            Unassign { key } => self.assign(key, None, at)?,
            SetMetadata {
                key,
                project,
                rank,
                assignee,
                points,
            } => {
                if project.as_ref().is_some_and(|name| name.trim().is_empty()) {
                    return Err(Invalid("project label cannot be blank"));
                }
                if assignee.as_ref().is_some_and(|name| name.trim().is_empty()) {
                    return Err(Invalid("assignee cannot be blank"));
                }
                let item = self.item_mut(key);
                item.project = project;
                item.rank = rank;
                item.assignee = assignee;
                item.points = points;
            }
            Authorize { key } => self.item_mut(key).authorized = true,
            Hold { key } => self.item_mut(key).authorized = false,
        }
        Ok(())
    }

    fn assign(
        &mut self,
        key: ItemKey,
        target: Option<String>,
        at: DateTime<Utc>,
    ) -> Result<(), PlanningError> {
        if let Some(id) = &target {
            if self.sprint_mut(id)?.status == SprintStatus::Completed {
                return Err(PlanningError::Invalid(
                    "cannot schedule into a completed sprint",
                ));
            }
        }
        let last = self.memberships.iter_mut().rev().find(|m| m.key == key);
        if let Some(previous) = last {
            if at < previous.left_at.unwrap_or(previous.joined_at) {
                return Err(PlanningError::Invalid("change predates membership history"));
            }
            if previous.left_at.is_none() {
                if target.as_ref() == Some(&previous.sprint_id) {
                    return Ok(());
                }
                previous.left_at = Some(at);
                if target.is_none() {
                    return Ok(());
                }
            }
        }
        let sprint_id = target.ok_or(PlanningError::Invalid("item is not scheduled"))?;
        let space = self.sprint_mut(&sprint_id)?.space.clone();
        self.item_mut(key.clone()).space = Some(space);
        self.memberships.push(Membership {
            key,
            sprint_id,
            joined_at: at,
            left_at: None,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PlanningChange::*;

    fn key() -> ItemKey {
        ItemKey {
            store: "alpha".into(),
            orb_id: OrbId::from_raw("orb-abc"),
        }
    }

    fn create(id: &str) -> PlanningChange {
        CreateSprint {
            space: default_space(),
            id: id.into(),
            name: format!("Sprint {id}"),
            goal: None,
            start: Some("2026-01-01".parse().unwrap()),
            end: Some("2026-01-14".parse().unwrap()),
        }
    }

    fn schedule(id: &str) -> PlanningChange {
        Schedule {
            key: key(),
            sprint_id: id.into(),
        }
    }

    #[test]
    fn rollover_and_unassignment_preserve_history_and_hold() {
        let mut board = PlanningBoard::default();
        let at = Utc::now();
        let later = at + chrono::Duration::days(14);
        assert!(!board.execution_allowed("alpha", &key().orb_id));
        for change in [
            create("1"),
            create("2"),
            schedule("1"),
            StartSprint { id: "1".into() },
        ] {
            board.apply(change, at).unwrap();
        }
        assert!(board.execution_allowed("alpha", &key().orb_id));
        assert!(!board.execution_allowed("beta", &key().orb_id));
        board
            .apply(CompleteSprint { id: "1".into() }, later)
            .unwrap();
        board.apply(schedule("2"), later).unwrap();
        assert_eq!(board.memberships.len(), 2);
        assert_eq!(board.memberships[0].sprint_id, "1");
        assert_eq!(board.memberships[0].joined_at, at);
        assert_eq!(board.memberships[0].left_at, Some(later));
        assert_eq!(board.memberships[1].left_at, None);
        board.apply(Unassign { key: key() }, later).unwrap();
        assert_eq!(board.memberships[1].left_at, Some(later));
        assert!(!board.execution_allowed("alpha", &key().orb_id));
        let json = serde_json::to_string(&board).unwrap();
        assert_eq!(serde_json::from_str::<PlanningBoard>(&json).unwrap(), board);
    }

    #[test]
    fn release_cannot_bypass_sprint_and_hold_survives_start() {
        let mut board = PlanningBoard::default();
        let at = Utc::now();
        let metadata = SetMetadata {
            key: key(),
            project: Some("beta".into()),
            rank: Some(7),
            assignee: Some("Pat".into()),
            points: Some(3),
        };
        board.apply(metadata.clone(), at).unwrap();
        assert!(!board.execution_allowed("alpha", &key().orb_id));
        board.apply(Authorize { key: key() }, at).unwrap();
        for change in [create("a"), schedule("a"), metadata] {
            board.apply(change, at).unwrap();
            assert!(!board.execution_allowed("alpha", &key().orb_id));
        }
        board.apply(Hold { key: key() }, at).unwrap();
        board
            .apply(
                StartNextSprint {
                    space: default_space(),
                },
                at,
            )
            .unwrap();
        assert!(!board.execution_allowed("alpha", &key().orb_id));
        board.apply(Authorize { key: key() }, at).unwrap();
        assert!(board.execution_allowed("alpha", &key().orb_id));
        assert_eq!(board.items.len(), 1);
        assert_eq!(board.items[0].project.as_deref(), Some("beta"));
        assert_eq!(board.items[0].assignee.as_deref(), Some("Pat"));
    }

    #[test]
    fn next_is_ordered_exclusive_and_children_inherit() {
        let mut board = PlanningBoard::default();
        let at = Utc::now();
        assert!(board
            .apply(
                StartNextSprint {
                    space: default_space()
                },
                at
            )
            .is_err());
        let mut later = create("later");
        if let CreateSprint { start, .. } = &mut later {
            *start = None;
        }
        for change in [
            later,
            create("first"),
            schedule("first"),
            StartNextSprint {
                space: default_space(),
            },
        ] {
            board.apply(change, at).unwrap();
        }
        assert_eq!(board.next_planned_in("default").unwrap().id, "later");
        assert!(board
            .apply(
                StartNextSprint {
                    space: default_space()
                },
                at
            )
            .is_err());
        assert!(board.apply(StartSprint { id: "later".into() }, at).is_err());
        let child = OrbId::from_raw("child");
        let links = [(key().orb_id, None), (child.clone(), Some(key().orb_id))];
        assert!(board.eligible_ids("alpha", links.clone()).contains(&child));
        board
            .apply(CompleteSprint { id: "first".into() }, at)
            .unwrap();
        assert!(board.eligible_ids("alpha", links).is_empty());
    }

    #[test]
    fn simultaneous_spaces_keep_membership_and_admission_independent() {
        let at = Utc::now();
        let mut board = PlanningBoard::default();
        let second = ItemKey {
            store: "alpha".into(),
            orb_id: OrbId::from_raw("orb-two"),
        };
        let mut other = create("two");
        if let CreateSprint { space, .. } = &mut other {
            *space = "desktop".into();
        }
        assert!(board.apply(other.clone(), at).is_err());
        for change in [
            CreateSpace {
                space: "desktop".into(),
            },
            create("one"),
            other,
            schedule("one"),
            Schedule {
                key: second.clone(),
                sprint_id: "two".into(),
            },
            StartNextSprint {
                space: "desktop".into(),
            },
            StartNextSprint {
                space: default_space(),
            },
        ] {
            board.apply(change, at).unwrap();
        }
        assert!(board.execution_allowed("alpha", &key().orb_id));
        assert!(board.execution_allowed("alpha", &second.orb_id));
        let links = [
            (key().orb_id, None),
            (second.orb_id.clone(), Some(key().orb_id)),
        ];
        assert!(!board
            .eligible_ids("alpha", links.clone())
            .contains(&second.orb_id));
        board
            .apply(
                MoveToBacklog {
                    key: second.clone(),
                    space: default_space(),
                },
                at,
            )
            .unwrap();
        assert!(!board.eligible_ids("alpha", links).contains(&second.orb_id));
        assert_eq!(board.for_space("default").items.len(), 2);
        assert!(board.for_space("desktop").items.is_empty());
        assert_eq!(board.for_space("desktop").memberships.len(), 1);
        board
            .apply(CompleteSprint { id: "two".into() }, at)
            .unwrap();
        assert!(board.execution_allowed("alpha", &key().orb_id));
    }

    #[test]
    fn legacy_events_replay_in_default_space() {
        let mut board = PlanningBoard::default();
        for event in [
            r#"{"type":"create_sprint","id":"a","name":"A"}"#,
            r#"{"type":"start_next_sprint"}"#,
        ] {
            board
                .apply(serde_json::from_str(event).unwrap(), Utc::now())
                .unwrap();
        }
        assert_eq!(board.active_in("default").unwrap().id, "a");
    }

    #[test]
    fn invalid_changes_leave_board_intact() {
        let mut board = PlanningBoard::default();
        let at = Utc::now();
        board.apply(create("a"), at).unwrap();
        for change in [
            create("a"),
            CompleteSprint { id: "a".into() },
            schedule("missing"),
            Unassign { key: key() },
            EditSprint {
                id: "a".into(),
                name: "Bad range".into(),
                goal: None,
                start: Some("2026-02-01".parse().unwrap()),
                end: Some("2026-01-31".parse().unwrap()),
            },
        ] {
            let before = board.clone();
            assert!(board.apply(change, at).is_err());
            assert_eq!(board, before);
        }
        for change in [
            StartSprint { id: "a".into() },
            CompleteSprint { id: "a".into() },
            create("b"),
            schedule("b"),
        ] {
            board.apply(change, at).unwrap();
        }
        let before = board.clone();
        assert!(board.apply(schedule("a"), at).is_err());
        assert_eq!(board, before);
    }
}
