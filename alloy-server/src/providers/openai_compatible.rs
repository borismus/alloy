//! OpenAI-compatible streaming chat client.
//!
//! Talks to any provider that exposes `POST /chat/completions` with the
//! standard OpenAI request/response/SSE shape. Used by OpenRouter, oMLX,
//! and custom compatible endpoints.

use async_trait::async_trait;
use eventsource_stream::{EventStreamError, Eventsource};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

use crate::config::ProviderConfig;
use crate::error::error_chain;
use crate::providers::{
    attachment_content_blocks, chat_messages_to_openai, fallback_title, sanitize_title,
    ChatMessage, Provider, ProviderStreamEvent, StreamRequest, StreamResult, Usage,
};
use crate::types::{to_openai_tools, ToolCall};

const TASK_CONNECT_RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(15), Duration::from_secs(60)];
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum silence between response body chunks. This is deliberately an idle
/// timeout, not a total request deadline: a healthy long-running generation may
/// continue for as long as it keeps producing data.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

pub struct OpenAICompatibleProvider {
    base_url: String,
    api_key: String,
    http: reqwest::Client,
}

impl OpenAICompatibleProvider {
    pub fn new(cfg: &ProviderConfig) -> Self {
        let base = cfg
            .base_url
            .clone()
            .unwrap_or_else(|| "https://openrouter.ai/api/v1".to_string());
        Self {
            base_url: base.trim_end_matches('/').to_string(),
            api_key: cfg.api_key.clone(),
            http: reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .read_timeout(STREAM_IDLE_TIMEOUT)
                .build()
                .expect("reqwest client"),
        }
    }

    fn chat_url(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn is_openrouter(&self) -> bool {
        self.base_url.contains("openrouter.ai")
    }

    /// Issue an authenticated POST to /chat/completions with optional
    /// OpenRouter analytics headers.
    fn post_chat(&self, body: Value) -> reqwest::RequestBuilder {
        let mut builder = self
            .http
            .post(self.chat_url())
            .header("Authorization", format!("Bearer {}", self.api_key))
            .header("Content-Type", "application/json");
        if self.is_openrouter() {
            builder = builder
                .header("HTTP-Referer", "https://github.com/borismus/alloy")
                .header("X-Title", "Alloy");
        }
        builder.json(&body)
    }

    /// Send one model request, retrying only failures reqwest identifies as
    /// connection establishment errors. Once a response exists—or streaming
    /// could have begun—we never replay the request.
    async fn send_chat(
        &self,
        body: Value,
        model: &str,
        retry_connect: bool,
    ) -> anyhow::Result<(reqwest::Response, u32)> {
        let delays: &[Duration] = if retry_connect {
            &TASK_CONNECT_RETRY_DELAYS
        } else {
            &[]
        };
        self.send_chat_with_delays(body, model, delays).await
    }

    async fn send_chat_with_delays(
        &self,
        body: Value,
        model: &str,
        delays: &[Duration],
    ) -> anyhow::Result<(reqwest::Response, u32)> {
        let mut retries = 0usize;
        loop {
            match self.post_chat(body.clone()).send().await {
                Ok(response) => return Ok((response, retries as u32)),
                Err(error) if error.is_connect() && retries < delays.len() => {
                    let delay = delays[retries];
                    retries += 1;
                    tracing::warn!(
                        "task model connection failed for {} at {}; retrying attempt {} of {} in {}s: {}",
                        model,
                        self.base_url,
                        retries + 1,
                        delays.len() + 1,
                        delay.as_secs(),
                        error_chain(&error)
                    );
                    tokio::time::sleep(delay).await;
                }
                Err(error) => {
                    let detail = error_chain(&error);
                    if retries > 0 {
                        anyhow::bail!(
                            "connection failed after {} attempts: {}",
                            retries + 1,
                            detail
                        );
                    }
                    return Err(anyhow::anyhow!(detail));
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct StreamChunk {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    choices: Vec<ChoiceDelta>,
    #[serde(default)]
    usage: Option<UsageDelta>,
    #[serde(default)]
    error: Option<StreamError>,
}

#[derive(Deserialize, Default)]
struct StreamError {
    #[serde(default)]
    message: String,
}

#[derive(Deserialize, Default)]
struct ChoiceDelta {
    #[serde(default)]
    delta: DeltaContent,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct DeltaContent {
    #[serde(default)]
    content: Option<String>,
    /// oMLX uses `reasoning_content`; other OpenAI-compatible servers use
    /// `reasoning` or `thinking`. These are display-only and never persisted.
    #[serde(default, alias = "reasoning", alias = "thinking")]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<ToolCallDelta>,
}

#[derive(Deserialize)]
struct ToolCallDelta {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<FunctionDelta>,
}

#[derive(Deserialize)]
struct FunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize, Default)]
struct UsageDelta {
    #[serde(default)]
    prompt_tokens: Option<u32>,
    #[serde(default)]
    completion_tokens: Option<u32>,
}

/// Accumulator for streaming tool calls. OpenAI delivers `tool_calls` deltas
/// indexed by position; we concat `arguments` until the stream ends.
#[derive(Default)]
struct ToolCallBuf {
    id: String,
    name: String,
    arguments: String,
}

#[async_trait]
impl Provider for OpenAICompatibleProvider {
    async fn stream(&self, req: StreamRequest) -> anyhow::Result<StreamResult> {
        let messages = if is_anthropic_model(&req.model) {
            // Anthropic via OpenRouter supports prompt caching via per-block
            // `cache_control` markers. We cache the system prompt and the
            // second-to-last user message so multi-turn replays hit the cache.
            apply_anthropic_caching(&req.messages)
        } else {
            chat_messages_to_openai(&req.messages)
        };

        let mut body = json!({
            "model": req.model,
            "messages": messages,
            "stream": true,
            "max_tokens": req.execution_policy.max_output_tokens,
            "stream_options": { "include_usage": true },
        });
        if !req.tools.is_empty() {
            body["tools"] = Value::Array(to_openai_tools(&req.tools));
        }
        // OpenRouter's one effort setting across providers. Only models that
        // list `reasoning` get an effort (see routes::models).
        if let Some(effort) = req.effort.as_deref() {
            body["reasoning"] = json!({ "effort": effort });
        }

        let (response, connection_retries) =
            self.send_chat(body, &req.model, req.retry_connect).await?;
        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            anyhow::bail!("upstream {} returned {}: {}", self.base_url, status, text);
        }

        let mut full_response = String::new();
        let mut response_id: Option<String> = None;
        let mut input_tokens: u32 = 0;
        let mut output_tokens: u32 = 0;
        let mut stop_reason = "end_turn".to_string();
        let mut stream_error: Option<String> = None;
        let mut saw_terminal = false;

        let mut tool_buf: Vec<ToolCallBuf> = Vec::new();

        let mut stream = response.bytes_stream().eventsource();
        while let Some(event) = stream.next().await {
            if *req.cancel.borrow() {
                break;
            }
            let event = match event {
                Ok(e) => e,
                Err(e) => {
                    // Once a finish_reason arrived, the answer itself is
                    // complete; a trailing framing/connection error can at
                    // worst omit optional usage metadata. Before that marker,
                    // continuing would persist partial text as a finished turn.
                    if saw_terminal {
                        tracing::warn!("SSE ended with a trailing error after completion: {}", e);
                    } else {
                        stream_error = Some(match &e {
                            EventStreamError::Transport(error) => {
                                format!("transport error: {}", error_chain(error))
                            }
                            _ => format!("SSE parse error: {e}"),
                        });
                    }
                    break;
                }
            };
            let data = event.data;
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                saw_terminal = true;
                break;
            }
            let chunk: StreamChunk = match serde_json::from_str(&data) {
                Ok(c) => c,
                Err(e) => {
                    if saw_terminal {
                        tracing::warn!("ignoring invalid SSE JSON after completion: {e}");
                    } else {
                        // A malformed event may have contained content. Skipping
                        // it and accepting a later finish marker would still
                        // produce a silently truncated answer, so fail without
                        // logging the potentially private event data.
                        stream_error = Some(format!("invalid SSE JSON: {e}"));
                    }
                    break;
                }
            };

            if let Some(error) = chunk.error {
                stream_error = Some(if error.message.is_empty() {
                    "upstream stream failed".into()
                } else {
                    error.message
                });
                break;
            }
            if let Some(id) = chunk.id {
                if response_id.is_none() {
                    response_id = Some(id);
                }
            }
            if let Some(usage) = chunk.usage {
                if let Some(p) = usage.prompt_tokens {
                    input_tokens = p;
                }
                if let Some(c) = usage.completion_tokens {
                    output_tokens = c;
                }
            }

            for choice in chunk.choices {
                if let Some(fr) = choice.finish_reason {
                    saw_terminal = true;
                    if fr == "error" {
                        stream_error.get_or_insert_with(|| {
                            "upstream ended the stream with an error".into()
                        });
                    }
                    stop_reason = match fr.as_str() {
                        "stop" => "end_turn".into(),
                        "length" => "max_tokens".into(),
                        "tool_calls" => "tool_use".into(),
                        other => other.to_string(),
                    };
                }
                if let Some(thinking) = choice.delta.reasoning_content {
                    if !thinking.is_empty() {
                        let _ = req.delta_tx.send(ProviderStreamEvent::Thinking(thinking));
                    }
                }
                if let Some(text) = choice.delta.content {
                    if let Some(error) = bracketed_stream_error(&text) {
                        // oMLX reports in-flight memory aborts as a final text
                        // delta plus finish_reason="error". Keep that marker
                        // out of assistant content and surface a real failure.
                        stream_error = Some(error);
                    } else if !text.is_empty() {
                        full_response.push_str(&text);
                        let _ = req.delta_tx.send(ProviderStreamEvent::Content(text));
                    }
                }
                for tc_delta in choice.delta.tool_calls {
                    let idx = tc_delta.index.unwrap_or(0);
                    while tool_buf.len() <= idx {
                        tool_buf.push(ToolCallBuf::default());
                    }
                    let slot = &mut tool_buf[idx];
                    if let Some(id) = tc_delta.id {
                        slot.id = id;
                    }
                    if let Some(func) = tc_delta.function {
                        if let Some(name) = func.name {
                            slot.name = name;
                        }
                        if let Some(args) = func.arguments {
                            slot.arguments.push_str(&args);
                        }
                    }
                }
            }
        }

        if let Some(error) = stream_error {
            anyhow::bail!("upstream {} stream failed: {}", self.base_url, error);
        }
        if !*req.cancel.borrow() && !saw_terminal {
            anyhow::bail!(
                "upstream {} stream ended before a completion marker",
                self.base_url
            );
        }

        // Finalize tool calls — parse the accumulated arguments JSON.
        let mut tool_calls = Vec::new();
        for buf in tool_buf {
            if buf.id.is_empty() || buf.name.is_empty() {
                continue;
            }
            let input: Value = if buf.arguments.is_empty() {
                Value::Object(serde_json::Map::new())
            } else {
                serde_json::from_str(&buf.arguments).unwrap_or_else(|e| {
                    tracing::warn!(
                        "tool arguments JSON parse failed for {}: {} (raw: {})",
                        buf.name,
                        e,
                        buf.arguments
                    );
                    Value::Object(serde_json::Map::new())
                })
            };
            tool_calls.push(ToolCall {
                id: buf.id,
                name: buf.name,
                input,
            });
        }
        // If the model emitted tool calls, normalize stop reason.
        if !tool_calls.is_empty() && stop_reason != "tool_use" {
            stop_reason = "tool_use".into();
        }

        let usage = if input_tokens > 0 || output_tokens > 0 || connection_retries > 0 {
            Some(Usage {
                input_tokens,
                output_tokens,
                response_id,
                cost: None,
                duration_ms: None,
                connection_retries,
            })
        } else {
            None
        };

        Ok(StreamResult {
            content: full_response,
            usage,
            stop_reason,
            tool_calls,
        })
    }

    fn title_model(&self, conversation_model: &str) -> String {
        if self.is_openrouter() {
            "anthropic/claude-haiku-4-5".to_string()
        } else {
            conversation_model.to_string()
        }
    }

    async fn generate_title(&self, user_msg: &str, assistant_msg: &str, model: &str) -> String {
        let prompt = format!(
            "Generate a short, descriptive title (3-6 words) for a conversation that started with this exchange. Return ONLY the title, no quotes or punctuation.\n\nUser: {}\n\nAssistant: {}",
            &user_msg.chars().take(500).collect::<String>(),
            &assistant_msg.chars().take(500).collect::<String>()
        );

        #[derive(Serialize)]
        struct TitleReq<'a> {
            model: &'a str,
            messages: Vec<TitleMsg<'a>>,
            max_tokens: u32,
        }
        #[derive(Serialize)]
        struct TitleMsg<'a> {
            role: &'a str,
            content: &'a str,
        }

        let body = serde_json::to_value(&TitleReq {
            model,
            messages: vec![TitleMsg {
                role: "user",
                content: &prompt,
            }],
            // Headroom for a reasoning model (e.g. Qwen on mlx) to finish its
            // <think> block and still emit the title; sanitize_title strips the
            // thinking afterward.
            max_tokens: 200,
        })
        .unwrap();

        let response = match self.post_chat(body).send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                tracing::warn!(
                    "title generation HTTP {}: {}",
                    r.status(),
                    r.text().await.unwrap_or_default()
                );
                return fallback_title(user_msg);
            }
            Err(e) => {
                tracing::warn!("title generation request failed: {}", e);
                return fallback_title(user_msg);
            }
        };

        let body: Value = match response.json().await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("title generation JSON parse failed: {}", e);
                return fallback_title(user_msg);
            }
        };

        let text = body
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or("");

        sanitize_title(text, user_msg)
    }

    async fn complete_once(
        &self,
        system: &str,
        user: &str,
        model: &str,
        max_tokens: u32,
    ) -> Option<String> {
        let body = json!({
            "model": model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user },
            ],
            "max_tokens": max_tokens,
        });

        let response = match self.post_chat(body).send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                tracing::warn!(
                    "complete_once HTTP {}: {}",
                    r.status(),
                    r.text().await.unwrap_or_default()
                );
                return None;
            }
            Err(e) => {
                tracing::warn!("complete_once request failed: {}", e);
                return None;
            }
        };

        let body: Value = match response.json().await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("complete_once JSON parse failed: {}", e);
                return None;
            }
        };

        let text = body
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .trim();

        if text.is_empty() {
            None
        } else {
            Some(text.to_string())
        }
    }

    /// Tool support varies by model and compatible endpoint. Assume support
    /// and let an actionable upstream error surface when a model lacks it.
    fn supports_tools(&self, _model: &str) -> bool {
        true
    }

    /// OpenRouter accepts `file` content parts for every model: models that
    /// read PDFs natively get the file, the rest go through OpenRouter's own
    /// parser. Other compatible endpoints (oMLX, …) have no PDF input.
    fn supports_pdfs(&self, _model: &str) -> bool {
        self.is_openrouter()
    }
}

fn bracketed_stream_error(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let message = trimmed.strip_prefix("[Error:")?.strip_suffix(']')?.trim();
    (!message.is_empty()).then(|| message.to_string())
}

/// True if the model id routes to an Anthropic upstream (so prompt-caching
/// markers apply). Covers both bare ("anthropic/claude-...") and provider-
/// prefixed ("openrouter/anthropic/claude-...") shapes.
fn is_anthropic_model(model: &str) -> bool {
    model.contains("anthropic/") || model.starts_with("claude-")
}

/// Build OpenAI-style messages for an Anthropic-targeted request, with
/// per-block `cache_control: { type: "ephemeral" }` markers on the system
/// prompt and the second-to-last user turn (matches the SPA-side pattern in
/// [src/services/providers/anthropic.ts:35-55](src/services/providers/anthropic.ts#L35-L55)).
fn apply_anthropic_caching(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
    // Find user-message indices in the post-cache wire format.
    let user_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| matches!(m, ChatMessage::User { .. }).then_some(i))
        .collect();
    let cache_target_user_idx = if user_indices.len() >= 2 {
        Some(user_indices[user_indices.len() - 2])
    } else {
        None
    };

    messages
        .iter()
        .enumerate()
        .map(|(i, m)| match m {
            ChatMessage::System { content } => json!({
                "role": "system",
                "content": [{
                    "type": "text",
                    "text": content,
                    "cache_control": { "type": "ephemeral" },
                }],
            }),
            ChatMessage::User {
                content,
                attachments,
            } => {
                let cache = Some(i) == cache_target_user_idx;
                let mut block = serde_json::Map::new();
                block.insert("type".into(), json!("text"));
                block.insert("text".into(), json!(content));
                if cache {
                    block.insert("cache_control".into(), json!({ "type": "ephemeral" }));
                }
                // Text block stays at content[0] so cache_control always lands
                // on it; image blocks follow.
                let mut parts = vec![serde_json::Value::Object(block)];
                parts.extend(attachment_content_blocks(attachments));
                json!({
                    "role": "user",
                    "content": parts,
                })
            }
            ChatMessage::Assistant {
                content,
                tool_calls,
            } => {
                let mut obj = serde_json::Map::new();
                obj.insert("role".into(), json!("assistant"));
                if content.is_empty() && !tool_calls.is_empty() {
                    obj.insert("content".into(), serde_json::Value::Null);
                } else {
                    obj.insert("content".into(), json!(content));
                }
                if !tool_calls.is_empty() {
                    obj.insert(
                        "tool_calls".into(),
                        serde_json::to_value(tool_calls).unwrap_or(serde_json::Value::Null),
                    );
                }
                serde_json::Value::Object(obj)
            }
            ChatMessage::Tool {
                tool_call_id,
                content,
            } => json!({
                "role": "tool",
                "tool_call_id": tool_call_id,
                "content": content,
            }),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn sanitize_title_rejects_leaked_reasoning_narration() {
        // The real Qwen-on-mlx output that produced a garbage title.
        let raw = "Here's a thinking process:\n\n1.  **Analyze User Input:**\n   - User asks: \"Hey what have I written abo";
        assert_eq!(
            sanitize_title(raw, "what have I written about hearth"),
            "what have I written about hearth",
        );
    }

    #[test]
    fn sanitize_title_strips_think_blocks_and_keeps_the_title() {
        let raw =
            "<think>The user wants a title. Let me summarize.</think>\nHearth architecture chat";
        assert_eq!(sanitize_title(raw, "fallback"), "Hearth architecture chat");
    }

    #[test]
    fn sanitize_title_drops_unclosed_think_block() {
        let raw = "<think>Okay, so the user is asking about"; // token limit cut it off
        assert_eq!(sanitize_title(raw, "my question here"), "my question here");
    }

    #[test]
    fn sanitize_title_keeps_a_clean_title_and_unquotes_it() {
        assert_eq!(
            sanitize_title("\"Weekly Spending Review\"", "fallback"),
            "Weekly Spending Review",
        );
    }

    #[test]
    fn parses_stream_errors_from_omlx_and_openai_shapes() {
        let marker = "\n\n[Error: Request aborted: process memory limit exceeded (usage 103.2 GB)]";
        assert_eq!(
            bracketed_stream_error(marker).as_deref(),
            Some("Request aborted: process memory limit exceeded (usage 103.2 GB)")
        );
        assert!(bracketed_stream_error("A normal response").is_none());

        let chunk: StreamChunk = serde_json::from_str(
            r#"{"error":{"message":"server overloaded","type":"server_error"}}"#,
        )
        .unwrap();
        assert_eq!(chunk.error.unwrap().message, "server overloaded");
    }

    #[test]
    fn parses_reasoning_delta_aliases_separately_from_content() {
        for field in ["reasoning_content", "reasoning", "thinking"] {
            let raw = format!(r#"{{"choices":[{{"delta":{{"{}":"hmm"}}}}]}}"#, field);
            let chunk: StreamChunk = serde_json::from_str(&raw).unwrap();
            assert_eq!(
                chunk.choices[0].delta.reasoning_content.as_deref(),
                Some("hmm")
            );
            assert!(chunk.choices[0].delta.content.is_none());
        }
    }

    #[test]
    fn detects_anthropic_models() {
        assert!(is_anthropic_model("openrouter/anthropic/claude-sonnet-4.6"));
        assert!(is_anthropic_model("anthropic/claude-haiku-4-5"));
        assert!(is_anthropic_model("claude-opus-4-7"));
        assert!(!is_anthropic_model("openai/gpt-5.5"));
        assert!(!is_anthropic_model("openrouter/google/gemini-3.5-flash"));
    }

    #[test]
    fn caches_only_second_to_last_user_turn() {
        let msgs = vec![
            ChatMessage::System {
                content: "sys".into(),
            },
            ChatMessage::User {
                content: "u1".into(),
                attachments: vec![],
            },
            ChatMessage::Assistant {
                content: "a1".into(),
                tool_calls: vec![],
            },
            ChatMessage::User {
                content: "u2".into(),
                attachments: vec![],
            },
            ChatMessage::Assistant {
                content: "a2".into(),
                tool_calls: vec![],
            },
            ChatMessage::User {
                content: "u3".into(),
                attachments: vec![],
            },
        ];
        let wire = apply_anthropic_caching(&msgs);
        // System always cached.
        let sys = &wire[0]["content"][0];
        assert_eq!(sys["cache_control"]["type"], "ephemeral");
        // u2 is second-to-last user → cached.
        let u2 = &wire[3]["content"][0];
        assert_eq!(u2["cache_control"]["type"], "ephemeral");
        // u1 not cached.
        let u1 = &wire[1]["content"][0];
        assert!(u1.get("cache_control").is_none());
        // u3 (latest) not cached.
        let u3 = &wire[5]["content"][0];
        assert!(u3.get("cache_control").is_none());
    }

    #[test]
    fn single_user_message_only_caches_system() {
        let msgs = vec![
            ChatMessage::System {
                content: "sys".into(),
            },
            ChatMessage::User {
                content: "u1".into(),
                attachments: vec![],
            },
        ];
        let wire = apply_anthropic_caching(&msgs);
        let sys = &wire[0]["content"][0];
        assert_eq!(sys["cache_control"]["type"], "ephemeral");
        let u1 = &wire[1]["content"][0];
        assert!(u1.get("cache_control").is_none());
    }

    #[test]
    fn appends_image_blocks_after_cached_text() {
        use crate::providers::AttachmentData;
        let msgs = vec![
            ChatMessage::System {
                content: "sys".into(),
            },
            ChatMessage::User {
                content: "u1".into(),
                attachments: vec![AttachmentData {
                    mime_type: "image/png".into(),
                    base64: "AAAA".into(),
                    name: None,
                }],
            },
        ];
        let wire = apply_anthropic_caching(&msgs);
        let content = &wire[1]["content"];
        // Text block stays first so cache_control can land on it; image follows.
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(content[1]["image_url"]["url"], "data:image/png;base64,AAAA");
    }

    async fn provider_for_app(
        app: axum::Router,
        http: reqwest::Client,
    ) -> OpenAICompatibleProvider {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        OpenAICompatibleProvider {
            base_url: format!("http://127.0.0.1:{port}/v1"),
            api_key: "test".into(),
            http,
        }
    }

    async fn provider_serving_sse(body: &'static str) -> OpenAICompatibleProvider {
        use axum::{http::header, routing::post, Router};

        let app = Router::new().route(
            "/v1/chat/completions",
            post(move || async move { ([(header::CONTENT_TYPE, "text/event-stream")], body) }),
        );
        provider_for_app(app, reqwest::Client::new()).await
    }

    fn test_stream_request(
        cancel: tokio::sync::watch::Receiver<bool>,
        delta_tx: tokio::sync::mpsc::UnboundedSender<ProviderStreamEvent>,
    ) -> StreamRequest {
        StreamRequest {
            messages: vec![],
            model: "test-model".into(),
            effort: None,
            tools: vec![],
            delta_tx,
            cancel,
            retry_connect: false,
            tool_sink: std::sync::Arc::new(crate::types::NullSink),
            mcp: None,
            execution_policy: crate::execution_policy::ExecutionPolicy::interactive(),
        }
    }

    /// The reply allowance is policy-owned: an unattended task may write a
    /// longer final report than an interactive turn, and the value must reach
    /// the wire rather than staying a local constant.
    #[tokio::test]
    async fn max_tokens_on_the_wire_follows_the_execution_policy() {
        use axum::{extract::Json as AxumJson, http::header, routing::post, Router};

        let seen: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let captured = seen.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |AxumJson(body): AxumJson<Value>| {
                let captured = captured.clone();
                async move {
                    *captured.lock().unwrap() = Some(body);
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    )
                }
            }),
        );
        let provider = provider_for_app(app, reqwest::Client::new()).await;

        let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);
        let (delta_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut req = test_stream_request(cancel, delta_tx);
        req.execution_policy =
            crate::execution_policy::ExecutionPolicy::task(&Default::default(), None, false);
        provider.stream(req).await.unwrap();

        assert_eq!(
            seen.lock().unwrap().as_ref().unwrap()["max_tokens"],
            crate::execution_policy::TASK_MAX_OUTPUT_TOKENS
        );
    }

    /// OpenRouter takes one `reasoning.effort` across providers; a turn without
    /// an effort sends no `reasoning` at all.
    #[tokio::test]
    async fn an_effort_goes_out_as_reasoning_effort() {
        use axum::{extract::Json as AxumJson, http::header, routing::post, Router};

        let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = seen.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |AxumJson(body): AxumJson<Value>| {
                let captured = captured.clone();
                async move {
                    captured.lock().unwrap().push(body);
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    )
                }
            }),
        );
        let provider = provider_for_app(app, reqwest::Client::new()).await;
        for effort in [Some("high"), None] {
            let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);
            let (delta_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let mut req = test_stream_request(cancel, delta_tx);
            req.effort = effort.map(str::to_string);
            provider.stream(req).await.unwrap();
        }
        let bodies = seen.lock().unwrap();
        assert_eq!(bodies[0]["reasoning"], json!({ "effort": "high" }));
        assert!(bodies[1].get("reasoning").is_none());
    }

    #[tokio::test]
    async fn incomplete_stream_is_an_error_instead_of_a_partial_success() {
        let provider = provider_serving_sse(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial answer\"},",
            "\"finish_reason\":null}]}\n\n",
        ))
        .await;
        let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);
        let (delta_tx, mut delta_rx) = tokio::sync::mpsc::unbounded_channel();

        let error = provider
            .stream(test_stream_request(cancel, delta_tx))
            .await
            .unwrap_err()
            .to_string();

        assert!(
            error.contains("stream ended before a completion marker"),
            "{error}"
        );
        assert_eq!(
            delta_rx.try_recv().unwrap(),
            ProviderStreamEvent::Content("partial answer".into())
        );
    }

    #[tokio::test]
    async fn idle_transport_timeout_is_an_error_instead_of_a_partial_success() {
        use axum::{
            body::{Body, Bytes},
            http::{header, Response},
            routing::post,
            Router,
        };
        use std::convert::Infallible;

        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                let stream = async_stream::stream! {
                    yield Ok::<_, Infallible>(Bytes::from_static(
                        b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n"
                    ));
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    yield Ok::<_, Infallible>(Bytes::from_static(b"data: [DONE]\n\n"));
                };
                Response::builder()
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(stream))
                    .unwrap()
            }),
        );
        let http = reqwest::Client::builder()
            .read_timeout(Duration::from_millis(30))
            .build()
            .unwrap();
        let provider = provider_for_app(app, http).await;
        let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);
        let (delta_tx, _delta_rx) = tokio::sync::mpsc::unbounded_channel();

        let error = provider
            .stream(test_stream_request(cancel, delta_tx))
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains("stream failed: transport error"), "{error}");
        assert!(error.contains("timed out"), "{error}");
    }

    #[tokio::test]
    async fn finish_reason_completes_a_stream_without_done_marker() {
        let provider = provider_serving_sse(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"complete\"},",
            "\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        ))
        .await;
        let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);
        let (delta_tx, _delta_rx) = tokio::sync::mpsc::unbounded_channel();

        let result = provider
            .stream(test_stream_request(cancel, delta_tx))
            .await
            .unwrap();

        assert_eq!(result.content, "complete");
        assert_eq!(result.stop_reason, "end_turn");
    }

    #[tokio::test]
    async fn done_marker_completes_a_stream_without_finish_reason() {
        let provider = provider_serving_sse(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"complete\"},",
            "\"finish_reason\":null}]}\n\n",
            "data: [DONE]\n\n",
        ))
        .await;
        let (_cancel_tx, cancel) = tokio::sync::watch::channel(false);
        let (delta_tx, _delta_rx) = tokio::sync::mpsc::unbounded_channel();

        let result = provider
            .stream(test_stream_request(cancel, delta_tx))
            .await
            .unwrap();

        assert_eq!(result.content, "complete");
    }

    #[tokio::test]
    async fn cancellation_does_not_turn_an_incomplete_stream_into_an_error() {
        let provider = provider_serving_sse(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},",
            "\"finish_reason\":null}]}\n\n",
        ))
        .await;
        let (cancel_tx, cancel) = tokio::sync::watch::channel(false);
        cancel_tx.send(true).unwrap();
        let (delta_tx, _delta_rx) = tokio::sync::mpsc::unbounded_channel();

        let result = provider
            .stream(test_stream_request(cancel, delta_tx))
            .await
            .unwrap();

        assert!(result.content.is_empty());
    }

    fn unavailable_provider() -> OpenAICompatibleProvider {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        OpenAICompatibleProvider {
            base_url: format!("http://127.0.0.1:{port}/v1"),
            api_key: "test".into(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap(),
        }
    }

    #[tokio::test]
    async fn task_connection_policy_exhausts_all_attempts() {
        let provider = unavailable_provider();
        let error = provider
            .send_chat_with_delays(
                json!({"model":"test","messages":[]}),
                "test",
                &[Duration::ZERO, Duration::ZERO],
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("connection failed after 3 attempts"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn ordinary_chat_connection_policy_does_not_retry() {
        let provider = unavailable_provider();
        let error = provider
            .send_chat_with_delays(json!({"model":"test","messages":[]}), "test", &[])
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("after 2 attempts"), "{error}");
        assert!(!error.contains("after 3 attempts"), "{error}");
    }
}
