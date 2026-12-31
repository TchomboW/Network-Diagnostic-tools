//! HTTP check: status + time-to-first-byte (response headers).
//!
//! TTFB semantics match the Go original (client.Do returns on headers);
//! `total_ms` is kept for schema compatibility.

use crate::report::{round2, HttpReport};
use std::time::{Duration, Instant};

/// Build the probe URL: add https:// when the target has no scheme.
/// A target that already carries a scheme (and port/path) is used verbatim.
pub fn http_url(target: &str) -> String {
    let t = target.trim();
    if t.starts_with("http://") || t.starts_with("https://") {
        t.to_string()
    } else {
        format!("https://{t}")
    }
}

/// reqwest only says "error sending request"; add the underlying cause.
pub fn describe(e: &reqwest::Error) -> String {
    let mut cause = std::error::Error::source(e);
    let mut root = None;
    while let Some(c) = cause {
        root = Some(c.to_string());
        cause = c.source();
    }
    match root {
        Some(root) => format!("{e}: {root}"),
        None => e.to_string(),
    }
}

pub async fn check(client: &reqwest::Client, url: &str, timeout: Duration) -> HttpReport {
    let start = Instant::now();
    let send = tokio::time::timeout(timeout, client.get(url).send());
    match send.await {
        Ok(Ok(resp)) => {
            let ttfb = round2(start.elapsed().as_secs_f64() * 1000.0);
            let status = resp.status().as_u16();
            let status_text = resp
                .status()
                .canonical_reason()
                .unwrap_or("")
                .to_string();
            HttpReport {
                ok: true,
                url: url.to_string(),
                status,
                status_text,
                ttfb_ms: ttfb,
                total_ms: ttfb,
                error: None,
            }
        }
        Ok(Err(e)) => HttpReport {
            ok: false,
            url: url.to_string(),
            status: 0,
            status_text: String::new(),
            ttfb_ms: 0.0,
            total_ms: round2(start.elapsed().as_secs_f64() * 1000.0),
            error: Some(describe(&e)),
        },
        Err(_) => HttpReport {
            ok: false,
            url: url.to_string(),
            status: 0,
            status_text: String::new(),
            ttfb_ms: 0.0,
            total_ms: round2(timeout.as_secs_f64() * 1000.0),
            error: Some(format!("request timed out after {:?}", timeout)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder().build().unwrap()
    }

    #[test]
    fn url_normalization() {
        assert_eq!(http_url("8.8.8.8"), "https://8.8.8.8");
        assert_eq!(http_url("example.com/path"), "https://example.com/path");
        assert_eq!(http_url("http://127.0.0.1:8080/x"), "http://127.0.0.1:8080/x");
        assert_eq!(http_url("https://a.b"), "https://a.b");
    }

    /// Minimal HTTP/1.1 responder: reads the request, writes a canned response.
    async fn serve_once(listener: tokio::net::TcpListener, response: &'static str) {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    }

    #[tokio::test]
    async fn gets_status_and_ttfb() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(serve_once(
            listener,
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        ));
        let r = check(&test_client(), &format!("http://127.0.0.1:{port}/"), Duration::from_secs(5)).await;
        assert!(r.ok, "{:?}", r.error);
        assert_eq!(r.status, 200);
        assert_eq!(r.status_text, "OK");
        assert!(r.ttfb_ms >= 0.0);
    }

    #[tokio::test]
    async fn error_status_is_reported() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(serve_once(
            listener,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ));
        let r = check(&test_client(), &format!("http://127.0.0.1:{port}/"), Duration::from_secs(5)).await;
        assert!(r.ok); // transport succeeded
        assert_eq!(r.status, 404);
        assert_eq!(r.status_text, "Not Found");
    }

    #[tokio::test]
    async fn connection_refused_is_graceful() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let r = check(&test_client(), &format!("http://127.0.0.1:{port}/"), Duration::from_secs(2)).await;
        assert!(!r.ok);
        assert!(r.error.is_some());
    }
}