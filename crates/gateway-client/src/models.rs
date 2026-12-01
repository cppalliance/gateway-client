//! Catalog transport: fetching and decoding gateway `GET /v1/models`.

use std::sync::OnceLock;

use reqwest::Client;
use serde::Deserialize;

use crate::error::{Error, make_classify_http_failure_error};
use crate::gateway::SecretString;
use crate::wire::stream::{escape_controls, read_body_capped};

/// How a model handles thinking tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Thinking {
    /// The backend always runs with thinking off.
    Never,
    /// The backend always emits thinking tokens.
    Always,
    /// The client may turn thinking on or off per request.
    Switchable,
}

/// One entry of `GET /v1/models`.
///
/// The Gateway fills every field. A stock server fills `id`, and the other
/// fields are `None` or empty. The list mixes inference models with the
/// Gateway's speech-to-text models, which have no context window because they
/// answer no completion request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    /// The model's name, as a request names it.
    pub id: String,
    /// A sentence about the model, or empty.
    pub description: String,
    /// The model's context window in tokens, when the server names one.
    pub context: Option<u32>,
    /// How the model handles thinking, when the server says.
    pub thinking: Option<Thinking>,
    /// The model's provider id, when the server names one.
    pub provider: Option<String>,
}

/// Wire shape of one entry from gateway `GET /v1/models`.
///
/// The inference fields are optional at the wire: a stock server sends only
/// `id`, and the Gateway's speech-to-text models have no context window.
#[derive(Debug, Deserialize)]
struct ModelsListEntry {
    id: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    context: Option<u32>,
    #[serde(default)]
    thinking: Option<Thinking>,
    /// The model's provider id, when the gateway names one.
    #[serde(default)]
    provider: Option<String>,
}

/// Wire shape of gateway `GET /v1/models`.
#[derive(Debug, Deserialize)]
struct ModelsListResponse {
    data: Vec<ModelsListEntry>,
}

/// The largest gateway error body kept for a catalog-fetch diagnostic, in bytes.
const MAX_CATALOG_ERROR_BODY: usize = 2000;

/// The largest success-path model-catalog body accepted before decoding, in
/// bytes. A gateway that returns more than this is refused rather than buffered
/// unbounded, mirroring the bound the error path already applies. Sized well
/// above any realistic model list (16 MiB) so legitimate catalogs are unaffected.
const MAX_CATALOG_BODY: u64 = 16 * 1024 * 1024;

/// Fetches the model list from the server's `/models` endpoint.
///
/// `base_url` is the root of the server's OpenAI-compatible API, for example
/// `http://127.0.0.1:8081/v1`. The request sends `key` as a bearer token.
/// Every entry the server lists comes back, including one with no context
/// window, which a stock server never has.
///
/// # Errors
/// Returns an [`Error`]. Its [`kind`](Error::kind) is:
///
/// - `Transport` or `Timeout` when the HTTP request or a response read fails;
/// - the kind the classifier picks for the response when the server returns a
///   status outside the 2xx range;
/// - `MalformedResponse` when the body is not a valid model list.
pub async fn fetch_models(base_url: &str, key: &SecretString) -> Result<Vec<Model>, Error> {
    // A single reusable client (MODEL-018) lets catalog fetches share one
    // connection pool and transport configuration.
    static CATALOG_CLIENT: OnceLock<Client> = OnceLock::new();
    let base = base_url.trim_end_matches('/');
    let mut response = CATALOG_CLIENT
        .get_or_init(Client::new)
        .get(format!("{base}/models"))
        .bearer_auth(key.expose_secret())
        .send()
        .await
        .map_err(Error::from_reqwest)?;
    let status = response.status();
    if !status.is_success() {
        // Read at most `MAX_CATALOG_ERROR_BODY` bytes so an oversized error
        // body cannot exhaust memory, and keep the concrete `reqwest::Error`
        // (MODEL-010) on read failure.
        let mut buffer = Vec::with_capacity(MAX_CATALOG_ERROR_BODY);
        while buffer.len() < MAX_CATALOG_ERROR_BODY {
            match response.chunk().await.map_err(Error::from_reqwest)? {
                Some(chunk) => {
                    let take = (MAX_CATALOG_ERROR_BODY - buffer.len()).min(chunk.len());
                    buffer.extend_from_slice(&chunk[..take]);
                    if take < chunk.len() {
                        break;
                    }
                }
                None => break,
            }
        }
        // F5: escape control characters so a hostile catalog error body cannot
        // forge log lines or smuggle terminal control sequences into a diagnostic.
        let body = escape_controls(&String::from_utf8_lossy(&buffer), MAX_CATALOG_ERROR_BODY);
        return Err(make_classify_http_failure_error(status.as_u16(), &body));
    }
    let content_length = response.content_length();
    // Bound the success body BEFORE decoding so an oversized (or unbounded)
    // model list cannot exhaust memory, matching the bound the error path applies.
    let body = read_body_capped(
        async move || response.chunk().await.map_err(Error::from_reqwest),
        content_length,
        MAX_CATALOG_BODY,
        "model list body",
    )
    .await?;
    // A body that does not decode as a model list is a malformed response, not a
    // transport failure - matching this function's documented error contract.
    let list: ModelsListResponse = serde_json::from_slice(&body).map_err(|error| {
        // MODEL-009: keep the decode error in the message and out of the
        // summary, while the classification stays `MalformedResponse`.
        Error::malformed("model list response was not valid JSON").with_cause(&error)
    })?;
    Ok(list
        .data
        .into_iter()
        .map(|entry| Model {
            id: entry.id,
            description: entry.description,
            context: entry.context,
            thinking: entry.thinking,
            provider: entry.provider,
        })
        .collect())
}

#[cfg(test)]
#[path = "models-tests.rs"]
mod tests;
