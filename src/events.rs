use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    ChatToken {
        text: String,
    },
    TerminalOutput {
        text: String,
    },
    CodeEdit {
        path: String,
        diff: String,
    },
    ToolCall {
        name: String,
        arguments: Value,
    },
    ToolResult {
        name: String,
        text: String,
    },
    ConfirmRequest {
        id: String,
        action: String,
        reason: String,
        human_required: bool,
        /// The owner may allow this kind of file change for the rest of the job.
        #[serde(default)]
        for_job: bool,
    },
    ResearchStep {
        action: String,
        detail: String,
        text: String,
    },
    /// Which model answers this message, and why that size was picked.
    ModelChoice {
        tier: String,
        model: String,
    },
    /// A path was refused because no folder rule covers it. `folder` is what the
    /// owner could open with one click.
    AccessBlocked {
        path: String,
        folder: Option<String>,
    },
    /// The agent's checklist for a long job, sent whenever it changes.
    Plan {
        steps: Vec<crate::tools::plan::Step>,
    },
    /// Speed of one model reply: time to first token, tokens per second, cache use.
    ModelStats(crate::model::ModelStats),
    /// Kuldur is at one of the owner's programs. `state`: "looking", "using" or
    /// "paused" (the owner is using the mouse or keyboard). Ends with `Done`.
    Desktop {
        state: String,
        program: String,
    },
    /// Kuldur stepped in: "empty", "malformed", "cut_off", "unverified",
    /// "unfinished_plan" or "history_condensed".
    Recovery {
        reason: String,
    },
    /// A progress report during a long job, which goes on after it.
    Update {
        minutes: u64,
        steps: usize,
        text: String,
    },
    /// A long job is running in this chat, sent when a page connects to it.
    JobRunning {
        chat_id: Option<String>,
    },
    Error {
        message: String,
    },
    StepLimit {
        steps: usize,
    },
    Done {
        reason: String,
    },
}

pub type EmitFn<'a> = dyn FnMut(Event) + Send + 'a;
