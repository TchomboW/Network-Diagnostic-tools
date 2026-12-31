//! Outage history: keeps the dashboard's measurements in a local file and
//! summarizes them ("2 outages, longest 40 s, slowest at 21:00").
//!
//! One JSON object per line: an `Outage`, or `Stats` over a few minutes. The
//! file never leaves this computer.

use crate::link::LinkKind;
use crate::path::{self, Place, Sample, FAULT_SAMPLES};
use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

const STATS_SECS: i64 = 300;
/// A longer pause between samples (sleep, pause key) is not observed time.
const MAX_GAP_SECS: i64 = 60;
const KEEP_DAYS: i64 = 90;
/// Rewrite the file only when this much is outdated, not on every start.
const PRUNE_SLACK_DAYS: i64 = 7;
const DAY: i64 = 86_400;
/// An hour is called slow if it is this much worse than the average.
const SLOW_RATIO: f64 = 1.5;
const SLOW_MIN_MS: f64 = 10.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Record {
    Outage(Outage),
    Stats(Stats),
}

/// Times are Unix seconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outage {
    pub start: i64,
    pub end: i64,
    pub place: Place,
    pub target: String,
    /// Still down when it was last observed.
    #[serde(default)]
    pub ongoing: bool,
    /// The connection in use when it began. Older records do not have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkKind>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    pub start: i64,
    pub end: i64,
    pub target: String,
    pub samples: usize,
    pub router_ms: Option<f64>,
    pub internet_ms: Option<f64>,
    pub internet_loss_pct: Option<f64>,
    pub target_ms: Option<f64>,
    pub target_loss_pct: Option<f64>,
}

impl Record {
    fn span(&self) -> (i64, i64) {
        match self {
            Record::Outage(o) => (o.start, o.end),
            Record::Stats(s) => (s.start, s.end),
        }
    }
}

/// What `Tracker::push` noticed.
#[derive(Debug, PartialEq)]
pub enum Event {
    Lost(Place),
    Back { secs: i64 },
}

/// Turns samples into records. Pure: the caller stores what it returns.
#[derive(Default)]
pub struct Tracker {
    target: String,
    group: Vec<Sample>,
    /// Failed samples in a row.
    failing: Vec<(i64, Place)>,
    /// The connection before `failing` began; it may change during an outage.
    link: Option<LinkKind>,
    /// A target that never answered (e.g. a typo) has no outages.
    target_seen: bool,
}

impl Tracker {
    pub fn new(target: &str) -> Self {
        Self { target: target.into(), ..Default::default() }
    }

    pub fn push(&mut self, s: Sample) -> (Vec<Record>, Option<Event>) {
        let (mut done, mut event) = (vec![], None);
        if self.group.last().is_some_and(|last| s.at - last.at > MAX_GAP_SECS) {
            done = self.finish();
        }

        self.target_seen |= s.target.up();
        let place = path::locate(&s)
            .filter(|p| self.target_seen || !matches!(p, Place::Target | Place::Dns));
        match place {
            Some(p) => {
                self.link = self.link.or(s.link);
                self.failing.push((s.at, p));
                if self.failing.len() == FAULT_SAMPLES {
                    event = Some(Event::Lost(p));
                }
            }
            None => {
                if let Some(o) = self.outage(s.at, false) {
                    event = Some(Event::Back { secs: o.end - o.start });
                    done.push(Record::Outage(o));
                }
                self.failing.clear();
                self.link = s.link;
            }
        }

        if self.group.first().is_some_and(|first| s.at - first.at >= STATS_SECS) {
            done.extend(self.stats(s.at));
            self.group.clear();
        }
        self.group.push(s);
        (done, event)
    }

    /// Everything not returned yet, for the summary of a running session.
    pub fn pending(&self) -> Vec<Record> {
        let Some(last) = self.group.last() else { return vec![] };
        self.outage(last.at, true).map(Record::Outage).into_iter().chain(self.stats(last.at)).collect()
    }

    /// Ends the session; the tracker starts afresh.
    pub fn finish(&mut self) -> Vec<Record> {
        let records = self.pending();
        self.group.clear();
        self.failing.clear();
        self.link = None;
        records
    }

    fn outage(&self, end: i64, ongoing: bool) -> Option<Outage> {
        if self.failing.len() < FAULT_SAMPLES {
            return None;
        }
        // The first and last samples may catch a half-broken state.
        let mut votes = BTreeMap::new();
        self.failing.iter().for_each(|(_, p)| *votes.entry(*p).or_insert(0) += 1);
        let place = votes.into_iter().max_by_key(|(_, n)| *n)?.0;
        Some(Outage { start: self.failing[0].0, end, place, target: self.target.clone(), ongoing, link: self.link })
    }

    fn stats(&self, end: i64) -> Option<Record> {
        let g = &self.group;
        let round = |v: Option<f64>| v.map(crate::report::round2);
        let (router_ms, internet, target) = (
            path::averages(g, |s| s.router).1,
            path::averages(g, |s| s.internet),
            path::averages(g, |s| s.target),
        );
        Some(Record::Stats(Stats {
            start: g.first()?.at,
            end,
            target: self.target.clone(),
            samples: g.len(),
            router_ms: round(router_ms),
            internet_ms: round(internet.1),
            internet_loss_pct: round(internet.0),
            target_ms: round(target.1),
            target_loss_pct: round(target.0),
        }))
    }
}

// ---- file ------------------------------------------------------------------

/// Where the history is kept; `None` if the system names no home directory.
pub fn default_file() -> Option<PathBuf> {
    let dir = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(target_os = "windows") {
        dir("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        dir("HOME").map(|h| h.join("Library/Application Support"))
    } else {
        dir("XDG_STATE_HOME").or_else(|| dir("HOME").map(|h| h.join(".local/state")))
    };
    Some(base?.join("network_tool").join("history.jsonl"))
}

pub fn append(file: &Path, records: &[Record]) -> io::Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut text = String::new();
    for r in records {
        text += &serde_json::to_string(r)?;
        text.push('\n');
    }
    // One write, so that two running dashboards do not mix their lines.
    fs::OpenOptions::new().create(true).append(true).open(file)?.write_all(text.as_bytes())
}

/// All records that end after `since`. Damaged lines are skipped, a missing
/// file is an empty history.
pub fn load(file: &Path, since: i64) -> io::Result<Vec<Record>> {
    let file = match fs::File::open(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        other => other?,
    };
    let mut records = vec![];
    for line in io::BufReader::new(file).split(b'\n') {
        if let Ok(r) = serde_json::from_slice::<Record>(&line?) {
            if r.span().1 >= since {
                records.push(r);
            }
        }
    }
    Ok(records)
}

/// Drops records older than `KEEP_DAYS`.
pub fn prune(file: &Path, now: i64) -> io::Result<()> {
    let limit = now - KEEP_DAYS * DAY;
    let mut all = load(file, i64::MIN)?;
    if !all.first().is_some_and(|r| r.span().1 < limit - PRUNE_SLACK_DAYS * DAY) {
        return Ok(());
    }
    all.retain(|r| r.span().1 >= limit);
    let new = file.with_extension("tmp");
    let _ = fs::remove_file(&new);
    append(&new, &all)?;
    if all.is_empty() {
        return fs::remove_file(file);
    }
    fs::rename(&new, file)
}

// ---- summary ---------------------------------------------------------------

/// "45 s", "3 min 5 s", "9 h 12 min"
pub fn span(secs: i64) -> String {
    match secs.max(0) {
        s @ 0..=59 => format!("{s} s"),
        s @ 60..=3599 if s % 60 == 0 => format!("{} min", s / 60),
        s @ 60..=3599 => format!("{} min {} s", s / 60, s % 60),
        s if s % DAY == 0 => format!("{} d", s / DAY),
        s if s < DAY => format!("{} h {} min", s / 3600, s % 3600 / 60),
        s => format!("{} d {} h", s / DAY, s % DAY / 3600),
    }
}

fn local(unix: i64, format: &str) -> String {
    Local.timestamp_opt(unix, 0).single().map_or_else(String::new, |t| t.format(format).to_string())
}

/// Readable lines about the time from `since` to now, in local time. Lists the
/// newest `max_outages` outages.
pub fn summary(records: &[Record], since: i64, max_outages: usize) -> Vec<String> {
    let mut outages: Vec<&Outage> = vec![];
    let mut stats: Vec<&Stats> = vec![];
    for r in records.iter().filter(|r| r.span().1 >= since) {
        match r {
            Record::Outage(o) => outages.push(o),
            Record::Stats(s) => stats.push(s),
        }
    }
    if outages.is_empty() && stats.is_empty() {
        return vec!["Nothing recorded in this time.".into()];
    }
    outages.sort_by_key(|o| o.start);

    let watched: i64 = stats.iter().map(|s| s.end - s.start.max(since)).sum();
    let mut lines = vec![format!("Watched for {}.", span(watched))];
    if outages.is_empty() {
        lines.push("No outages.".into());
    } else {
        let secs = |o: &Outage| o.end - o.start.max(since);
        let total: i64 = outages.iter().map(|o| secs(o)).sum();
        let longest = outages.iter().map(|o| secs(o)).max().unwrap_or(0);
        lines.push(match outages.len() {
            1 => format!("1 outage of {}:", span(total)),
            n => format!("{n} outages, {} in total, longest {}:", span(total), span(longest)),
        });
        for o in outages.iter().rev().take(max_outages) {
            let place = match o.place {
                Place::Target | Place::Dns => format!("{} ({})", o.place.label(o.link), o.target),
                p => p.label(o.link).into(),
            };
            let end = if o.ongoing { ", not over when last seen" } else { "" };
            let on = o.link.map_or(String::new(), |l| format!(" on {}", l.label()));
            lines.push(format!("  {}  {}{on}: {place}{end}", local(o.start, "%a %d %b %H:%M"), span(secs(o))));
        }
        if outages.len() > max_outages {
            lines.push(format!("  ...and {} earlier", outages.len() - max_outages));
        }
    }
    lines.extend(latency(&stats));
    lines.extend(loss(&stats));
    lines
}

/// Average weighted by the number of samples.
fn weighted<'a>(stats: impl Iterator<Item = &'a &'a Stats>, value: fn(&Stats) -> Option<f64>) -> Option<f64> {
    let (sum, n) = stats
        .filter_map(|s| value(s).map(|v| (v * s.samples as f64, s.samples)))
        .fold((0.0, 0), |(sum, n), (v, k)| (sum + v, n + k));
    (n > 0).then_some(sum / n as f64)
}

fn latency(stats: &[&Stats]) -> Option<String> {
    let usual = weighted(stats.iter(), |s| s.internet_ms)?;
    let mut hours: BTreeMap<String, Vec<&Stats>> = BTreeMap::new();
    for s in stats {
        hours.entry(local(s.start, "%Y-%m-%d %H")).or_default().push(s);
    }
    let slowest = hours
        .values()
        .filter_map(|v| Some((weighted(v.iter(), |s| s.internet_ms)?, v[0].start)))
        .max_by(|a, b| a.0.total_cmp(&b.0));
    match slowest {
        Some((ms, at)) if ms > usual * SLOW_RATIO && ms > usual + SLOW_MIN_MS => Some(format!(
            "Internet ping {usual:.0} ms on average; slowest hour {}: {ms:.0} ms.",
            local(at, "%a %H:00")
        )),
        _ => Some(format!("Internet ping {usual:.0} ms on average, no slow hours.")),
    }
}

fn loss(stats: &[&Stats]) -> Option<String> {
    weighted(stats.iter(), |s| s.internet_loss_pct).map(|l| format!("Lost pings to the internet, outages included: {l:.1}%."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path::{tests::sample, Reach};

    const OK: Reach = Reach::Ping(5.0);
    const NOW: i64 = 1_798_700_000;

    fn at(at: i64, router: Reach, internet: Reach, target: Reach) -> Sample {
        Sample { at, ..sample(router, internet, target) }
    }
    fn good(t: i64) -> Sample {
        at(t, OK, OK, OK)
    }
    fn outage(start: i64, secs: i64) -> Record {
        Record::Outage(Outage {
            start, end: start + secs, place: Place::Provider, target: "example.com".into(), ongoing: false, link: None,
        })
    }
    fn stats(start: i64, internet_ms: f64) -> Record {
        Record::Stats(Stats {
            start, end: start + 300, target: "example.com".into(), samples: 300, router_ms: Some(1.0),
            internet_ms: Some(internet_ms), internet_loss_pct: Some(0.0), target_ms: Some(9.0), target_loss_pct: None,
        })
    }
    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("network_tool-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("sub").join("history.jsonl")
    }

    #[test]
    fn an_outage_runs_from_the_first_failure_to_the_first_answer() {
        let mut t = Tracker::new("example.com");
        assert_eq!(t.push(good(0)), (vec![], None));
        // The link breaks at the router's side first, then it is clearly local.
        assert_eq!(t.push(at(10, OK, Reach::Down, Reach::Down)).1, None);
        assert_eq!(t.push(at(12, Reach::Down, Reach::Down, Reach::Down)).1, None);
        assert_eq!(t.push(at(14, Reach::Down, Reach::Down, Reach::Down)).1, Some(Event::Lost(Place::Local)));
        assert!(matches!(&t.pending()[0], Record::Outage(o) if o.ongoing && o.end == 14));
        let (records, event) = t.push(good(50));
        assert_eq!(event, Some(Event::Back { secs: 40 }));
        let expected = Outage { start: 10, end: 50, place: Place::Local, target: "example.com".into(), ongoing: false, link: None };
        assert_eq!(records, [Record::Outage(expected)]);
    }

    #[test]
    fn an_outage_keeps_the_connection_it_began_on() {
        let on = |s: Sample, link| Sample { link: Some(link), ..s };
        let down = |t| at(t, Reach::Down, Reach::Down, Reach::Down);
        let mut t = Tracker::new("example.com");
        t.push(on(good(0), LinkKind::Ethernet));
        t.push(on(down(1), LinkKind::Ethernet));
        // The cable is out; the computer changes to Wi-Fi.
        (2..5).for_each(|i| drop(t.push(on(down(i), LinkKind::Wifi))));
        let (records, _) = t.push(on(good(5), LinkKind::Wifi));
        let text = summary(&records, 0, 5).join("\n");
        assert!(text.contains("4 s on Ethernet: your cable or router"), "{text}");
        let json = serde_json::to_string(&records[0]).unwrap();
        assert!(json.contains(r#""link":"ethernet""#), "{json}");

        // The next one counts for the new connection.
        (6..9).for_each(|i| drop(t.push(on(down(i), LinkKind::Wifi))));
        assert!(matches!(&t.pending()[0], Record::Outage(o) if o.link == Some(LinkKind::Wifi)));
    }

    #[test]
    fn records_from_before_the_connection_was_saved_still_load() {
        let old = r#"{"kind":"outage","start":1,"end":9,"place":"local","target":"example.com"}"#;
        let r: Record = serde_json::from_str(old).unwrap();
        assert!(summary(&[r], 0, 5).join("\n").contains("8 s: your Wi-Fi, cable or router"));
    }

    #[test]
    fn short_failures_and_targets_that_never_answered_are_no_outages() {
        let mut t = Tracker::new("example.com");
        for i in 0..20 {
            let s = if i % 3 == 2 { good(i) } else { at(i, OK, Reach::Down, Reach::Down) };
            assert_eq!(t.push(s), (vec![], None));
        }
        let mut t = Tracker::new("typo.example");
        for i in 0..20 {
            assert_eq!(t.push(at(i, OK, OK, Reach::Down)).1, None);
        }
        assert!(t.finish().iter().all(|r| matches!(r, Record::Stats(_))));
    }

    #[test]
    fn a_sleeping_computer_is_not_an_outage() {
        let mut t = Tracker::new("example.com");
        t.push(good(0));
        for i in 1..=5 {
            t.push(at(i, OK, Reach::Down, Reach::Down));
        }
        let (records, _) = t.push(good(30_000));
        assert!(matches!(&records[0], Record::Outage(o) if o.start == 1 && o.end == 5 && o.ongoing));
        assert!(matches!(&records[1], Record::Stats(s) if s.end == 5));
        assert_eq!(records.len(), 2);
    }

    #[test]
    fn stats_are_written_every_few_minutes() {
        let mut t = Tracker::new("example.com");
        let records: Vec<Record> = (0..=600).flat_map(|i| t.push(good(i)).0).collect();
        assert_eq!(records.len(), 2);
        assert!(matches!(&records[0], Record::Stats(s) if s.samples == 300 && s.internet_ms == Some(5.0)));
    }

    #[test]
    fn records_survive_the_file_and_damaged_lines_do_not_matter() {
        let file = temp("roundtrip");
        assert_eq!(load(&file, 0).unwrap(), []);
        let all = [outage(100, 40), stats(200, 5.0)];
        append(&file, &all[..1]).unwrap();
        fs::OpenOptions::new().append(true).open(&file).unwrap().write_all(b"{\"kind\":\"sta\xff\n\n").unwrap();
        append(&file, &all[1..]).unwrap();
        assert_eq!(load(&file, 0).unwrap(), all);
        assert_eq!(load(&file, 300).unwrap(), all[1..]);
        fs::remove_dir_all(file.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn only_old_records_are_pruned() {
        let file = temp("prune");
        let (old, recent) = (stats(NOW - 120 * DAY, 5.0), stats(NOW - DAY, 5.0));
        append(&file, &[old, recent.clone()]).unwrap();
        prune(&file, NOW - 30 * DAY).unwrap();
        assert_eq!(load(&file, 0).unwrap().len(), 2);
        prune(&file, NOW).unwrap();
        assert_eq!(load(&file, 0).unwrap(), [recent]);
        fs::remove_dir_all(file.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn summary_answers_how_the_night_was() {
        let records: Vec<Record> = (0..36)
            .map(|i| stats(NOW + i * 300, if i >= 24 { 80.0 } else { 5.0 }))
            .chain([outage(NOW + 1000, 40), outage(NOW + 5000, 30), outage(NOW - 9000, 500)])
            .collect();
        let text = summary(&records, NOW, 1).join("\n");
        for part in [
            "Watched for 3 h 0 min.", "2 outages, 1 min 10 s in total, longest 40 s:",
            "30 s: your provider or modem", "...and 1 earlier", "slowest hour", ": 80 ms", "0.0%",
        ] {
            assert!(text.contains(part), "{part} missing:\n{text}");
        }
        assert_eq!(summary(&records, NOW + 9 * DAY, 5), ["Nothing recorded in this time."]);
        let calm = summary(&[stats(NOW, 5.0)], NOW, 5).join("\n");
        assert!(calm.contains("No outages.") && calm.contains("no slow hours"), "{calm}");
    }

    #[test]
    fn spans_are_readable() {
        let shown: Vec<String> = [5, 60, 185, 33_120, 180_000, DAY].into_iter().map(span).collect();
        assert_eq!(shown, ["5 s", "1 min", "3 min 5 s", "9 h 12 min", "2 d 2 h", "1 d"]);
    }
}
