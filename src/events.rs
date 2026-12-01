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
    },
    ResearchStep {
        action: String,
        detail: String,
        text: String,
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
