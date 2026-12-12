//! An editor owns a draft until the user explicitly submits it. A draft
//! always refers to the same board revision, even while a field has focus.
use chrono::NaiveDate;
use gpui::{prelude::*, Entity};
use orbs_client::orbs::planning::{ItemKey, PlanningChange, Sprint};
use uuid::Uuid;

use crate::{input::TextInput, model::Board, BoardView};

#[derive(Clone)]
pub(crate) enum Intent {
    Change(PlanningChange),
    Create {
        store: String,
        store_revision: u64,
        title: String,
        space: String,
    },
}

pub(crate) enum Form {
    Space,
    Sprint(Option<String>, String),
    Metadata(ItemKey),
    NewIssue(Option<String>, String),
    Confirm(PlanningChange),
}

pub(crate) struct Editor {
    pub form: Form,
    pub heading: String,
    pub description: String,
    pub submit: &'static str,
    pub fields: Vec<(&'static str, Entity<TextInput>)>,
    pub error: Option<String>,
}

fn optional(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

fn date(value: &str) -> Result<Option<NaiveDate>, String> {
    if value.is_empty() {
        return Ok(None);
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map(Some)
        .map_err(|_| format!("Use a valid date in YYYY-MM-DD format for {value}."))
}

impl Editor {
    pub fn new(
        form: Form,
        heading: impl Into<String>,
        description: impl Into<String>,
        submit: &'static str,
    ) -> Self {
        Self {
            form,
            heading: heading.into(),
            description: description.into(),
            submit,
            fields: Vec::new(),
            error: None,
        }
    }

    fn field(
        mut self,
        name: &'static str,
        hint: &str,
        initial: String,
        cx: &mut Context<BoardView>,
    ) -> Self {
        let field = cx.new(|cx| {
            let mut field = TextInput::new(hint, cx);
            field.set_text(initial, cx);
            field
        });
        self.fields.push((name, field));
        self
    }

    pub fn space(cx: &mut Context<BoardView>) -> Self {
        Self::new(
            Form::Space,
            "New space",
            "Each space has its own backlog and sprint schedule.",
            "Create space",
        )
        .field("Name", "Space name", String::new(), cx)
    }

    pub fn issue(space: String, cx: &mut Context<BoardView>) -> Self {
        Self::new(Form::NewIssue(None, space.clone()), format!("New issue · {space}"),
            "Choose a source store. Agents can start this issue only once it joins the active sprint.",
            "Create backlog issue")
            .field("Title", "What needs to be done?", String::new(), cx)
    }

    pub fn sprint(sprint: Option<&Sprint>, space: String, cx: &mut Context<BoardView>) -> Self {
        let new = sprint.is_none();
        Self::new(Form::Sprint(sprint.map(|s| s.id.clone()), space.clone()),
            format!("{} · {space}", if new { "New sprint" } else { "Edit sprint" }),
            "Only the name is required. Dates describe the plan. Start and close the sprint separately.",
            if new { "Create sprint" } else { "Save sprint" })
            .field("Name", "Sprint name", sprint.map(|s| s.name.clone()).unwrap_or_default(), cx)
            .field("Goal", "What will you deliver?", sprint.and_then(|s| s.goal.clone()).unwrap_or_default(), cx)
            .field("Start date", "YYYY-MM-DD", sprint.and_then(|s| s.start).map(|d| d.to_string()).unwrap_or_default(), cx)
            .field("End date", "YYYY-MM-DD", sprint.and_then(|s| s.end).map(|d| d.to_string()).unwrap_or_default(), cx)
    }

    pub fn metadata(board: &Board, key: ItemKey, cx: &mut Context<BoardView>) -> Self {
        let item = board.item(&key);
        let info = "Clear a field to remove it. Lower ranks come first. These details do not change agent priority or access.";
        Self::new(Form::Metadata(key), "Plan issue", info, "Save details")
            .field(
                "Project label",
                "Optional",
                item.and_then(|i| i.project.clone()).unwrap_or_default(),
                cx,
            )
            .field(
                "Assignee",
                "Unassigned",
                item.and_then(|i| i.assignee.clone()).unwrap_or_default(),
                cx,
            )
            .field(
                "Story points",
                "Whole number",
                item.and_then(|i| i.points)
                    .map(|n| n.to_string())
                    .unwrap_or_default(),
                cx,
            )
            .field(
                "Manual rank",
                "Unranked",
                item.and_then(|i| i.rank)
                    .map(|n| n.to_string())
                    .unwrap_or_default(),
                cx,
            )
    }

    fn intent(&self, board: &Board, cx: &Context<BoardView>) -> Result<Intent, String> {
        let value = |i: usize| self.fields[i].1.read(cx).text().trim().to_owned();
        let change = match &self.form {
            Form::Confirm(change) => change.clone(),
            Form::Space => {
                let space = value(0);
                if space.is_empty() || board.data.board.spaces.contains(&space) {
                    return Err("Enter a unique space name.".into());
                }
                PlanningChange::CreateSpace { space }
            }
            Form::NewIssue(store, space) => {
                let store = store.clone().ok_or("Choose a source store.")?;
                let store_revision = *board
                    .data
                    .stores
                    .get(&store)
                    .ok_or("The store is unavailable.")?;
                let title = value(0);
                if title.is_empty() || title.len() > 1024 {
                    return Err("Enter a title up to 1024 bytes long.".into());
                }
                return Ok(Intent::Create {
                    store,
                    store_revision,
                    title,
                    space: space.clone(),
                });
            }
            Form::Metadata(key) => {
                let points = optional(&value(2))
                    .map(|s| s.parse::<u32>())
                    .transpose()
                    .map_err(|_| "Points must be a nonnegative whole number.")?;
                let rank = optional(&value(3))
                    .map(|s| s.parse::<i64>())
                    .transpose()
                    .map_err(|_| "Rank must be a whole number.")?;
                PlanningChange::SetMetadata {
                    key: key.clone(),
                    project: optional(&value(0)),
                    assignee: optional(&value(1)),
                    points,
                    rank,
                }
            }
            Form::Sprint(id, space) => {
                let name = value(0);
                if name.is_empty() {
                    return Err("Enter a sprint name.".into());
                }
                let goal = optional(&value(1));
                let start = date(&value(2))?;
                let end = date(&value(3))?;
                if start.zip(end).is_some_and(|(a, b)| a > b) {
                    return Err("The start date must be on or before the end date.".into());
                }
                match id {
                    Some(id) => PlanningChange::EditSprint {
                        id: id.clone(),
                        name,
                        goal,
                        start,
                        end,
                    },
                    None => PlanningChange::CreateSprint {
                        id: Uuid::new_v4().to_string(),
                        space: space.clone(),
                        name,
                        goal,
                        start,
                        end,
                    },
                }
            }
        };
        Ok(Intent::Change(change))
    }
}

impl BoardView {
    pub(crate) fn open_editor(&mut self, editor: Editor) {
        if self.editable() {
            self.pending = None;
            self.editor = Some(editor);
        }
    }

    pub(crate) fn save_editor(&mut self, cx: &mut Context<Self>) {
        let (Some(editor), Some(board)) = (&self.editor, &self.board) else {
            return;
        };
        match editor.intent(board, cx) {
            Ok(intent) => self.submit(intent, cx),
            Err(message) => {
                if let Some(editor) = &mut self.editor {
                    editor.error = Some(message);
                }
            }
        }
    }
}
