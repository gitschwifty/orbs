# Orbs server

This process owns the local issue stores and the shared sprint board.
It runs independently of the desktop, Dockyard and Orboros. It never
starts agents. A new user gets one store called `local` and a space
called `default`. A store identifies the source of an issue. A space
groups sprints. Project labels are optional.

## Running locally

Keep `orbs`, `orbs-client` and `orbs-server` in sibling directories.
Build with `cargo build --locked` in this checkout. Run
`target/debug/orbs-server` in the foreground, or put the executable
beside a managed client or on its PATH for automatic startup.
The desktop bundle includes its own copy. A standalone Orboros CLI
needs a running server or a discoverable binary.

For an isolated session, pass `--home /absolute/path/to/disposable/home`.
The server creates a private `.orbs` directory there. It refuses a
non-private directory or a second process. A managed server can continue
running after a client exits. Only the lock owner can retire a stale socket.

## Data and protocol

Clients send one newline-terminated JSON request per connection to
`~/.orbs/server.sock`. The request limit is 16 MiB including the newline.
Use `orbs_client::LocalClient` and `BoardClient` for board reads and edits.
Use `ensure_store` to register a named store. Orboros queue attachment
and detachment never remove a store from the board.

- `catalog.sqlite3` remembers registered stores.
- `planning/operations.sqlite3` stores planning events and receipts.
- `stores/<key>/operations.sqlite3` stores each store's mutation history.
  Record versions rebuild from these receipts. Retries must preserve
  the original operation ID and payload.
- The service projects accepted changes to local JSONL for existing readers.
  Treat these files as read-only. Do not point a direct file writer at them.

The databases are local and contain plaintext data. Stop the service before
copying the entire directory for backup. The service never scans an Orboros
home. On first use a legacy operations.jsonl already in a journal directory
can seed that database transactionally. Do not combine old and new journals.
A repository import into an empty store copies the latest issue and edge
records only. It does not recover a previous supervisor's planning history.

## Future transport

The Unix listener decodes typed commands and calls the service handler.
A future authenticated transport can call the same handler after validating
workspace permissions. Keep direct store mutations and local paths private.
There is no TCP listener or remote authentication in this version.
