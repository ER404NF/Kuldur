use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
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

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChatResponse {
    pub text: String,
    /// A call whose arguments could not be read keeps them as a JSON string, so
    /// the agent can tell the model what was wrong.
    pub calls: Vec<ToolCall>,
    pub stats: Option<ModelStats>,
}

/// Speed of one model reply, from the server's own counters where it has them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelStats {
    pub model: String,
    /// Wall-clock wait for the first text or tool call, loading included.
    pub first_token_ms: Option<u64>,
    pub load_ms: u64,
    /// Whole prompt, reused part included.
    pub prompt_tokens: u64,
    /// Prompt tokens served from the prefix cache, when the server says.
    pub cached_tokens: Option<u64>,
    pub prompt_ms: u64,
    pub output_tokens: u64,
    pub tokens_per_second: Option<f64>,
    /// "stop", "length" and so on.
    pub done_reason: String,
}

/// Longest single reply. Shorter when the context has less room left.
const MAX_OUTPUT_TOKENS: usize = 4096;
/// Big models leave little memory for other apps, so they are let go sooner.
const BIG_MODEL_KEEP_ALIVE: &str = "10m";

/// Tokens a reply may use so prompt plus reply stay inside the context.
/// `num_predict` can differ per call: unlike `num_ctx` it never reloads a model.
fn output_limit(context: usize, messages: &[Value], tools: &[Value]) -> usize {
    let prompt = crate::agent::estimated_tokens(messages) + crate::agent::schema_tokens(tools);
    context
        .saturating_sub(prompt + 64)
        .clamp(512, MAX_OUTPUT_TOKENS)
}

/// Drops a leading `<think>...</think>` block. Thinking is switched off in the
/// request, but some abliterated templates ignore that and emit the tags as text.
#[derive(Default)]
enum ThinkFilter {
    #[default]
    Empty,
    Start(String),
    Inside(String),
    Pass,
}

impl ThinkFilter {
    /// Returns the part of `token` the user should see now.
    fn push(&mut self, token: &str) -> String {
        const OPEN: &str = "<think>";
        const CLOSE: &str = "</think>";
        let mut held = match std::mem::take(self) {
            Self::Pass => {
                *self = Self::Pass;
                return token.to_string();
            }
            Self::Inside(held) => {
                let held = held + token;
                return self.inside(held, CLOSE);
            }
            Self::Start(held) => held,
            Self::Empty => String::new(),
        };
        held.push_str(token);
        let visible = held.trim_start();
        if let Some(rest) = visible.strip_prefix(OPEN) {
            let rest = rest.to_string();
            return self.inside(rest, CLOSE);
        }
        if OPEN.starts_with(visible) {
            *self = Self::Start(held);
            return String::new();
        }
        *self = Self::Pass;
        held
    }

    fn inside(&mut self, held: String, close: &str) -> String {
        if let Some((_, rest)) = held.split_once(close) {
            *self = Self::Pass;
            return rest.trim_start().to_string();
        }
        *self = Self::Inside(held);
        String::new()
    }

    /// Text still held back when the stream ends, such as a lone "<".
    fn finish(&mut self) -> String {
        match std::mem::take(self) {
            Self::Start(held) => held,
            _ => String::new(),
        }
    }
}

fn parse_arguments(raw: &str) -> Value {
    if raw.trim().is_empty() {
        return json!({});
    }
    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_string()))
}

/// Small models often send numbers and booleans as text ("5"). Convert them
/// when the tool's own schema asks for a number or a boolean.
fn coerce_arguments(calls: &mut [ToolCall], tools: &[Value]) {
    for call in calls {
        let Some(properties) = tools
            .iter()
            .find(|t| t.pointer("/function/name").and_then(Value::as_str) == Some(&call.name))
            .and_then(|t| t.pointer("/function/parameters/properties"))
        else {
            continue;
        };
        let Some(arguments) = call.arguments.as_object_mut() else {
            continue;
        };
        for (key, value) in arguments.iter_mut() {
            let kind = properties.get(key).and_then(|p| p.get("type")).and_then(Value::as_str);
            let Some(text) = value.as_str() else { continue };
            let parsed = serde_json::from_str::<Value>(text.trim()).ok();
            let fits = match kind {
                Some("integer" | "number") => parsed.as_ref().is_some_and(Value::is_number),
                Some("boolean") => parsed.as_ref().is_some_and(Value::is_boolean),
                Some("array") => parsed.as_ref().is_some_and(Value::is_array),
                Some("object") => parsed.as_ref().is_some_and(Value::is_object),
                _ => false,
            };
            if fits && let Some(parsed) = parsed {
                *value = parsed;
            }
        }
    }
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
pub(crate) async fn wait_for_cancel(cancel: Option<&AtomicBool>) {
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

    /// Load the model for `role` and read `messages` and `tools` into its prefix
    /// cache, so the first real message starts quickly. Optional.
    async fn warm(
        &self,
        _messages: &[Value],
        _tools: &[Value],
        _role: &str,
    ) -> Result<(), ModelError> {
        Ok(())
    }
}

pub struct Ollama {
    client: reqwest::Client,
    host: String,
    agent_model: String,
    coder_model: String,
    max_context_tokens: usize,
    keep_alive: String,
}

impl Ollama {
    pub fn new(config: &Config) -> Result<Self, ModelError> {
        let client = crate::http_builder()
            .connect_timeout(Duration::from_secs(10))
            // Between chunks, not in total: a cold 30B plus a long reply can take
            // more than ten minutes and is still making progress.
            .read_timeout(Duration::from_secs(600))
            .build()
            .map_err(|e| ModelError::Invalid(e.to_string()))?;
        Ok(Self {
            client,
            host: config.ollama_host.trim_end_matches('/').into(),
            agent_model: config.agent_model.clone(),
            coder_model: config.coder_model.clone(),
            max_context_tokens: config.max_context_tokens,
            keep_alive: config.keep_alive.clone(),
        })
    }

    /// The one place a request is built. `num_ctx` is the same for every call:
    /// Ollama reloads the model when it changes.
    fn body(&self, messages: &[Value], tools: &[Value], role: &str, num_predict: usize) -> Value {
        let model = self.model_for(role);
        let mut body = json!({"model":model, "messages":messages, "stream":true, "think":false,
            "keep_alive":keep_alive_for(model, &self.keep_alive),
            "options":{"num_ctx":self.max_context_tokens, "temperature":0.2, "num_predict":num_predict}});
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools.to_vec());
        }
        body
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

fn keep_alive_for(model: &str, configured: &str) -> Value {
    let big = crate::models::SUGGESTIONS
        .iter()
        .any(|s| s.name == model && s.gigabytes > 12.0);
    let wanted = if big { BIG_MODEL_KEEP_ALIVE } else { configured };
    // Ollama reads plain numbers as seconds (-1 is forever) but only as numbers.
    wanted
        .parse::<i64>()
        .map_or_else(|_| json!(wanted), |seconds| json!(seconds))
}

/// Accumulates Ollama's newline-delimited reply.
#[derive(Default)]
struct OllamaReply {
    text: String,
    calls: Vec<ToolCall>,
    filter: ThinkFilter,
    stats: ModelStats,
}

impl OllamaReply {
    /// Feed one line; returns any new visible text.
    fn line(&mut self, line: &[u8]) -> Result<Option<String>, ModelError> {
        if line.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        let value: Value =
            serde_json::from_slice(line).map_err(|e| ModelError::Invalid(e.to_string()))?;
        if let Some(error) = value.get("error").and_then(Value::as_str) {
            return Err(ModelError::Invalid(error.into()));
        }
        for item in value
            .pointer("/message/tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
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
                arguments = parse_arguments(raw);
            }
            self.calls.push(ToolCall { name, arguments });
        }
        let mut visible = value
            .pointer("/message/content")
            .and_then(Value::as_str)
            .map(|token| self.filter.push(token))
            .unwrap_or_default();
        if value.get("done").and_then(Value::as_bool) == Some(true) {
            visible.push_str(&self.filter.finish());
            let count = |key: &str| value.get(key).and_then(Value::as_u64);
            let ms = |key: &str| count(key).unwrap_or(0) / 1_000_000;
            self.stats.load_ms = ms("load_duration");
            self.stats.prompt_ms = ms("prompt_eval_duration");
            self.stats.prompt_tokens = count("prompt_eval_count").unwrap_or(0);
            self.stats.cached_tokens = count("prompt_eval_cached_count");
            self.stats.output_tokens = count("eval_count").unwrap_or(0);
            self.stats.tokens_per_second = count("eval_duration")
                .filter(|ns| *ns > 0)
                .map(|ns| self.stats.output_tokens as f64 * 1e9 / ns as f64);
            self.stats.done_reason = value
                .get("done_reason")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
        }
        self.text.push_str(&visible);
        Ok((!visible.is_empty()).then_some(visible))
    }

    fn finish(mut self, tools: &[Value]) -> ChatResponse {
        finish_calls(&self.text, &mut self.calls, tools);
        ChatResponse {
            text: self.text,
            calls: self.calls,
            stats: Some(self.stats),
        }
    }
}

/// Fall back to calls written as text, then tidy argument types.
fn finish_calls(text: &str, calls: &mut Vec<ToolCall>, tools: &[Value]) {
    if calls.is_empty() && !tools.is_empty() {
        let known: HashSet<String> = tools
            .iter()
            .filter_map(|t| t.pointer("/function/name")?.as_str().map(str::to_owned))
            .collect();
        *calls = parse_text_tool_calls(text, &known);
    }
    coerce_arguments(calls, tools);
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

/// Send a request and hand every line of the streamed reply to `on_line`.
async fn stream_lines(
    request: reqwest::RequestBuilder,
    host: &str,
    cancel: Option<&AtomicBool>,
    on_line: &mut (dyn FnMut(&[u8]) -> Result<(), ModelError> + Send),
) -> Result<(), ModelError> {
    let response = tokio::select! {
        response = request.send() => response.map_err(|e| {
            if e.is_timeout() {
                ModelError::Timeout
            } else {
                ModelError::Connection(host.to_string())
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
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::<u8>::new();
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
            on_line(&line)?;
        }
    }
    on_line(&buffer)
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
        let limit = output_limit(self.max_context_tokens, messages, tools);
        let request = self
            .client
            .post(format!("{}/api/chat", self.host))
            .json(&self.body(messages, tools, role, limit));
        let started = Instant::now();
        let mut first = None;
        let mut reply = OllamaReply::default();
        stream_lines(request, &self.host, cancel, &mut |line| {
            let token = reply.line(line)?;
            if first.is_none() && (token.is_some() || !reply.calls.is_empty()) {
                first = Some(elapsed_ms(started));
            }
            if let Some(token) = token {
                on_token(token);
            }
            Ok(())
        })
        .await?;
        reply.stats.model = self.model_for(role).to_string();
        reply.stats.first_token_ms = first;
        Ok(reply.finish(tools))
    }

    async fn warm(
        &self,
        messages: &[Value],
        tools: &[Value],
        role: &str,
    ) -> Result<(), ModelError> {
        let request = self
            .client
            .post(format!("{}/api/chat", self.host))
            .json(&self.body(messages, tools, role, 1));
        let mut reply = OllamaReply::default();
        stream_lines(request, &self.host, None, &mut |line| {
            reply.line(line).map(|_| ())
        })
        .await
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
    max_context_tokens: usize,
}

impl LlamaCpp {
    pub fn new(config: &Config) -> Result<Self, ModelError> {
        let client = crate::http_builder()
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
            max_context_tokens: config.max_context_tokens,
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
    filter: ThinkFilter,
    stats: ModelStats,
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
        // llama-server adds its own counters to the last piece.
        if let Some(timings) = value.get("timings") {
            let count = |key: &str| timings.get(key).and_then(Value::as_u64);
            let number = |key: &str| timings.get(key).and_then(Value::as_f64);
            self.stats.cached_tokens = count("cache_n");
            self.stats.prompt_tokens =
                count("prompt_n").unwrap_or(0) + self.stats.cached_tokens.unwrap_or(0);
            self.stats.prompt_ms = number("prompt_ms").unwrap_or(0.0) as u64;
            self.stats.output_tokens = count("predicted_n").unwrap_or(0);
            self.stats.tokens_per_second = number("predicted_per_second");
        }
        if let Some(reason) = value
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
        {
            self.stats.done_reason = reason.to_string();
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
            .map(|s| self.filter.push(s))
            .filter(|s| !s.is_empty());
        if let Some(token) = &token {
            self.text.push_str(token);
        }
        Ok(token)
    }

    fn finish(mut self, tools: &[Value]) -> ChatResponse {
        self.text.push_str(&self.filter.finish());
        let mut calls: Vec<ToolCall> = self
            .calls
            .into_values()
            .map(|(name, arguments)| ToolCall {
                name,
                arguments: parse_arguments(&arguments),
            })
            .collect();
        finish_calls(&self.text, &mut calls, tools);
        ChatResponse {
            text: self.text,
            calls,
            stats: Some(self.stats),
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
            "stream":true, "temperature":0.2, "cache_prompt":true,
            "max_tokens":output_limit(self.max_context_tokens, messages, tools),
            "chat_template_kwargs":{"enable_thinking":false}});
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
        let started = Instant::now();
        let mut first = None;
        let mut reply = OpenAiReply::default();
        stream_lines(request, &self.host, cancel, &mut |line| {
            let token = reply.line(&String::from_utf8_lossy(line))?;
            if first.is_none() && (token.is_some() || !reply.calls.is_empty()) {
                first = Some(elapsed_ms(started));
            }
            if let Some(token) = token {
                on_token(token);
            }
            Ok(())
        })
        .await?;
        reply.stats.model = self.model.clone();
        reply.stats.first_token_ms = first;
        Ok(reply.finish(tools))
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
    parse_xml_tool_calls(text, known)
}

/// Qwen3-Coder's own format, which sometimes leaks into the text:
/// `<function=name><parameter=key>value</parameter></function>`.
fn parse_xml_tool_calls(text: &str, known: &HashSet<String>) -> Vec<ToolCall> {
    let function = Regex::new(r"(?s)<function=([\w.-]+)>(.*?)</function>").unwrap();
    let parameter = Regex::new(r"(?s)<parameter=([\w.-]+)>\n?(.*?)\n?</parameter>").unwrap();
    function
        .captures_iter(text)
        .filter(|call| known.contains(&call[1]))
        .map(|call| ToolCall {
            name: call[1].to_string(),
            arguments: Value::Object(
                parameter
                    .captures_iter(&call[2])
                    .map(|p| (p[1].to_string(), Value::String(p[2].to_string())))
                    .collect(),
            ),
        })
        .collect()
}

/// Whether the text looks like a tool call that could not be read.
pub fn looks_like_broken_call(text: &str) -> bool {
    let start = text.trim_start();
    text.contains("<tool_call>")
        || text.contains("<function=")
        || (start.starts_with('{') && start.contains("\"name\"") && start.contains("\"arguments\""))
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
        let done = reply.finish(&[]);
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

    fn ollama() -> Ollama {
        let mut config = Config::load(None).unwrap();
        config.max_context_tokens = 8192;
        config.keep_alive = "30m".into();
        Ollama::new(&config).unwrap()
    }

    #[test]
    fn every_request_uses_the_same_context_and_no_thinking() {
        let client = ollama();
        let messages = [json!({"role":"user","content":"hi"})];
        let role = "model:huihui_ai/qwen3-abliterated:8b";
        let warm = client.body(&messages, &[], role, 1);
        let chat = client.body(&messages, &crate::tools::tool_schemas(), role, 900);
        assert_eq!(warm["options"]["num_ctx"], chat["options"]["num_ctx"]);
        assert_eq!(chat["options"]["num_ctx"], 8192);
        assert_eq!(chat["think"], false);
        assert_eq!(chat["keep_alive"], "30m");
        let deep = client.body(&messages, &[], "model:huihui_ai/qwen3-coder-abliterated:30b", 1);
        assert_eq!(deep["keep_alive"], BIG_MODEL_KEEP_ALIVE);
        assert_eq!(keep_alive_for("x", "-1"), json!(-1));
    }

    #[test]
    fn replies_are_limited_to_the_room_left() {
        let short = [json!({"role":"user","content":"hi"})];
        assert_eq!(output_limit(8192, &short, &[]), MAX_OUTPUT_TOKENS);
        let long = [json!({"role":"user","content":"word ".repeat(4_500)})];
        let room = output_limit(8192, &long, &[]);
        assert!((512..MAX_OUTPUT_TOKENS).contains(&room), "{room}");
    }

    #[test]
    fn ollama_counters_become_stats() {
        let mut reply = OllamaReply::default();
        assert_eq!(
            reply.line(br#"{"message":{"content":"Hi"},"done":false}"#).unwrap().as_deref(),
            Some("Hi")
        );
        reply.line(br#"{"message":{"content":""},"done":true,"done_reason":"stop","load_duration":2000000,"prompt_eval_count":3000,"prompt_eval_cached_count":2900,"prompt_eval_duration":50000000,"eval_count":96,"eval_duration":2000000000}"#).unwrap();
        let stats = reply.finish(&[]).stats.unwrap();
        assert_eq!(stats.tokens_per_second, Some(48.0));
        assert_eq!((stats.prompt_tokens, stats.cached_tokens), (3000, Some(2900)));
        assert_eq!((stats.load_ms, stats.prompt_ms), (2, 50));
        assert_eq!(stats.done_reason, "stop");
    }

    #[test]
    fn stray_thinking_is_hidden_and_other_text_is_not() {
        let run = |parts: &[&str]| {
            let mut filter = ThinkFilter::default();
            let mut out: String = parts.iter().map(|p| filter.push(p)).collect();
            out.push_str(&filter.finish());
            out
        };
        assert_eq!(run(&["<thi", "nk>\nhmm", "</thi", "nk>\n\nHello"]), "Hello");
        assert_eq!(run(&["<", "b>bold"]), "<b>bold");
        assert_eq!(run(&["a <think> tag"]), "a <think> tag");
        assert_eq!(run(&["<"]), "<");
    }

    #[test]
    fn coder_xml_calls_and_text_numbers_are_understood() {
        let tools = crate::tools::tool_schemas();
        let text = "<tool_call>\n<function=read_file>\n<parameter=path>\na.rs\n</parameter>\n<parameter=start_line>\n12\n</parameter>\n</function>\n</tool_call>";
        let mut calls = Vec::new();
        finish_calls(text, &mut calls, &tools);
        assert_eq!(calls[0].arguments, json!({"path":"a.rs","start_line":12}));
        assert!(looks_like_broken_call("<tool_call>{\"name\": \"read_f"));
        assert!(!looks_like_broken_call("All good."));
    }

    #[test]
    fn unreadable_arguments_are_kept_for_the_error_message() {
        let mut reply = OllamaReply::default();
        reply
            .line(br#"{"message":{"tool_calls":[{"function":{"name":"read_file","arguments":"{\"path\": "}}]}}"#)
            .unwrap();
        assert!(reply.finish(&[]).calls[0].arguments.is_string());
    }

    #[tokio::test]
    async fn ollama_client_streams_warms_and_cancels_over_http() {
        use axum::{Json, Router, extract::State, routing::post};
        use std::sync::{Arc, Mutex};
        type Seen = Arc<Mutex<Vec<Value>>>;
        let seen = Seen::default();
        let app = Router::new()
            .route(
                "/api/chat",
                post(|State(seen): State<Seen>, Json(body): Json<Value>| async move {
                    let slow = body["messages"][0]["content"] == "slow";
                    seen.lock().unwrap().push(body);
                    if slow {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                    // The last line has no newline and still counts.
                    concat!(
                        r#"{"message":{"content":"Let me look."},"done":false}"#, "\n",
                        r#"{"message":{"content":"","tool_calls":[{"function":{"name":"read_file","arguments":{"path":"a","start_line":"3"}}}]},"done":false}"#, "\n",
                        r#"{"message":{"content":""},"done":true,"done_reason":"stop","eval_count":10,"eval_duration":1000000000}"#
                    )
                }),
            )
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = ollama();
        client.host = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await });

        let tools = crate::tools::tool_schemas();
        let messages = [json!({"role":"user","content":"hi"})];
        client.warm(&messages, &tools, "model:m").await.unwrap();
        let mut shown = String::new();
        let mut on_token = |t: String| shown.push_str(&t);
        let reply = client
            .chat(&messages, &tools, "model:m", &mut on_token, None)
            .await
            .unwrap();
        assert_eq!(shown, "Let me look.");
        assert_eq!(reply.calls[0].arguments, json!({"path":"a","start_line":3}));
        let stats = reply.stats.unwrap();
        assert_eq!((stats.model.as_str(), stats.tokens_per_second), ("m", Some(10.0)));
        assert!(stats.first_token_ms.is_some());
        {
            let seen = seen.lock().unwrap();
            for key in ["model", "messages", "tools", "think", "keep_alive"] {
                assert_eq!(seen[0][key], seen[1][key], "{key}");
            }
            assert_eq!(seen[0]["options"]["num_ctx"], seen[1]["options"]["num_ctx"]);
            assert_eq!(seen[0]["options"]["num_predict"], 1);
        }

        let cancel = AtomicBool::new(false);
        let slow = [json!({"role":"user","content":"slow"})];
        let mut ignore = |_| {};
        let (result, ()) = tokio::join!(
            client.chat(&slow, &tools, "model:m", &mut ignore, Some(&cancel)),
            async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                cancel.store(true, Ordering::Relaxed);
            }
        );
        assert!(matches!(result, Err(ModelError::Cancelled)));
        server.abort();
    }
}
