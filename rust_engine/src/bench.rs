//! Benchmark mode: N full diagnostic runs, timing distribution report.
//! Used to compare the Rust engine against the Go original on the same box.

use crate::engine::{Engine, EngineConfig};
use std::time::Instant;

#[derive(Default)]
struct Stats {
    min: f64,
    avg: f64,
    max: f64,
    p95: f64,
}

fn summarize(mut v: Vec<f64>) -> Option<Stats> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = v.len();
    let idx95 = ((n as f64) * 0.95).ceil().max(1.0) as usize - 1;
    Some(Stats {
        min: v[0],
        avg: v.iter().sum::<f64>() / n as f64,
        max: v[n - 1],
        p95: v[idx95.min(n - 1)],
    })
}

pub async fn run(cfg: EngineConfig, iterations: u32) {
    eprintln!(
        "bench: {} full diagnostic runs against {} (speed test {})",
        iterations,
        cfg.target,
        if cfg.speed { "on" } else { "off" }
    );
    let engine = Engine::new(cfg);

    let mut total_ms = Vec::new();
    let mut ping_avg = Vec::new();
    let mut dns_ms = Vec::new();
    let mut tcp_ms = Vec::new();
    let mut http_ms = Vec::new();
    let mut down = Vec::new();
    let mut up = Vec::new();

    for i in 1..=iterations {
        let t0 = Instant::now();
        let r = engine.run().await;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        total_ms.push(ms);
        ping_avg.push(r.ping.avg_ms);
        dns_ms.push(r.dns.elapsed_ms);
        tcp_ms.push(r.tcp.elapsed_ms);
        http_ms.push(r.http.ttfb_ms);
        if !r.speed.skipped {
            down.push(r.speed.download_mbps);
            up.push(r.speed.upload_mbps);
        }
        eprintln!(
            "  run {i:>3}/{iterations}: {:.0}ms total | ping {:.1}ms | dns {:.1} | tcp {:.1} | http {:.1}",
            ms, r.ping.avg_ms, r.dns.elapsed_ms, r.tcp.elapsed_ms, r.http.ttfb_ms
        );
    }

    println!();
    println!(
        "{:<24}{:>10}{:>10}{:>10}{:>10}",
        "metric (ms unless noted)", "min", "avg", "p95", "max"
    );
    let row = |name: &str, v: Vec<f64>| {
        if let Some(s) = summarize(v) {
            println!(
                "{name:<24}{:>10.1}{:>10.1}{:>10.1}{:>10.1}",
                s.min, s.avg, s.p95, s.max
            );
        }
    };
    row("total run", total_ms);
    row("ping avg", ping_avg);
    row("dns", dns_ms);
    row("tcp connect", tcp_ms);
    row("http ttfb", http_ms);
    if !down.is_empty() {
        row("download Mbps", down);
        row("upload Mbps", up);
    }
    println!();
    println!("iterations: {iterations}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_math() {
        let s = summarize(vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        assert_eq!(s.min, 1.0);
        assert_eq!(s.avg, 2.5);
        assert_eq!(s.max, 4.0);
        assert!(s.p95 >= 3.0);
        assert!(summarize(vec![]).is_none());
    }
}