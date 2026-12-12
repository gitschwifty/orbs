mod tools;
use crate::edit::Editor;
use gpui::{
    div, prelude::*, px, relative, rgb, Context, Div, FontWeight, SharedString, Stateful, Window,
};
use orbs_client::{
    orbs::{
        planning::{PlanningChange, SprintStatus},
        task::TaskStatus,
    },
    BoardCard,
};
use tools::DragIssue;

use crate::{
    model::{Board, Lane, Scope},
    BoardView,
};

const INK: u32 = 0x222339;
const MUTED: u32 = 0x676b80;
const LINE: u32 = 0xe1e3ec;
const PAPER: u32 = 0xffffff;
const CANVAS: u32 = 0xf6f7fb;
const RAIL: u32 = 0x202139;
const ACCENT: u32 = 0x6053cf;
const INDIGO: u32 = 0xeceaff;
const GREEN: u32 = 0x158363;
const RUST: u32 = 0xb24c31;

fn row() -> Div {
    div().flex().items_center().gap_2()
}

fn stack() -> Div {
    div().flex().flex_col().min_w_0()
}

fn small(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .text_color(rgb(MUTED))
        .child(text.into())
}

fn dot(color: u32) -> Div {
    div()
        .size(px(8.))
        .rounded_full()
        .flex_shrink_0()
        .bg(rgb(color))
}

fn tag(label: impl Into<SharedString>, ink: u32, background: u32) -> Div {
    div()
        .rounded_md()
        .px_2()
        .py_1()
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(ink))
        .bg(rgb(background))
        .truncate()
        .child(label.into())
}

fn status(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Pending => "To do",
        TaskStatus::Active => "In progress",
        TaskStatus::Review => "In review",
        TaskStatus::Done => "Done",
        TaskStatus::Failed => "Failed",
        TaskStatus::Cancelled => "Cancelled",
    }
}

fn action(
    id: impl Into<SharedString>,
    cx: &Context<BoardView>,
    f: impl Fn(&mut BoardView, &mut Context<BoardView>) + 'static,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .tab_index(0)
        .cursor_pointer()
        .rounded_md()
        .focus(|s| s.border_1().border_color(rgb(0x998eff)))
        .on_click(cx.listener(move |view, _, _, cx| {
            f(view, cx);
            cx.notify();
        }))
}

fn button(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    cx: &Context<BoardView>,
    f: impl Fn(&mut BoardView, &mut Context<BoardView>) + 'static,
) -> Stateful<Div> {
    action(id, cx, f)
        .px_3()
        .py_2()
        .bg(rgb(PAPER))
        .border_1()
        .border_color(rgb(LINE))
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .hover(|s| s.border_color(rgb(0xa6a1ea)))
        .child(text.into())
}

fn section(text: &'static str) -> Div {
    div()
        .pt_5()
        .pb_1()
        .px_3()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(0xa1a4bf))
        .child(text)
}

fn nav(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    active: bool,
    cx: &Context<BoardView>,
    f: impl Fn(&mut BoardView, &mut Context<BoardView>) + 'static,
) -> Stateful<Div> {
    action(id, cx, f)
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap_2()
        .px_3()
        .py_2()
        .bg(rgb(if active { 0x424269 } else { RAIL }))
        .text_color(rgb(if active { PAPER } else { 0xd2d4e5 }))
        .hover(|s| s.bg(rgb(0x383957)))
        .child(div().flex_1().truncate().child(title.into()))
}

impl BoardView {
    fn sidebar(&self, board: &Board, cx: &Context<Self>) -> Div {
        let mut menu = stack()
            .id("navigation")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_1()
            .child(section("SPACES"))
            .child(nav(
                "all-spaces",
                "All spaces",
                self.space.is_none(),
                cx,
                |v, _| v.choose_space(None),
            ));
        for (i, space) in board.data.board.spaces.iter().enumerate() {
            let name = space.clone();
            menu = menu.child(nav(
                format!("space-{i}"),
                name.clone(),
                self.space.as_ref() == Some(space),
                cx,
                move |v, _| v.choose_space(Some(name.clone())),
            ));
        }
        if self.editable() {
            menu = menu.child(nav("new-space", "+ New space", false, cx, |v, cx| {
                v.open_editor(Editor::space(cx));
            }));
        }
        menu = menu
            .child(section("WORKSPACE"))
            .child(nav(
                "all",
                "All issues",
                self.scope == Scope::All,
                cx,
                |v, _| v.go_to(Scope::All),
            ))
            .child(nav(
                "inbox",
                "Inbox",
                self.scope == Scope::Inbox,
                cx,
                |v, cx| {
                    v.reset_filters(cx);
                    v.go_to(Scope::Inbox);
                },
            ))
            .child(self.drop_target(
                nav(
                    "backlog",
                    "Backlog",
                    self.scope == Scope::Backlog,
                    cx,
                    |v, _| v.go_to(Scope::Backlog),
                ),
                None,
                cx,
            ))
            .child(section("SPRINTS"));
        let mut has_sprints = false;
        for (i, sprint) in board.data.board.sprints.iter().enumerate() {
            if self
                .space
                .as_ref()
                .is_some_and(|space| *space != sprint.space)
            {
                continue;
            }
            has_sprints = true;
            let scope = Scope::Sprint(sprint.id.clone());
            let (label, color) = match sprint.status {
                SprintStatus::Active => ("Active", 0x74dab4),
                SprintStatus::Planned => ("Planned", 0xc2baff),
                SprintStatus::Completed => ("Closed", 0xa1a4bf),
            };
            let subtitle = if self.space.is_none() {
                format!("{} · {label}", sprint.space)
            } else {
                label.to_owned()
            };
            let active = self.scope == scope;
            let link = action(format!("sprint-{i}"), cx, move |v, _| {
                v.go_to(scope.clone())
            })
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .flex_shrink_0()
            .bg(rgb(if active { 0x424269 } else { RAIL }))
            .text_color(rgb(if active { PAPER } else { 0xd2d4e5 }))
            .hover(|s| s.bg(rgb(0x383957)))
            .child(div().w(px(160.)).truncate().child(sprint.name.clone()))
            .child(
                small(subtitle)
                    .w(px(160.))
                    .text_color(rgb(color))
                    .truncate(),
            );
            menu = menu.child(if sprint.status == SprintStatus::Completed {
                link
            } else {
                self.drop_target(link, Some(sprint.id.clone()), cx)
            });
        }
        if !has_sprints {
            menu = menu.child(small("No sprints yet").px_3().text_color(rgb(0xb7b9d0)));
        }
        if self.editable() {
            menu = menu.child(nav("new-sprint", "+ New sprint", false, cx, |v, cx| {
                v.open_editor(Editor::sprint(None, v.creation_space(), cx));
            }));
        }
        menu = menu.child(section("PROJECT FILTER")).child(nav(
            "all-projects",
            "All projects",
            self.project.is_none(),
            cx,
            |v, _| {
                v.project = None;
                v.select(None);
            },
        ));
        for (i, label) in board.projects.iter().enumerate() {
            let project = label.clone();
            menu = menu.child(nav(
                format!("project-{i}"),
                label.clone(),
                self.project.as_ref() == Some(label),
                cx,
                move |v, _| {
                    v.project = Some(project.clone());
                    v.select(None);
                },
            ));
        }
        if !self.filters.entries.is_empty() {
            menu = menu.child(section("SAVED FILTERS"));
            let current = self.current_filter(cx);
            for (i, filter) in self.filters.entries.iter().enumerate() {
                let filter = filter.clone();
                menu = menu.child(nav(
                    format!("filter-{i}"),
                    filter.label(),
                    current == filter,
                    cx,
                    move |v, cx| {
                        v.select(None);
                        v.project = filter.project.clone();
                        v.search
                            .update(cx, |field, cx| field.set_text(filter.query.clone(), cx));
                    },
                ));
            }
        }
        if let Some(error) = &self.filters.error {
            menu = menu.child(
                small(format!("Saved filters unavailable. {error}")).text_color(rgb(0xffb899)),
            );
        }
        stack()
            .flex_shrink_0()
            .w(px(213.))
            .bg(rgb(RAIL))
            .p_3()
            .text_color(rgb(PAPER))
            .child(
                row()
                    .px_3()
                    .py_4()
                    .gap_3()
                    .child(
                        div()
                            .size(px(25.))
                            .rounded_full()
                            .border_2()
                            .border_color(rgb(0xaca5ff))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(dot(0xaca5ff)),
                    )
                    .child(
                        div()
                            .text_size(px(23.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Orbs"),
                    ),
            )
            .child(menu)
            .child(
                row()
                    .px_3()
                    .py_3()
                    .child(dot(if self.stale { 0xef9869 } else { 0x74dab4 }))
                    .child(if self.stale {
                        "Offline".to_owned()
                    } else {
                        self.source.clone()
                    })
                    .child(
                        small(match board.data.stores.len() {
                            1 => "·  1 store".to_owned(),
                            n => format!("·  {n} stores"),
                        })
                        .text_color(rgb(0xc0c2d6)),
                    ),
            )
    }

    fn tile(&self, board: &Board, index: usize, cx: &Context<Self>) -> Stateful<Div> {
        let card = &board.data.cards[index];
        let key = card.key.clone();
        let item = board.item(&key);
        let children = board.children(&key).len();
        let mut badges = row()
            .flex_wrap()
            .child(tag(card.space.clone(), GREEN, 0xe0f4ec));
        if let Some(project) = item.and_then(|i| i.project.as_ref()) {
            badges = badges.child(tag(project.clone(), ACCENT, INDIGO));
        }
        if card.blocked {
            badges = badges.child(tag("Blocked", RUST, 0xffeee7));
        }
        if board.held(&key) {
            badges = badges.child(tag("Held", MUTED, 0xeff0f5));
        } else if !board.eligible(&key) {
            badges = badges.child(tag("Outside active scope", MUTED, 0xeff0f5));
        }
        if matches!(card.status, TaskStatus::Failed | TaskStatus::Cancelled) {
            badges = badges.child(tag(status(card.status), RUST, 0xffeee7));
        }
        let assignee = item
            .and_then(|i| i.assignee.as_deref())
            .unwrap_or("Unassigned");
        let mut footer = row()
            .pt_1()
            .child(small(assignee.to_owned()).flex_1().truncate());
        if children > 0 {
            footer = footer.child(small(format!("{children} sub")));
        }
        if let Some(points) = item.and_then(|i| i.points) {
            footer = footer.child(small(format!("{points} pt")).font_weight(FontWeight::MEDIUM));
        }
        // Keep the full key in the inspector and use a short UUID on cards.
        let id = key.orb_id.as_str();
        let identity = match id.strip_prefix("orb-") {
            Some(token) if token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit()) => {
                format!("{} / orb-{}…", key.store, &token[..8])
            }
            _ => format!("{} / {}", key.store, id),
        };
        let selected = self.selected.as_ref() == Some(&key);
        let mut tile = action(format!("issue-{index}"), cx, move |v, _| {
            v.select(Some(key.clone()))
        })
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap_3()
        .rounded_lg()
        .p_3()
        .bg(rgb(PAPER))
        .border_1()
        .border_color(rgb(if selected { ACCENT } else { LINE }))
        .hover(|s| s.border_color(rgb(0xa6a1ea)))
        .child(row().child(small(identity).flex_1().truncate()).child(
            small(format!("P{}", card.priority)).text_color(rgb(if card.priority == 1 {
                RUST
            } else {
                MUTED
            })),
        ))
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .line_clamp(3)
                .child(card.title.clone()),
        )
        .child(badges)
        .child(footer);
        if self.editable() {
            tile = tile.on_drag(
                DragIssue {
                    owner: self.instance,
                    key: card.key.clone(),
                    title: card.title.clone(),
                },
                |drag, _, _, cx| cx.new(|_| drag.clone()),
            );
        }
        tile
    }

    fn columns(&self, board: &Board, indices: &[usize], cx: &Context<Self>) -> Stateful<Div> {
        let mut lanes = div()
            .id("lanes")
            .flex()
            .flex_1()
            .min_h_0()
            .gap_3()
            .overflow_x_scroll();
        for (i, (lane, name, color)) in [
            (Lane::Todo, "To do", 0x9296ae),
            (Lane::Active, "In progress", 0x7663e5),
            (Lane::Review, "In review", 0xe09a32),
            (Lane::Done, "Done", GREEN),
            (Lane::Exceptions, "Exceptions", RUST),
        ]
        .into_iter()
        .enumerate()
        {
            let cards: Vec<_> = indices
                .iter()
                .copied()
                .filter(|&index| Lane::of(board.data.cards[index].status) == lane)
                .collect();
            if lane == Lane::Exceptions && cards.is_empty() {
                continue;
            }
            let heading = row()
                .py_2()
                .px_1()
                .child(dot(color))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                .child(small(cards.len().to_string()));
            let mut list = stack()
                .id(("lane", i))
                .flex_1()
                .min_h_0()
                .gap_3()
                .overflow_y_scroll();
            if cards.is_empty() {
                list = list.child(small("No issues").px_3().py_5());
            } else {
                list = list.children(cards.into_iter().map(|idx| self.tile(board, idx, cx)));
            }
            lanes = lanes.child(
                stack()
                    .min_w(px(224.))
                    .flex_1()
                    .gap_2()
                    .child(heading)
                    .child(list),
            );
        }
        lanes
    }

    fn details(&self, board: &Board, card: &BoardCard, cx: &Context<Self>) -> Stateful<Div> {
        let item = board.item(&card.key);
        let mut pane = stack()
            .id("details")
            .flex_shrink_0()
            .w(px(318.))
            .bg(rgb(PAPER))
            .border_l_1()
            .border_color(rgb(LINE))
            .p_5()
            .gap_3()
            .overflow_y_scroll()
            .child(
                row()
                    .justify_between()
                    .child(small("ISSUE DETAILS"))
                    .child(button("close", "Close", cx, |v, _| v.select(None))),
            )
            .child(small(format!("{} / {}", card.key.store, card.key.orb_id)).truncate())
            .child(
                div()
                    .text_size(px(19.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(card.title.clone()),
            );
        let current = board.effective_sprint(&card.key);
        let sprint = board
            .data
            .board
            .sprints
            .iter()
            .find(|s| Some(s.id.as_str()) == current);
        let admission = if item.is_some_and(|i| !i.authorized) {
            "Held"
        } else if board.held(&card.key) {
            "Held by parent"
        } else if !board.eligible(&card.key) {
            "Outside active scope"
        } else if board.sprint_id(&card.key).is_none() {
            "Inherited from parent"
        } else {
            "In active sprint"
        };
        for (field, value) in [
            ("Status", status(card.status)),
            ("Space", card.space.as_str()),
            ("Sprint", sprint.map_or("None", |s| s.name.as_str())),
            (
                "Project",
                item.and_then(|i| i.project.as_deref()).unwrap_or("None"),
            ),
            (
                "Assignee",
                item.and_then(|i| i.assignee.as_deref())
                    .unwrap_or("Unassigned"),
            ),
            ("Agent access", admission),
        ] {
            pane = pane.child(
                row()
                    .justify_between()
                    .child(small(field))
                    .child(div().truncate().child(value.to_owned())),
            );
        }
        if card.blocked {
            pane = pane.child(small("Waiting for a dependency").text_color(rgb(RUST)));
        }
        if let Some(rank) = item.and_then(|i| i.rank) {
            pane = pane.child(small(format!("Manual rank · {rank}")));
        }
        if let Some(points) = item.and_then(|i| i.points) {
            pane = pane.child(small(format!("Story points · {points}")));
        }
        if !board.children(&card.key).is_empty() {
            pane = pane.child(small("SUBTASKS").pt_3());
            for &index in board.children(&card.key) {
                let child = &board.data.cards[index];
                let key = child.key.clone();
                pane = pane.child(button(
                    format!("child-{index}"),
                    child.title.clone(),
                    cx,
                    move |v, _| v.select(Some(key.clone())),
                ));
            }
        }
        if self.read_only {
            return pane.child(small("Read-only view"));
        }
        if !self.editable() {
            return pane.child(small("Editing is paused until the board is up to date."));
        }
        if let Some(change) = &self.pending {
            let target = match change {
                PlanningChange::Schedule { sprint_id, .. } => board
                    .data
                    .board
                    .sprints
                    .iter()
                    .find(|s| &s.id == sprint_id)
                    .map_or_else(
                        || "this sprint".to_owned(),
                        |s| format!("{} / {}", s.space, s.name),
                    ),
                PlanningChange::MoveToBacklog { space, .. }
                    if matches!(card.status, TaskStatus::Done | TaskStatus::Cancelled) =>
                {
                    format!("{space} / All issues without a sprint")
                }
                PlanningChange::MoveToBacklog { space, .. } => format!("{space} / Backlog"),
                _ => "the backlog".to_owned(),
            };
            return pane.child(div().pt_3().child(format!("Move to {target}?")))
                .child(small(match change {
                    PlanningChange::Schedule { sprint_id, .. } if board.data.board.sprints.iter()
                        .any(|s| &s.id == sprint_id && s.status == SprintStatus::Active) =>
                        "Agents may start this issue and its descendants immediately. Holds, ancestor restrictions and dependencies still apply.",
                    PlanningChange::Schedule { .. } =>
                        "Agents can start this issue when the sprint starts. If it starts during this move, the issue may run immediately.",
                    _ => "This prevents new starts for this issue and its descendants until they qualify for an active sprint. Running workers continue.",
                }))
                .child(row().child(button("cancel", "Cancel", cx, |v, _| v.pending = None))
                    .child(button("confirm", "Move issue", cx, |v, cx| v.confirm(cx))
                        .bg(rgb(ACCENT)).text_color(rgb(PAPER))));
        }
        pane = pane
            .child(self.issue_actions(board, card, cx))
            .child(small("MOVE TO").pt_4());
        let mut targets = 0;
        for (i, space) in board.data.board.spaces.iter().enumerate() {
            if current.is_none() && *space == card.space {
                continue;
            }
            let key = card.key.clone();
            let label = if matches!(card.status, TaskStatus::Done | TaskStatus::Cancelled) {
                format!("{space} / No sprint")
            } else {
                format!("{space} / Backlog")
            };
            let space = space.clone();
            pane = pane.child(button(format!("backlog-{i}"), label, cx, move |v, _| {
                v.pending = Some(PlanningChange::MoveToBacklog {
                    key: key.clone(),
                    space: space.clone(),
                });
            }));
            targets += 1;
        }
        for (i, sprint) in board.data.board.sprints.iter().enumerate() {
            if Some(sprint.id.as_str()) == current || sprint.status == SprintStatus::Completed {
                continue;
            }
            let key = card.key.clone();
            let id = sprint.id.clone();
            pane = pane.child(button(
                format!("assign-{i}"),
                format!("{} / {}", sprint.space, sprint.name),
                cx,
                move |v, _| {
                    v.pending = Some(PlanningChange::Schedule {
                        key: key.clone(),
                        sprint_id: id.clone(),
                    });
                },
            ));
            targets += 1;
        }
        if targets == 0 {
            pane = pane.child(small("No open sprints available."));
        }
        pane
    }
}

impl Render for BoardView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .id("orbs-board")
            .tab_group()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::keyboard))
            .size_full()
            .flex()
            .bg(rgb(CANVAS))
            .text_color(rgb(INK))
            .text_size(px(14.))
            .overflow_hidden();

        let Some(board) = &self.board else {
            let mut intro = stack().max_w(px(460.)).gap_4().p_6().child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(28.))
                    .child("Orbs"),
            );
            if self.busy {
                intro = intro.child("Loading planning board…");
            } else {
                intro = intro
                    .child("The board is unavailable.")
                    .child(small(self.notice.clone().unwrap_or_default()))
                    .child(small(
                        "Check the connection and the Orbs server version, then retry.",
                    ))
                    .child(button("retry", "Try again", cx, |v, cx| v.refresh(cx)));
            }
            return root.items_center().justify_center().child(intro);
        };

        if let Some(editor) = &self.editor {
            return root.child(self.form_panel(board, editor, cx));
        }
        // Keep the sidebar available for navigation without shrinking the
        // list and inspector into competing columns on a narrow display.
        if window.viewport_size().width < px(1060.) {
            if let Some(card) = self.selected.as_ref().and_then(|key| board.card(key)) {
                return root
                    .child(self.sidebar(board, cx))
                    .child(self.details(board, card, cx).flex_1());
            }
        }
        let sprint = board.sprint(&self.scope);
        let title = match &self.scope {
            Scope::All => "All issues",
            Scope::Inbox => "Inbox",
            Scope::Backlog => "Backlog",
            Scope::Sprint(_) => sprint.map_or("Sprint", |s| s.name.as_str()),
        };
        let indices = board.visible(
            &self.scope,
            self.space.as_deref(),
            self.project.as_deref(),
            self.show_children,
            self.search.read(cx).text(),
        );
        let done = indices
            .iter()
            .filter(|&&i| board.data.cards[i].status == TaskStatus::Done)
            .count();
        let total = indices.len();
        let held = indices
            .iter()
            .filter(|&&i| board.held(&board.data.cards[i].key))
            .count();
        let mut title_row = row()
            .flex_wrap()
            .gap_3()
            .child(
                div()
                    .truncate()
                    .text_size(px(28.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title.to_owned()),
            )
            .child(small(
                sprint
                    .map(|s| s.space.as_str())
                    .or(self.space.as_deref())
                    .unwrap_or("All spaces")
                    .to_owned(),
            ));
        if let Some(sprint) = sprint {
            let badge = match sprint.status {
                SprintStatus::Active => tag("Active", GREEN, 0xe0f4ec),
                SprintStatus::Planned => tag("Planned", ACCENT, INDIGO),
                SprintStatus::Completed => tag("Completed", MUTED, 0xe8eaf1),
            };
            title_row = title_row.child(badge);
            if let (Some(start), Some(end)) = (sprint.start, sprint.end) {
                title_row = title_row.child(small(format!(
                    "{} – {}",
                    start.format("%b %-d"),
                    end.format("%b %-d")
                )));
            }
        }
        let mut heading = stack().gap_1().flex_1().child(title_row);
        if let Some(goal) = sprint.and_then(|s| s.goal.as_ref()) {
            heading = heading.child(div().text_color(rgb(MUTED)).child(goal.clone()));
        }
        let mut header = row().justify_between().child(heading);
        if self.busy {
            header = header.child(small("Updating…"));
        } else if self.pending.is_none() {
            header = header.child(button("reload", "Refresh", cx, |v, cx| v.refresh(cx)));
        }
        let mut tools = row()
            .gap_3()
            .flex_wrap()
            .child(small(format!(
                "{total} {}",
                if total == 1 { "issue" } else { "issues" }
            )))
            .child(small(format!("{held} held")));
        if total > 0 && self.scope != Scope::Backlog {
            tools = tools
                .child(
                    div()
                        .w(px(96.))
                        .h(px(6.))
                        .rounded_full()
                        .bg(rgb(LINE))
                        .child(
                            div()
                                .h_full()
                                .w(relative(done as f32 / total as f32))
                                .rounded_full()
                                .bg(rgb(GREEN)),
                        ),
                )
                .child(small(format!("{done} of {total} done")));
        }
        if let Some(project) = &self.project {
            tools = tools.child(tag(project.clone(), ACCENT, INDIGO));
        }
        if board.data.cards.iter().any(|card| card.parent_id.is_some()) {
            let label = if self.show_children {
                "Hide subtasks"
            } else {
                "Show subtasks"
            };
            tools = tools.child(button("children", label, cx, |v, _| {
                v.show_children = !v.show_children;
                v.select(None);
            }));
        }
        let mut content = stack()
            .flex_1()
            .p_6()
            .gap_4()
            .child(header)
            .child(self.toolbar(board, sprint, cx))
            .child(tools);
        if self.scope == Scope::Inbox {
            content = content.child(small("Unscheduled root issues awaiting triage. Add a rank, project, estimate or assignee to file one."));
        }
        if sprint.is_some_and(|s| s.status == SprintStatus::Completed) {
            content = content.child(small("Roster at close · Statuses are current. Select unfinished work to roll it into another sprint."));
        }
        if self.uncertain.is_some() && !self.stale && !self.busy {
            content = content.child(
                row()
                    .flex_wrap()
                    .child(small("A previous edit may already have been saved."))
                    .child(button("retry-edit", "Retry same request", cx, |v, cx| {
                        if let Some(write) = v.uncertain.clone() {
                            v.request(Some(write), cx);
                        }
                    }))
                    .child(button("dismiss-edit", "Dismiss", cx, |v, _| {
                        v.uncertain = None
                    })),
            );
        }
        if let Some(message) = &self.notice {
            let text = if self.stale {
                format!("Last known board · Read only. {message}")
            } else {
                message.clone()
            };
            content = content.child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(if self.stale { 0xffeee7 } else { INDIGO }))
                    .child(text),
            );
        }
        if board.unavailable != 0 {
            content = content.child(small(format!(
                "{} planned items unavailable across detached stores or deleted issues.",
                board.unavailable
            )));
        }
        if indices.is_empty() {
            let hint = if board.data.stores.is_empty() {
                "No stores are attached. Register a store with the Orbs server, then refresh."
            } else if !self.search.read(cx).text().is_empty() {
                "No matches. Try a shorter search or reset the filters."
            } else if self.project.is_some() {
                "No matches in this view. Choose All projects to reset the filter."
            } else if sprint.is_some() {
                "Open an issue in the backlog to move it into this sprint."
            } else {
                "No issues to show in this view."
            };
            content = content.child(
                stack()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("No issues"))
                    .child(small(hint)),
            );
        } else if self.list || matches!(self.scope, Scope::Backlog | Scope::Inbox) {
            content = content.child(self.issue_list(board, &indices, cx));
        } else {
            content = content.child(self.columns(board, &indices, cx));
        }
        let mut body = root.child(self.sidebar(board, cx)).child(content);
        if let Some(card) = self.selected.as_ref().and_then(|key| board.card(key)) {
            body = body.child(self.details(board, card, cx));
        }
        body
    }
}
