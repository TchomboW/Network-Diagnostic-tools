//! Interactive TUI dashboard (the feature the Go README promised but never
//! shipped): live ping/DNS/TCP/HTTP/speed panels, latency sparkline, issue
//! log, pause and run-now controls. Built on ratatui + crossterm.
//!
//! Keys: q = quit, p = pause/resume, r = run now.

use crate::{
    engine::{Engine, EngineConfig},
    issues::{JITTER_WARN_MS, LATENCY_WARN_MS, LOSS_WARN_PCT},
    report::Report,
};
use ratatui::{
    crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind},
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Stylize},
    symbols::border,
    text::{Line, Span},
    widgets::{Block, Paragraph, Sparkline, Wrap},
    Frame, Terminal,
};
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

const HISTORY_CAP: usize = 120;
const LOG_CAP: usize = 40;

#[derive(Default)]
struct TuiState {
    latest: Option<Report>,
    avg_history: Vec<u64>,
    loss_history: Vec<u64>,
    down_history: Vec<u64>,
    up_history: Vec<u64>,
    paused: bool,
    running: bool,
    should_quit: bool,
    logs: VecDeque<String>,
}

impl TuiState {
    fn update(&mut self, r: Report) {
        self.running = false;
        if let Some(last) = self.logs.back() {
            if last == &r.issue_summary && r.issue_summary.is_empty() {
                // avoid spamming identical empty summaries
            }
        }
        self.logs.push_back(format!(
            "{} {} run {:.0}ms{}",
            r.timestamp,
            r.host,
            r.run_ms,
            if r.issue_detected {
                format!(" — {}", r.issue_summary)
            } else {
                String::new()
            }
        ));
        while self.logs.len() > LOG_CAP {
            self.logs.pop_front();
        }
        self.avg_history.push(r.ping.avg_ms as u64);
        self.loss_history.push(r.ping.loss_pct as u64);
        self.down_history.push(r.speed.download_mbps as u64);
        self.up_history.push(r.speed.upload_mbps as u64);
        for v in [
            &mut self.avg_history,
            &mut self.loss_history,
            &mut self.down_history,
            &mut self.up_history,
        ] {
            while v.len() > HISTORY_CAP {
                v.remove(0);
            }
        }
        self.latest = Some(r);
    }

    fn log(&mut self, msg: &str) {
        self.logs.push_back(msg.to_string());
        while self.logs.len() > LOG_CAP {
            self.logs.pop_front();
        }
    }
}

pub async fn run(cfg: EngineConfig, interval: Duration) -> io::Result<()> {
    let engine = Arc::new(Engine::new(cfg));
    let paused = Arc::new(AtomicBool::new(false));

    let (report_tx, mut report_rx) = mpsc::channel::<Report>(32);
    let (manual_tx, mut manual_rx) = mpsc::channel::<()>(8);
    let (key_tx, mut key_rx) = mpsc::channel::<KeyEvent>(32);

    // Producer: runs diagnostics on interval and on manual trigger.
    {
        let engine = engine.clone();
        let paused = paused.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {}
                    _ = manual_rx.recv() => {}
                }
                if paused.load(Ordering::Relaxed) {
                    continue;
                }
                let rep = engine.run().await;
                if report_tx.send(rep).await.is_err() {
                    break;
                }
            }
        });
    }

    // Key reader: blocking crossterm polling off the async runtime.
    tokio::spawn(async move {
        loop {
            let ev = tokio::task::spawn_blocking(|| {
                if event::poll(Duration::from_millis(150)).unwrap_or(false) {
                    event::read().ok()
                } else {
                    None
                }
            })
            .await;
            match ev {
                Ok(Some(Event::Key(k))) if k.kind == KeyEventKind::Press => {
                    if key_tx.send(k).await.is_err() {
                        break;
                    }
                }
                Ok(Some(Event::Resize(_, _))) => {}
                _ => {}
            }
        }
    });

    let mut terminal = ratatui::init();
    let mut state = TuiState::default();
    state.log("monitoring started — q quit, p pause, r run now");

    let result = event_loop(&mut terminal, &mut state, &mut report_rx, &mut key_rx, &manual_tx, &paused).await;

    ratatui::restore();
    result
}

#[allow(clippy::too_many_arguments)]
async fn event_loop(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>,
    state: &mut TuiState,
    report_rx: &mut mpsc::Receiver<Report>,
    key_rx: &mut mpsc::Receiver<KeyEvent>,
    manual_tx: &mpsc::Sender<()>,
    paused: &Arc<AtomicBool>,
) -> io::Result<()> {
    let mut redraw = tokio::time::interval(Duration::from_millis(250));
    redraw.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        terminal.draw(|f| draw(f, state))?;
        tokio::select! {
            Some(rep) = report_rx.recv() => {
                state.update(rep);
            }
            Some(k) = key_rx.recv() => {
                match k.code {
                    KeyCode::Char('q') => { state.should_quit = true; break; }
                    KeyCode::Char('c') if k.modifiers.contains(event::KeyModifiers::CONTROL) => break,
                    KeyCode::Char('p') => {
                        let now = !paused.load(Ordering::Relaxed);
                        paused.store(now, Ordering::Relaxed);
                        state.paused = now;
                        state.log(if now { "paused" } else { "resumed" });
                    }
                    KeyCode::Char('r') => {
                        state.running = true;
                        let _ = manual_tx.try_send(());
                    }
                    _ => {}
                }
            }
            _ = redraw.tick() => {}
            _ = tokio::signal::ctrl_c() => break,
        }
        if state.should_quit {
            break;
        }
    }
    Ok(())
}

fn color_for_ms(v: f64, warn: f64) -> Color {
    if v <= 0.0 {
        Color::DarkGray
    } else if v > warn * 2.5 {
        Color::Red
    } else if v > warn {
        Color::Yellow
    } else {
        Color::Green
    }
}

fn draw(f: &mut Frame, state: &TuiState) {
    let root = f.area();
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(6),
            Constraint::Length(7),
            Constraint::Length(1),
        ])
        .split(root);

    draw_header(f, outer[0], state);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(40), Constraint::Percentage(30), Constraint::Percentage(30)])
        .split(outer[1]);
    draw_ping(f, cols[0], state);
    draw_checks(f, cols[1], state);
    draw_speed_issues(f, cols[2], state);

    draw_logs(f, outer[2], state);
    draw_footer(f, outer[3], state);
}

fn draw_header(f: &mut Frame, area: Rect, state: &TuiState) {
    let target = state
        .latest
        .as_ref()
        .map(|r| r.target.as_str())
        .unwrap_or("-");
    let status = if state.paused {
        "PAUSED".yellow().bold().to_string()
    } else if state.running {
        "RUNNING…".cyan().to_string()
    } else {
        "LIVE".green().bold().to_string()
    };
    let line = Line::from(vec![
        Span::from(" network_tool ").bold(),
        Span::from(format!("target: {target}  ")),
        Span::from(status),
        Span::from(format!(
            "   {}   ",
            state.latest.as_ref().map(|r| r.timestamp.clone()).unwrap_or_else(|| "-".into())
        ))
        .dim(),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn panel(title: &str) -> Block<'_> {
    Block::bordered()
        .border_set(border::ROUNDED)
        .title_top(Line::from(format!(" {title} ")))
        .title_alignment(ratatui::layout::Alignment::Center)
}

fn draw_ping(f: &mut Frame, area: Rect, state: &TuiState) {
    let mut lines: Vec<Line> = Vec::new();
    match &state.latest {
        Some(r) => {
            let p = &r.ping;
            let c = color_for_ms(p.avg_ms, LATENCY_WARN_MS);
            lines.push(Line::from(vec![
                Span::from(" method  "),
                Span::from(&p.method).cyan(),
                Span::from(format!("  ({} probes)", p.transmitted)),
            ]));
            lines.push(Line::from(vec![
                Span::from(" avg     "),
                Span::from(format!("{:.1} ms", p.avg_ms)).fg(c).bold(),
            ]));
            lines.push(Line::from(vec![
                Span::from(" min/max "),
                Span::from(format!("{:.1} / {:.1} ms", p.min_ms, p.max_ms)),
            ]));
            let jc = color_for_ms(p.jitter_ms, JITTER_WARN_MS);
            lines.push(Line::from(vec![
                Span::from(" jitter  "),
                Span::from(format!("{:.1} ms", p.jitter_ms)).fg(jc),
            ]));
            let lc = if p.loss_pct >= LOSS_WARN_PCT {
                Color::Red
            } else if p.loss_pct > 0.0 {
                Color::Yellow
            } else {
                Color::Green
            };
            lines.push(Line::from(vec![
                Span::from(" loss    "),
                Span::from(format!("{:.1}%  ({}/{})", p.loss_pct, p.received, p.transmitted)).fg(lc),
            ]));
            lines.push(Line::from(""));
            if !state.avg_history.is_empty() {
                lines.push(Line::from(Span::from("avg ms (history)").dim()));
            }
        }
        None => lines.push(Line::from(Span::from("waiting for first run…").dim())),
    }
    let block = panel("PING");
    let inner = block.inner(area);
    f.render_widget(block, area);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);

    if area.height > 10 && !state.avg_history.is_empty() {
        let spark_area = Rect {
            x: inner.x,
            y: inner.y + inner.height.saturating_sub(2),
            width: inner.width,
            height: 2,
        };
        f.render_widget(Sparkline::default().data(state.avg_history.clone()), spark_area);
    }
}

fn draw_checks(f: &mut Frame, area: Rect, state: &TuiState) {
    let mut lines: Vec<Line> = Vec::new();
    if let Some(r) = &state.latest {
        // DNS
        let dns_c = if r.dns.ok { Color::Green } else { Color::Red };
        lines.push(Line::from(vec![
            Span::from("DNS   ").bold(),
            Span::from(if r.dns.ok { "OK" } else { "FAIL" }).fg(dns_c),
            Span::from(format!(
                "  {:.1}ms{}  {}",
                r.dns.elapsed_ms,
                if r.dns.cached { " (cached)" } else { "" },
                r.dns.ips.first().map(|s| s.as_str()).unwrap_or("-")
            )),
        ]));
        if let Some(e) = &r.dns.error {
            lines.push(Line::from(Span::from(format!("      {e}")).red().dim()));
        }
        // TCP
        let tcp_c = if r.tcp.ok { Color::Green } else { Color::Red };
        lines.push(Line::from(vec![
            Span::from("TCP   ").bold(),
            Span::from(format!(":{} ", r.tcp.port)),
            Span::from(if r.tcp.ok { "OK" } else { "FAIL" }).fg(tcp_c),
            Span::from(format!("  {:.1}ms", r.tcp.elapsed_ms)),
        ]));
        if let Some(e) = &r.tcp.error {
            lines.push(Line::from(Span::from(format!("      {e}")).red().dim()));
        }
        // HTTP
        let http_c = if !r.http.ok || r.http.status >= 500 {
            Color::Red
        } else if r.http.status >= 400 {
            Color::Yellow
        } else {
            Color::Green
        };
        lines.push(Line::from(vec![
            Span::from("HTTP  ").bold(),
            Span::from(if r.http.ok {
                format!("{} {}", r.http.status, r.http.status_text)
            } else {
                "FAIL".into()
            })
            .fg(http_c),
        ]));
        lines.push(Line::from(format!("      TTFB {:.1} ms", r.http.ttfb_ms)));
        if let Some(e) = &r.http.error {
            lines.push(Line::from(Span::from(format!("      {e}")).red().dim()));
        }
    } else {
        lines.push(Line::from(Span::from("waiting…").dim()));
    }
    let block = panel("CHECKS");
    let inner = block.inner(area);
    f.render_widget(block, area);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn draw_speed_issues(f: &mut Frame, area: Rect, state: &TuiState) {
    let mut lines: Vec<Line> = Vec::new();
    if let Some(r) = &state.latest {
        if r.speed.skipped {
            lines.push(Line::from(Span::from("speed test skipped").dim()));
        } else {
            lines.push(Line::from(vec![
                Span::from("down  "),
                Span::from(format!("{:.1} Mbps", r.speed.download_mbps)).cyan().bold(),
            ]));
            lines.push(Line::from(vec![
                Span::from("up    "),
                Span::from(format!("{:.1} Mbps", r.speed.upload_mbps)).green().bold(),
            ]));
            if let Some(e) = &r.speed.error {
                lines.push(Line::from(Span::from(format!("  {e}")).yellow().dim()));
            }
        }
        lines.push(Line::from(""));
        if r.issue_detected {
            for issue in r.issues.iter().take(6) {
                let c = if issue.level == "error" { Color::Red } else { Color::Yellow };
                lines.push(Line::from(vec![
                    Span::from(if issue.level == "error" { "ERR " } else { "WARN" }).fg(c).bold(),
                    Span::from(&issue.message).fg(c),
                ]));
            }
        } else {
            lines.push(Line::from(Span::from("no issues detected").green()));
        }
    } else {
        lines.push(Line::from(Span::from("waiting…").dim()));
    }
    let block = panel("SPEED / ISSUES");
    let inner = block.inner(area);
    f.render_widget(block, area);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn draw_logs(f: &mut Frame, area: Rect, state: &TuiState) {
    let block = panel("EVENTS");
    let inner = block.inner(area);
    f.render_widget(block, area);
    let start = state.logs.len().saturating_sub(inner.height as usize);
    let lines: Vec<Line> = state
        .logs
        .iter()
        .skip(start)
        .map(|s| Line::from(Span::from(s.as_str()).dim()))
        .collect();
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn draw_footer(f: &mut Frame, area: Rect, state: &TuiState) {
    let hint = if state.paused {
        "q quit · p resume · r run now"
    } else {
        "q quit · p pause · r run now"
    };
    f.render_widget(Paragraph::new(Line::from(Span::from(format!(" {hint}")).dim())), area);
}