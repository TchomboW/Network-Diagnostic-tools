//! network_tool — CLI entry point.
//!
//! Modes: single diagnostic run (default), watch loop (--watch/--duration),
//! TUI (--tui), web dashboard (--web), benchmark (--bench N).

use clap::Parser;
use network_tool::{
    config::parse_duration,
    engine::EngineConfig,
    history, issues, path,
    report::Report,
};
use std::process::exit;
use std::time::{Duration, Instant};

#[derive(Parser, Debug)]
#[command(
    name = "network_tool",
    version,
    about = "Fast, portable network diagnostics — ICMP ping, DNS, TCP, HTTP TTFB and speed test with CLI, TUI and web dashboard",
    after_help = "Examples:\n  network_tool                          one-shot run against 8.8.8.8\n  network_tool -t example.com --json    machine-readable output\n  network_tool --watch -i 10s           keep monitoring every 10s\n  network_tool --tui                    interactive dashboard\n  network_tool --web --port 8080        browser dashboard\n  network_tool --history 7d             outages recorded by --tui\n  network_tool --bench 20               timing benchmark\n\nExit codes: 0 = clean, 2 = issues detected (single run), 1 = usage error.\nPing uses raw ICMP when the OS permits; otherwise a labeled TCP-connect\nfallback (real RTT, unlike the old UDP probe). On Windows/Linux run as\nAdministrator (or with CAP_NET_RAW) for true ICMP."
)]
struct Cli {
    /// Target host to monitor (IP, hostname, or URL)
    #[arg(short, long, default_value = "8.8.8.8")]
    target: String,
    /// Monitoring interval for watch mode (e.g. 5s, 1m)
    #[arg(short, long, default_value = "5s")]
    interval: String,
    /// Stop after this duration in watch mode (0 = infinite)
    #[arg(short, long, default_value = "0s")]
    duration: String,
    /// Keep running forever (watch mode, ignores --duration)
    #[arg(long)]
    watch: bool,
    /// Ping probes per run
    #[arg(short, long, default_value = "4")]
    count: u32,
    /// Web dashboard mode
    #[arg(long)]
    web: bool,
    /// Web dashboard port
    #[arg(long, default_value = "8080")]
    port: u16,
    /// Interactive TUI dashboard
    #[arg(long)]
    tui: bool,
    /// JSON output (single run: one pretty object; watch: NDJSON lines)
    #[arg(long)]
    json: bool,
    /// Verbose: per-probe RTTs, cache stats, error details
    #[arg(short, long)]
    verbose: bool,
    /// Skip the bandwidth (speed) test
    #[arg(long)]
    no_speed: bool,
    /// How often the TUI repeats the speed test (e.g. 1m, 5m)
    #[arg(long, default_value = "5m")]
    speed_interval: String,
    /// Speed test download size in bytes
    #[arg(long, default_value = "7500000")]
    speed_bytes: u64,
    /// Per-check timeout (e.g. 5s)
    #[arg(long, default_value = "5s")]
    timeout: String,
    /// TCP probe port
    #[arg(long, default_value = "443")]
    tcp_port: u16,
    /// Show recorded outages and exit (e.g. --history 7d; default: 24h)
    #[arg(long, value_name = "PERIOD", num_args = 0..=1, default_missing_value = "24h")]
    history: Option<String>,
    /// Do not record outages while --tui is open
    #[arg(long)]
    no_history: bool,
    /// Run N full diagnostics and print timing statistics
    #[arg(long)]
    bench: Option<u32>,
}

fn fail(msg: &str) -> ! {
    eprintln!("Error: {msg}");
    exit(1);
}

fn req_dur(raw: &str, flag: &str) -> Duration {
    parse_duration(raw).unwrap_or_else(|| fail(&format!("invalid {flag} '{raw}' (try 5s, 500ms, 1m, 90)")))
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();

    let interval = req_dur(&cli.interval, "--interval");
    let duration = req_dur(&cli.duration, "--duration");
    let timeout = req_dur(&cli.timeout, "--timeout");
    let speed_interval = req_dur(&cli.speed_interval, "--speed-interval");
    if cli.count == 0 {
        fail("--count must be >= 1");
    }

    let cfg = EngineConfig {
        target: cli.target.clone(),
        count: cli.count,
        timeout,
        tcp_port: cli.tcp_port,
        speed: !cli.no_speed,
        speed_bytes_down: cli.speed_bytes,
        speed_bytes_up: 512 * 1024,
        dns_ttl: Duration::from_secs(60),
    };

    // ---- outage history ----
    if let Some(period) = &cli.history {
        show_history(req_dur(period, "--history"));
        exit(0);
    }

    // ---- benchmark mode ----
    if let Some(n) = cli.bench {
        network_tool::bench::run(cfg, n).await;
        exit(0);
    }

    // ---- web dashboard ----
    if cli.web {
        let addr = format!("0.0.0.0:{}", cli.port);
        let listener = match tokio::net::TcpListener::bind(&addr).await {
            Ok(l) => l,
            Err(e) => fail(&format!("cannot bind {addr}: {e}")),
        };
        if let Err(e) = network_tool::web::serve(listener, cfg, interval).await {
            fail(&format!("web server: {e}"));
        }
        exit(0);
    }

    // ---- TUI ----
    if cli.tui {
        let history_file = history::default_file().filter(|_| !cli.no_history);
        if let Err(e) = network_tool::tui::run(cfg, interval, speed_interval, history_file).await {
            fail(&format!("tui: {e}"));
        }
        exit(0);
    }

    // ---- CLI: single run or watch ----
    let engine = network_tool::engine::Engine::new(cfg.clone());
    let watch = cli.watch || !duration.is_zero();

    if !cli.json {
        println!("=== Network Diagnostic Tool v{} (Rust) ===", env!("CARGO_PKG_VERSION"));
        println!(
            "Target: {}   Probes: {}   Timeout: {:?}   Speed test: {}",
            cli.target,
            cli.count,
            cfg.timeout,
            if cli.no_speed { "off" } else { "on" }
        );
        println!(
            "Platform: {}/{}   Mode: {}",
            std::env::consts::OS,
            std::env::consts::ARCH,
            if watch {
                format!("watch every {interval:?}")
            } else {
                "single run".into()
            }
        );
        println!();
    }

    if !watch {
        // First and on its own: the speed test would slow the pings down.
        if !cli.json {
            print_path(&path::Prober::new(engine.clone()).sample().await, &engine.config().target);
        }
        let r = engine.run().await;
        if cli.json {
            println!("{}", serde_json::to_string_pretty(&r).unwrap_or_else(|_| "{}".into()));
        } else {
            print_report(&r, 1, cli.verbose);
        }
        exit(if r.issue_detected { 2 } else { 0 });
    }

    // watch loop
    let start = Instant::now();
    let mut run_count = 0u64;
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ctrlc = std::pin::pin!(tokio::signal::ctrl_c());

    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = &mut ctrlc => {
                if !cli.json { println!("\nInterrupted — shutting down."); }
                break;
            }
        }
        if !duration.is_zero() && start.elapsed() >= duration {
            if !cli.json {
                println!("\nDuration {:?} reached — exiting.", duration);
            }
            break;
        }
        run_count += 1;
        let r = engine.run().await;
        if cli.json {
            // NDJSON: one compact object per line
            println!("{}", serde_json::to_string(&r).unwrap_or_else(|_| "{}".into()));
        } else {
            print_report(&r, run_count, cli.verbose);
        }
    }
    exit(0);
}

fn show_history(period: Duration) {
    let Some(file) = history::default_file() else { fail("no home directory to keep a history in") };
    let since = network_tool::report::unix_now() - period.as_secs() as i64;
    let records = history::load(&file, since)
        .unwrap_or_else(|e| fail(&format!("cannot read {}: {e}", file.display())));
    println!("=== Outage history, last {} ===", history::span(period.as_secs() as i64));
    for line in history::summary(&records, since, 50) {
        println!("{line}");
    }
    println!("\nRecorded while --tui is open, in {}", file.display());
}

/// "[PATH ] router 1 ms > internet 3 ms > target 9 ms"
fn print_path(s: &path::Sample, target: &str) {
    let hop = |name: &str, reach: path::Reach| match reach {
        path::Reach::Ping(ms) | path::Reach::Alive(ms) => format!("{name} {ms:.1} ms"),
        path::Reach::Down => format!("{name} DOWN"),
        path::Reach::Unknown => format!("{name} ?"),
    };
    let router = if s.connected { s.router } else { path::Reach::Down };
    println!(
        "[PATH ] {} > {} > {}",
        hop("router", router),
        hop("internet", s.internet),
        hop("target", s.target)
    );
    if let Some(place) = path::locate(s) {
        let i = issues::fault(place, target, s.link);
        println!("        {}. {}", i.message, i.advice);
    }
    println!();
}

fn print_report(r: &Report, run: u64, verbose: bool) {
    println!("--- Run #{run} ({}) ---", r.timestamp);

    match &r.network {
        Some(n) => println!("[NET  ] {n}"),
        None => println!("[NET  ] no connection found"),
    }

    let p = &r.ping;
    if p.received > 0 {
        println!(
            "[PING ] {}/{} probes, {:.1}% loss | min {:.1} / avg {:.1} / max {:.1} ms | jitter {:.1} ms ({})",
            p.received, p.transmitted, p.loss_pct, p.min_ms, p.avg_ms, p.max_ms, p.jitter_ms, p.method
        );
    } else {
        println!(
            "[PING ] {}/{} probes, {:.0}% loss — no response ({})",
            p.received, p.transmitted, p.loss_pct, p.method
        );
    }
    if verbose && !p.rtts_ms.is_empty() {
        println!("        rtts: {:?} ms", p.rtts_ms);
    }

    let d = &r.dns;
    if let (true, Some(name)) = (d.ok, &d.test_name) {
        println!("[DNS  ] resolver OK: {name} in {:.1} ms{} (target is an IP)", d.elapsed_ms, if d.cached { " (cached)" } else { "" });
    } else if d.ok {
        println!(
            "[DNS  ] {} in {:.1} ms{} -> {}",
            r.host,
            d.elapsed_ms,
            if d.cached { " (cached)" } else { "" },
            d.ips.join(", ")
        );
    } else {
        println!("[DNS  ] FAIL after {:.1} ms: {}", d.elapsed_ms, d.error.as_deref().unwrap_or("-"));
    }

    let t = &r.tcp;
    if t.ok {
        println!("[TCP  ] :{} OK in {:.1} ms", t.port, t.elapsed_ms);
    } else {
        println!("[TCP  ] :{} FAIL: {}", t.port, t.error.as_deref().unwrap_or("-"));
    }

    let h = &r.http;
    if h.ok {
        println!("[HTTP ] {} {} — TTFB {:.1} ms ({})", h.status, h.status_text, h.ttfb_ms, h.url);
    } else {
        println!("[HTTP ] FAIL: {} ({})", h.error.as_deref().unwrap_or("-"), h.url);
    }

    let s = &r.speed;
    if s.skipped {
        println!("[SPEED] skipped");
    } else if s.error.is_some() && s.download_mbps == 0.0 && s.upload_mbps == 0.0 {
        println!("[SPEED] FAIL: {}", s.error.as_deref().unwrap_or("-"));
    } else {
        println!(
            "[SPEED] down {:.2} Mbps / up {:.2} Mbps{}",
            s.download_mbps,
            s.upload_mbps,
            s.error.as_ref().map(|e| format!(" (partial: {e})")).unwrap_or_default()
        );
    }

    if r.issue_detected {
        let count = r.issues.iter().filter(|i| network_tool::issues::is_problem(i)).count();
        println!("[CHECK] {count} issue(s): {}", r.issue_summary);
    } else {
        println!("[CHECK] no issues detected");
    }
    for i in &r.issues {
        if verbose {
            println!("        [{}] {} -> {}", i.level.to_uppercase(), i.message, i.advice);
        } else if i.level == "info" {
            println!("        note: {}", i.message);
        }
    }
    println!("        total {:.2} s wall (checks ran in parallel)", r.run_ms / 1000.0);
    println!();
}