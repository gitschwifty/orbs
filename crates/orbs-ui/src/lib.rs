//! Transport-independent GPUI board. All I/O runs on the background executor.
mod edit;
mod filters;
mod input;
mod model;
mod view;

use std::{sync::Arc, time::Duration};

use gpui::{prelude::*, Entity, FocusHandle, Focusable, Window};
use orbs_client::{
    orbs::planning::{ItemKey, PlanningChange},
    BoardClient, ClientError, Snapshot,
};
use uuid::Uuid;

use edit::{Editor, Intent};
pub use filters::{FilterStore, SavedFilter};
pub use input::install_keymap;
use input::TextInput;
use model::{Board, Scope};

pub struct BoardView {
    instance: Uuid,
    filters: filters::Filters,
    client: Arc<dyn BoardClient>,
    source: String,
    read_only: bool,
    board: Option<Board>,
    scope: Scope,
    space: Option<String>,
    project: Option<String>,
    show_children: bool,
    list: bool,
    search: Entity<TextInput>,
    focus: FocusHandle,
    selected: Option<ItemKey>,
    pending: Option<PlanningChange>,
    editor: Option<Editor>,
    busy: bool,
    stale: bool,
    notice: Option<String>,
    uncertain: Option<Submission>,
}

#[derive(Clone)]
struct Submission {
    id: Uuid,
    revision: u64,
    intent: Intent,
}

impl Focusable for BoardView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

enum Outcome {
    Live(Board, Option<String>, Option<Destination>),
    Cached(Board, String),
    Failed(String, Option<Submission>),
    Unchanged,
}

enum Destination {
    Space(String),
    Sprint(String),
    Issue(ItemKey),
}

impl Submission {
    fn send(&self, client: &dyn BoardClient) -> Result<Option<Destination>, ClientError> {
        match self.intent.clone() {
            Intent::Change(change) => {
                let destination = match &change {
                    PlanningChange::CreateSpace { space } => {
                        Some(Destination::Space(space.clone()))
                    }
                    PlanningChange::CreateSprint { id, .. } => {
                        Some(Destination::Sprint(id.clone()))
                    }
                    _ => None,
                };
                client.change(self.id, self.revision, change)?;
                Ok(destination)
            }
            Intent::Create {
                store,
                store_revision,
                title,
                space,
            } => client
                .create_backlog(self.id, self.revision, store_revision, store, title, space)
                .map(|key| Some(Destination::Issue(key))),
        }
    }
}

fn load(
    client: &dyn BoardClient,
    submission: Option<Submission>,
    previous: Option<&Snapshot>,
    allow_cache: bool,
) -> Outcome {
    let mut notice = None;
    let mut destination = None;
    if let Some(write) = submission {
        match write.send(client) {
            Ok(next) => {
                destination = next;
                notice = Some("Changes saved.".to_owned());
            }
            Err(ClientError::RevisionConflict(_)) => {
                notice = Some(
                    "This record changed. Review the refreshed board before saving again.".into(),
                );
            }
            Err(error @ (ClientError::Rejected { .. } | ClientError::OperationConflict(_))) => {
                notice = Some(format!("Change rejected. {error}"));
            }
            Err(error) => {
                return Outcome::Failed(
                    format!(
                        "Delivery uncertain for {}. Refresh to inspect the board. {error}",
                        write.id
                    ),
                    Some(write),
                );
            }
        }
    }
    let result = match previous {
        Some(data) if notice.is_none() => client.snapshot_if_changed(data.revision, &data.stores),
        _ => client.snapshot().map(Some),
    };
    match result {
        Ok(Some(data)) => Outcome::Live(Board::new(data), notice, destination),
        Ok(None) => Outcome::Unchanged,
        Err(error) => {
            let prefix = notice.map_or_else(String::new, |s| format!("{s} "));
            let mut problem = format!("{prefix}Could not refresh. {error}");
            if allow_cache {
                match client.cached_snapshot() {
                    Ok(Some(cache)) => {
                        let when = cache.saved_at.format("%b %-d, %Y · %H:%M UTC");
                        return Outcome::Cached(
                            Board::new(cache.snapshot),
                            format!("Saved {when}. {problem}"),
                        );
                    }
                    Err(e) => problem.push_str(&format!(" Cache unavailable. {e}")),
                    Ok(None) => {}
                }
            }
            Outcome::Failed(problem, None)
        }
    }
}

impl BoardView {
    pub fn new(
        client: Arc<dyn BoardClient>,
        source: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| TextInput::new("Search issues, IDs, people…", cx));
        cx.observe(&search, |_, _, cx| cx.notify()).detach();
        let mut view = Self {
            instance: Uuid::new_v4(),
            filters: filters::Filters::default(),
            client,
            source: source.into(),
            read_only: false,
            board: None,
            scope: Scope::All,
            space: None,
            project: None,
            show_children: false,
            list: false,
            search,
            focus: cx.focus_handle(),
            selected: None,
            pending: None,
            editor: None,
            busy: false,
            stale: false,
            notice: None,
            uncertain: None,
        };
        view.refresh(cx);
        view
    }

    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self.pending = None;
        self.editor = None;
        self
    }

    /// Optional for hosts that don't already have their own update stream.
    pub fn start_polling(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            gpui::Timer::after(Duration::from_secs(20)).await;
            if this
                .update(cx, |view, cx| {
                    if !view.stale && view.uncertain.is_none() && view.selected.is_none() {
                        view.refresh(cx);
                    }
                })
                .is_err()
            {
                break;
            }
        })
        .detach();
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.pending.is_none() && self.editor.is_none() {
            self.request(None, cx);
        }
    }

    fn editable(&self) -> bool {
        !self.read_only
            && !self.busy
            && !self.stale
            && self.board.is_some()
            && self.uncertain.is_none()
    }

    fn submit(&mut self, intent: Intent, cx: &mut Context<Self>) {
        if !self.editable() {
            return;
        }
        let Some(board) = &self.board else { return };
        let write = Submission {
            id: Uuid::new_v4(),
            revision: board.data.revision,
            intent,
        };
        self.select(None);
        self.request(Some(write), cx);
    }

    fn request(&mut self, edit: Option<Submission>, cx: &mut Context<Self>) {
        if self.busy || (edit.is_some() && (self.read_only || self.stale)) {
            return;
        }
        let allow_cache = self.board.is_none() && edit.is_none();
        let previous = self
            .board
            .as_ref()
            .filter(|_| !self.stale && self.uncertain.is_none())
            .map(|b| Arc::clone(&b.data));
        self.busy = true;
        let client = Arc::clone(&self.client);
        let writing = edit.is_some();
        let task = cx
            .background_executor()
            .spawn(async move { load(client.as_ref(), edit, previous.as_deref(), allow_cache) });
        cx.spawn(async move |this, cx| {
            let outcome = task.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                if writing {
                    view.uncertain = None;
                }
                match outcome {
                    Outcome::Live(board, notice, next) => {
                        view.replace(board);
                        view.stale = false;
                        view.notice = notice;
                        if let Some(destination) = next {
                            view.reset_filters(cx);
                            match destination {
                                Destination::Space(space) => view.choose_space(Some(space)),
                                Destination::Sprint(id) => {
                                    let scope = Scope::Sprint(id);
                                    view.space = view
                                        .board
                                        .as_ref()
                                        .and_then(|b| b.sprint(&scope))
                                        .map(|s| s.space.clone());
                                    view.go_to(scope);
                                }
                                Destination::Issue(key) => {
                                    view.space = view
                                        .board
                                        .as_ref()
                                        .and_then(|b| b.card(&key))
                                        .map(|c| c.space.clone());
                                    view.go_to(Scope::Backlog);
                                    view.select(Some(key));
                                }
                            }
                        }
                    }
                    Outcome::Cached(board, message) => {
                        view.replace(board);
                        view.stale = true;
                        view.notice = Some(message);
                    }
                    Outcome::Failed(message, retry) => {
                        view.stale = true;
                        view.notice = Some(message);
                        if retry.is_some() {
                            view.uncertain = retry;
                        }
                    }
                    Outcome::Unchanged => {}
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn replace(&mut self, board: Board) {
        if self.board.is_none()
            || (matches!(self.scope, Scope::Sprint(_)) && board.sprint(&self.scope).is_none())
        {
            self.scope = Scope::All;
        }
        if self
            .project
            .as_ref()
            .is_some_and(|p| !board.projects.contains(p))
        {
            self.project = None;
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|key| board.card(key).is_none())
        {
            self.select(None);
        }
        self.board = Some(board);
    }

    fn reset_filters(&mut self, cx: &mut Context<Self>) {
        self.project = None;
        self.search.update(cx, |field, cx| field.set_text("", cx));
    }

    fn select(&mut self, key: Option<ItemKey>) {
        self.selected = key;
        self.pending = None;
        self.editor = None;
    }

    fn creation_space(&self) -> String {
        self.space.clone().unwrap_or_else(|| "default".into())
    }

    fn choose_space(&mut self, space: Option<String>) {
        self.space = space;
        let scope = match &self.scope {
            Scope::Sprint(_) => Scope::All,
            other => other.clone(),
        };
        self.go_to(scope);
    }

    fn go_to(&mut self, scope: Scope) {
        self.scope = scope;
        self.select(None);
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some(change) = self.pending.take() {
            self.submit(Intent::Change(change), cx);
        }
    }

    fn keyboard(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        if key == "tab" {
            if modifiers.shift {
                window.focus_prev();
            } else {
                window.focus_next();
            }
        } else if key == "escape" {
            if self.editor.is_some() || self.pending.is_some() {
                self.editor = None;
                self.pending = None;
            } else if self.selected.is_some() {
                self.select(None);
            } else {
                self.reset_filters(cx);
            }
            window.focus(&self.focus);
        } else if self.editor.is_none() && (modifiers.platform || modifiers.control) && key == "f" {
            window.focus(&self.search.read(cx).focus_handle(cx));
        } else if (modifiers.platform || modifiers.control) && key == "r" {
            self.refresh(cx);
        } else {
            return;
        }
        cx.stop_propagation();
        cx.notify();
    }
}
