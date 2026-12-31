//! Interactive TUI dashboard: the original Go dashboard's layout (button bar,
//! two-column metric grid, error samples, potential issues, recommendations,
//! event log) on top of the Rust engine. Built on ratatui + crossterm.
//!
//! The speed test runs on its own, slower timer and strictly *after* the
//! latency checks: running both at once saturates the link and shows up as
//! false packet loss.
//!
//! Keys: p = pause/resume, r = run everything now, R = restart session,
//! g = report, h = outage history, a = ask an AI, q = quit. Buttons also work with the mouse or Tab + Enter.

use crate::{
    ai,
    engine::{Engine, EngineConfig},
    history::{self, Tracker},
    icmp,
    issues::{self, JITTER_WARN_MS, LATENCY_WARN_MS, LOSS_WARN_PCT},
    path::{self, PathView, Place, Prober, Reach, Sample},
    report::{Issue, PingReport, Report, SpeedReport},
};
use ratatui::{
    crossterm::{
        event::{
            self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
            KeyModifiers, MouseButton, MouseEventKind,
        },
        execute,
    },
    layout::{Alignment, Constraint, Layout, Position, Rect},
    style::{Color, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
    Frame, Terminal,
};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const HISTORY_CAP: usize = 120;
const LOG_CAP: usize = 100;
/// Loss, latency and jitter are judged over this many live pings (one minute)...
const PING_WINDOW: usize = 60;
/// ...but not before there are this many.
const PING_WINDOW_MIN: usize = 20;
const ERROR_CAP: usize = 3;
/// A speed below this fraction of the baseline is reported as an issue.
const BASELINE_WARN_RATIO: f64 = 0.75;
const ZSCALER_URL: &str = "https://www.zscaler.com/";
const ZSCALER_WARN_MS: f64 = 2000.0;
/// Pace of the live latency graph, independent of the full checks.
const LIVE_PING_INTERVAL: Duration = Duration::from_secs(1);
const ZSCALER_INTERVAL: Duration = Duration::from_secs(60);
/// Per direction. Checks wait for the speed test, so a stalled one must give
/// up quickly or the dashboard looks frozen.
const SPEED_DEADLINE: Duration = Duration::from_secs(10);
/// Below this height the metric grid collapses to one line per row.
const FULL_HEIGHT: u16 = 37;

/// Producer -> UI.
enum Update {
    /// One live latency sample; `None` = no reply.
    Ping(Option<f64>),
    /// The same moment, for every part of the way to the target.
    Path(Sample),
    ChecksStarted,
    Checks(Box<Report>),
    SpeedStarted,
    Speed(SpeedReport),
    /// `None` = no answer.
    Zscaler(Option<f64>),
    /// Answer to `question`, or why there is none.
    AiAnswer { question: String, answer: Result<String, String> },
}

/// UI -> producer. Runs every check immediately, even while paused.
enum Command {
    RunNow,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    Pause,
    Restart,
    Report,
    History,
    AskAi,
    /// Open the popup's question in the browser instead.
    AiInBrowser,
    Quit,
}

const BUTTONS: [Action; 5] =
    [Action::Pause, Action::Restart, Action::Report, Action::AskAi, Action::Quit];

#[derive(Default)]
struct TuiState {
    target: String,
    speed_enabled: bool,
    latest: Option<Report>,
    speed: Option<SpeedReport>,
    /// First successful speed test of the session (down, up) in Mbps.
    baseline: Option<(f64, f64)>,
    /// `None` = not tested yet, `Some(None)` = no answer.
    zscaler: Option<Option<f64>>,
    /// Live latency samples, oldest first; `None` = no reply.
    pings: VecDeque<Option<f64>>,
    errors: VecDeque<String>,
    logs: VecDeque<String>,
    activity: Option<(&'static str, Instant)>,
    paused: bool,
    focus: usize,
    show_report: bool,
    path: PathView,
    tracker: Tracker,
    /// Where the history is kept; `None` = not recorded.
    history_file: Option<PathBuf>,
    /// The history popup's text while it is open.
    history: Option<Vec<String>>,
    /// The "Ask AI" popup while it is open.
    ai: Option<AiPopup>,
}

struct AiPopup {
    question: String,
    /// `None` while waiting.
    answer: Option<Result<String, String>>,
    /// Whether a browser started, once the user asked for one.
    opened: Option<bool>,
}

fn push_capped<T>(q: &mut VecDeque<T>, v: T, cap: usize) {
    q.push_back(v);
    while q.len() > cap {
        q.pop_front();
    }
}

/// "2026-12-08T12:34:56Z" -> "12:34:56"
fn clock(ts: &str) -> &str {
    ts.get(11..19).unwrap_or(ts)
}

impl TuiState {
    fn new(target: String, speed_enabled: bool) -> Self {
        Self { tracker: Tracker::new(&target), target, speed_enabled, ..Default::default() }
    }

    /// Stops recording when the file cannot be written.
    fn store(&mut self, records: &[history::Record]) {
        let Some(file) = &self.history_file else { return };
        if let Err(e) = history::append(file, records) {
            self.log(format!("history is off, cannot write {}: {e}", file.display()));
            self.history_file = None;
        }
    }

    /// The last day and week, including what is not in the file yet.
    fn history_lines(&self) -> Vec<String> {
        const DAY: i64 = 86_400;
        let Some(file) = &self.history_file else {
            return vec!["The history is not being recorded (--no-history, or no writable folder).".into()];
        };
        let now = crate::report::unix_now();
        let mut records = match history::load(file, now - 7 * DAY) {
            Ok(r) => r,
            Err(e) => return vec![format!("Cannot read {}: {e}", file.display())],
        };
        records.extend(self.tracker.pending());
        let mut lines = vec!["LAST 24 HOURS".to_string()];
        lines.extend(history::summary(&records, now - DAY, 5));
        lines.extend([String::new(), "LAST 7 DAYS".into()]);
        lines.extend(history::summary(&records, now - 7 * DAY, 3));
        lines
    }

    fn log(&mut self, msg: impl AsRef<str>) {
        let now = crate::report::utc_now_rfc3339();
        push_capped(&mut self.logs, format!("{} {}", clock(&now), msg.as_ref()), LOG_CAP);
    }

    fn error(&mut self, msg: String) {
        let now = crate::report::utc_now_rfc3339();
        push_capped(&mut self.errors, format!("{} {msg}", clock(&now)), ERROR_CAP);
    }

    fn apply(&mut self, u: Update) {
        match u {
            Update::Ping(ms) => push_capped(&mut self.pings, ms, HISTORY_CAP),
            Update::Path(sample) => {
                self.path.push(sample);
                let (records, event) = self.tracker.push(sample);
                match event {
                    Some(history::Event::Lost(place)) => {
                        self.log(format!("connection lost: {}", place.label(sample.link)));
                    }
                    Some(history::Event::Back { secs }) => {
                        self.log(format!("connection back after {}", history::span(secs)));
                    }
                    None => {}
                }
                self.store(&records);
            }
            Update::ChecksStarted => self.activity = Some(("CHECKING", Instant::now())),
            Update::SpeedStarted => self.activity = Some(("SPEED TEST", Instant::now())),
            Update::Checks(r) => {
                self.activity = None;
                // Without an address everything else fails for the same
                // reason; repeating it would push out older samples.
                let no_address = !r.dns.ok && r.dns.test_name.is_none();
                let no_reply = r.issues.iter().any(|i| i.code == "unreachable")
                    .then(|| format!("no reply to {} probes", r.ping.transmitted));
                for (name, e) in [
                    ("dns", &r.dns.error),
                    ("ping", &r.ping.error.clone().or(no_reply)),
                    ("tcp", &r.tcp.error),
                    ("http", &r.http.error),
                ] {
                    if let Some(e) = e.as_ref().filter(|_| name == "dns" || !no_address) {
                        self.error(format!("{name}: {e}"));
                    }
                }
                let network = |r: &Report| r.network.as_ref().map_or("none".into(), |n| n.to_string());
                if let Some(old) = self.latest.as_ref().map(network).filter(|old| *old != network(&r)) {
                    self.log(format!("network changed: {old} -> {}", network(&r)));
                }
                let checked = format!("{} checked in {:.0} ms", r.host, r.run_ms);
                self.latest = Some(*r);
                let summary = issues::summarize(&self.check_issues());
                self.log(format!("{checked}: {}", if summary.is_empty() { "OK" } else { &summary }));
            }
            Update::Speed(s) => {
                self.activity = None;
                if let Some(e) = &s.error {
                    self.error(format!("speed: {e}"));
                    self.log(format!("speed test problem: {e}"));
                }
                if s.download_mbps > 0.0 || s.upload_mbps > 0.0 {
                    let first = self.baseline.is_none() && s.error.is_none();
                    if first {
                        self.baseline = Some((s.download_mbps, s.upload_mbps));
                    }
                    self.log(format!(
                        "{}: DL {:.1} / UL {:.1} Mbps",
                        if first { "baseline speed" } else { "speed test" },
                        s.download_mbps,
                        s.upload_mbps
                    ));
                }
                self.speed = Some(s);
            }
            Update::Zscaler(ms) => self.zscaler = Some(ms),
            Update::AiAnswer { question, answer } => {
                // The popup may be closed by now, or hold a newer question.
                if let Some(p) = self.ai.as_mut().filter(|p| p.question == question) {
                    p.answer = Some(answer);
                }
            }
        }
    }

    /// Forget everything measured so far; the next speed test is the baseline.
    fn restart(&mut self) {
        *self = Self {
            logs: std::mem::take(&mut self.logs),
            focus: self.focus,
            // The history goes on: a restart does not undo an outage.
            tracker: std::mem::take(&mut self.tracker),
            history_file: self.history_file.take(),
            ..Self::new(std::mem::take(&mut self.target), self.speed_enabled)
        };
        self.log("session restarted, measuring a new baseline");
    }

    /// Ping statistics to show and judge: the last live pings once there are
    /// enough of them, because the few pings of one check say little.
    fn ping(&self) -> Option<PingReport> {
        let check = &self.latest.as_ref()?.ping;
        let window = self.pings.len().min(PING_WINDOW);
        let recent = self.pings.iter().skip(self.pings.len() - window);
        let rtts: Vec<Duration> =
            recent.flatten().map(|ms| Duration::from_secs_f64(ms / 1000.0)).collect();
        // The latest check knows best whether the target answers at all.
        if window < PING_WINDOW_MIN || rtts.is_empty() || check.received == 0 {
            return Some(check.clone());
        }
        Some(icmp::compute_stats(rtts, window as u32, &check.method, None))
    }

    /// Issues of the latest check, judged with the live ping statistics.
    fn check_issues(&self) -> Vec<Issue> {
        match (&self.latest, self.ping()) {
            (Some(r), Some(ping)) => self.locate(issues::detect(&Report { ping, ..r.clone() })),
            _ => vec![],
        }
    }

    /// Adds where the problem is.
    fn locate(&self, mut found: Vec<Issue>) -> Vec<Issue> {
        let link = self.path.latest().and_then(|s| s.link);
        match self.path.fault() {
            // Everything the checks found follows from this.
            Some(p @ (Place::Local | Place::Provider | Place::Network)) => {
                return vec![issues::fault(p, &self.target, link)];
            }
            Some(Place::Target) => {
                for i in found.iter_mut().filter(|i| i.code == "unreachable") {
                    *i = issues::fault(Place::Target, &self.target, link);
                }
            }
            // The DNS findings of the check already say it, with the reason.
            Some(Place::Dns) | None => {}
        }
        if let Some(part) = self.path.slow_part() {
            for i in &mut found {
                if matches!(i.code.as_str(), "packet_loss" | "high_latency" | "high_jitter") {
                    i.message += &format!(" (cause: {})", part.label(link));
                    if let Some(advice) = issues::slow_advice(part, link) {
                        i.advice = advice.into();
                    }
                }
            }
        }
        found
    }

    /// The question for an AI about the current results, once there are any.
    fn ai_question(&self) -> Option<String> {
        let report = Report { ping: self.ping()?, ..self.latest.clone()? };
        let speed = self.speed.as_ref().filter(|s| s.error.is_none());
        Some(ai::question(&report, &self.issues(), speed.map(|s| (s.download_mbps, s.upload_mbps)), self.path.facts()))
    }

    /// Closes an open popup; false when there was none.
    fn close_popup(&mut self) -> bool {
        let report = std::mem::take(&mut self.show_report);
        let history = self.history.take().is_some();
        self.ai.take().is_some() || report || history
    }

    /// Check issues plus the dashboard-only ones (speed, baseline, Zscaler).
    fn issues(&self) -> Vec<Issue> {
        let mut v = self.check_issues();
        // Without DNS or any connection these fail too; that is not news.
        let offline = v.iter().any(|i| {
            i.code == "dns_failure" || i.code == "unreachable" || i.code.ends_with("_down")
        });
        if let Some(s) = &self.speed {
            if !offline {
                v.extend(issues::speed_failure(s));
            }
            if let Some((down, up)) = self.baseline {
                for (code, name, now, base) in [
                    ("slow_download", "download", s.download_mbps, down),
                    ("slow_upload", "upload", s.upload_mbps, up),
                ] {
                    if now > 0.0 && now < base * BASELINE_WARN_RATIO {
                        v.push(issues::warn(
                            code,
                            format!("{name} {now:.1} Mbps is below baseline {base:.1} Mbps"),
                            "Speed dropped well below baseline: check for other traffic, then press r.",
                        ));
                    }
                }
            }
        }
        match self.zscaler {
            Some(None) if !offline => v.push(issues::warn(
                "zscaler_unreachable",
                "www.zscaler.com did not answer".into(),
                "Only the public Zscaler website was tested: if other sites work, a filter or proxy may block it.",
            )),
            Some(Some(ms)) if ms > ZSCALER_WARN_MS => v.push(issues::warn(
                "slow_zscaler",
                format!("www.zscaler.com took {ms:.0} ms"),
                "Only the public Zscaler website was tested, not your tunnel: compare with HTTP TTFB before blaming Zscaler.",
            )),
            _ => {}
        }
        v
    }
}

/// Best-effort terminal clean-up for the part ratatui does not own.
fn release_mouse() {
    let _ = execute!(io::stdout(), DisableMouseCapture);
}

/// `history_file` = where to record outages, if at all.
pub async fn run(
    cfg: EngineConfig,
    interval: Duration,
    speed_interval: Duration,
    history_file: Option<PathBuf>,
) -> io::Result<()> {
    let speed_enabled = cfg.speed;
    let mut state = TuiState::new(cfg.target.clone(), speed_enabled);
    if let Some(e) = history_file.as_ref().and_then(|f| history::prune(f, crate::report::unix_now()).err()) {
        state.log(format!("cannot tidy up the history: {e}"));
    }
    state.history_file = history_file;
    // The engine's own (parallel) speed test stays off; see the module docs.
    let engine = Engine::new(EngineConfig { speed: false, ..cfg });
    let paused = Arc::new(AtomicBool::new(false));

    let (update_tx, mut update_rx) = mpsc::channel::<Update>(32);
    let (command_tx, command_rx) = mpsc::channel::<Command>(8);
    let (input_tx, mut input_rx) = mpsc::channel::<Event>(32);

    let schedule = Schedule { interval, speed_interval, speed_enabled };
    let speed_running = Arc::new(AtomicBool::new(false));
    let ai_client = engine.client().clone();
    let ai_tx = update_tx.clone();
    tokio::spawn(live_pings(engine.clone(), paused.clone(), speed_running.clone(), update_tx.clone()));
    tokio::spawn(produce(engine, schedule, paused.clone(), speed_running, update_tx, command_rx));

    // ratatui's panic hook restores the screen, then calls this one.
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        release_mouse();
        previous_hook(info);
    }));
    let mut terminal = ratatui::init();
    let _ = execute!(io::stdout(), EnableMouseCapture);

    // Input reader: blocking crossterm polling off the async runtime.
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
                Ok(Some(ev)) => {
                    if input_tx.send(ev).await.is_err() {
                        break;
                    }
                }
                Ok(None) => {
                    if input_tx.is_closed() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    state.log("monitoring started");
    let result =
        event_loop(&mut terminal, &mut state, &mut update_rx, &mut input_rx, &command_tx, &paused, |q| {
            let (client, tx) = (ai_client.clone(), ai_tx.clone());
            tokio::spawn(async move {
                let answer = ai::ask(&client, &q).await;
                let _ = tx.send(Update::AiAnswer { question: q, answer }).await;
            });
        })
        .await;

    // Before touching the terminal, which may be gone.
    let records = state.tracker.finish();
    state.store(&records);
    release_mouse();
    ratatui::restore();
    result
}

struct Schedule {
    interval: Duration,
    speed_interval: Duration,
    speed_enabled: bool,
}

/// Feeds the latency graph and the fault location. Skips the speed test, which would distort it.
async fn live_pings(
    engine: Engine,
    paused: Arc<AtomicBool>,
    speed_running: Arc<AtomicBool>,
    tx: mpsc::Sender<Update>,
) {
    let mut ticker = tokio::time::interval(LIVE_PING_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut prober = Prober::new(engine);
    let suspended = || paused.load(Ordering::Relaxed) || speed_running.load(Ordering::Relaxed);
    loop {
        ticker.tick().await;
        if suspended() {
            continue;
        }
        let sample = prober.sample().await;
        // Drop a sample that overlapped the start of a speed test.
        if suspended() {
            continue;
        }
        let _ = tx.send(Update::Ping(sample.target.ping_ms())).await;
        if tx.send(Update::Path(sample)).await.is_err() {
            return;
        }
    }
}

/// Runs the checks one group after another so they never disturb each other.
async fn produce(
    engine: Engine,
    schedule: Schedule,
    paused: Arc<AtomicBool>,
    speed_running: Arc<AtomicBool>,
    tx: mpsc::Sender<Update>,
    mut commands: mpsc::Receiver<Command>,
) {
    let due = |last: Option<Instant>, every: Duration| last.is_none_or(|t| t.elapsed() >= every);
    let (mut last_speed, mut last_zscaler) = (None, None);
    let mut ticker = tokio::time::interval(schedule.interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let forced = tokio::select! {
            _ = ticker.tick() => false,
            c = commands.recv() => match c {
                Some(Command::RunNow) => true,
                None => return,
            },
        };
        if paused.load(Ordering::Relaxed) && !forced {
            continue;
        }

        let _ = tx.send(Update::ChecksStarted).await;
        let report = engine.run().await;
        // The UI is gone once a send fails.
        if tx.send(Update::Checks(Box::new(report))).await.is_err() {
            return;
        }
        if forced || due(last_zscaler, ZSCALER_INTERVAL) {
            let r = engine.check_url(ZSCALER_URL).await;
            let _ = tx.send(Update::Zscaler(r.ok.then_some(r.ttfb_ms))).await;
            last_zscaler = Some(Instant::now());
        }
        if schedule.speed_enabled && (forced || due(last_speed, schedule.speed_interval)) {
            let _ = tx.send(Update::SpeedStarted).await;
            speed_running.store(true, Ordering::Relaxed);
            let result = engine.run_speed(SPEED_DEADLINE).await;
            speed_running.store(false, Ordering::Relaxed);
            let _ = tx.send(Update::Speed(result)).await;
            last_speed = Some(Instant::now());
        }
    }
}

/// Resolves when the terminal window is closed or the process is told to stop,
/// so that the history can still be saved.
async fn terminated() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let (Ok(mut hangup), Ok(mut term)) = (signal(SignalKind::hangup()), signal(SignalKind::terminate())) {
            tokio::select! { _ = hangup.recv() => {}, _ = term.recv() => {} }
            return;
        }
    }
    #[cfg(windows)]
    if let Ok(mut close) = tokio::signal::windows::ctrl_close() {
        close.recv().await;
        return;
    }
    std::future::pending().await
}

async fn event_loop(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>,
    state: &mut TuiState,
    updates: &mut mpsc::Receiver<Update>,
    input: &mut mpsc::Receiver<Event>,
    commands: &mpsc::Sender<Command>,
    paused: &AtomicBool,
    ask: impl Fn(String),
) -> io::Result<()> {
    // Keeps the elapsed time in the header moving while a check is running.
    let mut redraw = tokio::time::interval(Duration::from_secs(1));
    redraw.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut terminated = std::pin::pin!(terminated());
    loop {
        terminal.draw(|f| draw(f, state))?;
        let action = tokio::select! {
            Some(u) = updates.recv() => { state.apply(u); None }
            Some(ev) = input.recv() => match ev {
                Event::Key(k) if k.kind == KeyEventKind::Press => on_key(state, k, commands),
                Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                    let size = terminal.size()?;
                    on_click(state, Rect::new(0, 0, size.width, size.height), Position::new(m.column, m.row))
                }
                _ => None, // resize: just redraw
            },
            _ = redraw.tick() => None,
            _ = tokio::signal::ctrl_c() => Some(Action::Quit),
            _ = &mut terminated => Some(Action::Quit),
        };
        match action {
            Some(Action::Quit) => return Ok(()),
            Some(Action::Report) => state.show_report = true,
            Some(Action::History) => state.history = Some(state.history_lines()),
            Some(Action::AskAi) => match state.ai_question() {
                Some(question) => {
                    state.log("asking AI");
                    state.ai = Some(AiPopup { question: question.clone(), answer: None, opened: None });
                    ask(question);
                }
                None => state.log("no results to ask about yet"),
            },
            Some(Action::AiInBrowser) => ai_in_browser(state),
            Some(Action::Pause) => {
                state.paused = !state.paused;
                paused.store(state.paused, Ordering::Relaxed);
                state.log(if state.paused { "paused" } else { "resumed" });
            }
            Some(Action::Restart) => {
                state.restart();
                paused.store(false, Ordering::Relaxed);
                let _ = commands.try_send(Command::RunNow);
            }
            None => {}
        }
    }
}

/// Also copies the question, for when there is no browser or the user prefers
/// another AI.
fn ai_in_browser(state: &mut TuiState) {
    let Some(popup) = &mut state.ai else { return };
    let mut out = io::stdout();
    let copy = ai::clipboard_sequence(&popup.question);
    let _ = out.write_all(copy.as_bytes()).and_then(|()| out.flush());
    popup.opened = Some(ai::open_browser(&ai::url(&popup.question)));
}

fn on_key(state: &mut TuiState, k: KeyEvent, commands: &mpsc::Sender<Command>) -> Option<Action> {
    if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
        return Some(Action::Quit);
    }
    if state.ai.is_some() && k.code == KeyCode::Char('b') {
        return Some(Action::AiInBrowser);
    }
    if state.close_popup() {
        return None;
    }
    match k.code {
        KeyCode::Char('q') => return Some(Action::Quit),
        KeyCode::Char('p') => return Some(Action::Pause),
        KeyCode::Char('R') => return Some(Action::Restart),
        KeyCode::Char('g') => return Some(Action::Report),
        KeyCode::Char('h') => return Some(Action::History),
        KeyCode::Char('a') => return Some(Action::AskAi),
        KeyCode::Enter | KeyCode::Char(' ') => return Some(BUTTONS[state.focus]),
        KeyCode::Tab | KeyCode::Right => state.focus = (state.focus + 1) % BUTTONS.len(),
        KeyCode::BackTab | KeyCode::Left => {
            state.focus = (state.focus + BUTTONS.len() - 1) % BUTTONS.len()
        }
        KeyCode::Char('r') => {
            state.log("run requested");
            let _ = commands.try_send(Command::RunNow);
        }
        _ => {}
    }
    None
}

fn on_click(state: &mut TuiState, root: Rect, at: Position) -> Option<Action> {
    if state.close_popup() {
        return None;
    }
    let i = button_rects(root).iter().position(|r| r.contains(at))?;
    state.focus = i;
    Some(BUTTONS[i])
}

// ---- drawing ---------------------------------------------------------------

/// The button bar is always the second row of the screen.
fn button_rects(root: Rect) -> [Rect; 5] {
    let row = Rect { y: root.y + 1, height: 1, ..root }.intersection(root);
    Layout::horizontal([Constraint::Fill(1); 5]).spacing(1).areas(row)
}

fn color_for(v: f64, warn: f64) -> Color {
    if v > warn * 2.5 {
        Color::Red
    } else if v > warn {
        Color::Yellow
    } else {
        Color::Green
    }
}

fn bar(value: f64, max: f64) -> String {
    let filled = ((value / max).clamp(0.0, 1.0) * 10.0).round() as usize;
    format!("{}{}", "█".repeat(filled), "░".repeat(10 - filled))
}

/// The newest `width` samples as block characters, scaled to their maximum.
/// A missing reply shows as `×`.
fn sparkline(history: &VecDeque<Option<f64>>, width: usize) -> String {
    const LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let recent = history.iter().skip(history.len().saturating_sub(width));
    let max = recent.clone().copied().flatten().fold(f64::MIN_POSITIVE, f64::max);
    recent
        .map(|v| v.map_or('×', |v| LEVELS[((v / max * 7.0).round() as usize).min(7)]))
        .collect()
}

/// `graph` = width of the latency graph in characters.
fn metrics(state: &TuiState, graph: usize) -> [(&'static str, Line<'static>); 10] {
    let na = || Line::from("N/A".dark_gray());
    let value = |text: String, color: Color, detail: String| {
        Line::from(vec![Span::from(text).fg(color).bold(), Span::from(format!("  {detail}"))])
    };
    let failed = || Line::from("FAILED".red().bold());

    let (mut latency, mut jitter, mut loss) = (na(), na(), na());
    let (mut tcp, mut dns, mut http) = (na(), na(), na());
    let mut tcp_label = "TCP";
    if let (Some(r), Some(p)) = (&state.latest, state.ping()) {
        if p.received > 0 {
            // Newest live reply; the last full check until one arrives.
            let now = state.pings.back().copied().flatten().unwrap_or(p.avg_ms);
            latency = value(
                // Fixed width, so the graph does not jitter sideways.
                format!("{now:>5.1} ms"),
                color_for(now, LATENCY_WARN_MS),
                format!("{:<graph$}  {:.1}-{:.1} {}", sparkline(&state.pings, graph), p.min_ms, p.max_ms, p.method),
            );
            jitter = value(
                format!("{:.1} ms", p.jitter_ms),
                color_for(p.jitter_ms, JITTER_WARN_MS),
                bar(p.jitter_ms, JITTER_WARN_MS * 2.0),
            );
        } else {
            latency = Line::from("NO REPLY".red().bold());
        }
        let loss_color = match p.loss_pct {
            l if l >= LOSS_WARN_PCT => Color::Red,
            l if l > 0.0 => Color::Yellow,
            _ => Color::Green,
        };
        loss = value(
            format!("{:.1}%", p.loss_pct),
            loss_color,
            format!("{}  {}/{} replies", bar(p.loss_pct, 100.0), p.received, p.transmitted),
        );
        if r.tcp.port == 443 {
            tcp_label = "TCP (443)";
        }
        tcp = if r.tcp.ok {
            value(format!("{:.1} ms", r.tcp.elapsed_ms), Color::Cyan, format!("port {} open", r.tcp.port))
        } else {
            failed()
        };
        dns = if r.dns.ok {
            let ip = r.dns.ips.first().cloned().unwrap_or_default();
            let ip = r.dns.test_name.clone().unwrap_or(ip);
            let cached = if r.dns.cached { " (cached)" } else { "" };
            value(format!("{:.1} ms", r.dns.elapsed_ms), Color::Yellow, format!("{ip}{cached}"))
        } else {
            failed()
        };
        http = if r.http.ok {
            let color = match r.http.status {
                500.. => Color::Red,
                400.. => Color::Yellow,
                _ => Color::Magenta,
            };
            value(format!("{:.1} ms", r.http.ttfb_ms), color, format!("{} {}", r.http.status, r.http.status_text))
        } else {
            failed()
        };
    }

    let speed = |pick: fn(&SpeedReport) -> f64, base: Option<f64>, color: Color| {
        if !state.speed_enabled {
            return Line::from("off (--no-speed)".dark_gray());
        }
        match &state.speed {
            None => Line::from("measuring…".dark_gray()),
            Some(s) if pick(s) <= 0.0 => failed(),
            // The bar compares with the baseline: full = as fast as at start.
            Some(s) => value(format!("{:.1} Mbps", pick(s)), color, bar(pick(s), base.unwrap_or(pick(s)))),
        }
    };
    let download = speed(|s| s.download_mbps, state.baseline.map(|b| b.0), Color::Cyan);
    let upload = speed(|s| s.upload_mbps, state.baseline.map(|b| b.1), Color::Green);
    let zscaler = match state.zscaler {
        None => na(),
        Some(None) => failed(),
        Some(Some(ms)) => {
            value(format!("{ms:.0} ms"), color_for(ms, ZSCALER_WARN_MS), bar(ms, ZSCALER_WARN_MS))
        }
    };
    let baseline = state.baseline.map_or_else(na, |(down, up)| {
        Line::from(format!("DL {down:.1} / UL {up:.1} Mbps").cyan())
    });

    [
        ("LATENCY", latency),
        ("JITTER", jitter),
        ("PACKET LOSS", loss),
        (tcp_label, tcp),
        ("DNS RESOLUTION", dns),
        ("HTTP TTFB", http),
        ("DOWNLOAD", download),
        ("UPLOAD", upload),
        ("ZSCALER", zscaler),
        ("BASELINE", baseline),
    ]
}

fn panel(title: &str) -> Block<'static> {
    Block::bordered().border_style(Style::new().dark_gray()).title(format!(" {title} ").white().bold())
}

fn draw(f: &mut Frame, state: &TuiState) {
    let root = f.area();
    let full = root.height >= FULL_HEIGHT;
    let (grid_h, errors_h) = if full { (15, 5) } else { (7, 4) };
    let [header, _buttons, way, grid, errors, findings, log, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(grid_h),
        Constraint::Length(errors_h),
        Constraint::Length(if full { 8 } else { 5 }),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(root);

    draw_header(f, header, state);
    draw_buttons(f, root, state);
    f.render_widget(Paragraph::new(way_line(&state.path)).centered(), way);
    draw_grid(f, grid, state, full);

    let lines: Vec<Line> = if state.errors.is_empty() {
        vec![Line::from("No errors detected.".green())]
    } else {
        // Newest first, so a short panel still shows the latest one.
        state.errors.iter().rev().map(|e| Line::from(e.clone().red())).collect()
    };
    f.render_widget(Paragraph::new(lines).block(panel("ERROR SAMPLES (last 3)")), errors);

    let [issues_area, advice_area] = if full {
        Layout::vertical([Constraint::Fill(1); 2]).areas(findings)
    } else {
        Layout::horizontal([Constraint::Fill(1); 2]).areas(findings)
    };
    draw_findings(f, issues_area, advice_area, state);

    let visible = log.height.saturating_sub(2) as usize;
    let lines: Vec<Line> = state
        .logs
        .iter()
        .skip(state.logs.len().saturating_sub(visible))
        .map(|s| Line::from(s.as_str()))
        .collect();
    f.render_widget(
        Paragraph::new(lines).block(panel("Event Log (UTC)").title_alignment(Alignment::Center)),
        log,
    );

    let hint = " p pause · r run · R restart · g report · h history · a AI · q quit · Tab/mouse";
    f.render_widget(Paragraph::new(hint).dim(), footer);

    if state.show_report {
        draw_report(f, root, state);
    }
    if let Some(lines) = &state.history {
        let lines: Vec<Line> = lines
            .iter()
            .map(|l| match l.starts_with("LAST ") {
                true => Line::from(l.as_str().bold()),
                false => Line::from(l.as_str()),
            })
            .collect();
        let area = popup_area(root, lines.len() as u16 + 2);
        f.render_widget(Clear, area);
        f.render_widget(Paragraph::new(lines).block(panel("OUTAGE HISTORY (any key to close)")), area);
    }
    if let Some(popup) = &state.ai {
        draw_ai(f, root, popup);
    }
}

/// "You > Router 1 ms > Internet 3 ms > Target 9 ms   all good"
fn way_line(path: &PathView) -> Line<'static> {
    let Some(s) = path.latest() else { return Line::from("Where's the problem? Testing...".dark_gray()) };
    let hop = |name: &str, reach: Reach| match reach {
        Reach::Ping(ms) | Reach::Alive(ms) => format!("{name} {ms:.0} ms").green(),
        Reach::Down => format!("{name} DOWN").red().bold(),
        Reach::Unknown => format!("{name} ?").dark_gray(),
    };
    let router = if s.connected { s.router } else { Reach::Down };
    let mut spans = vec![Span::from("You").green()];
    for h in [hop("Router", router), hop("Internet", s.internet), hop("Target", s.target)] {
        spans.extend([" > ".dark_gray(), h]);
    }
    spans.push(Span::from("   "));
    spans.push(match (path.fault(), path.slow_part(), path::locate(s)) {
        (Some(p), _, _) => format!("Fault: {}", p.label(s.link)).red().bold(),
        (_, Some(p), _) => format!("Slow: {}", p.label(s.link)).yellow().bold(),
        // Not confirmed yet.
        (_, _, Some(_)) => "checking...".yellow(),
        _ => "all good".green(),
    });
    Line::from(spans)
}

fn draw_header(f: &mut Frame, area: Rect, state: &TuiState) {
    let status = match (state.activity, state.paused) {
        (Some((what, since)), _) => match since.elapsed().as_secs() {
            0 => what.cyan().bold(),
            s => format!("{what} {s}s").cyan().bold(),
        },
        (None, true) => "PAUSED".yellow().bold(),
        (None, false) => "LIVE".green().bold(),
    };
    let line = |network: String| {
        Line::from(vec![
            "Network Monitoring Dashboard".bold(),
            Span::from(format!("  {}  ", state.target)),
            network.cyan().bold(),
            status.clone(),
        ])
    };
    let network = state.latest.as_ref().and_then(|r| r.network.as_ref());
    let mut full = line(network.map_or(String::new(), |n| format!("{n}  ")));
    if full.width() > area.width as usize {
        // Whether it is Wi-Fi or Ethernet matters more than the name.
        full = line(network.map_or(String::new(), |n| format!("{}  ", n.kind.label())));
    }
    f.render_widget(Paragraph::new(full).centered(), area);
}

fn draw_buttons(f: &mut Frame, root: Rect, state: &TuiState) {
    for (i, (area, action)) in button_rects(root).into_iter().zip(BUTTONS).enumerate() {
        let label = match action {
            Action::Pause if state.paused => "Resume",
            Action::Pause => "Pause",
            Action::Restart => "Restart",
            Action::Report => "Generate Report",
            Action::History => "History",
            Action::AskAi | Action::AiInBrowser => "Ask AI",
            Action::Quit => "Quit",
        };
        let style = if i == state.focus {
            Style::new().black().on_white().bold()
        } else {
            Style::new().white().on_blue()
        };
        f.render_widget(Paragraph::new(label).centered().style(style), area);
    }
}

fn draw_grid(f: &mut Frame, area: Rect, state: &TuiState, full: bool) {
    // Leaves room for the value, the range and (compact) the label.
    let half = area.width as usize / 2;
    let graph = half.saturating_sub(if full { 30 } else { 27 }).clamp(8, HISTORY_CAP);
    let cells = metrics(state, graph);
    let block = panel("METRICS");
    let inner = if full { area } else { block.inner(area) };
    if !full {
        f.render_widget(block, area);
    }
    let rows: [Rect; 5] = Layout::vertical([Constraint::Length(if full { 3 } else { 1 }); 5]).areas(inner);
    for (i, (label, value)) in cells.into_iter().enumerate() {
        let cols: [Rect; 2] = Layout::horizontal([Constraint::Fill(1); 2])
            .spacing(if full { 0 } else { 2 })
            .areas(rows[i / 2]);
        let cell = cols[i % 2];
        if full {
            f.render_widget(Paragraph::new(value).block(panel(label)), cell);
        } else {
            let mut line = Line::from(format!("{label:<15}").bold());
            line.spans.extend(value.spans);
            f.render_widget(Paragraph::new(line), cell);
        }
    }
}

fn draw_findings(f: &mut Frame, issues_area: Rect, advice_area: Rect, state: &TuiState) {
    let issues = state.issues();
    let (mut found, mut todo): (Vec<Line>, Vec<Line>) = (vec![], vec![]);
    if state.latest.is_none() {
        found.push(Line::from("Analyzing network conditions...".dark_gray()));
        todo.push(Line::from("Waiting for the first results...".dark_gray()));
    } else if issues.is_empty() {
        found.push(Line::from("No issues detected.".green()));
        todo.push(Line::from("- Network looks stable. Continue monitoring in real time.".green()));
    } else {
        let mut seen = Vec::new();
        for i in &issues {
            let color = match i.level.as_str() {
                "error" => Color::Red,
                "info" => Color::Cyan,
                _ => Color::Yellow,
            };
            found.push(Line::from(i.message.clone().fg(color)));
            let tip = i.advice.as_str();
            if !seen.contains(&tip) {
                seen.push(tip);
                todo.push(Line::from(format!("- {tip}").yellow()));
            }
        }
    }
    let wrap = Wrap { trim: true };
    f.render_widget(Paragraph::new(found).wrap(wrap).block(panel("POTENTIAL ISSUES")), issues_area);
    f.render_widget(Paragraph::new(todo).wrap(wrap).block(panel("RECOMMENDATIONS")), advice_area);
}

fn popup_area(root: Rect, height: u16) -> Rect {
    let (width, height) = (root.width.min(84), root.height.min(height));
    Rect {
        x: root.x + (root.width - width) / 2,
        y: root.y + (root.height - height) / 2,
        width,
        height,
    }
}

fn draw_ai(f: &mut Frame, root: Rect, popup: &AiPopup) {
    let mut lines = match &popup.answer {
        None => vec![Line::from(format!("Asking {}...", ai::PROVIDER).cyan())],
        Some(Ok(answer)) => vec![Line::from(answer.as_str())],
        Some(Err(reason)) => vec![
            Line::from(format!("No answer: {reason}.").yellow()),
            Line::from("You can ask any other AI this:"),
            Line::default(),
            Line::from(popup.question.as_str()),
        ],
    };
    lines.push(Line::default());
    lines.push(match popup.opened {
        None => Line::from("b = ask Google AI in the browser · any other key closes".bold()),
        Some(true) => Line::from("Opening the browser. The question is also copied.".green()),
        Some(false) => Line::from("No browser here. The question is copied if your terminal allows it.".yellow()),
    });
    lines.push(Line::from(
        "AI can be wrong. Sent: measurements only, not your target's name or address. The service may log them.".dark_gray(),
    ));
    let area = popup_area(root, 16);
    f.render_widget(Clear, area);
    let title = format!("ASK AI ({})", ai::PROVIDER);
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }).block(panel(&title)), area);
}

fn draw_report(f: &mut Frame, root: Rect, state: &TuiState) {
    let mut lines = vec![Line::from(format!("Target: {}", state.target))];
    match &state.latest {
        Some(r) => lines.push(Line::from(format!("Last check: {}", r.timestamp))),
        None => lines.push(Line::from("No results yet.")),
    }
    if let Some(n) = state.latest.as_ref().and_then(|r| r.network.as_ref()) {
        lines.push(Line::from(format!("Network: {n}")));
    }
    lines.push(Line::default());
    for (label, value) in metrics(state, 24) {
        let mut line = Line::from(format!("{label:<15}").bold());
        line.spans.extend(value.spans);
        lines.push(line);
    }
    lines.push(Line::default());
    let issues = state.issues();
    if issues.is_empty() {
        lines.push(Line::from("Issues: none"));
    }
    lines.extend(issues.iter().map(|i| Line::from(format!("Issue: {}", i.message).yellow())));
    lines.extend(state.errors.iter().map(|e| Line::from(format!("Error: {e}").red())));

    let area = popup_area(root, lines.len() as u16 + 2);
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new(lines).block(panel("REPORT (any key to close)")), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::{Link, LinkKind};
    use crate::report::{DnsReport, HttpReport, PingReport, TcpReport};
    use ratatui::backend::TestBackend;

    fn report() -> Report {
        Report {
            timestamp: "2026-12-08T12:34:56Z".into(),
            target: "example.com".into(),
            host: "example.com".into(),
            run_ms: 100.0,
            network: Some(Link { kind: LinkKind::Ethernet, name: "eth0".into() }),
            ping: PingReport {
                method: "icmp".into(), transmitted: 4, received: 4, loss_pct: 0.0,
                min_ms: 10.0, avg_ms: 12.0, max_ms: 15.0, jitter_ms: 1.0, rtts_ms: vec![], error: None,
            },
            dns: DnsReport { ok: true, elapsed_ms: 5.0, ips: vec!["192.0.2.1".into()], cached: false, test_name: None, error: None },
            tcp: TcpReport { ok: true, port: 443, elapsed_ms: 10.0, error: None },
            http: HttpReport {
                ok: true, url: "https://example.com".into(), status: 200, status_text: "OK".into(),
                ttfb_ms: 50.0, total_ms: 50.0, error: None,
            },
            speed: speed(0.0, 0.0),
            issue_detected: false,
            issue_summary: String::new(),
            issues: vec![],
        }
    }

    fn speed(down: f64, up: f64) -> SpeedReport {
        SpeedReport {
            skipped: false, download_mbps: down, upload_mbps: up,
            download_bytes: 0, upload_bytes: 0, error: None,
        }
    }

    fn state() -> TuiState {
        TuiState::new("example.com".into(), true)
    }

    fn render(state: &TuiState, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, state)).unwrap();
        t.backend().to_string()
    }

    const SECTIONS: [&str; 20] = [
        "Pause", "Restart", "Generate Report", "Ask AI", "Quit", "LATENCY", "JITTER", "PACKET LOSS", "TCP (443)",
        "DNS RESOLUTION", "HTTP TTFB", "DOWNLOAD", "UPLOAD", "ZSCALER", "BASELINE", "ERROR SAMPLES",
        "POTENTIAL ISSUES", "RECOMMENDATIONS", "Event Log", "192.0.2.1",
    ];

    #[test]
    fn every_section_is_visible_in_full_and_compact_layouts() {
        let mut s = state();
        s.apply(Update::Checks(Box::new(report())));
        for (w, h) in [(140, 50), (100, FULL_HEIGHT), (80, 24)] {
            let screen = render(&s, w, h);
            for section in SECTIONS {
                assert!(screen.contains(section), "{section} missing at {w}x{h}:\n{screen}");
            }
        }
    }

    #[test]
    fn the_network_in_use_is_shown_and_changes_are_logged() {
        let mut s = state();
        s.apply(Update::Checks(Box::new(report())));
        assert!(render(&s, 80, 24).contains("Ethernet (eth0)"));
        // Too narrow for the name, but the kind stays.
        let narrow = render(&s, 60, 24);
        assert!(narrow.contains("Ethernet  LIVE") && !narrow.contains("eth0"), "{narrow}");
        assert!(!s.logs.iter().any(|l| l.contains("network changed")));

        let mut r = report();
        r.network = Some(Link { kind: LinkKind::Wifi, name: "wlan0".into() });
        s.apply(Update::Checks(Box::new(r)));
        assert!(render(&s, 80, 24).contains("Wi-Fi (wlan0)"));
        assert!(s.logs.iter().any(|l| l.ends_with("network changed: Ethernet (eth0) -> Wi-Fi (wlan0)")));

        s.show_report = true;
        assert!(render(&s, 100, 40).contains("Network: Wi-Fi (wlan0)"));
    }

    #[test]
    fn tiny_terminals_do_not_panic() {
        let mut s = state();
        s.apply(Update::Checks(Box::new(report())));
        for show_report in [false, true] {
            s.show_report = show_report;
            for (w, h) in [(1, 1), (5, 2), (20, 5), (40, 12)] {
                render(&s, w, h);
                button_rects(Rect::new(0, 0, w, h));
            }
        }
    }

    #[test]
    fn first_good_speed_test_is_the_baseline_and_drops_are_issues() {
        let mut s = state();
        s.apply(Update::Checks(Box::new(report())));
        s.apply(Update::Speed(speed(100.0, 50.0)));
        assert_eq!(s.baseline, Some((100.0, 50.0)));
        assert!(s.issues().is_empty());

        s.apply(Update::Speed(speed(60.0, 45.0)));
        assert_eq!(s.baseline, Some((100.0, 50.0)));
        let codes: Vec<String> = s.issues().into_iter().map(|i| i.code).collect();
        assert_eq!(codes, ["slow_download"]);
        assert!(render(&s, 140, 50).contains("below baseline"));
    }

    #[test]
    fn failed_speed_test_never_becomes_the_baseline() {
        let mut s = state();
        s.apply(Update::Speed(SpeedReport { error: Some("upload: x".into()), ..speed(100.0, 0.0) }));
        assert_eq!(s.baseline, None);
        assert_eq!(s.errors.len(), 1);
    }

    #[test]
    fn restart_forgets_measurements_but_keeps_target_and_log() {
        let mut s = state();
        s.apply(Update::Checks(Box::new(report())));
        s.apply(Update::Speed(speed(100.0, 50.0)));
        s.paused = true;
        s.restart();
        assert!(s.latest.is_none() && s.baseline.is_none() && !s.paused);
        assert_eq!(s.target, "example.com");
        assert!(s.speed_enabled && s.logs.len() == 3);
    }

    #[test]
    fn clicks_hit_the_button_under_the_cursor() {
        let mut s = state();
        let root = Rect::new(0, 0, 80, 24);
        for (rect, action) in button_rects(root).into_iter().zip(BUTTONS) {
            assert_eq!(on_click(&mut s, root, Position::new(rect.x, rect.y)), Some(action));
        }
        assert_eq!(on_click(&mut s, root, Position::new(5, 10)), None);
        // With the report open, a click only closes it.
        s.show_report = true;
        assert_eq!(on_click(&mut s, root, Position::new(0, 1)), None);
        assert!(!s.show_report);
    }

    #[test]
    fn no_reply_is_not_shown_as_zero_latency() {
        let mut s = state();
        let mut r = report();
        r.ping.received = 0;
        r.ping.loss_pct = 100.0;
        s.apply(Update::Checks(Box::new(r)));
        assert!(render(&s, 140, 50).contains("NO REPLY"));
    }

    #[test]
    fn live_pings_move_the_latency_graph_between_checks() {
        let mut s = state();
        s.apply(Update::Checks(Box::new(report())));
        for ms in [Some(10.0), None, Some(80.0)] {
            s.apply(Update::Ping(ms));
        }
        assert_eq!(sparkline(&s.pings, 8), "▂×█");
        assert_eq!(sparkline(&s.pings, 2), "×█");
        for (w, h) in [(140, 50), (80, 24)] {
            let screen = render(&s, w, h);
            assert!(screen.contains("80.0 ms") && screen.contains("▂×█"), "{screen}");
        }
    }

    #[test]
    fn loss_and_jitter_are_judged_over_many_live_pings() {
        let mut s = state();
        let mut r = report();
        r.ping.received = 3;
        r.ping.loss_pct = 25.0;
        s.apply(Update::Checks(Box::new(r)));
        assert_eq!(s.issues()[0].code, "packet_loss");

        for _ in 0..PING_WINDOW_MIN {
            s.apply(Update::Ping(Some(10.0)));
        }
        assert!(s.issues().is_empty(), "live pings show no loss: {:?}", s.issues());

        for _ in 0..5 {
            s.apply(Update::Ping(None));
        }
        assert_eq!(s.issues()[0].level, "error");
        assert!(render(&s, 140, 50).contains("20/25 replies"));

        // Old samples leave the window.
        for _ in 0..PING_WINDOW {
            s.apply(Update::Ping(Some(10.0)));
        }
        assert!(s.issues().is_empty());
    }

    #[test]
    fn failed_speed_and_zscaler_tests_are_issues() {
        let mut s = state();
        s.apply(Update::Checks(Box::new(report())));
        s.apply(Update::Speed(SpeedReport { error: Some("download: x".into()), ..speed(0.0, 0.0) }));
        s.apply(Update::Zscaler(None));
        let codes: Vec<String> = s.issues().into_iter().map(|i| i.code).collect();
        assert_eq!(codes, ["speed_failure", "zscaler_unreachable"]);
        assert!(!render(&s, 140, 50).contains("looks stable"));
    }

    #[test]
    fn dns_failure_takes_one_error_sample() {
        let mut s = state();
        let mut r = report();
        r.dns.ok = false;
        r.dns.error = Some("no such host".into());
        r.tcp.error = Some("no such host".into());
        r.http.error = Some("no such host".into());
        s.apply(Update::Checks(Box::new(r)));
        assert_eq!(s.errors.len(), 1);
    }

    #[test]
    fn ai_popup_shows_the_question_and_closes_on_click() {
        let mut s = state();
        assert!(s.ai_question().is_none(), "nothing to ask before the first check");
        let mut r = report();
        r.http.status = 503;
        s.apply(Update::Checks(Box::new(r)));
        s.apply(Update::Speed(speed(100.0, 50.0)));
        let question = s.ai_question().unwrap();
        assert!(question.contains("HTTP status 503") && question.contains("100 Mbps down"));
        assert!(!question.contains("example.com"), "{question}");

        let popup = |answer, opened| Some(AiPopup { question: question.clone(), answer, opened });
        let long = "word ".repeat(140);
        for (answer, opened, shown) in [
            (None, None, "Asking Kilo AI"),
            (Some(Ok("Restart it.".to_string())), None, "Restart it."),
            (Some(Ok(long)), Some(true), "Opening the browser"),
            (Some(Err("busy".to_string())), Some(false), "HTTP status 503"),
        ] {
            s.ai = popup(answer, opened);
            for (w, h) in [(140, 50), (80, 24)] {
                let screen = render(&s, w, h);
                assert!(screen.contains(shown) && screen.contains("AI can be wrong"), "{screen}");
            }
            render(&s, 5, 2);
            assert_eq!(on_click(&mut s, Rect::new(0, 0, 80, 24), Position::new(0, 1)), None);
            assert!(s.ai.is_none());
        }
    }

    #[test]
    fn ai_answers_only_reach_the_popup_that_asked() {
        let mut s = state();
        let answer = |q: &str| Update::AiAnswer { question: q.into(), answer: Ok("x".into()) };
        s.apply(answer("old"));
        assert!(s.ai.is_none(), "a late answer must not reopen the popup");
        s.ai = Some(AiPopup { question: "new".into(), answer: None, opened: None });
        s.apply(answer("old"));
        assert!(s.ai.as_ref().unwrap().answer.is_none());
        s.apply(answer("new"));
        assert!(s.ai.as_ref().unwrap().answer.is_some());

        let (tx, _rx) = mpsc::channel(1);
        assert_eq!(on_key(&mut s, KeyCode::Char('b').into(), &tx), Some(Action::AiInBrowser));
        assert_eq!(on_key(&mut s, KeyCode::Char('q').into(), &tx), None);
        assert!(s.ai.is_none());
    }

    fn go(s: &mut TuiState, n: i64, from: i64, router: Reach, internet: Reach, target: Reach) {
        for i in 0..n {
            let sample = path::tests::sample(router, internet, target);
            s.apply(Update::Path(Sample { at: from + i, link: Some(LinkKind::Ethernet), ..sample }));
        }
    }

    #[test]
    fn an_outage_is_one_finding_that_says_where() {
        let mut s = state();
        let ok = Reach::Ping(3.0);
        let mut r = report();
        r.ping.received = 0;
        r.tcp.ok = false;
        r.http.ok = false;
        s.apply(Update::Checks(Box::new(r)));
        s.apply(Update::Zscaler(None));
        go(&mut s, 5, 0, ok, ok, ok);
        for (router, internet, code, text) in [
            (ok, Reach::Down, "provider_down", "your provider or modem"),
            (Reach::Down, Reach::Down, "local_network_down", "your cable or router"),
            (ok, ok, "target_down", "only the target"),
        ] {
            go(&mut s, 3, 10, router, internet, Reach::Down);
            let codes: Vec<String> = s.issues().into_iter().map(|i| i.code).collect();
            assert_eq!(codes, [code]);
            for (w, h) in [(140, 50), (80, 24)] {
                let screen = render(&s, w, h);
                assert!(screen.contains(text), "{text} missing:\n{screen}");
            }
        }
        let question = s.ai_question().unwrap();
        assert!(question.contains("target down") && question.contains("home router answers in 3 ms"), "{question}");
        assert!(!question.contains("example.com"));
    }

    #[test]
    fn loss_says_which_part_causes_it() {
        let mut s = state();
        s.apply(Update::Checks(Box::new(report())));
        for i in 0..40 {
            let (ms, net) = if i % 5 == 0 { (None, Reach::Down) } else { (Some(9.0), Reach::Ping(9.0)) };
            s.apply(Update::Ping(ms));
            go(&mut s, 1, i, Reach::Ping(1.0), net, net);
        }
        assert!(s.issues()[0].message.contains("(cause: your provider or modem)"), "{:?}", s.issues());
    }

    #[test]
    fn history_popup_includes_the_running_session_and_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("network_tool-tui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = state();
        assert!(s.history_lines()[0].contains("not being recorded"));
        s.history_file = Some(dir.join("history.jsonl"));
        let (ok, down, now) = (Reach::Ping(3.0), Reach::Down, crate::report::unix_now() - 100);
        go(&mut s, 5, now, ok, ok, ok);
        go(&mut s, 20, now + 5, ok, down, down);
        s.restart();
        go(&mut s, 5, now + 25, ok, ok, ok);
        assert!(s.logs.iter().any(|l| l.contains("connection back after 20 s")), "{:?}", s.logs);
        s.history = Some(s.history_lines());
        let screen = render(&s, 80, 24);
        assert!(screen.contains("1 outage of 20 s:") && screen.contains("20 s on Ethernet: your provider or modem"), "{screen}");
        assert!(s.close_popup() && s.history.is_none());
        let records = s.tracker.finish();
        s.store(&records);
        assert_eq!(history::load(&dir.join("history.jsonl"), 0).unwrap().len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
