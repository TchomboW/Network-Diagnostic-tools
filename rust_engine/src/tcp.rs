//! TCP connect latency to a given port (default 443).

use crate::report::{round2, TcpReport};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

pub async fn check(host: &str, port: u16, timeout: Duration) -> TcpReport {
    let start = Instant::now();
    match tokio::time::timeout(timeout, TcpStream::connect((host, port))).await {
        Ok(Ok(_stream)) => TcpReport {
            ok: true,
            port,
            elapsed_ms: round2(start.elapsed().as_secs_f64() * 1000.0),
            error: None,
        },
        Ok(Err(e)) => TcpReport {
            ok: false,
            port,
            elapsed_ms: round2(start.elapsed().as_secs_f64() * 1000.0),
            error: Some(e.to_string()),
        },
        Err(_) => TcpReport {
            ok: false,
            port,
            elapsed_ms: round2(timeout.as_secs_f64() * 1000.0),
            error: Some(format!("connect timed out after {:?}", timeout)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn connects_to_local_listener() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                if listener.accept().await.is_err() {
                    break;
                }
            }
        });
        let r = check("127.0.0.1", port, Duration::from_secs(2)).await;
        assert!(r.ok, "{:?}", r.error);
        assert_eq!(r.port, port);
    }

    #[tokio::test]
    async fn fails_on_closed_port() {
        // Bind then drop => port closed (usually; race acceptable in tests)
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let r = check("127.0.0.1", port, Duration::from_secs(1)).await;
        assert!(!r.ok);
        assert!(r.error.is_some());
    }
}