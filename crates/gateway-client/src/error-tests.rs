//! Tests for [`Error`], [`ErrorKind`], and the HTTP and stream failure
//! classifiers: error formatting, cause chaining, one case per classification
//! rule, every overflow phrase, every token-count form, and in-stream error
//! envelopes.

use std::fmt;
use std::future;
use std::time::Duration;

use tokio::time;

use super::ErrorKind::{
    ContextOverflow, Overloaded, QuotaExhausted, RateLimited, Refused, Rejected, ServerError,
    Transport, Unavailable,
};
use super::*;

/// A cause with an optional cause under it.
#[derive(Debug)]
struct Chain(&'static str, Option<Box<Chain>>);

impl fmt::Display for Chain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Chain {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.1
            .as_deref()
            .map(|inner| inner as &(dyn std::error::Error + 'static))
    }
}

#[test]
fn every_kind_has_one_distinct_phrase_and_all_lists_each_kind_once() {
    let mut phrases: Vec<&str> = ErrorKind::ALL.map(ErrorKind::phrase).to_vec();
    phrases.sort_unstable();
    phrases.dedup();
    assert_eq!(
        phrases.len(),
        ErrorKind::ALL.len(),
        "no two kinds share a phrase"
    );
    assert!(phrases.iter().all(|phrase| !phrase.is_empty()));
}

#[test]
fn display_prints_the_summary_and_never_the_server_text() {
    let error = Error::phrased(ErrorKind::Rejected).with_detail("secret server text");
    assert_eq!(error.to_string(), ErrorKind::Rejected.phrase());
    assert!(error.message.ends_with(": secret server text"));
    assert!(!error.summary.contains("secret"));
}

#[test]
fn with_cause_appends_each_cause_after_a_colon() {
    let cause = Chain("outer", Some(Box::new(Chain("inner", None))));
    let error = Error::phrased(ErrorKind::Transport).with_cause(&cause);
    assert_eq!(
        error.message,
        format!("{}: outer: inner", ErrorKind::Transport.phrase())
    );
    assert_eq!(error.summary, ErrorKind::Transport.phrase());
}

#[test]
fn with_cause_skips_text_the_message_already_holds() {
    let error = Error::new(ErrorKind::Transport, "failed: broken pipe");
    let error = error.with_cause(&Chain("broken pipe", None));
    assert_eq!(error.message, "failed: broken pipe");
}

#[test]
fn with_cause_adds_only_what_follows_a_repeated_prefix() {
    let error = Error::new(ErrorKind::Transport, "connect failed");
    let error = error.with_cause(&Chain("connect failed: refused", None));
    assert_eq!(error.message, "connect failed: refused");
}

#[test]
fn a_setup_error_names_its_reason_and_keeps_two_texts_when_asked() {
    let error = Error::setup("empty_secret", "secret must not be empty")
        .with_summary("The secret is empty. Supply a non-empty secret.");
    assert_eq!(error.kind, ErrorKind::InvalidConfig);
    assert_eq!(error.reason, Some("empty_secret"));
    assert_eq!(error.message, "secret must not be empty");
    assert_eq!(
        error.summary,
        "The secret is empty. Supply a non-empty secret."
    );
}

#[tokio::test]
async fn each_helper_uses_the_fixed_phrase_for_its_code() {
    let elapsed_error = time::timeout(Duration::from_millis(1), future::pending::<()>())
        .await
        .expect_err("a pending future elapses");
    let cause = elapsed_error.to_string();
    let timed_out = Error::from_elapsed(elapsed_error);
    assert_eq!(timed_out.kind, ErrorKind::Timeout);
    assert_eq!(
        timed_out.summary,
        "the model backend did not answer in time"
    );
    assert!(
        timed_out.message.contains(&cause) && !timed_out.summary.contains(&cause),
        "the elapsed error is in the message only: {timed_out:?}"
    );

    let disabled = Error::unavailable();
    assert_eq!(disabled.kind, ErrorKind::Unavailable);
    assert_eq!(
        disabled.to_string(),
        "model access is turned off or not configured"
    );

    let unreadable = Error::malformed("model list body exceeds the 8-byte limit");
    assert_eq!(unreadable.kind, ErrorKind::MalformedResponse);
    assert_eq!(
        unreadable.to_string(),
        "the model backend sent a reply that could not be understood: \
         model list body exceeds the 8-byte limit"
    );
    assert_eq!(unreadable.message, unreadable.summary);
}

type OverflowCounts = (Option<u32>, Option<u32>);

const TEST_OVERFLOW_PHRASES: &[&str] = &[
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

const HTTP_KIND_CASES: &[(&str, u16, &str, ErrorKind)] = &[
    (
        "400 upper overflow",
        400,
        "CONTEXT WINDOW exceeded",
        ContextOverflow,
    ),
    (
        "413 title overflow",
        413,
        "Prompt Is Too Long",
        ContextOverflow,
    ),
    (
        "500 not overflow",
        500,
        "maximum context length is 4096 tokens",
        ServerError,
    ),
    ("401 beats overflow", 401, "context length", Unavailable),
    ("422 not overflow", 422, "context length exceeded", Rejected),
    ("429 not overflow", 429, "context length", RateLimited),
    ("429 quota", 429, "your quota has run out", QuotaExhausted),
    (
        "429 billing",
        429,
        "your billing has run out",
        QuotaExhausted,
    ),
    (
        "429 insufficient_quota",
        429,
        "insufficient_quota",
        QuotaExhausted,
    ),
    ("429 credit", 429, "your credit has run out", QuotaExhausted),
    (
        "429 upper QUOTA",
        429,
        "your QUOTA has run out",
        QuotaExhausted,
    ),
    (
        "429 rate prose",
        429,
        "slow down: too many requests",
        RateLimited,
    ),
    ("429 empty body", 429, "(empty body)", RateLimited),
    ("503 overloaded", 503, "service unavailable", Overloaded),
    ("529 overloaded", 529, "busy", Overloaded),
    (
        "500 overloaded json",
        500,
        "{\"type\":\"overloaded_error\"}",
        Overloaded,
    ),
    (
        "502 upper OVERLOADED",
        502,
        "The server is OVERLOADED",
        Overloaded,
    ),
    ("500 server error", 500, "internal failure", ServerError),
    ("501 server error", 501, "internal failure", ServerError),
    ("502 server error", 502, "internal failure", ServerError),
    ("504 server error", 504, "internal failure", ServerError),
    ("599 server error", 599, "internal failure", ServerError),
    (
        "400 content_filter",
        400,
        "blocked by content_filter",
        Refused,
    ),
    (
        "400 content policy",
        400,
        "blocked by content policy",
        Refused,
    ),
    ("400 safety", 400, "blocked by safety rules", Refused),
    ("400 refus", 400, "blocked by refus rules", Refused),
    (
        "400 overflow beats safety",
        400,
        "context length exceeded; safety",
        ContextOverflow,
    ),
    ("422 not refused", 422, "content_filter", Rejected),
    (
        "400 plain rejected",
        400,
        "invalid request: unknown field",
        Rejected,
    ),
    ("404 rejected", 404, "no such model", Rejected),
    ("422 rejected", 422, "unprocessable", Rejected),
    ("418 rejected", 418, "(empty body)", Rejected),
    ("302 rejected", 302, "moved", Rejected),
    ("200 rejected", 200, "ok", Rejected),
];

const OVERFLOW_COUNT_CASES: &[(&str, &str, OverflowCounts)] = &[
    (
        "openai both counts",
        "This model's maximum context length is 4096 tokens. However, your messages \
         resulted in 5120 tokens. Please reduce the length of the messages.",
        (Some(5120), Some(4096)),
    ),
    (
        "gt maximum both",
        "prompt is too long: 205000 tokens > 200000 maximum",
        (Some(205_000), Some(200_000)),
    ),
    ("no counts", "context_length_exceeded", (None, None)),
    (
        "max window > u32",
        "maximum context length is 99999999999 tokens, however you sent 5 tokens",
        (Some(5), None),
    ),
    (
        "gt prompt > u32",
        "prompt is too long: 99999999999 tokens > 200000 maximum",
        (None, Some(200_000)),
    ),
    (
        "gt maximum > u32",
        "prompt is too long: 205000 tokens > 99999999999 maximum",
        (Some(205_000), None),
    ),
    (
        "max without prompt",
        "This model's maximum context length is 4096 tokens.",
        (None, Some(4096)),
    ),
];

const HTTP_PHRASE_CASES: &[(&str, u16, &str, &str)] = &[
    (
        "context overflow",
        400,
        "upstream: context length",
        "the request is larger than the model's context window (status 400)",
    ),
    (
        "rate limited",
        429,
        "upstream: slow down",
        "the model backend is limiting the request rate (status 429)",
    ),
    (
        "quota exhausted",
        429,
        "upstream: quota",
        "the model backend says the usage quota is spent (status 429)",
    ),
    (
        "overloaded",
        503,
        "upstream <busy>",
        "the model backend is overloaded (status 503)",
    ),
    (
        "refused",
        400,
        "upstream: content_filter",
        "the model backend refused the request on content policy grounds (status 400)",
    ),
    (
        "server error",
        500,
        "upstream: boom",
        "the model backend reported a fault of its own (status 500)",
    ),
    (
        "rejected",
        404,
        "upstream: no model",
        "the model backend rejected the request (status 404)",
    ),
    (
        "credentials unavailable",
        401,
        "upstream: no key",
        "the model backend did not accept the credentials (status 401)",
    ),
];

const STREAM_ERROR_CASES: &[(&str, &str, ErrorKind, OverflowCounts)] = &[
    (
        "context limit",
        "This model's maximum context length is 4096 tokens, however you sent 5000 tokens",
        ContextOverflow,
        (Some(5000), Some(4096)),
    ),
    (
        "overloaded_error",
        "overloaded_error: try again",
        Overloaded,
        (None, None),
    ),
    (
        "upper OVERLOADED",
        "Server is OVERLOADED",
        Overloaded,
        (None, None),
    ),
    ("quota", "insufficient_quota", QuotaExhausted, (None, None)),
    (
        "content_filter",
        "blocked by content_filter",
        Refused,
        (None, None),
    ),
    (
        "upper SAFETY",
        "blocked by SAFETY rules",
        Refused,
        (None, None),
    ),
    (
        "fallback transport",
        "upstream\\ndied",
        Transport,
        (None, None),
    ),
];

fn code_of(status: u16, body: &str) -> ErrorKind {
    make_classify_http_failure_error(status, body).kind
}

/// The `(prompt_tokens, window)` counts an overflow names as its
/// `prompt_tokens` and `context_window` fields.
fn overflow(error: &Error) -> OverflowCounts {
    (error.prompt_tokens, error.context_window)
}

#[test]
fn every_overflow_phrase_classifies_a_400_as_context_overflow() {
    assert_eq!(
        TEST_OVERFLOW_PHRASES.len(),
        12,
        "the plan lists twelve phrases"
    );
    for &phrase in TEST_OVERFLOW_PHRASES {
        let body = format!("{{\"error\":\"the request hit a limit: {phrase} reached\"}}");
        assert_eq!(code_of(400, &body), ContextOverflow, "400 with {phrase:?}");
        assert_eq!(code_of(413, &body), ContextOverflow, "413 with {phrase:?}");
    }
}

#[test]
fn http_status_and_body_classify_to_expected_error_kind() {
    for &(label, status, body, expected) in HTTP_KIND_CASES {
        assert_eq!(code_of(status, body), expected, "{label}");
    }
}

#[test]
fn overflow_token_counts_are_parsed_from_known_forms() {
    for &(label, body, expected) in OVERFLOW_COUNT_CASES {
        let error = make_classify_http_failure_error(400, body);
        assert_eq!(error.kind, ContextOverflow, "{label}");
        assert_eq!(overflow(&error), expected, "{label}");
    }
}

#[test]
fn a_401_or_403_is_unavailable_with_the_credentials_phrase() {
    for status in [401, 403] {
        let error = make_classify_http_failure_error(status, "bad key");
        assert_eq!(error.kind, Unavailable, "status {status}");
        assert_eq!(
            error.summary,
            format!("the model backend did not accept the credentials (status {status})"),
            "status {status}"
        );
    }
}

#[test]
fn each_http_code_carries_its_fixed_phrase_and_the_status_suffix() {
    for &(label, status, body, prose) in HTTP_PHRASE_CASES {
        let error = make_classify_http_failure_error(status, body);
        assert_eq!(error.summary, prose, "{label}");
        assert_eq!(error.message, format!("{prose}: {body}"), "{label}");
        assert!(
            !error.summary.contains(body),
            "{label}: provider text must stay out of the prose"
        );
        if !matches!(status, 401 | 403) {
            assert!(
                error.summary.starts_with(error.kind.phrase()),
                "{label}: summary starts with kind phrase"
            );
        }
    }
}

#[test]
fn the_classifier_keeps_only_the_body_it_was_given() {
    let body = "x".repeat(2000);
    let error = make_classify_http_failure_error(400, &body);
    assert_eq!(error.message, format!("{}: {body}", error.summary));
}

#[test]
fn in_stream_error_envelopes_apply_body_rules_without_a_status() {
    for &(label, body, expected_kind, expected_counts) in STREAM_ERROR_CASES {
        let error = make_classify_stream_error(body);
        assert_eq!(error.kind, expected_kind, "{label}: {error:?}");
        assert_eq!(overflow(&error), expected_counts, "{label}");
        assert_eq!(error.summary, expected_kind.phrase(), "{label}");
        assert!(
            !error.summary.contains("status"),
            "{label}: an in-stream envelope carries no status"
        );
        assert_eq!(
            error.message,
            format!("{}: {body}", error.summary),
            "{label}"
        );
    }
}
