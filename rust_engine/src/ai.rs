//! "Ask AI": turns the results into a short question for an AI chat, opened in
//! the user's own browser. Needs no account, key or local model.
//!
//! The question holds measurements and findings only. Host names, addresses,
//! URLs and raw error texts (which contain them) are left out, because the
//! question goes to a third party.

use crate::report::{Issue, Report};
use std::process::{Command, Stdio};

/// Google AI Mode with the question filled in.
const AI_URL: &str = "https://www.google.com/search?udm=50";

/// `issues` are the ones shown to the user; `speed` is (down, up) in Mbps.
pub fn question(r: &Report, issues: &[Issue], speed: Option<(f64, f64)>) -> String {
    let p = &r.ping;
    let mut facts = vec![if p.received > 0 {
        format!(
            "ping {:.0} ms, jitter {:.0} ms, {} of {} pings lost",
            p.avg_ms, p.jitter_ms, p.transmitted.saturating_sub(p.received), p.transmitted
        )
    } else {
        "no ping reply".into()
    }];
    facts.push(match r.dns.ok {
        true => format!("DNS OK ({:.0} ms)", r.dns.elapsed_ms),
        false => format!("DNS failed{}", kind(&r.dns.error)),
    });
    facts.push(match r.tcp.ok {
        true => format!("TCP port {} open", r.tcp.port),
        false => format!("TCP port {} failed{}", r.tcp.port, kind(&r.tcp.error)),
    });
    facts.push(match r.http.ok {
        true => format!("HTTP status {} in {:.0} ms", r.http.status, r.http.ttfb_ms),
        false => format!("HTTP failed{}", kind(&r.http.error)),
    });
    if let Some((down, up)) = speed {
        facts.push(format!("speed {down:.0} Mbps down, {up:.0} Mbps up"));
    }
    // Codes, not messages: messages can name the target.
    let found: Vec<String> = issues.iter().map(|i| i.code.replace('_', " ")).collect();
    let found = if found.is_empty() { "none".into() } else { found.join(", ") };
    format!(
        "I checked a network connection to one server. Results: {}. Findings of the tool: {found}. \
         What is the most likely cause, and what should I do? Answer in 3 short sentences.",
        facts.join("; ")
    )
}

/// The kind of failure, without the names an error text may contain.
fn kind(error: &Option<String>) -> &'static str {
    let e = error.as_deref().unwrap_or("").to_lowercase();
    if e.contains("certificate") {
        " (certificate not accepted)"
    } else if e.contains("refused") {
        " (connection refused)"
    } else if e.contains("reset") {
        " (connection reset)"
    } else if e.contains("timed out") {
        " (timeout)"
    } else if e.contains("not known") || e.contains("no such host") || e.contains("nodename") {
        " (unknown name)"
    } else {
        ""
    }
}

pub fn url(question: &str) -> String {
    reqwest::Url::parse_with_params(AI_URL, [("q", question)]).map(String::from).unwrap_or_default()
}

/// False over SSH or without a desktop, where no browser can appear.
fn has_browser() -> bool {
    let set = |name| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    let desktop = !cfg!(target_os = "linux") || set("DISPLAY") || set("WAYLAND_DISPLAY");
    desktop && !set("SSH_CONNECTION")
}

/// Opens `url` in the default browser; false when that is not possible.
pub fn open_browser(url: &str) -> bool {
    if !has_browser() {
        return false;
    }
    let mut command = if cfg!(target_os = "windows") {
        // Not `cmd /c start`: that would interpret the & in the URL.
        let mut c = Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else if cfg!(target_os = "macos") {
        Command::new("open")
    } else {
        Command::new("xdg-open")
    };
    // Any output would garble the dashboard.
    let child =
        command.arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    match child {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
            true
        }
        Err(_) => false,
    }
}

/// Terminal sequence (OSC 52) that copies `text`, also over SSH. Terminals
/// without support ignore it.
pub fn clipboard_sequence(text: &str) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    format!("\x1b]52;c;{}\x07", STANDARD.encode(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::issues::detect;
    use crate::report::*;

    #[test]
    fn question_has_the_results_but_never_names_the_target() {
        let host = "secret.corp.example";
        let url = format!("https://{host}/x");
        let e = |s: &str| Some(format!("{url} 10.1.2.3 {host}: {s}"));
        let mut r = Report {
            timestamp: "t".into(), target: url.clone(), host: host.into(), run_ms: 1.0,
            ping: PingReport {
                method: "icmp".into(), transmitted: 4, received: 0, loss_pct: 100.0, min_ms: 0.0,
                avg_ms: 0.0, max_ms: 0.0, jitter_ms: 0.0, rtts_ms: vec![], error: None,
            },
            dns: DnsReport { ok: true, elapsed_ms: 5.0, ips: vec!["10.1.2.3".into()], cached: false, test_name: None, error: None },
            tcp: TcpReport { ok: true, port: 443, elapsed_ms: 1.0, error: None },
            http: HttpReport { ok: false, url: url.clone(), status: 0, status_text: String::new(), ttfb_ms: 0.0, total_ms: 0.0, error: e("invalid peer certificate") },
            speed: SpeedReport { skipped: true, download_mbps: 0.0, upload_mbps: 0.0, download_bytes: 0, upload_bytes: 0, error: None },
            issue_detected: true, issue_summary: String::new(), issues: vec![],
        };
        let safe = |q: &str| assert!(!q.contains("secret") && !q.contains("10.1.2.3"), "{q}");

        let q = question(&r, &detect(&r), Some((50.0, 10.0)));
        safe(&q);
        for part in ["no ping reply", "certificate not accepted", "ping blocked, http failure", "50 Mbps down"] {
            assert!(q.contains(part), "{part}: {q}");
        }

        r.dns.ok = false;
        r.dns.error = e("Name or service not known");
        r.tcp.ok = false;
        r.tcp.error = e("x");
        let q = question(&r, &detect(&r), None);
        safe(&q);
        assert!(q.contains("DNS failed (unknown name)") && q.contains("dns failure"), "{q}");
    }

    #[test]
    fn url_escapes_the_question() {
        let u = url("a & b? 5%");
        let parsed = reqwest::Url::parse(&u).unwrap();
        assert!(u.starts_with("https://www.google.com/search?udm=50&q="));
        assert_eq!(parsed.query_pairs().last().unwrap().1, "a & b? 5%");
    }

    #[test]
    fn clipboard_sequence_is_osc52() {
        assert_eq!(clipboard_sequence("hi"), "\x1b]52;c;aGk=\x07");
    }
}
