use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{Duration, Utc};
use orbs_client::orbs::id::OrbId;
use orbs_client::orbs::planning::{
    ItemKey, Membership, PlanningBoard, PlanningChange, PlanningItem, PlanningVersions, Sprint,
    SprintStatus,
};
use orbs_client::orbs::task::TaskStatus::{Active, Done, Pending, Review};
use orbs_client::{BoardCard, BoardClient, ClientError, Snapshot};
use uuid::Uuid;

struct SampleClient(Mutex<State>);

struct State {
    snapshot: Snapshot,
    versions: PlanningVersions,
    receipts: HashMap<Uuid, (u64, PlanningChange, u64)>,
    created: HashMap<Uuid, (u64, u64, String, String, ItemKey)>,
}

impl SampleClient {
    fn state(&self) -> Result<MutexGuard<'_, State>, ClientError> {
        self.0
            .lock()
            .map_err(|_| ClientError::Protocol("sample board lock poisoned"))
    }
}

impl BoardClient for SampleClient {
    fn snapshot(&self) -> Result<Snapshot, ClientError> {
        Ok(self.state()?.snapshot.clone())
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
        let mut state = self.state()?;
        if let Some((base, rev, original, initial_space, key)) = state.created.get(&operation_id) {
            if (*base, *rev) == (base_revision, store_revision)
                && original == &title
                && key.store == store
                && initial_space == &space
            {
                return Ok(key.clone());
            }
            return Err(ClientError::OperationConflict(operation_id.to_string()));
        }
        if state.receipts.contains_key(&operation_id) {
            return Err(ClientError::OperationConflict(operation_id.to_string()));
        }
        let data = &mut state.snapshot;
        if !data.board.spaces.contains(&space) {
            return Err(ClientError::Rejected {
                code: "unknown_space".into(),
                detail: space,
            });
        }
        let current = data
            .stores
            .get(&store)
            .copied()
            .ok_or_else(|| ClientError::Rejected {
                code: "project_not_attached".into(),
                detail: store.clone(),
            })?;
        if data.revision < base_revision || current < store_revision {
            return Err(ClientError::RevisionConflict(
                "Refresh before creating this issue.".into(),
            ));
        }
        let key = ItemKey {
            store,
            orb_id: OrbId::from_raw(format!("orb-{}", operation_id.simple())),
        };
        data.cards.push(BoardCard {
            space: space.clone(),
            key: key.clone(),
            title: title.clone(),
            status: Pending,
            priority: 3,
            blocked: false,
            parent_id: None,
        });
        data.stores.insert(key.store.clone(), current + 1);
        state.created.insert(
            operation_id,
            (base_revision, store_revision, title, space, key.clone()),
        );
        Ok(key)
    }

    fn change(
        &self,
        operation_id: Uuid,
        base_revision: u64,
        change: PlanningChange,
    ) -> Result<u64, ClientError> {
        let mut state = self.state()?;
        if state.created.contains_key(&operation_id) {
            return Err(ClientError::OperationConflict(operation_id.to_string()));
        }
        if let Some((base, previous, accepted)) = state.receipts.get(&operation_id) {
            return if *base == base_revision && previous == &change {
                Ok(*accepted)
            } else {
                Err(ClientError::OperationConflict(operation_id.to_string()))
            };
        }
        let State {
            snapshot, versions, ..
        } = &mut *state;
        let required = versions.required_version(&snapshot.board, &change);
        if base_revision > snapshot.revision || base_revision < required {
            return Err(ClientError::RevisionConflict(format!(
                "record version {required}, observed at {base_revision}"
            )));
        }
        if let Some(key) = change.item_key() {
            if !snapshot.cards.iter().any(|card| &card.key == key) {
                return Err(ClientError::Rejected {
                    code: "unknown_item".into(),
                    detail: format!("{}:{}", key.store, key.orb_id.as_str()),
                });
            }
        }
        versions
            .apply(
                &mut snapshot.board,
                change.clone(),
                Utc::now(),
                snapshot.revision + 1,
            )
            .map_err(|error| ClientError::Rejected {
                code: "invalid_planning_change".into(),
                detail: error.to_string(),
            })?;
        for store in snapshot.stores.keys() {
            let mut spaces = snapshot.board.card_spaces(
                store,
                snapshot
                    .cards
                    .iter()
                    .filter(|c| &c.key.store == store)
                    .map(|c| {
                        (
                            c.key.orb_id.clone(),
                            c.parent_id.clone(),
                            Some(c.space.clone()),
                        )
                    }),
            );
            for card in snapshot.cards.iter_mut().filter(|c| &c.key.store == store) {
                if let Some(space) = spaces.remove(&card.key.orb_id) {
                    card.space = space;
                }
            }
        }
        snapshot.revision += 1;
        let accepted = snapshot.revision;
        state
            .receipts
            .insert(operation_id, (base_revision, change, accepted));
        Ok(accepted)
    }
}

pub(super) fn sample() -> Arc<dyn BoardClient> {
    let started = Utc::now() - Duration::days(6);
    let start = started.date_naive();
    let mut board = PlanningBoard::default();
    board.spaces.push("Desktop".into());
    board.sprints.push(Sprint {
        space: "default".into(),
        id: "sprint-08".into(),
        name: "Sprint 08".into(),
        goal: Some("Let teams share reports with guests.".into()),
        start: Some(start),
        end: Some(start + Duration::days(13)),
        status: SprintStatus::Active,
        started_at: Some(started),
        completed_at: None,
    });
    board.sprints.push(Sprint {
        space: "default".into(),
        id: "sprint-09".into(),
        name: "Sprint 09".into(),
        goal: Some("Give owners a history of report access.".into()),
        start: Some(start + Duration::days(14)),
        end: Some(start + Duration::days(27)),
        status: SprintStatus::Planned,
        started_at: None,
        completed_at: None,
    });

    board.sprints.push(Sprint {
        space: "Desktop".into(),
        id: "desktop-01".into(),
        name: "Keyboard navigation".into(),
        goal: Some("Make report sharing accessible from the keyboard.".into()),
        start: Some(start),
        end: Some(start + Duration::days(13)),
        status: SprintStatus::Active,
        started_at: Some(started),
        completed_at: None,
    });
    let mut cards = Vec::new();
    let sharing = Some("Sharing");
    let reports = Some("Reports");
    let mail = Some("Email");
    let mut add = |store: &str,
                   id: &str,
                   title: &str,
                   status,
                   priority,
                   project: Option<&str>,
                   assignee: Option<&str>,
                   points,
                   authorized,
                   blocked,
                   scheduled| {
        let key = ItemKey {
            store: store.into(),
            orb_id: OrbId::from_raw(id),
        };
        board.items.push(PlanningItem {
            space: Some("default".into()),
            key: key.clone(),
            project: project.map(str::to_owned),
            rank: Some((cards.len() as i64 + 1) * 100),
            assignee: assignee.map(str::to_owned),
            points: Some(points),
            authorized,
        });
        if scheduled {
            board.memberships.push(Membership {
                key: key.clone(),
                sprint_id: "sprint-08".into(),
                joined_at: started,
                left_at: None,
            });
        }
        cards.push(BoardCard {
            space: "default".into(),
            parent_id: key.orb_id.parent_id(),
            key,
            title: title.into(),
            status,
            priority,
            blocked,
        });
    };

    add(
        "web",
        "orb-341",
        "Preview reports as a guest",
        Pending,
        1,
        reports,
        Some("Maya"),
        3,
        true,
        false,
        true,
    );
    add(
        "api",
        "orb-342",
        "Send a reminder before links expire",
        Pending,
        2,
        mail,
        Some("Theo"),
        3,
        false,
        true,
        true,
    );
    add(
        "web",
        "orb-343",
        "Explain expired links to guests",
        Pending,
        3,
        sharing,
        None,
        1,
        false,
        false,
        true,
    );
    add(
        "web",
        "orb-338",
        "Build the report sharing dialog",
        Active,
        1,
        sharing,
        Some("Jules"),
        5,
        true,
        false,
        true,
    );
    add(
        "web",
        "orb-338.1",
        "Show confirmation after copying a link",
        Active,
        2,
        sharing,
        Some("Jules"),
        1,
        true,
        false,
        true,
    );
    add(
        "api",
        "orb-336",
        "Revoke guest access on request",
        Active,
        1,
        sharing,
        Some("Nina"),
        3,
        true,
        false,
        true,
    );
    add(
        "api",
        "orb-334",
        "Include the report name in invites",
        Review,
        2,
        mail,
        Some("Theo"),
        2,
        true,
        false,
        true,
    );
    add(
        "web",
        "orb-332",
        "Hide private notes in guest view",
        Review,
        1,
        reports,
        Some("Maya"),
        3,
        true,
        false,
        true,
    );
    add(
        "api",
        "orb-330",
        "Set a default link lifetime",
        Done,
        2,
        sharing,
        Some("Nina"),
        2,
        true,
        false,
        true,
    );
    add(
        "web",
        "orb-329",
        "Add a Share button to reports",
        Done,
        2,
        reports,
        Some("Jules"),
        1,
        true,
        false,
        true,
    );

    add(
        "api",
        "orb-345",
        "Record guest visits by report",
        Pending,
        2,
        reports,
        None,
        5,
        true,
        false,
        false,
    );
    add(
        "web",
        "orb-346",
        "Filter reports by last viewed date",
        Pending,
        3,
        reports,
        None,
        3,
        true,
        true,
        false,
    );
    cards.push(BoardCard {
        space: "Desktop".into(),
        key: ItemKey {
            store: "web".into(),
            orb_id: OrbId::from_raw("orb-347"),
        },
        title: "Add keyboard shortcuts to search".into(),
        status: Pending,
        priority: 3,
        blocked: false,
        parent_id: None,
    });

    let shortcuts = ItemKey {
        store: "web".into(),
        orb_id: OrbId::from_raw("orb-348"),
    };
    cards.push(BoardCard {
        key: shortcuts.clone(),
        space: "Desktop".into(),
        title: "Open the sharing dialog from the keyboard".into(),
        status: Active,
        priority: 2,
        blocked: false,
        parent_id: None,
    });
    board
        .apply(
            PlanningChange::Schedule {
                key: shortcuts.clone(),
                sprint_id: "desktop-01".into(),
            },
            started,
        )
        .expect("sample desktop sprint exists");
    board
        .apply(
            PlanningChange::SetMetadata {
                key: shortcuts,
                project: Some("Sharing".into()),
                rank: None,
                assignee: Some("Nina".into()),
                points: Some(2),
            },
            started,
        )
        .expect("valid sample metadata");
    Arc::new(SampleClient(Mutex::new(State {
        versions: PlanningVersions::default(),
        snapshot: Snapshot {
            revision: 1,
            board,
            stores: [("web".into(), 74), ("api".into(), 52)].into(),
            cards,
        },
        receipts: HashMap::new(),
        created: HashMap::new(),
    })))
}
