use orbs::orb::Orb;
use orbs::planning::{ItemKey, PlanningChange};
use orbs_server::supervisor::ProjectEntry;
use orbs_server::supervisor::{
    LocalSupervisor, SharedStateMutation, StateOperation, SupervisorRequest, SupervisorResponse,
};
use uuid::Uuid;

fn attach(supervisor: &mut LocalSupervisor, name: &str, orb: &Orb) {
    supervisor
        .attach(ProjectEntry { name: name.into() })
        .unwrap();
    supervisor
        .project_mut(name)
        .unwrap()
        .accept(StateOperation::mutation(
            Uuid::new_v4(),
            0,
            SharedStateMutation::UpsertOrb { orb: orb.clone() },
        ))
        .unwrap();
}

fn edit(revision: u64, change: PlanningChange) -> SupervisorRequest {
    SupervisorRequest::ChangePlanning {
        operation_id: Uuid::new_v4(),
        base_revision: revision,
        change,
    }
}

#[test]
fn board_v1_wire_shape_only_exposes_card_fields() {
    use serde_json::json;
    let home = tempfile::tempdir().unwrap();
    let mut supervisor = LocalSupervisor::new(home.path().into());
    let orb = Orb::new("Card", "private body").with_priority(2);
    attach(&mut supervisor, "demo", &orb);
    let request = SupervisorRequest::ReadBoardV1;
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({"type": "read_board_v1"})
    );
    let response = supervisor.handle(request);
    let expected = json!({
        "type": "board_v1",
        "revision": 0,
        "board": {"spaces": ["default"], "sprints": [], "items": [], "memberships": []},
        "stores": {"demo": 1},
        "cards": [{
            "key": {"store": "demo", "orb_id": orb.id.as_str()},
            "space": "default", "title": "Card", "status": "pending", "priority": 2,
            "blocked": false, "parent_id": null
        }]
    });
    assert_eq!(serde_json::to_value(&response).unwrap(), expected);
    assert_eq!(
        serde_json::from_value::<SupervisorResponse>(expected).unwrap(),
        response
    );
}

#[test]
fn board_v1_scopes_dependencies_to_attached_stores_and_retains_offline_plans() {
    use orbs::dep::{DepEdge, EdgeType};
    let home = tempfile::tempdir().unwrap();
    let mut supervisor = LocalSupervisor::new(home.path().into());
    let blocker = Orb::new("Blocker", "");
    let orb = Orb::new("Shared", "").with_parent(blocker.id.clone(), None);
    for store in ["b", "a"] {
        attach(&mut supervisor, store, &orb);
    }
    let edge = DepEdge::new(blocker.id.clone(), orb.id.clone(), EdgeType::Blocks);
    supervisor
        .project_mut("a")
        .unwrap()
        .accept(StateOperation::mutation(
            Uuid::new_v4(),
            1,
            SharedStateMutation::Batch {
                mutations: vec![
                    SharedStateMutation::UpsertOrb {
                        orb: blocker.clone(),
                    },
                    SharedStateMutation::UpsertDependency { edge },
                ],
            },
        ))
        .unwrap();
    let key = ItemKey {
        store: "a".into(),
        orb_id: orb.id.clone(),
    };
    assert!(matches!(
        supervisor.handle(edit(0, PlanningChange::Hold { key: key.clone() })),
        SupervisorResponse::Accepted { .. }
    ));
    let snapshot = supervisor.handle(SupervisorRequest::ReadBoardV1);
    assert_eq!(snapshot, supervisor.handle(SupervisorRequest::ReadBoardV1));
    let SupervisorResponse::BoardV1 {
        revision,
        board,
        stores,
        cards,
    } = snapshot
    else {
        panic!("missing snapshot")
    };
    assert_eq!(revision, 1);
    assert_eq!(stores, [("a".into(), 2), ("b".into(), 1)].into());
    assert_eq!(cards.len(), 3);
    assert_eq!(cards[2].key.store, "b");
    assert!(!cards[2].blocked);
    let blocked = cards.iter().filter(|card| card.blocked).collect::<Vec<_>>();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].key, key);
    assert_eq!(blocked[0].parent_id, Some(blocker.id));
    drop(supervisor.detach("a"));
    let SupervisorResponse::BoardV1 {
        board: offline,
        stores,
        cards,
        ..
    } = supervisor.handle(SupervisorRequest::ReadBoardV1)
    else {
        panic!("missing snapshot after detach")
    };
    assert_eq!(offline, board);
    assert_eq!(offline.items[0].key, key);
    assert_eq!(stores, [("b".into(), 1)].into());
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].key.store, "b");
}

#[test]
fn mid_sprint_moves_use_issue_versions_and_current_sprint_status() {
    let home = tempfile::tempdir().unwrap();
    let mut supervisor = LocalSupervisor::new(home.path().into());
    let first = Orb::new("First", "");
    let other = Orb::new("Second", "");
    attach(&mut supervisor, "a", &first);
    attach(&mut supervisor, "b", &other);
    let schedule = |store: &str, orb: &Orb| PlanningChange::Schedule {
        key: ItemKey {
            store: store.into(),
            orb_id: orb.id.clone(),
        },
        sprint_id: "s".into(),
    };
    for request in [
        edit(
            0,
            PlanningChange::CreateSprint {
                space: "default".into(),
                id: "s".into(),
                name: "First".into(),
                goal: None,
                start: None,
                end: None,
            },
        ),
        edit(1, PlanningChange::StartSprint { id: "s".into() }),
        edit(1, schedule("a", &first)),
    ] {
        assert!(matches!(
            supervisor.handle(request),
            SupervisorResponse::Accepted { .. }
        ));
    }
    let plan = orbs_server::planning::load_board(home.path()).unwrap();
    assert!(plan.execution_allowed("a", &first.id));
    assert!(matches!(
        supervisor.handle(edit(2, PlanningChange::CompleteSprint { id: "s".into() })),
        SupervisorResponse::Accepted { .. }
    ));
    assert!(matches!(supervisor.handle(edit(2, schedule("b", &other))),
        SupervisorResponse::Rejected { code, .. } if code == "invalid_planning_change"));
}

#[test]
fn planning_is_shared_replayable_and_revision_checked() {
    let home = tempfile::tempdir().unwrap();
    let mut supervisor = LocalSupervisor::new(home.path().into());
    let orb = Orb::new("same id", "separate stores");
    for store in ["a", "b"] {
        attach(&mut supervisor, store, &orb);
    }
    let create = edit(
        0,
        PlanningChange::CreateSprint {
            space: "default".into(),
            id: "one".into(),
            name: "First".into(),
            goal: None,
            start: None,
            end: None,
        },
    );
    let response = supervisor.handle(create.clone());
    assert!(matches!(response, SupervisorResponse::Accepted { .. }));
    let schedule = |store: &str, revision| {
        edit(
            revision,
            PlanningChange::Schedule {
                key: ItemKey {
                    store: store.into(),
                    orb_id: orb.id.clone(),
                },
                sprint_id: "one".into(),
            },
        )
    };
    assert!(matches!(
        supervisor.handle(schedule("missing", 1)),
        SupervisorResponse::Rejected { .. }
    ));
    assert!(matches!(
        supervisor.handle(schedule("a", 1)),
        SupervisorResponse::Accepted { .. }
    ));
    // The store is part of identity, even for two copies of the same orb ID.
    let other = schedule("b", 1);
    let accepted = supervisor.handle(other.clone());
    assert!(matches!(&accepted, SupervisorResponse::Accepted { receipt } if receipt.revision == 3));
    assert!(matches!(
        supervisor.handle(schedule("b", 2)),
        SupervisorResponse::Rejected { code, .. } if code == "revision_conflict"
    ));
    let key = ItemKey {
        store: "b".into(),
        orb_id: orb.id.clone(),
    };
    assert!(matches!(
        supervisor.handle(edit(3, PlanningChange::Hold { key })),
        SupervisorResponse::Accepted { .. }
    ));
    let start = edit(
        1,
        PlanningChange::StartNextSprint {
            space: "default".into(),
        },
    );
    let started = supervisor.handle(start.clone());
    assert!(matches!(started, SupervisorResponse::Accepted { .. }));
    assert_eq!(supervisor.handle(start), started);
    assert!(
        matches!(supervisor.handle(edit(4, PlanningChange::StartNextSprint { space: "default".into() })),
        SupervisorResponse::Rejected { code, .. } if code == "revision_conflict")
    );
    assert_eq!(supervisor.project("b").unwrap().revision(), 1);
    drop(supervisor);
    let mut restarted = LocalSupervisor::new(home.path().into());
    assert_eq!(restarted.handle(create), response);
    assert_eq!(restarted.handle(other), accepted);
    assert!(matches!(restarted.handle(schedule("a", 1)),
        SupervisorResponse::Rejected { code, .. } if code == "revision_conflict"));
    let SupervisorResponse::Planning { revision, board } =
        restarted.handle(SupervisorRequest::ReadPlanning)
    else {
        panic!("missing board")
    };
    assert_eq!(revision, 5);
    assert_eq!(board.memberships.len(), 2);
    assert!(board.execution_allowed("a", &orb.id));
    assert!(!board.execution_allowed("b", &orb.id));
    assert_eq!(
        board,
        orbs_server::planning::load_board(home.path()).unwrap()
    );
}

#[test]
fn named_backlog_survives_restart_without_a_second_planning_write() {
    let home = tempfile::tempdir().unwrap();
    let mut supervisor = LocalSupervisor::new(home.path().into());
    let seed = Orb::new("Seed", "");
    attach(&mut supervisor, "demo", &seed);
    supervisor.handle(edit(
        0,
        PlanningChange::CreateSpace {
            space: "desktop".into(),
        },
    ));
    let operation_id = Uuid::new_v4();
    let request = |space: &str| SupervisorRequest::CreateBacklogV1 {
        operation_id,
        base_revision: 1,
        store_revision: 1,
        store: "demo".into(),
        title: "Draft".into(),
        space: space.into(),
    };
    supervisor.handle(edit(
        1,
        PlanningChange::CreateSpace {
            space: "docs".into(),
        },
    ));
    supervisor
        .project_mut("demo")
        .unwrap()
        .accept(StateOperation::mutation(
            Uuid::new_v4(),
            1,
            SharedStateMutation::UpsertOrb {
                orb: Orb::new("Other", ""),
            },
        ))
        .unwrap();
    let result = supervisor.handle(request("desktop"));
    let SupervisorResponse::BacklogCreatedV1 { ref key, .. } = result else {
        panic!()
    };
    drop(supervisor);
    let mut supervisor = LocalSupervisor::new(home.path().into());
    supervisor
        .attach(ProjectEntry {
            name: "demo".into(),
        })
        .unwrap();
    assert_eq!(supervisor.handle(request("desktop")), result);
    assert!(matches!(supervisor.handle(request("default")),
        SupervisorResponse::Rejected { code, .. } if code == "operation_conflict"));
    let SupervisorResponse::BoardV1 {
        cards, revision, ..
    } = supervisor.handle(SupervisorRequest::ReadBoardV1)
    else {
        panic!()
    };
    assert_eq!(revision, 2);
    assert_eq!(
        cards.iter().find(|c| &c.key == key).unwrap().space,
        "desktop"
    );
}
