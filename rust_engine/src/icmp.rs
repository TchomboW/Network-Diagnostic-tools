//! ICMP ping with loss/jitter statistics and a labeled TCP fallback.
//!
//! The Go original fell back to UDP "connect" probes when raw sockets were
//! unavailable — but a UDP connect() sends no packets, so its latency was
//! really local syscall time (~0ms), not a round trip. Here the fallback is
//! an actual TCP handshake (real RTT), explicitly labeled "tcp-fallback".

use crate::report::{round2, PingReport};
use ping::tokio::ping;
use std::net::IpAddr;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

/// One ICMP echo via the `ping` crate. None = loss/timeout/error.
pub async fn ping_once(ip: IpAddr, timeout: Duration) -> Option<Duration> {
    // Small grace over the inner timeout so a reply arriving right at the
    // deadline is not cut off by the outer future.
    let outer = tokio::time::timeout(timeout + Duration::from_millis(500), ping(ip, timeout));
    match outer.await {
        Ok(Ok(reply)) => Some(reply.rtt),
        _ => None,
    }
}

/// `count` sequential ICMP echoes, paced 50ms apart.
pub async fn icmp_batch(ip: IpAddr, count: u32, timeout: Duration) -> PingReport {
    let mut rtts = Vec::new();
    for i in 0..count {
        if let Some(rtt) = ping_once(ip, timeout).await {
            rtts.push(rtt);
        }
        if i + 1 < count {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    compute_stats(rtts, count, "icmp", None)
}

/// TCP-connect latency probes — the honest fallback when raw ICMP is not
/// permitted (unprivileged Linux/Windows without admin, restricted macOS).
pub async fn tcp_fallback_batch(host: &str, port: u16, count: u32, timeout: Duration) -> PingReport {
    let mut rtts = Vec::new();
    for i in 0..count {
        let start = Instant::now();
        let conn = tokio::time::timeout(timeout, TcpStream::connect((host, port))).await;
        if matches!(conn, Ok(Ok(_))) {
            rtts.push(start.elapsed());
        }
        if i + 1 < count {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    compute_stats(rtts, count, "tcp-fallback", None)
}

/// Pure statistics computation — min/avg/max + RFC 3550-style jitter
/// (mean absolute delta of consecutive RTTs) + loss percentage.
pub fn compute_stats(rtts: Vec<Duration>, transmitted: u32, method: &str, error: Option<String>) -> PingReport {
    let received = rtts.len() as u32;
    let loss_pct = if transmitted > 0 {
        (transmitted - received) as f64 * 100.0 / transmitted as f64
    } else {
        100.0
    };

    let ms: Vec<f64> = rtts.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    let (min_ms, avg_ms, max_ms, jitter_ms) = if ms.is_empty() {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        let min_ms = ms.iter().cloned().fold(f64::INFINITY, f64::min);
        let max_ms = ms.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let avg_ms = ms.iter().sum::<f64>() / ms.len() as f64;
        let jitter_ms = if ms.len() >= 2 {
            let diffs: Vec<f64> = ms.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
            diffs.iter().sum::<f64>() / diffs.len() as f64
        } else {
            0.0
        };
        (min_ms, avg_ms, max_ms, jitter_ms)
    };

    PingReport {
        method: method.to_string(),
        transmitted,
        received,
        loss_pct: round2(loss_pct),
        min_ms: round2(min_ms),
        avg_ms: round2(avg_ms),
        max_ms: round2(max_ms),
        jitter_ms: round2(jitter_ms),
        rtts_ms: ms.into_iter().map(round2).collect(),
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_from_known_rtts() {
        let rtts = vec![
            Duration::from_millis(10),
            Duration::from_millis(20),
            Duration::from_millis(30),
        ];
        let s = compute_stats(rtts, 4, "icmp", None);
        assert_eq!(s.transmitted, 4);
        assert_eq!(s.received, 3);
        assert_eq!(s.loss_pct, 25.0);
        assert_eq!(s.min_ms, 10.0);
        assert_eq!(s.avg_ms, 20.0);
        assert_eq!(s.max_ms, 30.0);
        // |20-10| + |30-20| = 20, / 2 = 10
        assert_eq!(s.jitter_ms, 10.0);
        assert_eq!(s.rtts_ms, vec![10.0, 20.0, 30.0]);
    }

    #[test]
    fn total_loss() {
        let s = compute_stats(vec![], 4, "icmp", None);
        assert_eq!(s.received, 0);
        assert_eq!(s.loss_pct, 100.0);
        assert_eq!(s.avg_ms, 0.0);
        assert_eq!(s.jitter_ms, 0.0);
    }

    #[test]
    fn zero_transmitted_is_total_loss() {
        let s = compute_stats(vec![], 0, "none", Some("x".into()));
        assert_eq!(s.loss_pct, 100.0);
        assert_eq!(s.error.as_deref(), Some("x"));
    }

    #[tokio::test]
    async fn localhost_tcp_fallback_works() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((_, _)) = listener.accept().await {}
        });
        let s = tcp_fallback_batch("127.0.0.1", port, 2, Duration::from_secs(2)).await;
        assert_eq!(s.method, "tcp-fallback");
        assert_eq!(s.received, 2, "loopback TCP should always connect");
        assert_eq!(s.loss_pct, 0.0);
    }
}