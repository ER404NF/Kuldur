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
    #[error("Cannot reach the model server at {0}. Is it running?")]
    Connection(String),
    #[error("timed out waiting for the model")]
    Timeout,
    #[error("the model server returned {0}: {1}")]
    Http(u16, String),
    #[error("invalid model stream: {0}")]
    Invalid(String),
    #[error("cancelled")]
    Cancelled,
}

/// Convert the shared flag into an async signal so cancellation can interrupt
/// HTTP connect/read waits, not only the gaps between streamed chunks.
async fn wait_for_cancel(cancel: Option<&AtomicBool>) {
    loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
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

    pub fn model_for<'a>(&'a self, role: &'a str) -> &'a str {
        // The server picks a model per message and passes it as "model:<name>".
        if let Some(name) = role.strip_prefix("model:") {
            name
        } else if role == "coder" {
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
        let request = self
            .client
            .post(format!("{}/api/chat", self.host))
            .json(&body);
        let response = tokio::select! {
            response = request.send() => response.map_err(|e| {
                if e.is_timeout() {
                    ModelError::Timeout
                } else {
                    ModelError::Connection(self.host.clone())
                }
            })?,
            _ = wait_for_cancel(cancel) => return Err(ModelError::Cancelled),
        };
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
        loop {
            let chunk = tokio::select! {
                chunk = stream.next() => chunk,
                _ = wait_for_cancel(cancel) => return Err(ModelError::Cancelled),
            };
            let Some(chunk) = chunk else { break };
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

/// Pick the client for the configured backend.
pub fn client_for(config: &Config) -> Result<std::sync::Arc<dyn ChatClient>, ModelError> {
    Ok(if config.backend == "llamacpp" {
        std::sync::Arc::new(LlamaCpp::new(config)?)
    } else {
        std::sync::Arc::new(Ollama::new(config)?)
    })
}

/// llama.cpp's `llama-server`, which speaks the OpenAI chat protocol.
pub struct LlamaCpp {
    client: reqwest::Client,
    host: String,
    model: String,
    api_key: Option<String>,
}

impl LlamaCpp {
    pub fn new(config: &Config) -> Result<Self, ModelError> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            // A large model on a small machine can take many minutes per reply.
            .read_timeout(Duration::from_secs(1_200))
            .build()
            .map_err(|e| ModelError::Invalid(e.to_string()))?;
        Ok(Self {
            client,
            host: config.ollama_host.trim_end_matches('/').into(),
            model: config.agent_model.clone(),
            api_key: config.api_key.clone(),
        })
    }
}

/// Translate Kuldur's (Ollama-shaped) history into OpenAI messages, where tool
/// calls carry ids and arguments are JSON text.
pub fn to_openai_messages(messages: &[Value]) -> Vec<Value> {
    let mut waiting = std::collections::VecDeque::<String>::new();
    let mut next = 0usize;
    let mut out = Vec::with_capacity(messages.len());
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("user");
        let content = message.get("content").and_then(Value::as_str).unwrap_or("");
        if role == "tool" {
            // A trimmed history can leave a result without its call.
            match waiting.pop_front() {
                Some(id) => out.push(json!({"role":"tool", "tool_call_id":id, "content":content})),
                None => out.push(json!({"role":"user", "content":format!("Tool result:\n{content}")})),
            }
            continue;
        }
        waiting.clear();
        let mut converted = json!({"role":role, "content":content});
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            let calls: Vec<Value> = calls
                .iter()
                .map(|call| {
                    next += 1;
                    let id = format!("call_{next}");
                    waiting.push_back(id.clone());
                    let arguments = call
                        .pointer("/function/arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let arguments = match arguments {
                        Value::String(text) => text,
                        other => other.to_string(),
                    };
                    json!({"id":id, "type":"function", "function":{
                        "name":call.pointer("/function/name").cloned().unwrap_or(Value::Null),
                        "arguments":arguments}})
                })
                .collect();
            converted["tool_calls"] = Value::Array(calls);
        }
        out.push(converted);
    }
    out
}

/// Accumulates the streamed pieces of a reply.
#[derive(Default)]
struct OpenAiReply {
    text: String,
    calls: std::collections::BTreeMap<u64, (String, String)>,
}

impl OpenAiReply {
    /// Feed one server-sent-events line; returns any new visible text.
    fn line(&mut self, line: &str) -> Result<Option<String>, ModelError> {
        let Some(data) = line.trim().strip_prefix("data:") else {
            return Ok(None);
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Ok(None);
        }
        let value: Value =
            serde_json::from_str(data).map_err(|e| ModelError::Invalid(e.to_string()))?;
        if let Some(error) = value.get("error") {
            return Err(ModelError::Invalid(error.to_string().chars().take(300).collect()));
        }
        let Some(delta) = value.pointer("/choices/0/delta") else {
            return Ok(None);
        };
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                let slot = self.calls.entry(index).or_default();
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    slot.0.push_str(name);
                }
                if let Some(part) = call.pointer("/function/arguments").and_then(Value::as_str) {
                    slot.1.push_str(part);
                }
            }
        }
        let token = delta
            .get("content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(token) = &token {
            self.text.push_str(token);
        }
        Ok(token)
    }

    fn finish(self, known: &HashSet<String>) -> ChatResponse {
        let mut calls: Vec<ToolCall> = self
            .calls
            .into_values()
            .map(|(name, arguments)| ToolCall {
                name,
                arguments: serde_json::from_str(&arguments).unwrap_or_else(|_| json!({})),
            })
            .collect();
        if calls.is_empty() && !known.is_empty() {
            calls = parse_text_tool_calls(&self.text, known);
        }
        ChatResponse {
            text: self.text,
            calls,
        }
    }
}

#[async_trait]
impl ChatClient for LlamaCpp {
    async fn chat(
        &self,
        messages: &[Value],
        tools: &[Value],
        _role: &str,
        on_token: &mut (dyn FnMut(String) + Send),
        cancel: Option<&AtomicBool>,
    ) -> Result<ChatResponse, ModelError> {
        let mut body = json!({"model":self.model, "messages":to_openai_messages(messages),
            "stream":true, "temperature":0.2, "max_tokens":2048});
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools.to_vec());
        }
        let mut request = self
            .client
            .post(format!("{}/v1/chat/completions", self.host))
            .json(&body);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = tokio::select! {
            response = request.send() => response.map_err(|e| {
                if e.is_timeout() {
                    ModelError::Timeout
                } else {
                    ModelError::Connection(self.host.clone())
                }
            })?,
            _ = wait_for_cancel(cancel) => return Err(ModelError::Cancelled),
        };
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
        let mut reply = OpenAiReply::default();
        loop {
            let chunk = tokio::select! {
                chunk = stream.next() => chunk,
                _ = wait_for_cancel(cancel) => return Err(ModelError::Cancelled),
            };
            let Some(chunk) = chunk else { break };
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
                if let Some(token) = reply.line(&String::from_utf8_lossy(&line))? {
                    on_token(token);
                }
            }
        }
        if let Some(token) = reply.line(&String::from_utf8_lossy(&buffer))? {
            on_token(token);
        }
        Ok(reply.finish(&known))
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
    fn history_converts_to_openai_shape() {
        let history = [
            json!({"role":"assistant","content":"","tool_calls":[{"function":{"name":"read_file","arguments":{"path":"a"}}}]}),
            json!({"role":"tool","tool_name":"read_file","content":"x"}),
            json!({"role":"tool","content":"orphan"}),
        ];
        let out = to_openai_messages(&history);
        assert_eq!(out[0]["tool_calls"][0]["function"]["arguments"], r#"{"path":"a"}"#);
        assert_eq!(out[1]["tool_call_id"], out[0]["tool_calls"][0]["id"]);
        assert_eq!(out[2]["role"], "user");
    }

    #[test]
    fn streamed_tool_call_pieces_are_joined() {
        let mut reply = OpenAiReply::default();
        for line in [
            r#"data: {"choices":[{"delta":{"content":"Hi"}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a\"}"}}]}}]}"#,
            "data: [DONE]",
            "",
        ] {
            reply.line(line).unwrap();
        }
        let done = reply.finish(&known());
        assert_eq!(done.text, "Hi");
        assert_eq!(done.calls[0].arguments, json!({"path":"a"}));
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
