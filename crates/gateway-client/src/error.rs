//! The one failure type of the crate: an [`Error`] with an [`ErrorKind`],
//! plus the HTTP and stream failure classifiers that turn status codes and
//! backend error text into an [`ErrorKind`].
//!
//! Every [`Error`] has two texts. `summary` is this crate's own wording and
//! never holds server text, so it is safe to show a model. `message` is the
//! full diagnostic for logs: the summary, then server text and causes.
//!
//! [`make_classify_http_failure_error`] takes a non-success status and its
//! bounded, control-escaped body. [`make_classify_stream_error`] applies the
//! same body-text rules to an error envelope that arrives inside a 200 stream,
//! where there is no status. Both append the body to the error's message and
//! never put it in the summary.
//!
//! The HTTP classification rules run in this order, and the first match wins:
//!
//! 1. A 400 or 413 whose body names a context limit is `ContextOverflow`.
//! 2. A 429 whose body names quota or billing is `QuotaExhausted`; every
//!    other 429 is `RateLimited`.
//! 3. A 503 or 529, or any 5xx whose body names `overloaded`, is
//!    `Overloaded`; every other 5xx is `ServerError`.
//! 4. A 401 or 403 is `Unavailable`.
//! 5. A 400 whose body names a content policy term is `Refused`.
//! 6. Every other status is `Rejected`.

use std::fmt;

use tokio::time::error::Elapsed;

/// What went wrong, in the terms a caller acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// The request is larger than the model's context window.
    ContextOverflow,
    /// The server is limiting the request rate.
    RateLimited,
    /// The billing or usage quota is spent.
    QuotaExhausted,
    /// The server is temporarily at capacity.
    Overloaded,
    /// The server declined the content on policy grounds.
    Refused,
    /// The wait for a reply or for its next chunk timed out.
    Timeout,
    /// The connection failed or the stream broke.
    Transport,
    /// The server reported a fault of its own.
    ServerError,
    /// The server refused the request for any other reason.
    Rejected,
    /// The reply was malformed or over the size limit.
    MalformedResponse,
    /// The model's reply had no text and no tool calls.
    EmptyReply,
    /// Model access is turned off or not configured.
    Unavailable,
    /// The caller's setup is wrong: a bad URL, a missing variable, an empty key.
    InvalidConfig,
    /// The messages could not be written as chat messages.
    InvalidRequest,
}

impl ErrorKind {
    /// Every kind, in declaration order, for tests that must visit them all.
    /// The match in [`ErrorKind::phrase`] has no wildcard arm, so adding a
    /// kind fails to compile until it is handled there. This list is the one
    /// place the compiler cannot check.
    pub const ALL: [ErrorKind; 14] = [
        ErrorKind::ContextOverflow,
        ErrorKind::RateLimited,
        ErrorKind::QuotaExhausted,
        ErrorKind::Overloaded,
        ErrorKind::Refused,
        ErrorKind::Timeout,
        ErrorKind::Transport,
        ErrorKind::ServerError,
        ErrorKind::Rejected,
        ErrorKind::MalformedResponse,
        ErrorKind::EmptyReply,
        ErrorKind::Unavailable,
        ErrorKind::InvalidConfig,
        ErrorKind::InvalidRequest,
    ];

    /// The fixed wording of the kind. It never holds server text.
    #[must_use]
    pub const fn phrase(self) -> &'static str {
        match self {
            ErrorKind::ContextOverflow => "the request is larger than the model's context window",
            ErrorKind::RateLimited => "the model backend is limiting the request rate",
            ErrorKind::QuotaExhausted => "the model backend says the usage quota is spent",
            ErrorKind::Overloaded => "the model backend is overloaded",
            ErrorKind::Refused => "the model backend refused the request on content policy grounds",
            ErrorKind::Timeout => "the model backend did not answer in time",
            ErrorKind::Transport => "the connection to the model backend failed",
            ErrorKind::ServerError => "the model backend reported a fault of its own",
            ErrorKind::Rejected => "the model backend rejected the request",
            ErrorKind::MalformedResponse => {
                "the model backend sent a reply that could not be understood"
            }
            ErrorKind::EmptyReply => "the model replied with no text and no tool calls",
            ErrorKind::Unavailable => "model access is turned off or not configured",
            ErrorKind::InvalidConfig => "the client is not set up correctly",
            ErrorKind::InvalidRequest => "the request messages could not be sent as chat messages",
        }
    }
}

/// A failed round, model list, or setup step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// What went wrong.
    pub kind: ErrorKind,
    /// The full diagnostic for logs: the summary, then server text and causes.
    pub message: String,
    /// Wording that is safe to show a model. It holds this crate's text and
    /// never server text.
    pub summary: String,
    /// The HTTP status of a failed response, when there was one.
    pub status: Option<u16>,
    /// The `finish_reason` of an empty reply.
    pub finish_reason: Option<Box<str>>,
    /// Tokens in the prompt, when a context overflow named them.
    pub prompt_tokens: Option<u32>,
    /// The model's context window, when a context overflow named it.
    pub context_window: Option<u32>,
    /// Which setup rule failed, for [`ErrorKind::InvalidConfig`].
    pub reason: Option<&'static str>,
    /// The environment variable a setup error names.
    pub name: Option<Box<str>>,
}

impl Error {
    /// `message` is both the message and the summary.
    pub(crate) fn new(kind: ErrorKind, message: impl Into<String>) -> Error {
        let message = message.into();
        Error {
            kind,
            summary: message.clone(),
            message,
            status: None,
            finish_reason: None,
            prompt_tokens: None,
            context_window: None,
            reason: None,
            name: None,
        }
    }

    /// The kind's fixed phrase alone.
    pub(crate) fn phrased(kind: ErrorKind) -> Error {
        Error::new(kind, kind.phrase())
    }

    /// The kind's phrase, then `: ` and `specific`, which this crate wrote.
    pub(crate) fn specific(kind: ErrorKind, specific: impl fmt::Display) -> Error {
        Error::new(kind, format!("{}: {specific}", kind.phrase()))
    }

    pub(crate) fn malformed(specific: impl fmt::Display) -> Error {
        Error::specific(ErrorKind::MalformedResponse, specific)
    }

    pub(crate) fn invalid_request(specific: impl fmt::Display) -> Error {
        Error::specific(ErrorKind::InvalidRequest, specific)
    }

    pub(crate) fn unavailable() -> Error {
        Error::phrased(ErrorKind::Unavailable)
    }

    /// A send or read that failed: `Timeout` when `error` was a timeout and
    /// `Transport` otherwise, with `error` appended to the message as its cause.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "a `map_err` adapter takes the error by value"
    )]
    pub(crate) fn from_reqwest(error: reqwest::Error) -> Error {
        let kind = if error.is_timeout() {
            ErrorKind::Timeout
        } else {
            ErrorKind::Transport
        };
        Error::phrased(kind).with_cause(&error)
    }

    /// A receive deadline that elapsed: a `Timeout` with the elapsed error
    /// appended to the message as its cause.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "a `map_err` adapter takes the error by value"
    )]
    pub(crate) fn from_elapsed(error: Elapsed) -> Error {
        Error::phrased(ErrorKind::Timeout).with_cause(&error)
    }

    /// An empty reply. The text adds a specific when the reader dropped a
    /// reasoning side channel that it could not use as answer text.
    pub(crate) fn empty_reply(reasoning_present: bool) -> Error {
        if reasoning_present {
            Error::specific(
                ErrorKind::EmptyReply,
                "reasoning content was present but ignored",
            )
        } else {
            Error::phrased(ErrorKind::EmptyReply)
        }
    }

    fn context_overflow(
        prompt_tokens: Option<u32>,
        context_window: Option<u32>,
        message: impl Into<String>,
    ) -> Error {
        let mut error = Error::new(ErrorKind::ContextOverflow, message);
        error.prompt_tokens = prompt_tokens;
        error.context_window = context_window;
        error
    }

    /// A setup failure. `reason` is one of `missing_env`, `invalid_env`,
    /// `invalid_config`, and `empty_secret`.
    pub(crate) fn setup(reason: &'static str, message: impl Into<String>) -> Error {
        let mut error = Error::new(ErrorKind::InvalidConfig, message);
        error.reason = Some(reason);
        error
    }

    pub(crate) fn with_summary(mut self, summary: impl Into<String>) -> Error {
        self.summary = summary.into();
        self
    }

    /// Appends server text to the message after `: `. The summary stays as it
    /// was.
    fn with_detail(mut self, text: &str) -> Error {
        self.message.push_str(": ");
        self.message.push_str(text);
        self
    }

    /// Appends `cause`, and each cause under it, to the message after `: `,
    /// skipping any text the message already holds. A cause whose text starts
    /// with the message's end and then `: ` adds only what follows. The
    /// summary stays as it was.
    pub(crate) fn with_cause(mut self, cause: &(dyn std::error::Error + 'static)) -> Error {
        let mut next = Some(cause);
        while let Some(current) = next {
            let text = current.to_string();
            if !text.is_empty() && !self.message.contains(&text) {
                let repeated = text
                    .rmatch_indices(": ")
                    .map(|(at, _)| at)
                    .find(|&at| at > 0 && self.message.ends_with(&text[..at]));
                if let Some(at) = repeated {
                    self.message.push_str(&text[at..]);
                } else {
                    self.message.push_str(": ");
                    self.message.push_str(&text);
                }
            }
            next = current.source();
        }
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.summary)
    }
}

impl std::error::Error for Error {}

/// Body phrases the known backends emit when a request exceeds the model's
/// context window (OpenAI and compatible gateways, Anthropic, llama.cpp,
/// vLLM), matched case-insensitively.
const OVERFLOW_PHRASES: &[&str] = &[
    "context length",
    "context window",
    "context size",
    "context_length_exceeded",
    "maximum context length",
    "prompt is too long",
    "too many tokens",
    "exceeds the available context size",
    "exceed_context_size",
    "input is too long",
    "exceeds the maximum number of tokens",
    "too large for model",
];

/// Body words that mark a 429 as a spent quota rather than a rate limit.
const QUOTA_WORDS: &[&str] = &["quota", "billing", "insufficient_quota", "credit"];

/// Body words that mark a refusal on content policy grounds.
const REFUSAL_WORDS: &[&str] = &["content_filter", "content policy", "safety", "refus"];

/// The message for a 401 or 403, which says more than the generic
/// unavailable phrase.
const CREDENTIALS_PHRASE: &str = "the model backend did not accept the credentials";

/// Classifies a failed HTTP response into an [`Error`] under an error kind.
///
/// `body` must already be bounded and passed through
/// [`escape_controls`](crate::escape_controls). The error's message ends
/// with exactly that text after `: `. The summary never includes it.
///
/// The summary is the kind's fixed phrase with ` (status N)` appended. A 401
/// or 403 is `Unavailable`, and its summary uses
/// `the model backend did not accept the credentials` in place of the
/// phrase.
///
/// The result is always an error. When the body matches a rule, that rule
/// sets the kind. Otherwise a 429 is `RateLimited`, a 503 or 529 is
/// `Overloaded`, any other 5xx is `ServerError`, and any other status except
/// 401 and 403 is `Rejected`.
#[must_use]
pub(crate) fn make_classify_http_failure_error(status: u16, body: &str) -> Error {
    let lower = body.to_lowercase();
    let http = |kind: ErrorKind| make_http_error(kind, kind.phrase(), status).with_detail(body);
    if matches!(status, 400 | 413) && names_any(&lower, OVERFLOW_PHRASES) {
        let (prompt_tokens, window) = overflow_counts(&lower);
        let overflow = Error::context_overflow(
            prompt_tokens,
            window,
            format!("{} (status {status})", ErrorKind::ContextOverflow.phrase()),
        );
        return overflow.with_detail(body);
    }
    match status {
        429 if names_any(&lower, QUOTA_WORDS) => http(ErrorKind::QuotaExhausted),
        429 => http(ErrorKind::RateLimited),
        503 | 529 => http(ErrorKind::Overloaded),
        500..=599 if lower.contains("overloaded") => http(ErrorKind::Overloaded),
        500..=599 => http(ErrorKind::ServerError),
        401 | 403 => {
            make_http_error(ErrorKind::Unavailable, CREDENTIALS_PHRASE, status).with_detail(body)
        }
        400 if names_any(&lower, REFUSAL_WORDS) => http(ErrorKind::Refused),
        _ => http(ErrorKind::Rejected),
    }
}

/// Classifies an error envelope that arrives inside a 200 response stream.
///
/// The envelope carries body text alone, so only the body-text rules apply,
/// in this order. Text that names a context limit is `ContextOverflow`. Text
/// that names quota or billing is `QuotaExhausted`. Text that contains
/// `overloaded` is `Overloaded`. Text that names a content policy term is
/// `Refused`. Any other text is `Transport`, because the stream died in
/// flight.
///
/// The summary is the kind's fixed phrase alone. `body` must already be
/// bounded and control-escaped. The error's message ends with it after
/// `: `.
#[must_use]
pub(crate) fn make_classify_stream_error(body: &str) -> Error {
    let lower = body.to_lowercase();
    let error = if names_any(&lower, OVERFLOW_PHRASES) {
        let (prompt_tokens, window) = overflow_counts(&lower);
        Error::context_overflow(prompt_tokens, window, ErrorKind::ContextOverflow.phrase())
    } else {
        let kind = if names_any(&lower, QUOTA_WORDS) {
            ErrorKind::QuotaExhausted
        } else if lower.contains("overloaded") {
            ErrorKind::Overloaded
        } else if names_any(&lower, REFUSAL_WORDS) {
            ErrorKind::Refused
        } else {
            ErrorKind::Transport
        };
        Error::phrased(kind)
    };
    error.with_detail(body)
}

/// Builds an HTTP failure: `phrase` with the status appended.
fn make_http_error(kind: ErrorKind, phrase: &str, status: u16) -> Error {
    let mut error = Error::new(kind, format!("{phrase} (status {status})"));
    error.status = Some(status);
    error
}

fn names_any(lower: &str, words: &[&str]) -> bool {
    words.iter().any(|word| lower.contains(word))
}

/// The prompt and window token counts a context-limit message states, each
/// `None` when the text does not give it. `lower` is the lowercased body.
///
/// Two forms are read: "maximum context length is N tokens ... M tokens"
/// (window N, prompt M), and "N tokens > M maximum" (prompt N, window M).
fn overflow_counts(lower: &str) -> (Option<u32>, Option<u32>) {
    if let Some(counts) = counts_from_maximum(lower) {
        return counts;
    }
    counts_from_greater_than(lower).unwrap_or((None, None))
}

fn counts_from_maximum(lower: &str) -> Option<(Option<u32>, Option<u32>)> {
    const LEAD: &str = "maximum context length is ";
    let start = lower.find(LEAD)? + LEAD.len();
    let (window, rest) = leading_number(&lower[start..])?;
    Some((first_count_before_tokens(rest), window))
}

fn counts_from_greater_than(lower: &str) -> Option<(Option<u32>, Option<u32>)> {
    const MID: &str = " tokens > ";
    let at = lower.find(MID)?;
    let before = &lower[..at];
    let prompt = &before[before.trim_end_matches(|c: char| c.is_ascii_digit()).len()..];
    if prompt.is_empty() {
        return None;
    }
    let (window, rest) = leading_number(&lower[at + MID.len()..])?;
    rest.starts_with(" maximum")
        .then(|| (prompt.parse().ok(), window))
}

/// Splits a leading run of ASCII digits off `text`. The number is `None`
/// when the run does not fit a `u32`; the whole function is `None` when
/// `text` starts with no digit.
fn leading_number(text: &str) -> Option<(Option<u32>, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    if end == 0 {
        return None;
    }
    Some((text[..end].parse().ok(), &text[end..]))
}

/// The first number in `text` that is directly followed by " tokens".
fn first_count_before_tokens(text: &str) -> Option<u32> {
    let mut rest = text;
    while let Some(start) = rest.find(|c: char| c.is_ascii_digit()) {
        let (number, after) = leading_number(&rest[start..])?;
        if after.starts_with(" tokens") {
            return number;
        }
        rest = after;
    }
    None
}

#[cfg(test)]
#[path = "error-tests.rs"]
mod tests;
