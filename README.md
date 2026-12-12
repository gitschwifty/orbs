# Orbs desktop

Orbs is a standalone GPUI planning window. You can open it without Dockyard.
To try the local macOS bundle with isolated sample data, run
`open -n dist/Orbs.app --args --sample` from this directory after packaging.
Double-clicking the bundle starts live mode and launches the bundled Orbs server on demand.

## Local layout

Keep `orbs`, `orbs-client`, `orbs-ui`, `orbs-server` and `orbs-app` as sibling checkouts.
The first three are Rust libraries. This repository owns the desktop executable.
Use the pinned Rust toolchain and a macOS development environment with Xcode
and Metal support. The dependency on GPUI enables runtime shaders.

## Launch modes

| Invocation | Data source |
| --- | --- |
| `orbs-app --sample` | Isolated, in-memory board. Edits disappear on exit. |
| `orbs-app` | The local Orbs server at `~/.orbs/server.sock`, started on demand. |
| `orbs-app --socket PATH` | An explicit Unix socket for an already running compatible service. |

For a first walkthrough, use sample mode. The default and Desktop spaces
each have an active sprint. Select Sprint 08 and open an issue.
Choose Sprint 09, review the confirmation, then move the issue. Switch to
Sprint 09 to see it there. The sample and live clients never fall back to
each other.

For an unbundled launch, install `orbs-server` beside `orbs-app` or on
`PATH`. Explicit sockets and sample mode never launch a server. Live
changes persist in the service. Creating issues requires an attached store.

## Planning workflow

Select **All spaces** for the combined board or choose a space for its
backlog and sprints. Use **+ New space** to run a separate planning cycle.
New issues and sprints use the selected space, falling back to `default`
in the global view. Project labels can span spaces. Moving an issue between
spaces keeps its source store and ID.

1. Choose **New issue** and select the source store. The issue appears in
   the backlog and Inbox. Inbox collects pending, unscheduled root issues
   without a rank, project, estimate or assignee.
2. Open an issue and choose **Edit planning details** to set the project,
   assignee, points and manual rank. Lower ranks come first. Agent priority
   and access stay unchanged.
3. Choose **New sprint**. Only the name is required. Select an issue's
   destination from its detail pane or drag it onto a sprint in the sidebar.
   Confirm the move. Each space can have one active sprint. Select **Start sprint**
   when ready. Starting a sprint or moving work into the active sprint lets
   agents start eligible issues immediately. You can add issues mid-sprint.
   Changes to other issues do not invalidate your edit.
4. Root issues must belong to the active sprint. Subtasks inherit access
   unless held or assigned elsewhere. Every ancestor must qualify.
   **Hold agent work** prevents new starts for the issue and its descendants.
   **Clear hold** removes only that issue’s hold. Dependencies still apply.
5. **Close sprint** stops new starts and preserves the roster. Running work
   continues after a hold, move or close. Move unfinished issues individually
   to a planned sprint or back to the backlog. Statuses on a closed sprint
   show current progress. Removed or detached issues may be unavailable.

Search covers titles, IDs, stores, projects and assignees. Save a search
and project combination, then select it in the sidebar to reuse it in any
sprint. Select the active saved filter and choose **Unsave filter** to remove
it. Use Command-F for search, Command-R to refresh, Tab and Shift-Tab for
navigation, Escape to dismiss a draft or selection, and Command-Q to quit.

## Local storage and reconnects

Live mode checks for changes every 20 seconds while browsing. Opening an
issue or editing pauses polling. Use Refresh to reconnect. On a connection
failure the last board stays visible and read-only. On startup, a compatible
cached snapshot can supply a timestamped offline view. There is no offline
write queue. If delivery is uncertain, refresh and inspect the change.
**Retry same request** reuses the exact operation ID and payload while this
window remains open.

macOS keeps a best-effort plaintext snapshot under
`~/Library/Caches/orbs-app/<endpoint>/board.json` and saved filters under
`~/Library/Application Support/orbs-app/<endpoint>/filters.json`. These
files can include issue titles, project labels, names and searches. The
directories and files use owner-only permissions. Sample mode stores
everything in memory and never opens the local socket.

## Local macOS bundle

Build both release executables. From this checkout, run
`ORBS_SERVER_BINARY=../orbs-server/target/release/orbs-server sh macos/bundle.sh target/release/orbs-app`
to assemble `dist/Orbs.app`. Omit the environment variable if both binaries
are in the same directory. The script accepts another output directory as its second
argument and refuses to replace an existing bundle. It uses local ad hoc
signing. Distribution signing, notarization and installation are separate.
