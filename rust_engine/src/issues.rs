//! Issue detection: turns a Report into ranked, machine-readable findings.
//! Pure functions — fully unit-tested, no I/O.

use crate::report::{Issue, Report};

pub const LATENCY_WARN_MS: f64 = 200.0;
pub const JITTER_WARN_MS: f64 = 50.0;
pub const LOSS_WARN_PCT: f64 = 5.0;
pub const DNS_WARN_MS: f64 = 500.0;

fn warn(code: &str, message: String) -> Issue {
    Issue { level: "warning".into(), code: code.into(), message }
}

fn err(code: &str, message: String) -> Issue {
    Issue { level: "error".into(), code: code.into(), message }
}

pub fn detect(r: &Report) -> Vec<Issue> {
    let mut v = Vec::new();

    // --- ping ---
    if r.ping.received == 0 {
        v.push(err(
            "unreachable",
            format!(
                "no response from {} ({} probes, method={})",
                r.host, r.ping.transmitted, r.ping.method
            ),
        ));
    } else {
        if r.ping.loss_pct >= LOSS_WARN_PCT {
            v.push(err("packet_loss", format!("{:.1}% packet loss", r.ping.loss_pct)));
        } else if r.ping.loss_pct > 0.0 {
            v.push(warn("packet_loss", format!("{:.1}% packet loss", r.ping.loss_pct)));
        }
        if r.ping.avg_ms > LATENCY_WARN_MS {
            v.push(warn(
                "high_latency",
                format!("avg latency {:.0}ms exceeds {:.0}ms", r.ping.avg_ms, LATENCY_WARN_MS),
            ));
        }
        if r.ping.jitter_ms > JITTER_WARN_MS {
            v.push(warn(
                "high_jitter",
                format!("jitter {:.0}ms exceeds {:.0}ms", r.ping.jitter_ms, JITTER_WARN_MS),
            ));
        }
    }

    // --- dns ---
    if !r.dns.ok {
        v.push(err(
            "dns_failure",
            format!("DNS resolution failed: {}", r.dns.error.as_deref().unwrap_or("unknown")),
        ));
    } else if r.dns.elapsed_ms > DNS_WARN_MS && !r.dns.cached {
        v.push(warn("slow_dns", format!("DNS resolution took {:.0}ms", r.dns.elapsed_ms)));
    }

    // --- tcp ---
    if !r.tcp.ok {
        v.push(err(
            "tcp_failure",
            format!("TCP :{} failed: {}", r.tcp.port, r.tcp.error.as_deref().unwrap_or("unknown")),
        ));
    }

    // --- http ---
    if !r.http.ok {
        v.push(err(
            "http_failure",
            format!("HTTP request failed: {}", r.http.error.as_deref().unwrap_or("unknown")),
        ));
    } else if r.http.status >= 500 {
        v.push(err("http_status", format!("HTTP server error {}", r.http.status)));
    } else if r.http.status >= 400 {
        v.push(warn("http_status", format!("HTTP client error {}", r.http.status)));
    }

    v
}

/// Semicolon-joined human summary (parity with the Go dashboard's
/// `issue_summary` string), empty when healthy.
pub fn summarize(issues: &[Issue]) -> String {
    issues
        .iter()
        .map(|i| i.message.clone())
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::*;

    fn healthy() -> Report {
        Report {
            timestamp: "t".into(),
            target: "8.8.8.8".into(),
            host: "8.8.8.8".into(),
            run_ms: 100.0,
            ping: PingReport {
                method: "icmp".into(), transmitted: 4, received: 4, loss_pct: 0.0,
                min_ms: 10.0, avg_ms: 12.0, max_ms: 15.0, jitter_ms: 1.0,
                rtts_ms: vec![10.0, 12.0, 15.0, 11.0], error: None,
            },
            dns: DnsReport { ok: true, elapsed_ms: 5.0, ips: vec!["8.8.8.8".into()], cached: false, error: None },
            tcp: TcpReport { ok: true, port: 443, elapsed_ms: 10.0, error: None },
            http: HttpReport { ok: true, url: "https://8.8.8.8".into(), status: 200, status_text: "OK".into(), ttfb_ms: 50.0, total_ms: 50.0, error: None },
            speed: SpeedReport { skipped: true, download_mbps: 0.0, upload_mbps: 0.0, download_bytes: 0, upload_bytes: 0, error: None },
            issue_detected: false,
            issue_summary: String::new(),
            issues: vec![],
        }
    }

    #[test]
    fn healthy_report_has_no_issues() {
        assert!(detect(&healthy()).is_empty());
    }

    #[test]
    fn total_loss_is_unreachable_error() {
        let mut r = healthy();
        r.ping.received = 0;
        r.ping.loss_pct = 100.0;
        r.ping.avg_ms = 0.0;
        let issues = detect(&r);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "unreachable");
        assert_eq!(issues[0].level, "error");
    }

    #[test]
    fn partial_loss_warns_under_five_percent() {
        let mut r = healthy();
        r.ping.received = 3;
        r.ping.loss_pct = 25.0;
        let issues = detect(&r);
        assert_eq!(issues[0].code, "packet_loss");
        assert_eq!(issues[0].level, "error"); // >= 5% is an error
    }

    #[test]
    fn high_latency_and_jitter_warn() {
        let mut r = healthy();
        r.ping.avg_ms = 350.0;
        r.ping.jitter_ms = 90.0;
        let issues = detect(&r);
        assert!(issues.iter().any(|i| i.code == "high_latency"));
        assert!(issues.iter().any(|i| i.code == "high_jitter"));
    }

    #[test]
    fn http_status_classes() {
        let mut r = healthy();
        r.http.status = 404;
        r.http.status_text = "Not Found".into();
        assert_eq!(detect(&r)[0].code, "http_status");
        assert_eq!(detect(&r)[0].level, "warning");

        r.http.status = 503;
        assert_eq!(detect(&r)[0].level, "error");
    }

    #[test]
    fn summary_joins_messages() {
        let issues = vec![
            warn("a", "first".into()),
            err("b", "second".into()),
        ];
        assert_eq!(summarize(&issues), "first; second");
        assert!(summarize(&[]).is_empty());
    }
}