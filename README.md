# orbs-client

`BoardClient` gives synchronous callers a board snapshot and a way to submit
one planning change. The crate re-exports `orbs` for shared domain types.

On Unix, construct `LocalClient::new(socket_path)` with the supervisor control
socket and import `BoardClient` to use its methods. Run calls off the UI thread.
The adapter opens one Unix connection per live call and never reads or writes
project files. It uses newline-delimited JSON with a 16 MiB response limit
including the newline and ten-second read and write inactivity timeouts.

* `snapshot()` requests `read_board_v1`. The flat `board_v1` response contains
  the planning revision, planning board, store revisions and cards. Identify
  cards by the full store and orb key. Each card carries its effective space.
  The planning revision identifies a snapshot across spaces. The supervisor
  checks the versions of the records involved in each change.
* `snapshot_if_changed(revision, stores)` requests `read_board_if_changed_v1`.
  A matching planning revision and attached store map yield `None`. An old
  supervisor without conditional reads can still supply a full snapshot.
* `change(operation_id, base_revision, change)` sends `change_planning`.
  Use a fresh UUID and the snapshot's planning revision. The result is the
  revision from the matching accepted receipt. Unrelated changes can
  advance the journal between the snapshot and this receipt.
* `create_backlog(operation_id, base_revision, store_revision, store, title, space)`
  creates an unscheduled issue and returns its full item key. Supply the store
  revision from the same snapshot as the planning revision.

Callers control retries. If a reply is lost, repeat the identical operation
with its original UUID. On `RevisionConflict`, refresh the board and reconsider
the edit before submitting a new operation. `OperationConflict` means the
UUID was already used for different input. An internal write error can occur
after a journal append. Treat `Uncertain` like a lost reply and inspect the
board before retrying. Both `Uncertain` and `Rejected` preserve the
supervisor's code and detail.

## Offline display

Caching is disabled by default. Use `LocalClient::new(socket_path).with_cache(directory)`
with a dedicated directory under a trusted user-owned path. Each successful
`snapshot()` attempts to atomically replace the directory's single `board.json`
file. The directory must have mode `0700` and the file `0600`. The cache stores
board contents in plaintext. Use a separate directory for each socket.

Live reads always report live failures. Call `cached_snapshot()` explicitly to
show historical data with its UTC `saved_at` timestamp. A disabled or missing
cache, a different absolute socket path, or an unsupported version yields
`Ok(None)`. Corrupt or unreadable entries can return an error. Refresh from
the supervisor before allowing edits.
