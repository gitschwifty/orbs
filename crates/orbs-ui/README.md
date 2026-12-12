# Orbs UI

`BoardView` is a reusable GPUI entity. A host supplies an
`Arc<dyn orbs_client::BoardClient>` and a short source label. Call
`orbs_ui::install_keymap(cx)` once at host startup to register the
`OrbsTextInput` keyboard context.

```rust,ignore
let board = cx.new(move |cx| {
    orbs_ui::BoardView::new(client, "Local", cx).read_only()
});
```

Use `.read_only()` for a session console. An editable host allows backlog issue
creation, spaces, planning metadata, sprint lifecycle, moves and manual holds.
The authority must enforce client permissions independently.
The UI owns no sockets, credentials, process supervision or application menus.

## Board behavior

- The board opens on All issues across all spaces. Select a space to filter
  issues, Inbox, Backlog and the sprint list. New issues and sprints use
  the selected space, or `default` from All spaces.
- Open issue details to move work to any space’s backlog or open sprint.
  Dragging to Backlog keeps the current space. Confirm each move before
  saving. Moving an inherited subtask to a backlog stops sprint inheritance.
- Inbox shows
  pending, unscheduled roots without a rank, project, estimate or assignee.
  Backlog shows open work with no direct or inherited sprint. Both use
  the ranked list. Other views switch between a list and a board.
- Each space can have one active sprint. Root issues must belong to it for agents
  to start. Subtasks inherit access unless held, parked or scheduled elsewhere.
  Every ancestor must qualify. Clearing a hold leaves sprint assignments intact.
- Rank sorts before priority. Child cards collapse when their parent is
  already visible. Open the parent to inspect them or select Show subtasks.
- Columns reflect execution state. Failed and cancelled work has a separate
  lane. Dependency blocks and inherited planning holds are shown separately.
- Progress reflects visible cards. Completed sprints reconstruct membership
  at close from membership intervals, even after moves between spaces.
  Statuses and card spaces are live. Workflow lanes
  reflect lifecycle state and never accept drops to force a transition.
- A host can supply `attach_filters` with a `FilterStore` for saved queries
  and project labels. Otherwise these last for the lifetime of the view.
- A host may call `refresh(cx)` on a notification. The view serializes
  operations and avoids replacing a pending confirmation. A stale edit
  reloads the board for review. The client never silently resubmits it.
  Call `start_polling` once to opt into 20-second conditional reads.
  Cached fallback is read-only until a live snapshot succeeds.

The sample host lives in the [orbs-app crate](../orbs-app). The client uses
blocking methods on a background executor, so a future service adapter
can implement the same interface without introducing network code here.
