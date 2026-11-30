use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use async_trait::async_trait;
use futures_util::StreamExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::config::Config;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatResponse {
    pub text: String,
    pub calls: Vec<ToolCall>,
}

#[derive(Debug, Error, Clone)]
pub enum ModelError {
    #[error("Cannot reach Ollama at {0}. Is it running?")]
    Connection(String),
    #[error("Ollama timed out waiting for the model")]
    Timeout,
    #[error("Ollama returned {0}: {1}")]
    Http(u16, String),
    #[error("invalid Ollama stream: {0}")]
    Invalid(String),
    #[error("cancelled")]
    Cancelled,
}

#[async_trait]
pub trait ChatClient: Send + Sync {
    async fn chat(
        &self,
        messages: &[Value],
        tools: &[Value],
        role: &str,
        on_token: &mut (dyn FnMut(String) + Send),
        cancel: Option<&AtomicBool>,
    ) -> Result<ChatResponse, ModelError>;
}

pub struct Ollama {
    client: reqwest::Client,
    host: String,
    agent_model: String,
    coder_model: String,
    max_context_tokens: usize,
}

impl Ollama {
    pub fn new(config: &Config) -> Result<Self, ModelError> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(600))
            .timeout(Duration::from_secs(660))
            .build()
            .map_err(|e| ModelError::Invalid(e.to_string()))?;
        Ok(Self {
            client,
            host: config.ollama_host.trim_end_matches('/').into(),
            agent_model: config.agent_model.clone(),
            coder_model: config.coder_model.clone(),
            max_context_tokens: config.max_context_tokens,
        })
    }

    pub fn model_for(&self, role: &str) -> &str {
        if role == "coder" {
            &self.coder_model
        } else {
            &self.agent_model
        }
    }
}

#[async_trait]
impl ChatClient for Ollama {
    async fn chat(
        &self,
        messages: &[Value],
        tools: &[Value],
        role: &str,
        on_token: &mut (dyn FnMut(String) + Send),
        cancel: Option<&AtomicBool>,
    ) -> Result<ChatResponse, ModelError> {
        let mut body = json!({"model":self.model_for(role), "messages":messages, "stream":true,
            "options":{"num_ctx":self.max_context_tokens, "temperature":0.2, "num_predict":2048}});
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools.to_vec());
        }
        let response = self
            .client
            .post(format!("{}/api/chat", self.host))
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    ModelError::Timeout
                } else {
                    ModelError::Connection(self.host.clone())
                }
            })?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            return Err(ModelError::Http(
                status.as_u16(),
                text.chars().take(300).collect(),
            ));
        }
        let known: HashSet<String> = tools
            .iter()
            .filter_map(|t| t.pointer("/function/name")?.as_str().map(str::to_owned))
            .collect();
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::<u8>::new();
        let mut text = String::new();
        let mut calls = Vec::new();
        while let Some(chunk) = stream.next().await {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(ModelError::Cancelled);
            }
            let chunk = chunk.map_err(|e| {
                if e.is_timeout() {
                    ModelError::Timeout
                } else {
                    ModelError::Invalid(e.to_string())
                }
            })?;
            buffer.extend_from_slice(&chunk);
            while let Some(pos) = buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buffer.drain(..=pos).collect();
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let value: Value = serde_json::from_slice(&line)
                    .map_err(|e| ModelError::Invalid(e.to_string()))?;
                if let Some(error) = value.get("error").and_then(Value::as_str) {
                    return Err(ModelError::Invalid(error.into()));
                }
                if let Some(token) = value
                    .pointer("/message/content")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    text.push_str(token);
                    on_token(token.to_string());
                }
                if let Some(items) = value
                    .pointer("/message/tool_calls")
                    .and_then(Value::as_array)
                {
                    for item in items {
                        let name = item
                            .pointer("/function/name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let mut arguments = item
                            .pointer("/function/arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        if let Some(raw) = arguments.as_str() {
                            arguments = serde_json::from_str(raw).unwrap_or_else(|_| json!({}));
                        }
                        calls.push(ToolCall { name, arguments });
                    }
                }
            }
        }
        if !buffer.iter().all(u8::is_ascii_whitespace) {
            let value: Value =
                serde_json::from_slice(&buffer).map_err(|e| ModelError::Invalid(e.to_string()))?;
            if let Some(token) = value
                .pointer("/message/content")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                text.push_str(token);
                on_token(token.to_string());
            }
        }
        if calls.is_empty() && !known.is_empty() {
            calls = parse_text_tool_calls(&text, &known);
        }
        Ok(ChatResponse { text, calls })
    }
}

pub fn parse_text_tool_calls(text: &str, known: &HashSet<String>) -> Vec<ToolCall> {
    let tag = Regex::new(r"(?s)<tool_call>\s*(.*?)\s*</tool_call>").unwrap();
    let fence = Regex::new(r"(?s)```(?:json)?\s*(.*?)```").unwrap();
    let mut candidates: Vec<String> = tag
        .captures_iter(text)
        .filter_map(|c| c.get(1).map(|m| m.as_str().into()))
        .collect();
    candidates.extend(
        fence
            .captures_iter(text)
            .filter_map(|c| c.get(1).map(|m| m.as_str().into())),
    );
    candidates.push(text.trim().into());
    for candidate in candidates {
        let candidate = candidate.trim();
        if !candidate.starts_with(['{', '[']) {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(candidate) else {
            continue;
        };
        let items = match value {
            Value::Array(v) => v,
            value => vec![value],
        };
        let mut calls = Vec::new();
        for item in items {
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            if !known.contains(name) {
                continue;
            }
            let mut arguments = item
                .get("arguments")
                .or_else(|| item.get("parameters"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            if let Some(raw) = arguments.as_str() {
                arguments = serde_json::from_str(raw).unwrap_or_else(|_| json!({}));
            }
            if arguments.is_object() {
                calls.push(ToolCall {
                    name: name.into(),
                    arguments,
                });
            }
        }
        if !calls.is_empty() {
            return calls;
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn known() -> HashSet<String> {
        ["run_command", "read_file"]
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn parses_supported_text_tool_call_forms() {
        assert_eq!(
            parse_text_tool_calls(
                r#"{"name":"run_command","arguments":{"command":"ls"}}"#,
                &known()
            )[0]
            .name,
            "run_command"
        );
        assert_eq!(
            parse_text_tool_calls(
                "Sure:\n```json\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"a\"}}\n```",
                &known()
            )[0]
            .name,
            "read_file"
        );
        assert_eq!(
            parse_text_tool_calls(
                "<tool_call>{\"name\":\"run_command\",\"arguments\":{}}</tool_call>",
                &known()
            )[0]
            .name,
            "run_command"
        );
    }

    #[test]
    fn ignores_unknown_tools_and_plain_json() {
        assert!(
            parse_text_tool_calls(r#"{"name":"rm_everything","arguments":{}}"#, &known())
                .is_empty()
        );
        assert!(parse_text_tool_calls(r#"{"result":5}"#, &known()).is_empty());
        assert!(parse_text_tool_calls("just words", &known()).is_empty());
    }
}
