//! Report schema — the JSON contract of the tool.
//!
//! `Report` is the full nested structure; `FlatMetrics` is the legacy shape
//! served by `/api/metrics` for compatibility with the original web dashboard.

use crate::link::Link;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PingReport {
    /// "icmp" | "tcp-fallback" | "none"
    pub method: String,
    pub transmitted: u32,
    pub received: u32,
    pub loss_pct: f64,
    pub min_ms: f64,
    pub avg_ms: f64,
    pub max_ms: f64,
    /// Mean absolute difference between consecutive RTTs (RFC 3550 style).
    pub jitter_ms: f64,
    pub rtts_ms: Vec<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DnsReport {
    pub ok: bool,
    pub elapsed_ms: f64,
    pub ips: Vec<String>,
    /// Answered from the cache; `elapsed_ms` is then the last real lookup.
    pub cached: bool,
    /// Set when the target is an IP address, so another name was looked up to
    /// test the resolver. `ok`, `elapsed_ms` and `error` describe that lookup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TcpReport {
    pub ok: bool,
    pub port: u16,
    pub elapsed_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HttpReport {
    pub ok: bool,
    pub url: String,
    pub status: u16,
    pub status_text: String,
    /// Time from request start until response headers arrive.
    pub ttfb_ms: f64,
    pub total_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SpeedReport {
    pub skipped: bool,
    pub download_mbps: f64,
    pub upload_mbps: f64,
    pub download_bytes: u64,
    pub upload_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Issue {
    /// "info" | "warning" | "error". Info is context, not a problem: it does
    /// not set `issue_detected`.
    pub level: String,
    /// Stable machine-readable code, e.g. "packet_loss".
    pub code: String,
    pub message: String,
    /// What to do about it.
    #[serde(default)]
    pub advice: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Report {
    pub timestamp: String,
    /// Target exactly as the user provided it.
    pub target: String,
    /// Normalized host used for probing (scheme/path/port stripped).
    pub host: String,
    /// Wall time of the whole parallel run, milliseconds.
    pub run_ms: f64,
    /// The connection in use (Wi-Fi, Ethernet, ...); `None` if there is none.
    #[serde(default)]
    pub network: Option<Link>,
    pub ping: PingReport,
    pub dns: DnsReport,
    pub tcp: TcpReport,
    pub http: HttpReport,
    pub speed: SpeedReport,
    pub issue_detected: bool,
    pub issue_summary: String,
    pub issues: Vec<Issue>,
}

/// Legacy flat metrics shape (matches the Go dashboard's `/api/metrics` JSON).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FlatMetrics {
    pub latency: f64,
    pub jitter: f64,
    pub loss: f64,
    pub tcp: f64,
    pub dns: f64,
    pub http: f64,
    pub download_speed: f64,
    pub upload_speed: f64,
    pub issue_detected: bool,
    pub issue_summary: String,
}

impl Report {
    pub fn flat(&self) -> FlatMetrics {
        FlatMetrics {
            latency: self.ping.avg_ms,
            jitter: self.ping.jitter_ms,
            loss: self.ping.loss_pct,
            tcp: if self.tcp.ok { self.tcp.elapsed_ms } else { 0.0 },
            dns: self.dns.elapsed_ms,
            http: if self.http.ok { self.http.ttfb_ms } else { 0.0 },
            download_speed: self.speed.download_mbps,
            upload_speed: self.speed.upload_mbps,
            issue_detected: self.issue_detected,
            issue_summary: self.issue_summary.clone(),
        }
    }
}

/// Round to 2 decimals for stable, readable JSON output.
pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Current UTC time as RFC 3339 (e.g. "2026-12-08T12:34:56Z").
///
/// Implemented without a date/time dependency: civil-from-days algorithm
/// (Howard Hinnant), unit-tested below.
pub fn utc_now_rfc3339() -> String {
    rfc3339_from_unix(unix_now())
}

pub fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn rfc3339_from_unix(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let (y, mo, d) = civil_from_days(days);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// Days since 1970-01-01 -> (year, month, day). Hinnant's civil_from_days.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_formats_correctly() {
        assert_eq!(rfc3339_from_unix(0), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn known_dates() {
        // 2026-12-08T00:00:00Z = 1796688000? compute via the same algorithm
        // backwards-compat: 2000-01-01 is 10957 days after epoch.
        assert_eq!(rfc3339_from_unix(10957 * 86400), "2000-01-01T00:00:00Z");
        assert_eq!(rfc3339_from_unix(10958 * 86400), "2000-01-02T00:00:00Z");
        // leap day 2024-02-29 and the day after it
        let leap = 1_709_164_800; // 2024-02-29T00:00:00Z
        assert_eq!(rfc3339_from_unix(leap), "2024-02-29T00:00:00Z");
        assert_eq!(rfc3339_from_unix(leap + 86_400), "2024-03-01T00:00:00Z");
    }

    #[test]
    fn now_is_well_formed() {
        let s = utc_now_rfc3339();
        assert_eq!(s.len(), 20);
        assert!(s.ends_with('Z'));
        assert_eq!(s.chars().filter(|c| *c == '-').count(), 2);
    }

    #[test]
    fn flat_metrics_mapping() {
        let r = Report {
            timestamp: "t".into(),
            target: "8.8.8.8".into(),
            host: "8.8.8.8".into(),
            run_ms: 1.0,
            network: None,
            ping: PingReport {
                method: "icmp".into(),
                transmitted: 4,
                received: 3,
                loss_pct: 25.0,
                min_ms: 1.0,
                avg_ms: 2.0,
                max_ms: 3.0,
                jitter_ms: 0.5,
                rtts_ms: vec![1.0, 3.0, 2.0],
                error: None,
            },
            dns: DnsReport { ok: true, elapsed_ms: 5.0, ips: vec!["1.1.1.1".into()], cached: false, test_name: None, error: None },
            tcp: TcpReport { ok: true, port: 443, elapsed_ms: 10.0, error: None },
            http: HttpReport { ok: true, url: "https://x".into(), status: 200, status_text: "OK".into(), ttfb_ms: 20.0, total_ms: 20.0, error: None },
            speed: SpeedReport { skipped: true, download_mbps: 0.0, upload_mbps: 0.0, download_bytes: 0, upload_bytes: 0, error: None },
            issue_detected: false,
            issue_summary: String::new(),
            issues: vec![],
        };
        let f = r.flat();
        assert_eq!(f.latency, 2.0);
        assert_eq!(f.loss, 25.0);
        assert_eq!(f.dns, 5.0);
        assert_eq!(f.download_speed, 0.0);
        assert!(!f.issue_detected);
    }
}