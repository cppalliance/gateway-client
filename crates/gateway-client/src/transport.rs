//! The HTTP transport: the gateway client and bounded SSE response reading.
//!
//! The request body, the stream reassembly, and the read loop that applies
//! the byte cap and measures the timing are the shared wire code in
//! `wire`; this file owns only what touches the wire: sending, the
//! per-receive timeout, the chunk closure, and the clock the read loop is
//! handed.

use std::fmt;
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

use reqwest::Client;
use serde::Serialize;
use tokio::time;

use crate::error::{Error, make_classify_http_failure_error};
use crate::gateway::{GatewayEndpoint, SecretString};
use crate::reply::Reply;
use crate::request::{Options, Tool, build_request_body};
use crate::wire::stream::{StreamDelta, escape_controls, read_body_capped, read_completion_stream};

/// A client that sends chat completion requests to one gateway URL.
///
/// The client usually presents the gateway's shared bearer key on every
/// request. The key is optional: by default, a gateway on the same machine
/// admits keyless loopback callers. A keyless client
/// ([`GatewayChat::keyless`]) omits the `Authorization` header entirely.
#[derive(Clone)]
pub struct GatewayChat {
    /// The HTTP client, or `None` when built with [`GatewayChat::disabled`].
    http: Option<Client>,
    base_url: String,
    /// The bearer presented on every request, or `None` to present nothing.
    key: Option<SecretString>,
    /// Longest wait for the response headers, and then for each next body
    /// chunk; a stream that keeps arriving is never cut off.
    receive_timeout: Duration,
    /// Byte ceiling enforced on a response body before it is decoded.
    max_response_bytes: u64,
}

/// Default longest wait for the next receive.
const DEFAULT_RECEIVE_TIMEOUT: Duration = Duration::from_secs(120);
/// Default response-body ceiling.
const DEFAULT_MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum escaped characters kept from a non-success response body.
const MAX_ERROR_BODY_CHARS: usize = 2000;

impl fmt::Debug for GatewayChat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The bearer key is a credential and must never appear in Debug output,
        // logs, or panic messages. It is redacted to a fixed marker regardless of
        // whether one is set, so no length or presence signal leaks either.
        f.debug_struct("GatewayChat")
            .field("base_url", &self.base_url)
            .field("key", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl GatewayChat {
    /// Builds a client that sends requests to `endpoint` with `key` as the
    /// bearer key.
    ///
    /// The endpoint is a validated [`GatewayEndpoint`], and the key is a
    /// [`SecretString`], which keeps it redacted. [`Gateway::client`](crate::Gateway::client)
    /// builds its client this way when the Gateway has a key.
    #[must_use]
    pub fn new(endpoint: GatewayEndpoint, key: SecretString) -> GatewayChat {
        GatewayChat::http(endpoint, Some(key))
    }

    /// Builds a client whose requests omit the `Authorization` header that
    /// carries the bearer key.
    ///
    /// This client suits a gateway on the same machine, because such a
    /// gateway trusts keyless loopback callers, unless its operator set
    /// `trust_loopback = false`. On a shared machine, that trust also covers
    /// every other OS account there. Against any other gateway, the requests
    /// fail with an `Unavailable`-kind error when the gateway answers 401.
    ///
    /// This constructor accepts an endpoint with any host, so the caller
    /// decides when a keyless client is appropriate.
    /// [`Gateway::find_env`](crate::Gateway::find_env) decides by
    /// [`GatewayEndpoint::is_loopback`].
    #[must_use]
    pub fn keyless(endpoint: GatewayEndpoint) -> GatewayChat {
        GatewayChat::http(endpoint, None)
    }

    fn http(endpoint: GatewayEndpoint, key: Option<SecretString>) -> GatewayChat {
        GatewayChat {
            http: Some(Client::new()),
            base_url: endpoint.url,
            key,
            receive_timeout: DEFAULT_RECEIVE_TIMEOUT,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }

    /// Builds an offline client, for execution paths that must stay
    /// hermetic.
    ///
    /// Any attempted model call fails with an [`Error`] with code
    /// `Unavailable`. The client reads no gateway configuration and sends no
    /// HTTP request.
    #[must_use]
    pub fn disabled() -> GatewayChat {
        GatewayChat {
            http: None,
            base_url: String::new(),
            key: None,
            receive_timeout: DEFAULT_RECEIVE_TIMEOUT,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
        }
    }

    /// Applies the client's request limits: a timeout for each receive and
    /// a cap on the response size.
    ///
    /// `receive_timeout` is the longest a completion request waits for its
    /// response headers, and then for each next body chunk. Every chunk that
    /// arrives restarts the wait. A long stream that keeps arriving
    /// completes, and a stream that stalls fails as a timeout.
    ///
    /// The client refuses the response body as soon as it would exceed
    /// `max_response_bytes`, before any UTF-8 or JSON decoding runs.
    #[must_use]
    pub fn with_request_limits(
        mut self,
        receive_timeout: Duration,
        max_response_bytes: NonZeroU64,
    ) -> GatewayChat {
        self.receive_timeout = receive_timeout;
        self.max_response_bytes = max_response_bytes.get();
        self
    }

    /// Sends a list of messages to the gateway and returns the model's reply.
    ///
    /// `messages` is a slice of anything that serde writes as a
    /// chat-completions message. The client checks only that the slice writes
    /// as an array of objects that each have a string `role`.
    ///
    /// The request always streams. It asks for server-sent events (SSE) and
    /// sets `stream_options.include_usage`, so the stream ends with a
    /// summary chunk that reports token usage. The client reassembles the
    /// streamed fragments into the body a buffered chat completion response
    /// would carry. It calls `on_delta` with each text or reasoning
    /// fragment, as a [`StreamDelta`], as soon as the fragment arrives. A
    /// caller that ignores the fragments passes an empty closure.
    ///
    /// The returned [`Reply`] holds the reassembled turn, the usage parsed
    /// from the stream's summary chunk, and a
    /// [`ClientTiming`](crate::ClientTiming) measured on this client's own
    /// clock: time to first token, mean inter-token latency, and end-to-end
    /// time.
    ///
    /// When `tools` is `Some` and holds at least one tool, the request
    /// carries a `tools` array with one `OpenAI` function tool per tool:
    /// an object whose `type` is `function` and whose `function` holds the
    /// tool's name, description, and parameters. The request also sets
    /// `tool_choice` to `auto`. Passing `None` or an empty slice omits the
    /// `tools` field, so the request is a plain chat completion.
    ///
    /// The request names the model that `options` names, and the returned
    /// reply is labeled with that name, whatever name the response gave. The
    /// optional `temperature`, `max_tokens`, and `thinking` settings in
    /// `options` extend the request when present.
    ///
    /// # Errors
    /// Returns an [`Error`] whose [`kind`](Error::kind) is always one of the
    /// following:
    /// - `Unavailable` when this client was built with [`GatewayChat::disabled`],
    ///   or when the gateway answers 401 or 403.
    /// - `InvalidRequest` when `messages` does not write as an array of
    ///   objects that each have a string `role`.
    /// - `Timeout` when the request timeout elapses before the response
    ///   headers or the next body chunk arrive.
    /// - `Transport` on any other transport failure, such as a failed
    ///   connection, or when the stream carries a mid-stream error envelope
    ///   that names no known cause.
    /// - `ContextOverflow`, `RateLimited`, `QuotaExhausted`, `Overloaded`,
    ///   `Refused`, `ServerError`, or `Rejected` when the gateway answers
    ///   with a status outside the 2xx range.
    /// - `MalformedResponse` when the stream exceeds the response size cap,
    ///   a chunk fails to parse as usable JSON (a JSON decode error is kept
    ///   in the error's message), or the stream ends before the `[DONE]`
    ///   sentinel. It is also the kind when a `length` or `content_filter`
    ///   finish reason cuts off a batch of tool calls, because partial
    ///   arguments must not run.
    /// - `EmptyReply` when the turn has zero tool calls and blank text.
    pub async fn complete<M: Serialize + Sync>(
        &self,
        messages: &[M],
        tools: Option<&[Tool]>,
        options: &Options,
        on_delta: impl Fn(StreamDelta),
    ) -> Result<Reply, Error> {
        let Some(http) = &self.http else {
            return Err(Error::unavailable());
        };
        let request_body = build_request_body(messages, tools, options)?;

        let started = Instant::now();
        // No reqwest `.timeout`: it caps the whole request including the
        // body, which would cut off a long stream that is still arriving.
        // The timeout bounds the headers here and each chunk receive below.
        let mut request = http
            .post(format!("{}/chat/completions", self.base_url))
            .json(&request_body);
        if let Some(key) = &self.key {
            request = request.bearer_auth(key.expose_secret());
        }
        let mut response = time::timeout(self.receive_timeout, request.send())
            .await
            .map_err(Error::from_elapsed)?
            .map_err(Error::from_reqwest)?;

        let status = response.status();
        let content_length = response.content_length();
        let timeout = self.receive_timeout;
        let next_chunk = async move || {
            time::timeout(timeout, response.chunk())
                .await
                .map_err(Error::from_elapsed)?
                .map_err(Error::from_reqwest)
        };
        if !status.is_success() {
            let raw_body = read_body_capped(
                next_chunk,
                content_length,
                self.max_response_bytes,
                "response body",
            )
            .await?;
            // F5: bound the body, then escape control characters so a hostile
            // payload cannot forge log lines. The classifier appends the
            // escaped body to the error's message only, never to its prose.
            let body = String::from_utf8_lossy(&raw_body);
            let body = escape_controls(&body, MAX_ERROR_BODY_CHARS);
            return Err(make_classify_http_failure_error(status.as_u16(), &body));
        }

        // The byte cap, the `[DONE]` rule, the truncation rule, the strict
        // turn normalizer, and the timing arithmetic all run inside the
        // shared read loop: one rule set for every transport. This client
        // contributes the chunks and the clock.
        read_completion_stream(
            next_chunk,
            request_body,
            self.max_response_bytes,
            on_delta,
            started,
            Instant::now,
        )
        .await
    }
}

#[cfg(test)]
pub(crate) mod tests;
