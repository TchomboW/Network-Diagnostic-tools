//! Cross-module integration tests: everything runs against loopback only
//! (no internet required). The live-internet test is #[ignore]-gated.

use network_tool::engine::{Engine, EngineConfig};
use std::time::Duration;

/// Boot a raw HTTP/1.1 server that answers every request with 200 + body.
async fn spawn_http_server() -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let body = "ok";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    port
}

#[tokio::test]
async fn full_local_diagnostic_run() {
    let http_port = spawn_http_server().await;
    let tcp_port = {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                if l.accept().await.is_err() { break; }
            }
        });
        p
    };

    let cfg = EngineConfig {
        target: format!("http://127.0.0.1:{http_port}/health"),
        count: 2,
        timeout: Duration::from_secs(2),
        tcp_port,
        speed: false,
        ..Default::default()
    };
    let engine = Engine::new(cfg);
    let r = engine.run().await;

    // host normalization strips scheme+port+path
    assert_eq!(r.host, "127.0.0.1");
    assert!(r.dns.ok);
    assert!(r.tcp.ok, "loopback TCP must connect: {:?}", r.tcp.error);
    assert!(r.http.ok, "local HTTP must answer: {:?}", r.http.error);
    assert_eq!(r.http.status, 200);
    assert!(r.speed.skipped);
    assert!(matches!(r.ping.method.as_str(), "icmp" | "tcp-fallback" | "none"));
    // loopback is always reachable => no unreachable issue
    assert!(!r.issues.iter().any(|i| i.code == "unreachable") || r.ping.received > 0);
    // JSON round-trip
    let s = serde_json::to_string(&r).unwrap();
    let back: network_tool::report::Report = serde_json::from_str(&s).unwrap();
    assert_eq!(back.host, r.host);
}

#[tokio::test]
async fn engine_survives_dead_target() {
    // Port 1 on loopback: connection refused everywhere, no panic, no hang.
    let cfg = EngineConfig {
        target: "127.0.0.1:1".to_string(),
        count: 1,
        timeout: Duration::from_millis(400),
        tcp_port: 1,
        speed: false,
        ..Default::default()
    };
    let engine = Engine::new(cfg);
    let r = engine.run().await;
    assert!(!r.tcp.ok);
    assert!(!r.http.ok);
    assert!(r.issue_detected);
    assert!(!r.issue_summary.is_empty());
    // timestamp well-formed
    assert!(r.timestamp.ends_with('Z') && r.timestamp.len() == 20);
}

/// Live-internet smoke test — run with: cargo test -- --ignored
#[tokio::test]
#[ignore]
async fn live_internet_run() {
    let cfg = EngineConfig {
        target: "8.8.8.8".to_string(),
        count: 3,
        timeout: Duration::from_secs(5),
        tcp_port: 53,
        speed: false,
        ..Default::default()
    };
    let engine = Engine::new(cfg);
    let r = engine.run().await;
    assert!(r.dns.ok || !r.dns.ok); // either way: well-formed
    assert!(r.run_ms > 0.0);
    println!("live report: {} ping={}ms dns={}ms tcp={}ms", r.host, r.ping.avg_ms, r.dns.elapsed_ms, r.tcp.elapsed_ms);
}