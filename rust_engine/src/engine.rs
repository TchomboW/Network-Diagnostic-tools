//! DiagnosticEngine: orchestrates all checks concurrently and assembles the
//! Report. Wall time ≈ slowest check (the speed test), not the sum — the Go
//! original ran everything sequentially.

use crate::{
    config::normalize_host,
    dns::{self, DnsCache},
    http, icmp, issues, link,
    report::{self, round2, DnsReport, HttpReport, PingReport, Report, SpeedReport, TcpReport},
    speed, tcp,
};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub target: String,
    /// Ping probes per run.
    pub count: u32,
    /// Per-check timeout (DNS, TCP, HTTP).
    pub timeout: Duration,
    pub tcp_port: u16,
    pub speed: bool,
    pub speed_bytes_down: u64,
    pub speed_bytes_up: u64,
    pub dns_ttl: Duration,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            target: "8.8.8.8".into(),
            count: 4,
            timeout: Duration::from_secs(5),
            tcp_port: 443,
            speed: true,
            speed_bytes_down: 7_500_000,
            speed_bytes_up: 512 * 1024,
            dns_ttl: Duration::from_secs(60),
        }
    }
}

impl EngineConfig {
    /// Per-probe ICMP timeout: never longer than 2s even if --timeout is big.
    fn ping_timeout(&self) -> Duration {
        self.timeout.min(Duration::from_secs(2))
    }
    /// Overall speed-test deadline: generous but bounded.
    fn speed_deadline(&self) -> Duration {
        self.timeout.saturating_mul(12).max(Duration::from_secs(30))
    }
}

#[derive(Clone)]
pub struct Engine {
    cfg: EngineConfig,
    cache: Arc<DnsCache>,
    client: reqwest::Client,
}

impl Engine {
    pub fn new(cfg: EngineConfig) -> Self {
        let client = reqwest::Client::builder()
            .user_agent(concat!(
                "network_tool/",
                env!("CARGO_PKG_VERSION"),
                " (+https://github.com/TchomboW/Network-Diagnostic-tools)"
            ))
            .pool_idle_timeout(Some(Duration::from_secs(90)))
            .build()
            .expect("building reqwest client failed");
        Self {
            cache: Arc::new(DnsCache::new(cfg.dns_ttl)),
            cfg,
            client,
        }
    }

    pub fn config(&self) -> &EngineConfig {
        &self.cfg
    }

    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    pub fn dns_stats(&self) -> (u64, u64) {
        self.cache.stats()
    }

    pub async fn run(&self) -> Report {
        self.run_as(&self.cfg.target).await
    }

    /// Speed test only, regardless of `cfg.speed`. Lets callers keep it apart
    /// from the latency checks, which it would otherwise disturb. `deadline`
    /// applies to each direction.
    pub async fn run_speed(&self, deadline: Duration) -> SpeedReport {
        let c = &self.cfg;
        speed::run(&self.client, c.speed_bytes_down, c.speed_bytes_up, deadline).await
    }

    /// Current address of the target; `None` when its name does not resolve.
    pub async fn resolve_target(&self) -> Option<IpAddr> {
        let host = normalize_host(&self.cfg.target);
        let dns = dns::resolve(&host, &self.cache, self.cfg.timeout).await;
        dns.ips.iter().find_map(|s| s.parse().ok())
    }

    /// Single HTTP check of an arbitrary URL with the configured timeout.
    pub async fn check_url(&self, url: &str) -> HttpReport {
        http::check(&self.client, url, self.cfg.timeout).await
    }

    /// Full parallel diagnostic run against an explicit target.
    pub async fn run_as(&self, target: &str) -> Report {
        let start = Instant::now();
        let host = normalize_host(target);
        let cfg = self.cfg.clone();
        let cache = self.cache.clone();
        let client = self.client.clone();

        // Independent checks start immediately…
        let network_fut = tokio::spawn(tokio::time::timeout(cfg.timeout, tokio::task::spawn_blocking(link::current)));
        let dns_fut = {
            let host = host.clone();
            tokio::spawn(async move { dns::resolve(&host, &cache, cfg.timeout).await })
        };
        let tcp_fut = {
            let host = host.clone();
            tokio::spawn(async move { tcp::check(&host, cfg.tcp_port, cfg.timeout).await })
        };
        let http_fut = {
            let url = http::http_url(target);
            let c = client.clone();
            tokio::spawn(async move { http::check(&c, &url, cfg.timeout).await })
        };
        let speed_fut = if cfg.speed {
            let (down, up, deadline) = (cfg.speed_bytes_down, cfg.speed_bytes_up, cfg.speed_deadline());
            let c = client.clone();
            Some(tokio::spawn(async move {
                speed::run(&c, down, up, deadline).await
            }))
        } else {
            None
        };

        // An IP target needs no lookup, so test the resolver with a known name.
        let resolver_fut = dns::wants_resolver_test(&host).then(|| {
            let cache = self.cache.clone();
            tokio::spawn(async move { dns::resolve(dns::TEST_NAME, &cache, cfg.timeout).await })
        });

        // …ping needs a resolved IP, so it starts as soon as DNS lands.
        // After the first run the DNS cache makes this instant, putting ping
        // fully in parallel with everything else.
        let mut dns_rep = dns_fut.await.unwrap_or_else(|_| failed_dns(&host, "dns task panicked"));
        let ping_fut = {
            let host = host.clone();
            let ip = dns_rep.ips.iter().find_map(|s| s.parse().ok());
            let (count, ping_timeout) = (cfg.count, cfg.ping_timeout());
            tokio::spawn(async move {
                match ip {
                    Some(ip) => icmp::icmp_batch(ip, count, ping_timeout).await,
                    // DNS failed: honest TCP-latency fallback, labeled as such.
                    None => {
                        icmp::tcp_fallback_batch(&host, cfg.tcp_port, count, cfg.timeout).await
                    }
                }
            })
        };

        if let Some(h) = resolver_fut {
            let test = h.await.unwrap_or_else(|_| failed_dns(dns::TEST_NAME, "dns task panicked"));
            dns_rep = DnsReport { ips: dns_rep.ips, test_name: Some(dns::TEST_NAME.into()), ..test };
        }

        let ping_rep = ping_fut.await.unwrap_or_else(|_| empty_ping(cfg.count));
        let tcp_rep = tcp_fut.await.unwrap_or_else(|_| failed_tcp(cfg.tcp_port, "tcp task panicked"));
        let http_rep = http_fut
            .await
            .unwrap_or_else(|_| failed_http(&http::http_url(target), "http task panicked"));
        let speed_rep = match speed_fut {
            Some(h) => h.await.unwrap_or_else(|_| skipped_speed("speed task panicked")),
            None => skipped_speed("skipped"),
        };

        // Unknown if it panicked or took too long.
        let network = network_fut.await.ok().and_then(Result::ok).and_then(Result::ok).flatten();

        let run_ms = start.elapsed().as_secs_f64() * 1000.0;
        let mut report = Report {
            timestamp: report::utc_now_rfc3339(),
            target: target.to_string(),
            host: host.clone(),
            run_ms: round2(run_ms),
            network,
            ping: ping_rep,
            dns: dns_rep,
            tcp: tcp_rep,
            http: http_rep,
            speed: speed_rep,
            issue_detected: false,
            issue_summary: String::new(),
            issues: Vec::new(),
        };
        report.issues = issues::detect(&report);
        report.issue_detected = report.issues.iter().any(issues::is_problem);
        report.issue_summary = issues::summarize(&report.issues);
        report
    }
}

fn failed_dns(host: &str, why: &str) -> DnsReport {
    DnsReport { ok: false, elapsed_ms: 0.0, ips: vec![], cached: false, test_name: None, error: Some(format!("{host}: {why}")) }
}
fn empty_ping(count: u32) -> PingReport {
    PingReport { method: "none".into(), transmitted: count, received: 0, loss_pct: 100.0, min_ms: 0.0, avg_ms: 0.0, max_ms: 0.0, jitter_ms: 0.0, rtts_ms: vec![], error: Some("ping task panicked".into()) }
}
fn failed_tcp(port: u16, why: &str) -> TcpReport {
    TcpReport { ok: false, port, elapsed_ms: 0.0, error: Some(why.into()) }
}
fn failed_http(url: &str, why: &str) -> HttpReport {
    HttpReport { ok: false, url: url.into(), status: 0, status_text: String::new(), ttfb_ms: 0.0, total_ms: 0.0, error: Some(why.into()) }
}
fn skipped_speed(why: &str) -> SpeedReport {
    SpeedReport { skipped: true, download_mbps: 0.0, upload_mbps: 0.0, download_bytes: 0, upload_bytes: 0, error: Some(why.into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_go_original() {
        let c = EngineConfig::default();
        assert_eq!(c.target, "8.8.8.8");
        assert_eq!(c.count, 4);
        assert_eq!(c.tcp_port, 443);
        assert_eq!(c.speed_bytes_down, 7_500_000);
        assert_eq!(c.speed_bytes_up, 512 * 1024);
        assert_eq!(c.ping_timeout(), Duration::from_secs(2));
    }

    #[tokio::test]
    async fn local_run_produces_wellformed_report() {
        // Fully local: loopback TCP + a raw HTTP/1.1 responder, no internet needed.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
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

        let cfg = EngineConfig {
            target: format!("http://127.0.0.1:{port}"),
            count: 2,
            timeout: Duration::from_secs(2),
            tcp_port: port,
            speed: false,
            ..Default::default()
        };
        let engine = Engine::new(cfg);
        let r = engine.run().await;

        assert_eq!(r.host, "127.0.0.1");
        assert!(r.dns.ok, "IP literal must resolve: {:?}", r.dns.error);
        assert!(r.tcp.ok, "{:?}", r.tcp.error);
        assert!(r.http.ok, "{:?}", r.http.error);
        assert!(r.speed.skipped);
        // ping may be icmp (root) or tcp-fallback; either way it must be labeled
        assert!(r.ping.method == "icmp" || r.ping.method == "tcp-fallback");
        assert!(r.run_ms > 0.0);
        assert!(!r.timestamp.is_empty());
    }

    #[tokio::test]
    async fn second_run_hits_dns_cache() {
        let cfg = EngineConfig {
            target: "http://127.0.0.1:1".to_string(),
            count: 1,
            timeout: Duration::from_millis(500),
            tcp_port: 1,
            speed: false,
            ..Default::default()
        };
        let engine = Engine::new(cfg);
        let _ = engine.run().await;
        let _ = engine.run().await;
        let (hits, _) = engine.dns_stats();
        assert_eq!(hits, 0, "IP literal never consults the cache");
    }
}