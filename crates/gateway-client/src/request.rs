//! Chat-completions request inputs and body construction: [`Role`],
//! [`Message`], [`Tool`], [`Options`], and [`build_request_body`].
//!
//! A round takes any type that serde can write as the chat-completions
//! message JSON, so a caller with its own type passes it as it is. [`Message`]
//! is for the caller that has none. [`Tool`] and [`Options`] describe the
//! offered tools and request settings. [`build_request_body`] turns them into
//! the one JSON shape every transport sends for a round.

use std::num::NonZeroU32;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::error::Error;

/// Who speaks a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Instructions that frame the conversation.
    System,
    /// A turn from the user.
    User,
    /// A turn from the model.
    Assistant,
    /// The result of a tool call the model requested.
    Tool,
}

/// One chat-completions message.
///
/// It writes the same JSON as the Runvil Engine's own message type. A test in
/// the Harness adapter keeps the two identical.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Message {
    role: Role,
    content: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

impl Message {
    /// A text message from `role`. A tool result also names the call it
    /// answers, so it has its own constructor, [`Message::tool`].
    #[must_use]
    pub fn text(role: Role, content: impl Into<String>) -> Message {
        Message {
            role,
            content: Value::String(content.into()),
            tool_call_id: None,
        }
    }

    /// A `tool` message holding the result of the call named by
    /// `tool_call_id`.
    #[must_use]
    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Message {
        Message {
            role: Role::Tool,
            content: Value::String(content.into()),
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

/// A tool offered to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tool {
    name: String,
    description: String,
    parameters: Map<String, Value>,
}

impl Tool {
    /// `parameters` is the JSON Schema object that describes the tool's
    /// arguments, for example `{"type": "object", "properties": {...},
    /// "required": [...]}`. The server defines what else it may hold. The
    /// type says it is an object, which is the one rule every server shares,
    /// and leaves the schema's keywords open.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Map<String, Value>,
    ) -> Tool {
        Tool {
            name: name.into(),
            description: description.into(),
            parameters,
        }
    }

    /// The name the model calls the tool by.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The sentence that tells the model what the tool does.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// The JSON Schema object for the tool's arguments.
    #[must_use]
    pub fn parameters(&self) -> &Map<String, Value> {
        &self.parameters
    }
}

/// The request settings of one round.
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    model: String,
    temperature: Option<f64>,
    max_tokens: Option<NonZeroU32>,
    thinking: Option<bool>,
}

impl Options {
    /// Settings for `model`, with the temperature, the token cap, and the
    /// thinking switch left to the server.
    #[must_use]
    pub fn new(model: impl Into<String>) -> Options {
        Options {
            model: model.into(),
            temperature: None,
            max_tokens: None,
            thinking: None,
        }
    }

    /// Sets the sampling temperature. The server decides what range it
    /// accepts.
    #[must_use]
    pub fn with_temperature(mut self, temperature: f64) -> Options {
        self.temperature = Some(temperature);
        self
    }

    /// Sets the cap on the tokens of the reply.
    #[must_use]
    pub fn with_max_tokens(mut self, max_tokens: NonZeroU32) -> Options {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// Turns the model's thinking on or off, for a server that has the
    /// switch.
    #[must_use]
    pub fn with_thinking(mut self, thinking: bool) -> Options {
        self.thinking = Some(thinking);
        self
    }

    /// The model name the request sends.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The sampling temperature, when set.
    #[must_use]
    pub fn temperature(&self) -> Option<f64> {
        self.temperature
    }

    /// The cap on the tokens of the reply, when set.
    #[must_use]
    pub fn max_tokens(&self) -> Option<NonZeroU32> {
        self.max_tokens
    }

    /// The thinking switch, when set.
    #[must_use]
    pub fn thinking(&self) -> Option<bool> {
        self.thinking
    }
}

/// Builds the JSON body of a streaming chat-completions request.
///
/// The body names the model given by `options.model()` and holds `messages`
/// as `serde` writes them. Every request streams, so `stream` is always true.
/// The body also sets `stream_options.include_usage`. That asks the backend
/// to send token usage in a final chunk with an empty `choices` list, so
/// token counts still arrive when the reply streams as server-sent events.
///
/// When `tools` is `Some` and holds at least one tool, the body sends each
/// tool in its `tools` array as an `OpenAI` function tool. Each entry is an
/// object with `type` set to `"function"` and a `function` object that holds
/// the tool's `name`, `description`, and `parameters`. The body then also
/// sets `tool_choice` to `"auto"`. When `tools` is `None` or an empty slice,
/// the body omits both fields and the request is a plain chat completion.
///
/// The optional settings in `options` extend the body only when set.
/// `temperature` and `max_tokens` become fields of the same name. `thinking`
/// becomes `chat_template_kwargs.enable_thinking`.
///
/// A transport must build its request body here. It sends the result as the
/// JSON body of its chat-completions request, and later hands the same value
/// to the stream reader. One shared builder keeps every transport sending the
/// same request.
///
/// # Errors
/// `InvalidRequest` when the messages do not write as JSON, or do not write
/// as an array of objects that each have a string `role`.
pub(crate) fn build_request_body<M: Serialize>(
    messages: &[M],
    tools: Option<&[Tool]>,
    options: &Options,
) -> Result<Value, Error> {
    let messages = serde_json::to_value(messages).map_err(|error| {
        Error::invalid_request("the messages could not be written as JSON").with_cause(&error)
    })?;
    let Value::Array(items) = &messages else {
        return Err(Error::invalid_request(
            "the messages did not write as a JSON array",
        ));
    };
    for (index, item) in items.iter().enumerate() {
        if !matches!(item.get("role"), Some(Value::String(_))) {
            return Err(Error::invalid_request(format!(
                "message {index} has no string `role`"
            )));
        }
    }
    let mut body = json!({
        "model": options.model(),
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if let Some(tools) = tools.filter(|tools| !tools.is_empty()) {
        let wrapped: Vec<Value> = tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name(),
                        "description": tool.description(),
                        "parameters": tool.parameters(),
                    },
                })
            })
            .collect();
        body["tools"] = Value::Array(wrapped);
        body["tool_choice"] = Value::String("auto".into());
    }
    if let Some(temperature) = options.temperature() {
        body["temperature"] = json!(temperature);
    }
    if let Some(max_tokens) = options.max_tokens() {
        body["max_tokens"] = json!(max_tokens.get());
    }
    if let Some(thinking) = options.thinking() {
        body["chat_template_kwargs"] = json!({
            "enable_thinking": thinking,
        });
    }
    Ok(body)
}

#[cfg(test)]
#[path = "request-tests.rs"]
mod tests;
