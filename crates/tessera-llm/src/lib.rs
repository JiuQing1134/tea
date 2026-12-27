pub mod anthropic;
pub mod balance;
pub mod caps;
pub mod mock;
pub mod models;
pub mod openai_compat;
pub mod provider;
pub mod sse;
pub mod utf8;

pub use anthropic::AnthropicProvider;
pub use mock::MockProvider;
pub use models::{list_models, ModelInfo};
pub use openai_compat::OpenAiCompatProvider;
pub use provider::*;
pub use utf8::Utf8Stream;

/// Canonical error returned by providers when the caller's cancel token fires
/// (before connecting, while waiting for the response headers, or mid-stream).
pub fn cancelled_error() -> LlmError {
    LlmError::Unknown("cancelled".to_string())
}

/// True when `err` reports caller-initiated cancellation rather than a failure.
/// The kernel checks its cancel token first; this also covers a provider that
/// reports cancellation before the token state is observed, so a cancelled
/// turn is never surfaced as an error.
pub fn is_cancelled_error(err: &LlmError) -> bool {
    matches!(err, LlmError::Unknown(msg) if msg == "cancelled")
}

#[cfg(test)]
mod cancel_tests {
    use super::*;
    use futures_util::StreamExt;
    use std::time::Duration;
    use tessera_protocol::Message;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_util::sync::CancellationToken;

    fn req() -> ModelRequest {
        ModelRequest {
            model: "deepseek-chat".into(),
            messages: vec![Message::user("hi")],
            tools: vec![],
            max_output_tokens: None,
            temperature: None,
        }
    }

    #[tokio::test]
    async fn pre_cancelled_token_returns_cancelled_error_without_connecting() {
        let tok = CancellationToken::new();
        tok.cancel();
        let oa = OpenAiCompatProvider::new("http://127.0.0.1:1", "k");
        let e = oa.stream(req(), tok.clone()).await.err().expect("openai must fail fast");
        assert!(is_cancelled_error(&e), "{e:?}");
        let an = AnthropicProvider::new("http://127.0.0.1:1", "k");
        let e = an.stream(req(), tok).await.err().expect("anthropic must fail fast");
        assert!(is_cancelled_error(&e), "{e:?}");
        assert!(!e.retryable(), "cancellation is not retryable");
    }

    #[tokio::test]
    async fn cancel_while_waiting_for_response_headers_returns_promptly() {
        // Accept connections and never answer: without racing `.send()` against
        // the cancel token the provider would wait for the response (or the
        // 600s client timeout).
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                held.push(sock);
            }
        });
        let base = format!("http://{addr}");

        let oa = OpenAiCompatProvider::new(base.clone(), "k");
        let tok = CancellationToken::new();
        let c = tok.clone();
        let h = tokio::spawn(async move { oa.stream(req(), c).await });
        tokio::time::sleep(Duration::from_millis(80)).await;
        tok.cancel();
        let r = tokio::time::timeout(Duration::from_secs(3), h)
            .await
            .expect("openai stream() must stop on cancel")
            .unwrap();
        let e = r.err().expect("cancelled");
        assert!(is_cancelled_error(&e), "{e:?}");

        let an = AnthropicProvider::new(base, "k");
        let tok = CancellationToken::new();
        let c = tok.clone();
        let h = tokio::spawn(async move { an.stream(req(), c).await });
        tokio::time::sleep(Duration::from_millis(80)).await;
        tok.cancel();
        let r = tokio::time::timeout(Duration::from_secs(3), h)
            .await
            .expect("anthropic stream() must stop on cancel")
            .unwrap();
        let e = r.err().expect("cancelled");
        assert!(is_cancelled_error(&e), "{e:?}");

        server.abort();
    }

    #[tokio::test]
    async fn cancel_mid_stream_yields_cancelled_error() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let mut buf = vec![0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
            let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
            let _ = sock.write_all(format!("{head}{chunk}").as_bytes()).await;
            let _ = sock.flush().await;
            tokio::time::sleep(Duration::from_secs(30)).await;
            drop(sock);
        });

        let p = OpenAiCompatProvider::new(format!("http://{addr}"), "k");
        let tok = CancellationToken::new();
        let mut s = p.stream(req(), tok.clone()).await.expect("stream established");
        let first = tokio::time::timeout(Duration::from_secs(3), s.next())
            .await
            .expect("first delta")
            .expect("stream item")
            .expect("ok item");
        assert_eq!(first, StreamEvent::text("hi"));
        tok.cancel();
        let next = tokio::time::timeout(Duration::from_secs(3), s.next())
            .await
            .expect("mid-stream cancel must not wait for the next chunk");
        let e = next.expect("stream must yield an error item").expect_err("cancelled");
        assert!(is_cancelled_error(&e), "{e:?}");
        server.abort();
    }
}
