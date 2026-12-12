use orbs_client::{socket_path, BoardClient, LocalClient};
use orbs_server::supervisor::{serve_local_socket, LocalSupervisor};
use uuid::Uuid;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn client_can_plan_without_an_agent_runtime() {
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let home = tmp.path();
    let service = LocalSupervisor::open(home.into()).unwrap();
    let listener = tokio::net::UnixListener::bind(socket_path(home)).unwrap();
    let client = LocalClient::new(socket_path(home));
    let task = tokio::spawn(serve_local_socket(
        listener,
        std::sync::Arc::new(tokio::sync::Mutex::new(service)),
    ));
    client.ensure_store("demo").unwrap();
    let board = client.snapshot().unwrap();
    let id = Uuid::new_v4();
    let create = || {
        client
            .create_backlog(
                id,
                board.revision,
                board.stores["demo"],
                "demo".into(),
                "First issue".into(),
                "default".into(),
            )
            .unwrap()
    };
    let key = create();
    assert_eq!(create(), key);
    let updated = client
        .snapshot_if_changed(board.revision, &board.stores)
        .unwrap()
        .unwrap();
    assert_eq!(updated.cards.len(), 1);
    assert_eq!(updated.cards[0].key, key);
    assert!(client
        .snapshot_if_changed(updated.revision, &updated.stores)
        .unwrap()
        .is_none());
    assert!(!home.join(".orboros").exists());
    task.abort();
}

#[test]
fn restart_recovers_stores_and_issues_and_excludes_a_second_process() {
    use std::{
        process::{Child, Command},
        thread::sleep,
        time::Duration,
    };
    struct Running(Child);
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let home = temp.path();
    let client = LocalClient::new(socket_path(home));
    let spawn = || {
        Running(
            Command::new(env!("CARGO_BIN_EXE_orbs-server"))
                .arg("--home")
                .arg(home)
                .spawn()
                .unwrap(),
        )
    };
    let start = || {
        let child = spawn();
        for _ in 0..150 {
            if client.snapshot().is_ok() {
                return child;
            }
            sleep(Duration::from_millis(20));
        }
        panic!("server didn't start");
    };
    let first = start();
    let mut second = spawn();
    assert!(!second.0.wait().unwrap().success());
    assert_eq!(client.snapshot().unwrap().stores["local"], 0);
    client.ensure_store("other").unwrap();
    let id = Uuid::new_v4();
    let create = || {
        client
            .create_backlog(
                id,
                0,
                0,
                "other".into(),
                "Persist me".into(),
                "default".into(),
            )
            .unwrap()
    };
    let key = create();
    drop(first);
    let _restarted = start();
    assert_eq!(create(), key);
    let board = client.snapshot().unwrap();
    assert_eq!(board.stores["other"], 1);
    assert_eq!(board.cards.len(), 1);
    assert_eq!(board.cards[0].key, key);
}
