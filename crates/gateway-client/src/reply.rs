//! What the client returns for one round: plain data, with nothing from
//! the Runvil Engine.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::Error;

/// One tool call the model asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// The id the call's result answers.
    pub id: String,
    /// The tool to run.
    pub name: String,
    /// The call's arguments, a JSON object.
    pub arguments: Map<String, Value>,
}

impl ToolCall {
    /// Builds a call from decoded parts.
    ///
    /// # Errors
    /// `MalformedResponse` when `id` or `name` is blank or `arguments` is not
    /// a JSON object.
    pub(crate) fn from_parts(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: Value,
    ) -> Result<ToolCall, Error> {
        let id = id.into();
        let name = name.into();
        if id.trim().is_empty() {
            return Err(Error::malformed("tool call id was blank"));
        }
        if name.trim().is_empty() {
            return Err(Error::malformed("tool call name was blank"));
        }
        let Value::Object(arguments) = arguments else {
            return Err(Error::malformed(
                "tool call arguments were not a JSON object",
            ));
        };
        Ok(ToolCall {
            id,
            name,
            arguments,
        })
    }
}

/// What the model produced: an answer or a request to call tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The model answered in text.
    Text(String),
    /// The model asked to call one or more tools.
    ToolCalls(Vec<ToolCall>),
}

/// Token counts as the server reported them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    /// Tokens in the prompt.
    pub prompt_tokens: u32,
    /// Tokens in the reply.
    pub completion_tokens: u32,
    /// The prompt tokens plus the reply tokens.
    pub total_tokens: u32,
    /// Prompt tokens served from a prefix cache, when the server says.
    pub cached_tokens: Option<u32>,
    /// Tokens spent on reasoning, when the server says.
    pub reasoning_tokens: Option<u32>,
}

impl Usage {
    /// The counts of the prompt, the reply, and their total, with neither
    /// detail reported.
    #[must_use]
    pub fn new(prompt_tokens: u32, completion_tokens: u32, total_tokens: u32) -> Usage {
        Usage {
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cached_tokens: None,
            reasoning_tokens: None,
        }
    }

    /// Sets the prompt tokens served from a prefix cache.
    #[must_use]
    pub fn with_cached_tokens(mut self, cached_tokens: Option<u32>) -> Usage {
        self.cached_tokens = cached_tokens;
        self
    }

    /// Sets the tokens spent on reasoning.
    #[must_use]
    pub fn with_reasoning_tokens(mut self, reasoning_tokens: Option<u32>) -> Usage {
        self.reasoning_tokens = reasoning_tokens;
        self
    }
}

/// Timing the client measured on its own clock.
///
/// It writes and reads as JSON, so a caller that records a round can store the
/// timing as text and read back exactly the value it stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientTiming {
    /// Milliseconds from sending the request to the first streamed token,
    /// when the stream produced one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<f64>,
    /// Mean inter-token latency in milliseconds, when at least two tokens
    /// streamed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mean_itl_ms: Option<f64>,
    /// Milliseconds from sending the request to the completed response.
    pub e2e_ms: f64,
}

impl ClientTiming {
    /// The timing of a call that took `e2e_ms` milliseconds, with no
    /// streamed-token timings.
    #[must_use]
    pub fn new(e2e_ms: f64) -> ClientTiming {
        ClientTiming {
            ttft_ms: None,
            mean_itl_ms: None,
            e2e_ms,
        }
    }

    /// Sets the milliseconds to the first streamed token.
    #[must_use]
    pub fn with_ttft_ms(mut self, ttft_ms: Option<f64>) -> ClientTiming {
        self.ttft_ms = ttft_ms;
        self
    }

    /// Sets the mean inter-token latency in milliseconds.
    #[must_use]
    pub fn with_mean_itl_ms(mut self, mean_itl_ms: Option<f64>) -> ClientTiming {
        self.mean_itl_ms = mean_itl_ms;
        self
    }
}

/// The finished reply of one round.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    /// What the model produced.
    pub outcome: Outcome,
    /// The model the request named, or the one the response named when the
    /// request named none.
    pub model: String,
    /// The `finish_reason`, when the server sent one.
    pub finish_reason: Option<String>,
    /// Reasoning text from the server. It is never promoted into the answer.
    pub reasoning: Option<String>,
    /// Token counts, when the server reported usage.
    pub usage: Option<Usage>,
    /// Timing the client measured on its own clock.
    pub timing: Option<ClientTiming>,
    /// One line for each part of the response that was present but unusable,
    /// and for a response that named no model.
    pub diagnostics: Vec<String>,
    /// The request body that was sent.
    pub request: Value,
    /// The response, reassembled into the buffered chat-completion shape when
    /// it streamed.
    pub response: Value,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::error::ErrorKind;

    #[test]
    fn a_blank_id_is_a_malformed_reply_with_its_specific() {
        let error = ToolCall::from_parts(" ", "fetch", json!({})).expect_err("a blank id");
        assert_eq!(error.kind, ErrorKind::MalformedResponse);
        assert_eq!(
            error.to_string(),
            "the model backend sent a reply that could not be understood: tool call id was blank"
        );
    }

    #[test]
    fn a_blank_name_and_non_object_arguments_are_refused() {
        let blank = ToolCall::from_parts("a", "", json!({})).expect_err("a blank name");
        assert!(blank.summary.ends_with("tool call name was blank"));
        let array = ToolCall::from_parts("a", "fetch", json!([])).expect_err("not an object");
        assert!(
            array
                .summary
                .ends_with("tool call arguments were not a JSON object")
        );
    }
}
