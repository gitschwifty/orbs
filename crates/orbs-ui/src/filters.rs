//! The host owns persistence. A saved filter never mutates the planning board.
use std::sync::Arc;

use crate::BoardView;
use gpui::Context;

#[derive(Clone, PartialEq, Eq)]
pub struct SavedFilter {
    pub project: Option<String>,
    pub query: String,
}

impl SavedFilter {
    pub(crate) fn label(&self) -> String {
        match (&self.project, self.query.is_empty()) {
            (Some(project), false) => format!("{project} · {}", self.query),
            (Some(project), true) => project.clone(),
            (None, _) => self.query.clone(),
        }
    }
}

pub trait FilterStore: Send + Sync {
    fn load(&self) -> Result<Vec<SavedFilter>, String>;
    fn save(&self, filters: &[SavedFilter]) -> Result<(), String>;
}

#[derive(Default)]
pub(crate) struct Filters {
    pub entries: Vec<SavedFilter>,
    pub busy: bool,
    pub error: Option<String>,
    store: Option<Arc<dyn FilterStore>>,
}

impl BoardView {
    pub fn attach_filters(&mut self, store: Arc<dyn FilterStore>, cx: &mut Context<Self>) {
        if self.filters.store.is_some() {
            return;
        }
        self.filters.store = Some(store.clone());
        self.filters.busy = true;
        let load = cx.background_executor().spawn(async move { store.load() });
        cx.spawn(async move |this, cx| {
            let result = load.await;
            let _ = this.update(cx, |view, cx| {
                view.filters.busy = false;
                match result {
                    Ok(entries) => view.filters.entries = entries,
                    Err(error) => view.filters.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn current_filter(&self, cx: &Context<Self>) -> SavedFilter {
        SavedFilter {
            project: self.project.clone(),
            query: self.search.read(cx).text().trim().to_owned(),
        }
    }

    pub(crate) fn toggle_filter(&mut self, cx: &mut Context<Self>) {
        if self.filters.busy || self.filters.error.is_some() {
            return;
        }
        let filter = self.current_filter(cx);
        let mut entries = self.filters.entries.clone();
        if let Some(i) = entries.iter().position(|entry| entry == &filter) {
            entries.remove(i);
        } else if !filter.label().is_empty() {
            if entries.len() >= 50 || filter.label().len() > 1024 {
                self.notice = Some("Use up to 50 saved filters and 1024 bytes per filter.".into());
                return;
            }
            entries.push(filter);
        }
        let Some(store) = self.filters.store.clone() else {
            self.filters.entries = entries;
            return;
        };
        self.filters.busy = true;
        let task = cx
            .background_executor()
            .spawn(async move { store.save(&entries).map(|()| entries) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.filters.busy = false;
                match result {
                    Ok(entries) => view.filters.entries = entries,
                    Err(message) => {
                        view.notice = Some(format!("Could not save filters. {message}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
