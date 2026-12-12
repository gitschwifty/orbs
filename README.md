# Orbs

Orbs is a local issue tracker and sprint planner. This repository contains
six Rust crates sharing one Cargo workspace, lockfile and build directory.

| Crate | Purpose |
| --- | --- |
| [orbs](crates/orbs) | Domain models, planning rules and JSONL storage |
| [orbs-cli](crates/orbs-cli) | Direct file-based CLI for repository-local work |
| [orbs-client](crates/orbs-client) | Shared protocol, Unix socket client and offline snapshots |
| [orbs-server](crates/orbs-server) | Local issue and sprint service with SQLite journals |
| [orbs-ui](crates/orbs-ui) | Reusable GPUI board |
| [orbs-app](crates/orbs-app) | Standalone macOS desktop application |

## Development

Run commands from the repository root. The default members cover the
library, CLI, client and server. The full workspace includes the native
desktop crates and requires a suitable development environment.

```sh
cargo test --locked
cargo test --locked --workspace
cargo build --locked -p orbs-app -p orbs-server
cargo run --locked -p orbs-app -- --sample
```

See the [desktop guide](crates/orbs-app/README.md) for macOS packaging.
A normal desktop launch starts the bundled service on demand. The sample
board runs entirely in memory. See the [server guide](crates/orbs-server/README.md)
for shared storage and the [client guide](crates/orbs-client/README.md) for
integration. Orboros lives in its own repository and consumes these crates.

## Core library

`orbs` is a standalone Rust library for modeling, storing, and querying
durable work items.

It grew out of Orboros, but it is not tied to Orboros. You can use it anywhere
you need append-only task records, dependency graphs, audit trails, hierarchical
work breakdowns, or lightweight local project state.

`orbs` is also an extension of Beads: it keeps the spirit of small,
file-backed work items while adding richer lifecycle state, typed dependency
edges, review metadata, audit events, session transcripts, and pipeline-local
stores.

The crate has no async runtime dependency and no knowledge of workers, IPC,
LLMs, CLIs, or daemon processes. Applications decide how work gets created,
displayed, routed, reviewed, or executed; `orbs` handles the durable data model
and local storage primitives.

## What It Provides

- Orb records with content-addressed, hierarchical IDs
- Task-style and phase-style lifecycles
- Append-only JSONL stores where the latest record wins
- Dependency edges with cycle checks and scheduling queries
- Audit events, comments, review reports, and confidence metadata
- Tree reconstruction for parent/child work breakdowns
- Pipeline directories with snapshots, compaction, and recovery helpers

## Sprint planning

`orbs::planning::PlanningBoard` groups work across stores. An `ItemKey`
contains the source store name and orb ID. The optional `project` label
can change without moving the orb or changing its identity. The board
also tracks manual rank, human assignee, story points and authorization.

Use `PlanningBoard::apply(change, at)` with a `PlanningChange` and a UTC
timestamp. The caller verifies the source orb exists and persists accepted
changes with their original timestamps. Sprints have optional goals and
dates and progress from planned to active to completed. Scheduling an item
again closes its previous membership and preserves that history. Use
`Unassign` to return it to the backlog.

Each space has its own backlog and one active sprint at a time. Use
`CreateSpace` for another planning cycle. Existing work belongs to `default`.
`MoveToBacklog` and `Schedule` can transfer work across spaces while keeping
its store, ID, project label and previous memberships. Sprint IDs are global.
`StartNextSprint` selects the earliest planned start date in its space, preserving
creation order for ties and putting undated sprints last. Dates alone never
start a sprint. Closing a sprint stops new admissions.

Use `eligible_ids` for the store's parent graph. Children inherit active
membership unless explicitly moved to the backlog or scheduled elsewhere.
Manual holds block entire subtrees. `Authorize` clears only the manual hold.
Use `execution_allowed` for a single root. Lifecycle and dependency rules
still apply.

## CLI

The crate also ships a small `orbs` CLI for direct local store operations. It
does not run workers, talk to a daemon, or know about Orboros. By default it
uses `.orbs/` in the current directory; pass `--state-dir <dir>` or set
`ORBS_STATE_DIR` to point somewhere else.

```bash
cargo run -p orbs-cli -- init
cargo install --locked --path crates/orbs-cli
```

```bash
# Create .orbs/orbs.jsonl, .orbs/deps.jsonl, and .orbs/events.jsonl
orbs init

# Create and inspect work items
orbs create "Write README" --type docs --priority 2 --label docs
orbs list --label docs
orbs show orb-k4f
orbs update orb-k4f --priority 1 --add-label release
orbs delete orb-k4f --reason "superseded"

# Manage dependency edges
orbs dep add orb-a orb-b --type blocks
orbs deps orb-b
orbs dep rm orb-a orb-b --type blocks

# Query local scheduling and hierarchy
orbs ready
orbs waiting
orbs pipeline
orbs tree orb-root
```

## Orb Basics

```rust
use orbs::orb::{Orb, OrbType, OrbStatus, OrbPhase};

// Create a task (default type)
let orb = Orb::new("Fix login bug", "Users can't log in with SSO");

// Create an epic (uses phase lifecycle)
let epic = Orb::new("User management", "Full CRUD for users")
    .with_type(OrbType::Epic)
    .with_priority(2);

// Create a child orb
let child = Orb::new("Add user creation endpoint", "POST /users")
    .with_parent(epic.id.clone(), None);
// child.parent_id == Some(epic.id)
// child.root_id == Some(epic.id)  (inherited)
```

### Lifecycle

Tasks use `status`, epics/features use `phase`:

```rust
// Task lifecycle
let mut task = Orb::new("Fix bug", "details");
assert_eq!(task.status, Some(OrbStatus::Pending));
task.set_status(OrbStatus::Active);
task.set_status(OrbStatus::Done);
assert!(task.closed_at.is_some());

// Epic lifecycle
let mut epic = Orb::new("Big feature", "details").with_type(OrbType::Epic);
assert_eq!(epic.phase, Some(OrbPhase::Pending));
epic.set_phase(OrbPhase::Speccing);
epic.set_phase(OrbPhase::Decomposing);
// ...continues through Refining, Review, Waiting, Executing, Done

// Deferral (only from inactive states)
let mut orb = Orb::new("Low priority", "later");
assert!(orb.defer()); // Pending -> Deferred
orb.undefer();         // Deferred -> Pending

// Soft delete
let mut orb = Orb::new("Duplicate", "oops");
orb.tombstone(Some("duplicate of orb-abc".into()));
assert!(orb.is_tombstoned());
```

### Content Hashing

Used for change detection (e.g. refinement termination):

```rust
let mut orb = Orb::new("Task", "description");
orb.update_content_hash();
let hash1 = orb.content_hash.clone();

orb.description = "changed description".into();
orb.update_content_hash();
assert_ne!(orb.content_hash, hash1); // content changed

orb.updated_at = chrono::Utc::now();  // metadata-only change
orb.update_content_hash();
// hash unchanged — content_hash ignores timestamps
```

### IDs

Content-addressed, hierarchical:

```rust
use orbs::id::OrbId;
use std::collections::HashSet;

// Generate from seed fields
let id = OrbId::generate("title", "desc", "user", 1234567890, &HashSet::new());
// e.g. "orb-k4f"

// Child IDs
let child_id = id.child(1);  // "orb-k4f.1"
let nested = child_id.child(3);  // "orb-k4f.1.3"

assert!(child_id.is_child());
assert_eq!(child_id.parent_id(), Some(id.clone()));
```

## Persistence

All stores use append-only JSONL. Latest entry per ID wins on read.

### OrbStore

```rust
use orbs::orb::Orb;
use orbs::orb_store::OrbStore;

let store = OrbStore::new("/path/to/orbs.jsonl");

// Write
let orb = Orb::new("Task", "description");
store.append(&orb)?;

// Update (appends new version)
let mut orb = orb;
orb.set_status(orbs::orb::OrbStatus::Done);
store.update(&orb)?;

// Read (deduplicates by ID, excludes tombstoned)
let all = store.load_all()?;
let by_id = store.load_by_id(&orb.id)?;
let pending = store.load_by_status(orbs::task::TaskStatus::Pending)?;
let epics = store.load_by_type(&orbs::orb::OrbType::Epic)?;
let children = store.load_children(&parent_id)?;

// Include tombstoned
let everything = store.load_all_including_tombstoned()?;

// For ID generation collision checking
let existing = store.existing_ids()?;
```

### DepStore

```rust
use orbs::dep::{DepEdge, EdgeType};
use orbs::dep_store::DepStore;
use orbs::id::OrbId;

let store = DepStore::new("/path/to/deps.jsonl");
let a = OrbId::from_raw("orb-a");
let b = OrbId::from_raw("orb-b");

// Add edge (rejects cycles on blocking edges)
store.add_edge(&a, &b, EdgeType::Blocks)?;

// Query
let from_a = store.edges_from(&a)?;    // edges where a is source
let to_b = store.edges_to(&b)?;        // edges where b is target
let all = store.all_edges()?;

// Remove (soft-delete)
store.remove_edge(&a, &b, EdgeType::Blocks)?;

// Scheduling queries (need an OrbStore for status lookups)
let orb_store = OrbStore::new("/path/to/orbs.jsonl");
let pipeline = store.pipeline(&orb_store)?;  // topological sort
let ready = store.ready(&orb_store)?;        // unblocked orbs
let waiting = store.waiting(&orb_store)?;    // blocked orbs

// Priority propagation
let priorities = store.effective_priorities(&orb_store)?;
// HashMap<OrbId, u8> — highest priority of transitive dependents
```

### AuditStore

```rust
use orbs::audit::{AuditEvent, EventType, Comment};
use orbs::audit_store::AuditStore;

let store = AuditStore::new("/path/to/events.jsonl");

// Log an event
store.log_event(AuditEvent::new(
    orb_id.clone(),
    EventType::StatusChanged,
    "system",
    Some("pending -> active".into()),
))?;

// Add a comment
store.add_comment(Comment::new(
    orb_id.clone(),
    "reviewer",
    "Looks good, but needs tests",
))?;

// Query
let events = store.events_for_orb(&orb_id)?;
let comments = store.comments_for_orb(&orb_id)?;
let all = store.all_events()?;
```

## Tree Reconstruction

Build orb hierarchies from parent_id relationships:

```rust
use orbs::tree::{build_orb_tree, build_full_timeline, leaves, depth, flatten, critical_path};

// Build tree from a root orb
if let Some(tree) = build_orb_tree(&orb_store, &root_id) {
    println!("Depth: {}", depth(&tree));
    println!("Leaves: {}", leaves(&tree).len());

    // All orbs in pre-order
    for orb in flatten(&tree) {
        println!("  {} — {}", orb.id, orb.title);
    }

    // Longest blocking chain
    let crit = critical_path(&tree, &dep_store);
    println!("Critical path: {} orbs", crit.len());
}

// Full timeline with dep edges
let timeline = build_full_timeline(&orb_store, &dep_store, &root_id);
println!("Total orbs: {}, Max depth: {}", timeline.total_orbs, timeline.max_depth);
```

## Pipeline Directories

Isolated work directories per pipeline:

```rust
use orbs::pipeline::{create_pipeline, snapshot, compact, resolve_store, recover_pipeline};

let base_dir = Path::new("/path/to/project/.orbs");

// Create pipeline directory structure
let pipeline = create_pipeline(base_dir, &epic_orb)?;
// Creates: pipelines/epic-k4f/orbs.jsonl, deps.jsonl, events.jsonl, snapshots/, history/

// Pipeline has its own stores
let pipe_store = pipeline.orb_store();
let pipe_deps = pipeline.dep_store();

// Snapshot current state
snapshot(&pipeline, "decomposition")?;
// Copies to: snapshots/decomposition/

// Multiple snapshots auto-number
snapshot(&pipeline, "refinement")?;   // snapshots/refinement/
snapshot(&pipeline, "refinement")?;   // snapshots/refinement-1/

// Compact (deduplicate, archive old entries)
compact(&pipeline)?;

// Store routing — finds the right store for an orb
let store = resolve_store(base_dir, &orb_id)?;
// Checks pipeline dirs first, falls back to canonical store

// Recovery after interruption
recover_pipeline(&pipeline)?;
// Restores from latest snapshot if .lock file is stale
```
