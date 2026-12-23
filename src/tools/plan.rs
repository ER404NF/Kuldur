//! A checklist the model keeps for long jobs. It holds no state of its own: the
//! latest `update_plan` call in the chat history is the plan, and the agent
//! carries it along when it condenses old history.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::events::{EmitFn, Event};

pub const NAME: &str = "update_plan";
const MAX_STEPS: usize = 20;
const MAX_STEP_CHARS: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    InProgress,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub step: String,
    pub status: Status,
}

pub fn schema() -> Value {
    json!({"type":"function", "function":{"name":NAME,
        "description":"Keep a checklist for a job with 3 or more steps. Send the whole list each time: once at the start, then whenever a step is finished.",
        "parameters":{"type":"object", "properties":{"steps":{"type":"array", "items":{"type":"object",
            "properties":{"step":{"type":"string"},
                "status":{"type":"string", "enum":["pending", "in_progress", "done"]}},
            "required":["step", "status"]}}}, "required":["steps"]}}})
}

/// Read the steps leniently: small models send plain strings and other words
/// for the same status.
pub fn parse(args: &Value) -> Result<Vec<Step>, String> {
    let items = args
        .get("steps")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or("steps must be a list of {step, status}")?;
    if items.len() > MAX_STEPS {
        return Err(format!("use at most {MAX_STEPS} steps; merge the small ones"));
    }
    items
        .iter()
        .map(|item| {
            let text = item
                .as_str()
                .or_else(|| item.get("step").and_then(Value::as_str))
                .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|text| !text.is_empty())
                .ok_or("every step needs a short text in 'step'")?;
            let status = match item.get("status").and_then(Value::as_str).unwrap_or("pending") {
                "done" | "completed" | "complete" | "finished" => Status::Done,
                "in_progress" | "in progress" | "doing" | "active" => Status::InProgress,
                _ => Status::Pending,
            };
            Ok(Step {
                step: text.chars().take(MAX_STEP_CHARS).collect(),
                status,
            })
        })
        .collect()
}

pub fn render(steps: &[Step]) -> String {
    steps
        .iter()
        .map(|s| {
            let mark = match s.status {
                Status::Done => "[x]",
                Status::InProgress => "[>]",
                Status::Pending => "[ ]",
            };
            format!("{mark} {}", s.step)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn run(args: &Value, emit: Option<&mut EmitFn<'_>>) -> String {
    match parse(args) {
        Err(error) => format!("ERROR: {error}"),
        Ok(steps) => {
            let done = steps.iter().filter(|s| s.status == Status::Done).count();
            let text = format!("plan saved: {done} of {} steps done", steps.len());
            if let Some(emit) = emit {
                emit(Event::Plan { steps });
            }
            text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_are_read_leniently_and_reported() {
        let args = json!({"steps":[
            {"step":"write  parser", "status":"completed"},
            {"step":"run tests", "status":"in_progress"},
            "write docs"
        ]});
        assert_eq!(
            render(&parse(&args).unwrap()),
            "[x] write parser\n[>] run tests\n[ ] write docs"
        );
        let mut events = Vec::new();
        let mut emit = |e| events.push(e);
        assert_eq!(run(&args, Some(&mut emit)), "plan saved: 1 of 3 steps done");
        assert!(matches!(&events[0], Event::Plan { steps } if steps.len() == 3));
    }

    #[test]
    fn bad_plans_are_refused() {
        for bad in [
            json!({}),
            json!({"steps":[]}),
            json!({"steps":[{"status":"done"}]}),
            json!({"steps":vec!["x"; 21]}),
        ] {
            assert!(run(&bad, None).starts_with("ERROR"), "{bad}");
        }
    }
}
