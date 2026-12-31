//! Issue detection: turns a Report into ranked, machine-readable findings.
//! Pure functions — fully unit-tested, no I/O.

use crate::link::LinkKind;
use crate::path::Place;
use crate::report::{Issue, Report, SpeedReport};

pub const LATENCY_WARN_MS: f64 = 200.0;
pub const JITTER_WARN_MS: f64 = 50.0;
pub const LOSS_WARN_PCT: f64 = 5.0;
pub const DNS_WARN_MS: f64 = 500.0;

fn issue(level: &str, code: &str, message: String, advice: &str) -> Issue {
    Issue { level: level.into(), code: code.into(), message, advice: advice.into() }
}

/// Context, not a problem: the check result looks odd but is harmless.
fn info(code: &str, message: String, advice: &str) -> Issue {
    issue("info", code, message, advice)
}

pub fn warn(code: &str, message: String, advice: &str) -> Issue {
    issue("warning", code, message, advice)
}

fn err(code: &str, message: String, advice: &str) -> Issue {
    issue("error", code, message, advice)
}

/// What to do about losses or delays that come from `place`.
pub fn slow_advice(place: Place, link: Option<LinkKind>) -> Option<&'static str> {
    match place {
        Place::Local => Some(match link {
            Some(LinkKind::Wifi) => "It starts at your end: move closer to the Wi-Fi or use a cable, then restart the router.",
            Some(LinkKind::Ethernet) => "It starts at your end: try another cable or router port, then restart the router.",
            Some(LinkKind::Mobile) => "It starts at your end: find a place with better reception, or use Wi-Fi or a cable.",
            _ => "It starts at your end: check the Wi-Fi or cable, then restart the router.",
        }),
        Place::Provider => Some("Your own network is fine: restart the modem. If it stays, show your provider the history (h)."),
        Place::Target => Some("Your connection is fine: the target, or the way to it, is slow. Nothing to fix here."),
        Place::Network | Place::Dns => None,
    }
}

/// A part of the way to the target is down.
pub fn fault(place: Place, target: &str, link: Option<LinkKind>) -> Issue {
    let (code, message, advice) = match place {
        Place::Local => (
            "local_network_down",
            format!("The problem is at your end: {}", place.label(link)),
            match link {
                Some(LinkKind::Wifi) => "Your router cannot be reached: check that the Wi-Fi is connected, then restart the router.",
                Some(LinkKind::Ethernet) => "Your router cannot be reached: check that the cable is plugged in at both ends, then restart the router.",
                Some(LinkKind::Mobile) => "The mobile connection does not work: check the signal and mobile data, then reconnect.",
                _ => "Your router cannot be reached: check the Wi-Fi or cable, then restart the router.",
            },
        ),
        Place::Provider => (
            "provider_down",
            "The problem is behind your router: modem, line or provider".to_string(),
            "Your router answers, but the internet does not: restart the modem, then check your provider's outage page.",
        ),
        Place::Network => (
            "network_down",
            "Nothing on the internet answers".to_string(),
            "The router does not answer tests, so this is either your own network or the provider: try another device.",
        ),
        Place::Dns => (
            "dns_down",
            format!("The internet works, but the name {target} has no address"),
            "Check the spelling, or try another DNS resolver such as 1.1.1.1.",
        ),
        Place::Target => (
            "target_down",
            format!("The internet works, only {target} does not answer"),
            "Your connection is fine: the target is down or blocks you. Wait, or ask whoever runs it.",
        ),
    };
    err(code, message, advice)
}

pub fn is_problem(i: &Issue) -> bool {
    i.level != "info"
}

/// Judges the checks together, so that one cause gives one finding.
pub fn detect(r: &Report) -> Vec<Issue> {
    let mut v = Vec::new();

    // --- dns ---
    if !r.dns.ok {
        let e = r.dns.error.as_deref().unwrap_or("unknown");
        let what = match &r.dns.test_name {
            Some(name) => format!("DNS test lookup of {name} failed: {e}"),
            None => format!("DNS resolution failed: {e}"),
        };
        v.push(err("dns_failure", what, dns_advice(e, r.dns.test_name.is_some())));
        if r.dns.test_name.is_none() {
            // No address: ping, TCP and HTTP can only fail for the same reason.
            v.extend(speed_failure(&r.speed));
            return v;
        }
    } else if r.dns.elapsed_ms > DNS_WARN_MS {
        v.push(warn(
            "slow_dns",
            format!("DNS resolution took {:.0}ms", r.dns.elapsed_ms),
            "DNS is slow: try another resolver such as 1.1.1.1.",
        ));
    }

    // --- ping ---
    let refused = r.tcp.error.as_deref().is_some_and(is_refused);
    if r.ping.received == 0 {
        // A refused connection is an answer too.
        if !(r.tcp.ok || r.http.ok || refused) {
            v.push(err(
                "unreachable",
                format!(
                    "no response from {} to ping ({} probes, method={}), TCP or HTTP",
                    r.host, r.ping.transmitted, r.ping.method
                ),
                "Nothing answers: try another target. If that fails too, check the cable/Wi-Fi and router; if not, the target is down or blocked.",
            ));
            v.extend(speed_failure(&r.speed));
            return v;
        }
        v.push(info(
            "ping_blocked",
            format!("{} does not answer ping, but it is up", r.host),
            "Ping is probably blocked by a firewall or not permitted here: nothing to fix, but latency and loss are unknown.",
        ));
    } else {
        ping_quality(r, &mut v);
    }

    // --- tcp ---
    if !r.tcp.ok {
        let e = r.tcp.error.as_deref().unwrap_or("unknown");
        let advice = if refused {
            "The host is up but refuses this port: check that the service runs and the port number is right."
        } else {
            "The host is up but this port does not answer: a firewall probably blocks it."
        };
        v.push(err("tcp_failure", format!("TCP :{} failed: {e}", r.tcp.port), advice));
    }

    // --- http ---
    if !r.http.ok {
        // A closed port was already reported above.
        if r.tcp.ok || http_port(&r.http.url) != Some(r.tcp.port) {
            let e = r.http.error.as_deref().unwrap_or("unknown");
            v.push(err("http_failure", format!("HTTP request failed: {e}"), http_advice(e)));
        }
    } else if r.http.status >= 500 {
        v.push(err(
            "http_status",
            format!("HTTP server error {}", r.http.status),
            "The server answers but has an internal problem: this is not your network. Try later or tell its owner.",
        ));
    } else if r.http.status >= 400 {
        v.push(client_error(r));
    }

    v.extend(speed_failure(&r.speed));
    v
}

fn ping_quality(r: &Report, v: &mut Vec<Issue>) {
    let p = &r.ping;
    let lost = p.transmitted.saturating_sub(p.received);
    let message = format!("{:.1}% packet loss ({lost} of {} pings)", p.loss_pct, p.transmitted);
    // One lost ping proves nothing, whatever percentage it makes.
    if lost >= 2 && p.loss_pct >= LOSS_WARN_PCT {
        v.push(err(
            "packet_loss",
            message,
            "Packets are being lost: ping your router. Loss there means cable or Wi-Fi; otherwise it is further away.",
        ));
    } else if lost > 0 {
        v.push(warn(
            "packet_loss",
            message,
            "A little loss can be chance: only act if it continues over more pings.",
        ));
    }
    if p.avg_ms > LATENCY_WARN_MS {
        v.push(warn(
            "high_latency",
            format!("avg latency {:.0}ms exceeds {:.0}ms", p.avg_ms, LATENCY_WARN_MS),
            "Latency is high: look for heavy traffic, a VPN or a distant target.",
        ));
    }
    if p.jitter_ms > JITTER_WARN_MS {
        v.push(warn(
            "high_jitter",
            format!("jitter {:.0}ms exceeds {:.0}ms", p.jitter_ms, JITTER_WARN_MS),
            "Latency is unstable: try a wired connection or pause large transfers.",
        ));
    }
}

/// A 4xx proves that the server works. It only matters when the user asked for
/// a particular URL; many healthy hosts have no page at their bare address.
fn client_error(r: &Report) -> Issue {
    let advice = match r.http.status {
        401 | 403 | 407 => "The server works but refuses this request: a login may be needed, or it blocks automated clients.",
        404 | 410 => "The server works but has no page at this address: check the URL if you expected one.",
        429 => "The server works but limits the request rate: check less often.",
        _ => "The server works but rejects this request: check the URL.",
    };
    let asked_for_url = r.target.contains('/');
    if asked_for_url {
        warn("http_status", format!("HTTP client error {}", r.http.status), advice)
    } else {
        info("http_status", format!("web server is up, but answers HTTP {}", r.http.status), advice)
    }
}

pub fn speed_failure(s: &SpeedReport) -> Option<Issue> {
    let e = s.error.as_deref().filter(|_| !s.skipped)?;
    let advice = if e.contains("deadline") {
        "The speed test ran out of time: the connection is very slow or stalled."
    } else {
        "The speed test could not reach speed.cloudflare.com: a firewall or proxy may block it."
    };
    Some(warn("speed_failure", format!("speed test failed: {e}"), advice))
}

fn is_refused(e: &str) -> bool {
    e.to_lowercase().contains("refused")
}

/// The wording of resolver errors differs per system (Linux, macOS, Windows).
fn dns_advice(e: &str, testing_resolver: bool) -> &'static str {
    let e = e.to_lowercase();
    let unknown_name = ["not known", "no such host", "no address", "nodename nor servname"]
        .iter()
        .any(|s| e.contains(s));
    if unknown_name && !testing_resolver {
        "This name does not exist: check the spelling, or connect the VPN if it is an internal name."
    } else {
        "The DNS server does not answer properly: check the connection, then try another resolver such as 1.1.1.1."
    }
}

fn http_advice(e: &str) -> &'static str {
    let lower = e.to_lowercase();
    if lower.contains("certificate") {
        "The TLS certificate is not accepted: it may be expired or for another name, or a proxy inspects the traffic."
    } else if is_refused(e) {
        "The host is up but refuses the web port: check that the web server runs and the port is right."
    } else if lower.contains("timed out") {
        "The web server did not answer in time: it may be overloaded, or a firewall drops the request."
    } else {
        "The web request failed although the host is up: check the URL, and whether it is a web server at all."
    }
}

fn http_port(url: &str) -> Option<u16> {
    reqwest::Url::parse(url).ok()?.port_or_known_default()
}

/// Semicolon-joined human summary (parity with the Go dashboard's
/// `issue_summary` string), empty when healthy. Leaves out info findings.
pub fn summarize(issues: &[Issue]) -> String {
    issues
        .iter()
        .filter(|i| is_problem(i))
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
            network: None,
            ping: PingReport {
                method: "icmp".into(), transmitted: 4, received: 4, loss_pct: 0.0,
                min_ms: 10.0, avg_ms: 12.0, max_ms: 15.0, jitter_ms: 1.0,
                rtts_ms: vec![10.0, 12.0, 15.0, 11.0], error: None,
            },
            dns: DnsReport { ok: true, elapsed_ms: 5.0, ips: vec!["8.8.8.8".into()], cached: false, test_name: None, error: None },
            tcp: TcpReport { ok: true, port: 443, elapsed_ms: 10.0, error: None },
            http: HttpReport { ok: true, url: "https://8.8.8.8".into(), status: 200, status_text: "OK".into(), ttfb_ms: 50.0, total_ms: 50.0, error: None },
            speed: SpeedReport { skipped: true, download_mbps: 0.0, upload_mbps: 0.0, download_bytes: 0, upload_bytes: 0, error: None },
            issue_detected: false,
            issue_summary: String::new(),
            issues: vec![],
        }
    }

    #[test]
    fn local_advice_fits_the_connection_in_use() {
        let text = |link| {
            let i = fault(Place::Local, "x", link);
            format!("{} {} {}", i.message, i.advice, slow_advice(Place::Local, link).unwrap())
        };
        let (wifi, lan) = (text(Some(LinkKind::Wifi)), text(Some(LinkKind::Ethernet)));
        assert!(wifi.contains("your Wi-Fi or router") && !wifi.contains("another cable"), "{wifi}");
        assert!(lan.contains("your cable or router") && !lan.contains("Wi-Fi"), "{lan}");
        let mobile = text(Some(LinkKind::Mobile));
        assert!(mobile.contains("your mobile connection") && !mobile.contains("router"), "{mobile}");
        assert!(text(None).contains("your Wi-Fi, cable or router"));
    }

    #[test]
    fn healthy_report_has_no_issues() {
        assert!(detect(&healthy()).is_empty());
    }

    fn found(r: &Report) -> Vec<(String, String)> {
        detect(r).into_iter().map(|i| (i.level, i.code)).collect()
    }

    fn pair(level: &str, code: &str) -> (String, String) {
        (level.into(), code.into())
    }

    fn no_ping(r: &mut Report) {
        r.ping.received = 0;
        r.ping.loss_pct = 100.0;
        r.ping.avg_ms = 0.0;
    }

    fn fail_tcp(r: &mut Report, e: &str) {
        r.tcp.ok = false;
        r.tcp.error = Some(e.into());
    }

    fn fail_http(r: &mut Report, e: &str) {
        r.http.ok = false;
        r.http.status = 0;
        r.http.error = Some(e.into());
    }

    #[test]
    fn nothing_answering_is_one_unreachable_error() {
        let mut r = healthy();
        no_ping(&mut r);
        fail_tcp(&mut r, "connect timed out after 5s");
        fail_http(&mut r, "request timed out after 5s");
        assert_eq!(found(&r), [pair("error", "unreachable")]);
    }

    #[test]
    fn blocked_ping_on_a_live_host_is_only_info() {
        let mut r = healthy();
        no_ping(&mut r);
        assert_eq!(found(&r), [pair("info", "ping_blocked")]);
        assert!(summarize(&detect(&r)).is_empty());

        // HTTP alone, or a refused connection, also proves the host is up.
        fail_tcp(&mut r, "connect timed out after 5s");
        assert_eq!(found(&r), [pair("info", "ping_blocked"), pair("error", "tcp_failure")]);
        fail_tcp(&mut r, "Connection refused (os error 111)");
        fail_http(&mut r, "error sending request: Connection refused (os error 111)");
        assert_eq!(found(&r), [pair("info", "ping_blocked"), pair("error", "tcp_failure")]);
    }

    #[test]
    fn unresolvable_name_is_one_error_that_mentions_spelling() {
        let mut r = healthy();
        r.dns.ok = false;
        r.dns.error = Some("failed to lookup address information: Name or service not known".into());
        no_ping(&mut r);
        fail_tcp(&mut r, "x");
        fail_http(&mut r, "x");
        assert_eq!(found(&r), [pair("error", "dns_failure")]);
        assert!(detect(&r)[0].advice.contains("spelling"));

        r.dns.error = Some("Temporary failure in name resolution".into());
        assert!(detect(&r)[0].advice.contains("resolver"));
    }

    #[test]
    fn broken_resolver_does_not_hide_other_issues_of_an_ip_target() {
        let mut r = healthy();
        r.dns.ok = false;
        r.dns.test_name = Some("example.com".into());
        r.dns.error = Some("Name or service not known".into());
        r.http.status = 503;
        assert_eq!(found(&r), [pair("error", "dns_failure"), pair("error", "http_status")]);
        assert!(!detect(&r)[0].advice.contains("spelling"));
    }

    #[test]
    fn slow_dns_stays_reported_while_cached() {
        let mut r = healthy();
        r.dns.elapsed_ms = 900.0;
        r.dns.cached = true;
        assert_eq!(found(&r), [pair("warning", "slow_dns")]);
    }

    #[test]
    fn loss_needs_more_than_one_lost_ping_to_be_an_error() {
        let mut r = healthy();
        for (sent, received, level) in [(4, 3, "warning"), (4, 2, "error"), (60, 57, "error"), (60, 58, "warning")] {
            r.ping.transmitted = sent;
            r.ping.received = received;
            r.ping.loss_pct = (sent - received) as f64 * 100.0 / sent as f64;
            assert_eq!(found(&r), [pair(level, "packet_loss")], "{received}/{sent}");
        }
    }

    #[test]
    fn http_failure_is_separate_unless_its_port_is_closed() {
        let mut r = healthy();
        fail_http(&mut r, "error sending request: invalid peer certificate: Expired");
        assert_eq!(found(&r), [pair("error", "http_failure")]);
        assert!(detect(&r)[0].advice.contains("certificate"));

        fail_tcp(&mut r, "connect timed out after 5s");
        assert_eq!(found(&r), [pair("error", "tcp_failure")]);
        r.http.url = "http://8.8.8.8:8080".into();
        assert_eq!(found(&r), [pair("error", "tcp_failure"), pair("error", "http_failure")]);
    }

    #[test]
    fn failed_speed_test_is_reported_but_a_skipped_one_is_not() {
        let mut r = healthy();
        r.speed.error = Some("skipped".into());
        assert!(detect(&r).is_empty());
        r.speed.skipped = false;
        assert_eq!(found(&r), [pair("warning", "speed_failure")]);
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
        assert_eq!(found(&r), [pair("info", "http_status")]);
        r.target = "https://8.8.8.8/page".into();
        assert_eq!(found(&r), [pair("warning", "http_status")]);
        r.http.status = 503;
        assert_eq!(found(&r), [pair("error", "http_status")]);
    }

    #[test]
    fn summary_joins_messages() {
        let issues = vec![
            warn("a", "first".into(), ""),
            info("i", "context".into(), ""),
            err("b", "second".into(), ""),
        ];
        assert_eq!(summarize(&issues), "first; second");
        assert!(summarize(&[]).is_empty());
    }
}