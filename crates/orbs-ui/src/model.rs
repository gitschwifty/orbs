//! A disposable display index. The snapshot and all revisions come from one read.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use orbs_client::{
    orbs::{
        planning::{ItemKey, PlanningItem, Sprint, SprintStatus},
        task::TaskStatus,
    },
    BoardCard, Snapshot,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    All,
    Inbox,
    Backlog,
    Sprint(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lane {
    Todo,
    Active,
    Review,
    Done,
    Exceptions,
}

impl Lane {
    pub fn of(status: TaskStatus) -> Self {
        match status {
            TaskStatus::Pending => Self::Todo,
            TaskStatus::Active => Self::Active,
            TaskStatus::Review => Self::Review,
            TaskStatus::Done => Self::Done,
            TaskStatus::Cancelled | TaskStatus::Failed => Self::Exceptions,
        }
    }
}

pub(crate) struct Board {
    pub data: Arc<Snapshot>,
    pub projects: BTreeSet<String>,
    pub unavailable: usize,
    items: HashMap<ItemKey, usize>,
    membership: HashMap<ItemKey, String>,
    inherited: HashMap<ItemKey, String>,
    final_rosters: HashMap<String, HashSet<ItemKey>>,
    search_text: Vec<String>,
    children: HashMap<ItemKey, Vec<usize>>,
    held: HashSet<ItemKey>,
    eligible: HashSet<ItemKey>,
}

impl Board {
    pub fn new(mut data: Snapshot) -> Self {
        let mut projects = BTreeSet::new();
        let mut held = HashSet::new();
        let mut items = HashMap::new();
        for (index, item) in data.board.items.iter().enumerate() {
            items.insert(item.key.clone(), index);
            if let Some(label) = &item.project {
                projects.insert(label.clone());
            }
            if !item.authorized {
                held.insert(item.key.clone());
            }
        }
        let membership: HashMap<ItemKey, String> = data
            .board
            .memberships
            .iter()
            .filter(|m| m.left_at.is_none())
            .map(|m| (m.key.clone(), m.sprint_id.clone()))
            .collect();

        // Retain authority order for ties. A missing rank follows any explicit rank.
        data.cards.sort_by_key(|card| {
            let rank = items.get(&card.key).and_then(|&i| data.board.items[i].rank);
            (rank.is_none(), rank, card.priority)
        });
        let closed: HashMap<_, _> = data
            .board
            .sprints
            .iter()
            .filter_map(|s| Some((s.id.clone(), s.completed_at?)))
            .collect();
        let mut final_rosters: HashMap<String, HashSet<ItemKey>> = HashMap::new();
        for membership in &data.board.memberships {
            if let Some(end) = closed.get(&membership.sprint_id) {
                if membership.joined_at <= *end && membership.left_at.is_none_or(|t| t >= *end) {
                    final_rosters
                        .entry(membership.sprint_id.clone())
                        .or_default()
                        .insert(membership.key.clone());
                }
            }
        }
        let mut children: HashMap<ItemKey, Vec<usize>> = HashMap::new();
        let mut search_text = Vec::with_capacity(data.cards.len());
        let mut unavailable = items.len();
        let mut links = HashMap::new();
        for (i, card) in data.cards.iter().enumerate() {
            links
                .entry(card.key.store.as_str())
                .or_insert_with(Vec::new)
                .push((card.key.orb_id.clone(), card.parent_id.clone()));
            let item = items.get(&card.key).map(|&i| &data.board.items[i]);
            search_text.push(
                format!(
                    "{} {} {} {} {}",
                    card.title,
                    card.key.store,
                    card.key.orb_id,
                    item.and_then(|m| m.project.as_deref()).unwrap_or_default(),
                    item.and_then(|m| m.assignee.as_deref()).unwrap_or_default(),
                )
                .to_lowercase(),
            );
            if items.contains_key(&card.key) {
                unavailable = unavailable.saturating_sub(1);
            }
            if let Some(parent) = &card.parent_id {
                let key = ItemKey {
                    store: card.key.store.clone(),
                    orb_id: parent.clone(),
                };
                children.entry(key).or_default().push(i);
            }
        }
        // Runtime subtasks belong in the parent's sprint view, even when held.
        // Keep direct membership separate for the move and unassign actions.
        let explicit: HashSet<_> = data
            .board
            .memberships
            .iter()
            .map(|m| &m.key)
            .chain(
                data.board
                    .items
                    .iter()
                    .filter(|item| item.space.is_some())
                    .map(|item| &item.key),
            )
            .collect();
        let mut inherited = HashMap::new();
        let mut scheduled: Vec<_> = membership
            .iter()
            .map(|(k, s)| (k.clone(), s.clone()))
            .collect();
        while let Some((parent, sprint)) = scheduled.pop() {
            for &index in children.get(&parent).into_iter().flatten() {
                let child = &data.cards[index].key;
                if !explicit.contains(child) && !inherited.contains_key(child) {
                    inherited.insert(child.clone(), sprint.clone());
                    scheduled.push((child.clone(), sprint.clone()));
                }
            }
        }
        let mut eligible = HashSet::new();
        for (store, links) in links {
            eligible.extend(
                data.board
                    .eligible_ids(store, links)
                    .into_iter()
                    .map(|orb_id| ItemKey {
                        store: store.to_owned(),
                        orb_id,
                    }),
            );
        }
        let mut pending: Vec<_> = held.iter().cloned().collect();
        while let Some(key) = pending.pop() {
            for &i in children.get(&key).into_iter().flatten() {
                let child = &data.cards[i].key;
                if held.insert(child.clone()) {
                    pending.push(child.clone());
                }
            }
        }
        Self {
            data: Arc::new(data),
            projects,
            unavailable,
            items,
            membership,
            children,
            held,
            eligible,
            inherited,
            final_rosters,
            search_text,
        }
    }

    pub fn effective_sprint(&self, key: &ItemKey) -> Option<&str> {
        self.sprint_id(key)
            .or_else(|| self.inherited.get(key).map(String::as_str))
    }

    pub fn sprint(&self, scope: &Scope) -> Option<&Sprint> {
        match scope {
            Scope::Sprint(id) => self.data.board.sprints.iter().find(|s| &s.id == id),
            _ => None,
        }
    }

    pub fn item(&self, key: &ItemKey) -> Option<&PlanningItem> {
        self.items.get(key).map(|&i| &self.data.board.items[i])
    }

    pub fn sprint_id(&self, key: &ItemKey) -> Option<&str> {
        self.membership.get(key).map(String::as_str)
    }

    pub fn held(&self, key: &ItemKey) -> bool {
        self.held.contains(key)
    }

    pub fn eligible(&self, key: &ItemKey) -> bool {
        self.eligible.contains(key)
    }

    pub fn children(&self, key: &ItemKey) -> &[usize] {
        self.children.get(key).map_or(&[], Vec::as_slice)
    }

    pub fn visible(
        &self,
        scope: &Scope,
        space: Option<&str>,
        project: Option<&str>,
        show_children: bool,
        query: &str,
    ) -> Vec<usize> {
        let search = query.trim().to_lowercase();
        let closed = self
            .sprint(scope)
            .filter(|s| s.status == SprintStatus::Completed);
        let mut matching: Vec<_> = self
            .data
            .cards
            .iter()
            .enumerate()
            .filter_map(|(i, card)| {
                // A closed sprint retains its roster even after cross-space transfers.
                let roster_space = closed.map_or(card.space.as_str(), |s| s.space.as_str());
                if space.is_some_and(|selected| selected != roster_space) {
                    return None;
                }
                if !search
                    .split_whitespace()
                    .all(|word| self.search_text[i].contains(word))
                {
                    return None;
                }
                if let Some(label) = project {
                    if self.item(&card.key).and_then(|p| p.project.as_deref()) != Some(label) {
                        return None;
                    }
                }
                let sprint = self.effective_sprint(&card.key);
                let matches = match scope {
                    Scope::All => true,
                    Scope::Inbox => {
                        sprint.is_none()
                            && card.parent_id.is_none()
                            && self.item(&card.key).is_none_or(|i| {
                                i.rank.is_none()
                                    && i.assignee.is_none()
                                    && i.project.is_none()
                                    && i.points.is_none()
                            })
                            && card.status == TaskStatus::Pending
                    }
                    Scope::Backlog => {
                        sprint.is_none()
                            && !matches!(card.status, TaskStatus::Done | TaskStatus::Cancelled)
                    }
                    Scope::Sprint(id) if closed.is_some() => self
                        .final_rosters
                        .get(id)
                        .is_some_and(|keys| keys.contains(&card.key)),
                    Scope::Sprint(id) => sprint == Some(id.as_str()),
                };
                matches.then_some(i)
            })
            .collect();
        if !show_children && search.is_empty() {
            // Keep an independently scheduled child visible when its parent is
            // outside the current sprint or project filter.
            let keys: HashSet<_> = matching.iter().map(|&i| &self.data.cards[i].key).collect();
            matching.retain(|&i| {
                let card = &self.data.cards[i];
                card.parent_id.as_ref().is_none_or(|id| {
                    !keys.contains(&ItemKey {
                        store: card.key.store.clone(),
                        orb_id: id.clone(),
                    })
                })
            });
        }
        matching
    }

    pub fn card(&self, key: &ItemKey) -> Option<&BoardCard> {
        self.data.cards.iter().find(|card| &card.key == key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orbs_client::orbs::{
        id::OrbId,
        planning::{PlanningBoard, PlanningChange},
    };

    #[test]
    fn space_filters_respect_explicit_backlogs_and_historical_rosters() {
        let mut planning = PlanningBoard::default();
        let parent = ItemKey {
            store: "local".into(),
            orb_id: OrbId::from_raw("orb-abc"),
        };
        let child = ItemKey {
            store: "local".into(),
            orb_id: parent.orb_id.child(1),
        };
        let at = chrono::Utc::now();
        for change in [
            PlanningChange::CreateSpace {
                space: "docs".into(),
            },
            PlanningChange::CreateSprint {
                id: "s1".into(),
                space: "default".into(),
                name: "First".into(),
                goal: None,
                start: None,
                end: None,
            },
            PlanningChange::StartSprint { id: "s1".into() },
            PlanningChange::Schedule {
                key: parent.clone(),
                sprint_id: "s1".into(),
            },
            PlanningChange::MoveToBacklog {
                key: child.clone(),
                space: "docs".into(),
            },
        ] {
            planning.apply(change, at).unwrap();
        }
        let snapshot = |board, space: &str| {
            let card = |key, parent_id, space: &str| BoardCard {
                key,
                parent_id,
                space: space.into(),
                title: "Issue".into(),
                priority: 1,
                blocked: false,
                status: TaskStatus::Pending,
            };
            Board::new(Snapshot {
                revision: 0,
                board,
                stores: Default::default(),
                cards: vec![
                    card(parent.clone(), None, space),
                    card(child.clone(), Some(parent.orb_id.clone()), "docs"),
                ],
            })
        };
        let board = snapshot(planning.clone(), "default");
        assert_eq!(board.visible(&Scope::All, None, None, true, ""), vec![0, 1]);
        assert_eq!(
            board.visible(&Scope::Backlog, Some("docs"), None, false, ""),
            vec![1]
        );
        let sprint = Scope::Sprint("s1".into());
        assert_eq!(
            board.visible(&sprint, Some("default"), None, true, ""),
            vec![0]
        );
        planning
            .apply(PlanningChange::CompleteSprint { id: "s1".into() }, at)
            .unwrap();
        planning
            .apply(
                PlanningChange::MoveToBacklog {
                    key: parent.clone(),
                    space: "docs".into(),
                },
                at + chrono::Duration::seconds(1),
            )
            .unwrap();
        let moved = snapshot(planning, "docs");
        assert_eq!(
            moved.visible(&sprint, Some("default"), None, true, ""),
            vec![0]
        );
        assert!(moved
            .visible(&sprint, Some("docs"), None, true, "")
            .is_empty());
        assert!(moved
            .visible(&Scope::All, Some("default"), None, true, "")
            .is_empty());
    }
}
