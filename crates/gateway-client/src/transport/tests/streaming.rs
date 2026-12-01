//! The streamed round end to end: what goes on the wire, and how the
//! stream comes back as one completion.

use super::*;
use crate::StreamDelta;
use crate::reply::Outcome;
use crate::request::{Message, Role};

#[tokio::test]
async fn complete_sends_completion_options_and_stream_flags_on_the_wire() {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::extract::Json;
    use axum::routing::post;

    let captured: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&captured);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let slot = Arc::clone(&slot);
            async move {
                *slot.lock().expect("capture lock") = Some(body);
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    ok_stream(),
                )
            }
        }),
    );
    let client = client_for(app).await;
    let options = Options::new("analyst")
        .with_temperature(0.0)
        .with_max_tokens(std::num::NonZeroU32::new(128).expect("128 is non-zero"))
        .with_thinking(false);
    client
        .complete(&[Message::text(Role::User, "hi")], None, &options, |_| {})
        .await
        .unwrap();
    let body = captured.lock().expect("capture lock").clone().unwrap();
    assert_eq!(body["model"], "analyst");
    assert_eq!(body["temperature"], 0.0);
    assert_eq!(body["max_tokens"], 128);
    assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
    // The one completion method always streams and always asks for the
    // final usage chunk.
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
}

/// The streamed round, end to end: the deltas arrive in order, the reply holds
/// the text, the usage, the client's own timing, and both bodies, and the
/// llama.cpp `timings` extension stays in the reassembled response for a
/// caller that reads it.
#[tokio::test]
async fn a_streamed_round_returns_text_usage_and_client_timing() {
    let client = sse_client(sse_body(&[
        content_chunk("Hel"),
        content_chunk("lo!"),
        serde_json::json!({
            "model": "qwen3-30b",
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }]
        }),
        serde_json::json!({
            "model": "qwen3-30b",
            "choices": [],
            "usage": { "completion_tokens": 3, "prompt_tokens": 7, "total_tokens": 10 },
            "timings": {
                "prompt_n": 7, "prompt_ms": 12.5, "prompt_per_second": 560.0,
                "predicted_n": 3, "predicted_ms": 30.5, "predicted_per_second": 98.5
            }
        }),
    ]))
    .await;
    let seen = std::sync::Mutex::new(Vec::new());
    let reply = client
        .complete(
            &[Message::text(Role::User, "hi")],
            None,
            &openai_options(),
            |delta| {
                seen.lock().expect("delta log").push(delta);
            },
        )
        .await
        .expect("a streamed text turn completes");
    match reply.outcome() {
        Outcome::Text(text) => assert_eq!(text, "Hello!"),
        other @ Outcome::ToolCalls(_) => panic!("expected text, got {other:?}"),
    }
    assert_eq!(
        *seen.lock().expect("delta log"),
        vec![
            StreamDelta::Text("Hel".to_owned()),
            StreamDelta::Text("lo!".to_owned()),
        ],
        "each content fragment reaches the callback live, in order"
    );
    assert_eq!(reply.finish_reason(), Some("stop"));
    assert_eq!(
        reply.model(),
        "m",
        "the label is the requested model, not the body's `qwen3-30b`"
    );
    let usage = reply.usage().expect("usage from the final chunk");
    assert_eq!(usage.total_tokens, 10);
    let timing = reply
        .timing()
        .expect("the streaming transport measures its own clock");
    assert!(
        timing.ttft_ms.is_some_and(|ttft| ttft >= 0.0),
        "TTFT is measured once the first delta arrives: {timing:?}"
    );
    assert!(
        timing.mean_itl_ms.is_some_and(|itl| itl >= 0.0),
        "mean ITL is measured with two delta chunks: {timing:?}"
    );
    assert!(timing.e2e_ms >= 0.0);
    assert_eq!(reply.request()["messages"][0]["content"], "hi");
    assert_eq!(reply.request()["stream"], true);
    assert_eq!(
        reply.response()["choices"][0]["message"]["content"],
        "Hello!",
        "the response is the reassembled buffered body"
    );
    assert_eq!(
        reply.response()["timings"]["predicted_n"],
        3,
        "the llama.cpp timings extension stays in the response, unread"
    );
}
