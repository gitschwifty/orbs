use super::*;
use crate::edit::{Editor, Form};
use gpui::AppContext as _;
use orbs_client::orbs::planning::{ItemKey, Sprint};

#[derive(Clone)]
pub(super) struct DragIssue {
    pub owner: uuid::Uuid,
    pub key: ItemKey,
    pub title: String,
}

impl Render for DragIssue {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(220.))
            .rounded_md()
            .shadow_md()
            .bg(rgb(ACCENT))
            .text_color(rgb(PAPER))
            .p_3()
            .truncate()
            .child(self.title.clone())
    }
}

fn primary(button: Stateful<Div>) -> Stateful<Div> {
    button.bg(rgb(ACCENT)).text_color(rgb(PAPER))
}

impl BoardView {
    pub(super) fn drop_target(
        &self,
        target: Stateful<Div>,
        sprint: Option<String>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        if !self.editable() {
            return target;
        }
        target
            .drag_over::<DragIssue>(|style, _, _, _| style.bg(rgb(ACCENT)))
            .on_drop(cx.listener(move |view, drag: &DragIssue, _, cx| {
                if view.instance != drag.owner || !view.editable() {
                    return;
                }
                let Some(board) = &view.board else { return };
                let Some(card) = board.card(&drag.key) else {
                    return;
                };
                let current = board.effective_sprint(&drag.key);
                if current == sprint.as_deref() {
                    return;
                }
                let key = drag.key.clone();
                let change = match sprint.clone() {
                    Some(sprint_id) => PlanningChange::Schedule { key, sprint_id },
                    None => PlanningChange::MoveToBacklog {
                        key,
                        space: card.space.clone(),
                    },
                };
                view.select(Some(drag.key.clone()));
                view.pending = Some(change);
                cx.notify();
            }))
    }

    pub(super) fn toolbar(
        &self,
        board: &Board,
        sprint: Option<&Sprint>,
        cx: &Context<Self>,
    ) -> Div {
        let mut bar = row()
            .flex_wrap()
            .child(div().flex_1().min_w(px(155.)).child(self.search.clone()));
        let filter = self.current_filter(cx);
        if !filter.label().is_empty() {
            if !self.filters.busy && self.filters.error.is_none() {
                let label = if self.filters.entries.contains(&filter) {
                    "Unsave filter"
                } else {
                    "Save filter"
                };
                bar = bar.child(button("favorite", label, cx, |v, cx| v.toggle_filter(cx)));
            }
            bar = bar.child(button("clear", "Reset filters", cx, |v, cx| {
                v.reset_filters(cx)
            }));
        }
        if self.scope != Scope::Backlog && self.scope != Scope::Inbox {
            bar = bar.child(button(
                "layout",
                if self.list { "Board" } else { "List" },
                cx,
                |v, _| v.list = !v.list,
            ));
        }
        if !self.editable() {
            return bar;
        }
        if let Some(sprint) = sprint.filter(|s| s.status != SprintStatus::Completed) {
            let edit = sprint.clone();
            let start = sprint.status == SprintStatus::Planned;
            let label = if start {
                "Start sprint"
            } else {
                "Close sprint"
            };
            let sprint_id = sprint.id.clone();
            let name = format!("{} / {}", sprint.space, sprint.name);
            bar = bar.child(button("edit-sprint", "Edit sprint", cx, move |v, cx| {
                v.open_editor(Editor::sprint(Some(&edit), edit.space.clone(), cx));
            }));
            if start
                && board
                    .data
                    .board
                    .sprints
                    .iter()
                    .any(|s| s.space == sprint.space && s.status == SprintStatus::Active)
            {
                bar = bar.child(small(
                    "Close this space’s active sprint before starting this one.",
                ));
            } else {
                bar = bar.child(button("lifecycle", label, cx, move |v, _| {
                    let (change, note) = if start {
                        (PlanningChange::StartSprint { id: sprint_id.clone() },
                            "Agents may immediately start eligible issues and their descendants. Holds and dependency checks still apply.")
                    } else {
                        (PlanningChange::CompleteSprint { id: sprint_id.clone() },
                            "This stops new starts. Running work continues. The final roster is preserved and unfinished issues stay assigned until you move them.")
                    };
                    v.open_editor(Editor::new(Form::Confirm(change), format!("{label} · {name}"), note, label));
                }));
            }
        }
        if !board.data.stores.is_empty() {
            bar = bar.child(primary(button("new-issue", "+ New issue", cx, |v, cx| {
                v.open_editor(Editor::issue(v.creation_space(), cx));
            })));
        }
        bar
    }

    pub(super) fn form_panel(&self, board: &Board, editor: &Editor, cx: &Context<Self>) -> Div {
        let mut controls = stack()
            .gap_4()
            .p_6()
            .max_w(px(525.))
            .w_full()
            .bg(rgb(PAPER))
            .border_1()
            .border_color(rgb(LINE))
            .rounded_lg()
            .child(
                div()
                    .text_size(px(22.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(editor.heading.clone()),
            )
            .child(small(editor.description.clone()));
        for (label, field) in &editor.fields {
            controls = controls.child(stack().gap_1().child(small(*label)).child(field.clone()));
        }
        if let Form::NewIssue(selected, _) = &editor.form {
            let mut choices = row().flex_wrap();
            for (i, store) in board.data.stores.keys().enumerate() {
                let name = store.clone();
                let choice = button(format!("source-{i}"), name.clone(), cx, move |v, _| {
                    if let Some(Editor {
                        form: Form::NewIssue(value, _),
                        error,
                        ..
                    }) = &mut v.editor
                    {
                        *value = Some(name.clone());
                        *error = None;
                    }
                });
                choices = choices.child(if selected.as_ref() == Some(store) {
                    primary(choice)
                } else {
                    choice
                });
            }
            controls = controls.child(small("Source store")).child(choices);
        }
        if let Some(problem) = &editor.error {
            controls = controls.child(small(problem.clone()).text_color(rgb(RUST)));
        }
        controls = controls.child(
            row()
                .justify_end()
                .child(button("discard", "Cancel", cx, |v, _| v.editor = None))
                .child(primary(button("save", editor.submit, cx, |v, cx| {
                    v.save_editor(cx)
                }))),
        );
        stack().flex_1().child(
            stack()
                .id("editor")
                .items_center()
                .flex_1()
                .overflow_y_scroll()
                .p_6()
                .child(controls.flex_shrink_0()),
        )
    }

    pub(super) fn issue_actions(&self, board: &Board, card: &BoardCard, cx: &Context<Self>) -> Div {
        let key = card.key.clone();
        let mut tools = stack().gap_2().pt_2().child(button(
            "plan-issue",
            "Edit planning details",
            cx,
            move |v, cx| {
                if let Some(board) = &v.board {
                    let editor = Editor::metadata(board, key.clone(), cx);
                    v.open_editor(editor);
                }
            },
        ));
        if !matches!(card.status, TaskStatus::Done | TaskStatus::Cancelled) {
            let release = board.item(&card.key).is_some_and(|item| !item.authorized);
            let label = if release {
                "Clear hold"
            } else {
                "Hold agent work"
            };
            let key = card.key.clone();
            let title = card.title.clone();
            tools = tools.child(button("admission", label, cx, move |v, _| {
                let (change, warning) = if release {
                    (PlanningChange::Authorize { key: key.clone() },
                        "This clears only this issue’s hold. Agents may start immediately if the active sprint, ancestor and dependency checks pass.")
                } else {
                    (PlanningChange::Hold { key: key.clone() },
                        "This prevents new worker admissions for this issue and its descendants. Workers already running will continue.")
                };
                v.open_editor(Editor::new(Form::Confirm(change), format!("{label} · {title}"), warning, label));
            }));
        }
        tools
    }

    pub(super) fn issue_list(
        &self,
        board: &Board,
        indices: &[usize],
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let mut list = stack()
            .id("issue-list")
            .flex_1()
            .min_h_0()
            .gap_1()
            .overflow_y_scroll();
        for &i in indices {
            let card = &board.data.cards[i];
            let key = card.key.clone();
            let item = board.item(&key);
            let selected = self.selected.as_ref() == Some(&key);
            let mut line = action(format!("row-{i}"), cx, move |v, _| {
                v.select(Some(key.clone()))
            })
            .flex()
            .items_center()
            .gap_3()
            .p_3()
            .flex_shrink_0()
            .border_1()
            .border_color(rgb(if selected { ACCENT } else { LINE }))
            .bg(rgb(PAPER))
            .hover(|s| s.bg(rgb(INDIGO)));
            if self.editable() {
                line = line.on_drag(
                    DragIssue {
                        owner: self.instance,
                        key: card.key.clone(),
                        title: card.title.clone(),
                    },
                    |drag, _, _, cx| cx.new(|_| drag.clone()),
                );
            }
            let rank = item
                .and_then(|p| p.rank)
                .map_or_else(|| "—".to_owned(), |r| r.to_string());
            let mut info = row()
                .flex_wrap()
                .min_w_0()
                .child(small(card.space.clone()))
                .child(
                    small(format!("{} / {}", card.key.store, card.key.orb_id))
                        .max_w_full()
                        .truncate(),
                )
                .child(small(format!("P{}", card.priority)));
            if let Some(label) = item.and_then(|p| p.project.as_ref()) {
                info = info.child(small(label.clone()));
            }
            if let Some(name) = item.and_then(|p| p.assignee.as_ref()) {
                info = info.child(small(name.clone()));
            }
            if let Some(points) = item.and_then(|p| p.points) {
                info = info.child(small(format!("{points} pt")));
            }
            if board.held(&card.key) {
                info = info.child(tag("Held", MUTED, 0xeff0f5));
            } else if !board.eligible(&card.key) {
                info = info.child(tag("Outside active scope", MUTED, 0xeff0f5));
            }
            if card.blocked {
                info = info.child(tag("Blocked", RUST, 0xffeee7));
            }
            list = list.child(
                line.child(small(rank).w(px(42.)).flex_shrink_0().truncate())
                    .child(
                        stack()
                            .flex_1()
                            .gap_1()
                            .child(div().truncate().child(card.title.clone()))
                            .child(info),
                    )
                    .child(small(status(card.status)).flex_shrink_0()),
            );
        }
        list
    }
}
