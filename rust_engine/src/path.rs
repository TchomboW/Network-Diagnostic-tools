//! "Where's the problem?": probes the router, the internet and the target side
//! by side, so that a fault can be pinned to one part of the way.
//!
//! Every step counts as alive when it answers a ping *or* a TCP connection
//! (a refused one is an answer too), because many hosts block ping.

use crate::{engine::Engine, http, icmp, issues::LATENCY_WARN_MS, link::{self, LinkKind}, report::unix_now};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

/// Well-known addresses that stand for "the internet".
const ANCHORS: [IpAddr; 2] =
    [IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))];
const ANCHOR_PORT: u16 = 443;
const ROUTER_PORT: u16 = 80;
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
/// Start the next way to test a host if there is no answer by then.
const HEDGE: Duration = Duration::from_millis(400);
/// How long a router address is trusted while the router answers...
const GATEWAY_TTL: Duration = Duration::from_secs(10);
/// ...and while it does not (the network may have changed).
const GATEWAY_RETRY: Duration = Duration::from_secs(5);
/// Use the other anchor after this many unanswered pings in a row.
const ANCHOR_SWAP: u32 = 5;

/// Samples (about one per second) used to judge loss and latency...
const WINDOW: usize = 60;
/// ...once there are this many.
const WINDOW_MIN: usize = 20;
/// A fault needs this many failed samples in a row; a single one means little.
pub const FAULT_SAMPLES: usize = 3;
const LOSS_BAD_PCT: f64 = 5.0;
const LOSS_BAD_MIN: usize = 3;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Reach {
    /// Answered a ping, in milliseconds.
    Ping(f64),
    /// Did not answer the ping, but a TCP connection, in milliseconds.
    Alive(f64),
    Down,
    /// Cannot be tested, or was never seen answering anything.
    Unknown,
}

impl Reach {
    pub fn up(self) -> bool {
        matches!(self, Reach::Ping(_) | Reach::Alive(_))
    }
    pub fn ping_ms(self) -> Option<f64> {
        match self {
            Reach::Ping(ms) => Some(ms),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Sample {
    /// Unix time at which the probes were sent.
    pub at: i64,
    /// False when this computer has no route to anywhere.
    pub connected: bool,
    pub router: Reach,
    pub internet: Reach,
    pub target: Reach,
    /// The target's name has no address right now.
    pub no_address: bool,
    /// The target is in a private network: reaching it says nothing about the
    /// internet.
    pub target_local: bool,
    /// The connection in use, or the last known one: an unplugged cable takes
    /// the route, and with it the answer, away.
    pub link: Option<LinkKind>,
}

/// Where a fault is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    /// This computer, its Wi-Fi or cable, or the router.
    Local,
    /// Behind the router: modem, line or provider.
    Provider,
    /// Local or provider; the router does not answer, so nobody can tell.
    Network,
    Dns,
    Target,
}

impl Place {
    /// `link` is the connection that was in use.
    pub fn label(self, link: Option<LinkKind>) -> &'static str {
        match self {
            Place::Local => match link {
                Some(LinkKind::Wifi) => "your Wi-Fi or router",
                Some(LinkKind::Ethernet) => "your cable or router",
                Some(LinkKind::Mobile) => "your mobile connection",
                _ => "your Wi-Fi, cable or router",
            },
            Place::Provider => "your provider or modem",
            Place::Network => "your router or provider",
            Place::Dns => "the DNS name lookup",
            Place::Target => "only the target",
        }
    }
}

/// The part of the way that is broken in this one sample, if any.
pub fn locate(s: &Sample) -> Option<Place> {
    let upstream = || match s.router {
        _ if !s.connected => Place::Local,
        Reach::Down => Place::Local,
        Reach::Unknown => Place::Network,
        _ => Place::Provider,
    };
    if s.target.up() {
        // A public target that answers proves that the internet works.
        return (s.target_local && s.internet == Reach::Down).then(upstream);
    }
    if !s.internet.up() {
        return Some(upstream());
    }
    Some(if s.no_address { Place::Dns } else { Place::Target })
}

/// Ping loss in percent (`None` if it never answers pings) and average time.
fn quality(hops: impl Iterator<Item = Reach>) -> (Option<f64>, Option<f64>) {
    let hops: Vec<Reach> = hops.filter(|h| *h != Reach::Unknown).collect();
    let pings: Vec<f64> = hops.iter().filter_map(|h| h.ping_ms()).collect();
    let avg = |v: &[f64]| (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64);
    if pings.is_empty() {
        let alive: Vec<f64> =
            hops.iter().filter_map(|h| if let Reach::Alive(ms) = h { Some(*ms) } else { None }).collect();
        return (None, avg(&alive));
    }
    let lost = hops.len() - pings.len();
    (Some(lost as f64 * 100.0 / hops.len() as f64), avg(&pings))
}

fn is_bad(hops: impl Iterator<Item = Reach> + Clone) -> bool {
    let missed = hops.clone().filter(|h| matches!(h, Reach::Alive(_) | Reach::Down)).count();
    let (loss, avg) = quality(hops);
    (missed >= LOSS_BAD_MIN && loss.is_some_and(|l| l >= LOSS_BAD_PCT))
        || avg.is_some_and(|ms| ms > LATENCY_WARN_MS)
}

/// The recent samples and what they say.
#[derive(Default)]
pub struct PathView {
    samples: VecDeque<Sample>,
}

impl PathView {
    pub fn push(&mut self, s: Sample) {
        // A finished outage is not a slow or lossy connection.
        if self.fault().is_some() && locate(&s).is_none() {
            self.samples.clear();
        }
        self.samples.push_back(s);
        while self.samples.len() > WINDOW {
            self.samples.pop_front();
        }
    }

    pub fn latest(&self) -> Option<&Sample> {
        self.samples.back()
    }

    /// Set while something is down, and not just for one sample.
    pub fn fault(&self) -> Option<Place> {
        let mut last = self.samples.iter().rev().take(FAULT_SAMPLES).map(locate);
        let newest = last.next()??;
        (self.samples.len() >= FAULT_SAMPLES && last.all(|p| p.is_some())).then_some(newest)
    }

    /// Everything answers, but slowly or with losses: the part that causes it.
    pub fn slow_part(&self) -> Option<Place> {
        if self.samples.len() < WINDOW_MIN {
            return None;
        }
        let bad = |hop: fn(&Sample) -> Reach| is_bad(self.samples.iter().map(hop));
        // A busy router answers its own pings late, so it is only to blame
        // when the traffic going through it suffers as well.
        match (bad(|s| s.router), bad(|s| s.internet), bad(|s| s.target)) {
            (true, true, _) => Some(Place::Local),
            (false, true, _) if self.samples.iter().any(|s| s.router.up()) => Some(Place::Provider),
            (false, true, _) => Some(Place::Network),
            (_, false, true) => Some(Place::Target),
            _ => None,
        }
    }

    /// Average times for the AI question; names no addresses.
    pub fn facts(&self) -> Option<String> {
        self.latest()?;
        let hop = |name: &str, hop: fn(&Sample) -> Reach| {
            let state = self.latest().map_or(Reach::Unknown, hop);
            match (state, quality(self.samples.iter().map(hop)).1) {
                (Reach::Unknown, _) => format!("{name} not testable"),
                (Reach::Down, _) => format!("{name} does not answer"),
                (_, Some(ms)) => format!("{name} answers in {ms:.0} ms"),
                _ => format!("{name} answers"),
            }
        };
        Some(format!("{}, {}", hop("home router", |s| s.router), hop("public internet", |s| s.internet)))
    }
}

/// Averages over a group of samples, for the history.
pub fn averages(samples: &[Sample], hop: fn(&Sample) -> Reach) -> (Option<f64>, Option<f64>) {
    quality(samples.iter().map(hop))
}

// ---- probing ---------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
enum Gateway {
    Addr(IpAddr),
    /// There is a default route, but no router address (e.g. a VPN).
    Hidden,
    None,
}

/// Takes the samples. Keeps the router address and what has answered before.
pub struct Prober {
    engine: Engine,
    port: u16,
    gateway: Gateway,
    gateway_read: Option<Instant>,
    /// Last known connection.
    link: Option<LinkKind>,
    /// Only a router that answered before can be "down".
    router_seen: Option<IpAddr>,
    router_up: bool,
    internet_seen: bool,
    anchor: usize,
    anchor_misses: u32,
}

impl Prober {
    pub fn new(engine: Engine) -> Self {
        let cfg = engine.config();
        // An explicit URL names the port that matters.
        let port = reqwest::Url::parse(&http::http_url(&cfg.target))
            .ok()
            .filter(|_| cfg.target.contains("://"))
            .and_then(|u| u.port_or_known_default())
            .unwrap_or(cfg.tcp_port);
        Self {
            engine,
            port,
            gateway: Gateway::Hidden,
            gateway_read: None,
            link: None,
            router_seen: None,
            router_up: false,
            internet_seen: false,
            anchor: 0,
            anchor_misses: 0,
        }
    }

    pub async fn sample(&mut self) -> Sample {
        let at = unix_now();
        self.refresh_gateway().await;
        let router_ip = match self.gateway {
            Gateway::Addr(ip) => Some(ip),
            _ => None,
        };
        let (first, second) = (ANCHORS[self.anchor], ANCHORS[1 - self.anchor]);
        let (router, (internet, primary_ping), (target_ip, target)) = tokio::join!(
            async {
                match router_ip {
                    Some(ip) => reach(ip, ROUTER_PORT).await,
                    None => Reach::Unknown,
                }
            },
            internet(first, second),
            async {
                let ip = self.engine.resolve_target().await;
                match ip {
                    Some(ip) => (Some(ip), reach(ip, self.port).await),
                    None => (None, Reach::Down),
                }
            },
        );

        self.router_up = router.up();
        if router.up() {
            self.router_seen = router_ip;
        }
        let router =
            if router == Reach::Down && self.router_seen != router_ip { Reach::Unknown } else { router };

        self.anchor_misses = if primary_ping || !internet.up() { 0 } else { self.anchor_misses + 1 };
        if self.anchor_misses >= ANCHOR_SWAP {
            self.anchor = 1 - self.anchor;
            self.anchor_misses = 0;
        }
        self.internet_seen |= internet.up();
        // Some networks block the anchors although other sites work.
        let internet =
            if internet == Reach::Down && !self.internet_seen && target.up() { Reach::Unknown } else { internet };

        Sample {
            at,
            connected: self.gateway != Gateway::None,
            router,
            internet,
            target,
            no_address: target_ip.is_none(),
            target_local: target_ip.is_some_and(is_local),
            link: self.link,
        }
    }

    async fn refresh_gateway(&mut self) {
        let ttl = if self.router_up { GATEWAY_TTL } else { GATEWAY_RETRY };
        if self.gateway_read.is_some_and(|t| t.elapsed() < ttl) {
            return;
        }
        let read = || {
            let (gateway, interface) = read_route();
            (gateway, interface.and_then(|i| link::describe(&i)))
        };
        let (gateway, link) = tokio::task::spawn_blocking(read).await.unwrap_or((Gateway::Hidden, None));
        self.gateway = gateway;
        self.link = link.map(|l| l.kind).or(self.link);
        self.gateway_read = Some(Instant::now());
    }
}

/// Ping, or a TCP connection for hosts that do not answer pings. The second
/// try starts before the first one is given up, to notice faults quickly.
async fn reach(ip: IpAddr, port: u16) -> Reach {
    let ping = async { icmp::ping_once(ip, PROBE_TIMEOUT).await.map(|d| d.as_secs_f64() * 1000.0) };
    let tcp = async {
        tokio::time::sleep(HEDGE).await;
        let start = Instant::now();
        let alive = match tokio::time::timeout(PROBE_TIMEOUT, TcpStream::connect((ip, port))).await {
            Ok(Ok(_)) => true,
            Ok(Err(e)) => e.kind() == std::io::ErrorKind::ConnectionRefused,
            Err(_) => false,
        };
        alive.then(|| start.elapsed().as_secs_f64() * 1000.0)
    };
    match prefer(ping, tcp).await {
        Ok(ms) => Reach::Ping(ms),
        Err(Some(ms)) => Reach::Alive(ms),
        Err(None) => Reach::Down,
    }
}

/// `Ok` as soon as `first` succeeds; otherwise what `second`, running at the
/// same time, came to.
async fn prefer<T, U>(
    first: impl std::future::Future<Output = Option<T>>,
    second: impl std::future::Future<Output = U>,
) -> Result<T, U> {
    let (mut first, mut second) = (std::pin::pin!(first), std::pin::pin!(second));
    tokio::select! {
        a = &mut first => match a {
            Some(a) => Ok(a),
            None => Err(second.await),
        },
        b = &mut second => first.await.ok_or(b),
    }
}

/// Asks the second anchor only if the first is silent. The flag tells whether
/// the first one answered its ping.
async fn internet(first: IpAddr, second: IpAddr) -> (Reach, bool) {
    let primary = async { Some(reach(first, ANCHOR_PORT).await).filter(|r| r.up()) };
    let backup = async {
        tokio::time::sleep(HEDGE).await;
        reach(second, ANCHOR_PORT).await
    };
    match prefer(primary, backup).await {
        Ok(r) => (r, r.ping_ms().is_some()),
        // The first ping did get lost; do not hide that.
        Err(Reach::Ping(ms)) => (Reach::Alive(ms), false),
        Err(r) => (r, false),
    }
}

fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback() || first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80
        }
    }
}

/// The router and the interface of the default route. The interface is a name,
/// on Windows its IPv4 address.
type Route = (Gateway, Option<String>);
const UNREADABLE: Route = (Gateway::Hidden, None);

pub fn default_interface() -> Option<String> {
    read_route().1
}

/// The IPv4 default route of this computer.
fn read_route() -> Route {
    if cfg!(target_os = "linux") {
        return std::fs::read_to_string("/proc/net/route").map_or(UNREADABLE, |t| parse_linux(&t));
    }
    let run = |program: &str, args: &[&str]| {
        Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::piped()).output().ok()
    };
    if cfg!(target_os = "windows") {
        run("route", &["print", "-4", "0.0.0.0"])
            .map_or(UNREADABLE, |o| parse_windows(&String::from_utf8_lossy(&o.stdout)))
    } else {
        run("route", &["-n", "get", "default"]).map_or(UNREADABLE, |o| {
            parse_macos(&String::from_utf8_lossy(&o.stdout), &String::from_utf8_lossy(&o.stderr))
        })
    }
}

/// Columns: Iface Destination Gateway Flags RefCnt Use Metric Mask ...
/// Addresses are little-endian hex.
fn parse_linux(table: &str) -> Route {
    let best = table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 8 || f[1] != "00000000" || f[7] != "00000000" {
                return None;
            }
            Some((f[6].parse::<u32>().ok()?, u32::from_str_radix(f[2], 16).ok()?, f[0]))
        })
        .min_by_key(|(metric, ..)| *metric);
    match best {
        None => (Gateway::None, None),
        Some((_, 0, interface)) => (Gateway::Hidden, Some(interface.into())),
        Some((_, ip, interface)) => {
            (Gateway::Addr(Ipv4Addr::from(ip.to_le_bytes()).into()), Some(interface.into()))
        }
    }
}

/// Rows: 0.0.0.0 0.0.0.0 <gateway, or a translated "On-link"> <interface> <metric>
fn parse_windows(table: &str) -> Route {
    table
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 5 || f[0] != "0.0.0.0" || f[1] != "0.0.0.0" {
                return None;
            }
            // Persistent routes have no interface and a word as metric.
            let metric = f[f.len() - 1].parse::<u32>().ok()?;
            let gateway = f[2].parse().map_or(Gateway::Hidden, Gateway::Addr);
            // Counted from the end: "On-link" can be several words.
            Some((metric, gateway, f[f.len() - 2]))
        })
        .min_by_key(|(metric, ..)| *metric)
        .map_or((Gateway::None, None), |(_, gateway, interface)| (gateway, Some(interface.into())))
}

fn parse_macos(out: &str, err: &str) -> Route {
    let field = |name: &str| out.lines().find_map(|l| l.trim().strip_prefix(name)).map(str::trim);
    let gateway = match field("gateway:").map(str::parse) {
        Some(Ok(ip)) => Gateway::Addr(ip),
        _ if err.contains("not in table") => Gateway::None,
        _ => Gateway::Hidden,
    };
    (gateway, field("interface:").map(Into::into))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn sample(router: Reach, internet: Reach, target: Reach) -> Sample {
        Sample { at: 0, connected: true, router, internet, target, no_address: false, target_local: false, link: None }
    }
    const OK: Reach = Reach::Ping(5.0);
    use Reach::{Alive, Down, Ping, Unknown};

    #[test]
    fn one_sample_names_the_broken_part() {
        for (router, internet, target, expected) in [
            (OK, OK, OK, None),
            (OK, OK, Alive(9.0), None),
            (OK, OK, Down, Some(Place::Target)),
            (OK, Down, Down, Some(Place::Provider)),
            (Down, Down, Down, Some(Place::Local)),
            (Unknown, Down, Down, Some(Place::Network)),
            // Blocked anchors or a silent router do not matter if it works.
            (OK, Down, OK, None),
            (Down, OK, OK, None),
        ] {
            assert_eq!(locate(&sample(router, internet, target)), expected, "{router:?} {internet:?} {target:?}");
        }
        let s = sample(Unknown, Down, Down);
        assert_eq!(locate(&Sample { connected: false, ..s }), Some(Place::Local));
        let s = sample(OK, OK, Down);
        assert_eq!(locate(&Sample { no_address: true, ..s }), Some(Place::Dns));
    }

    #[test]
    fn a_target_at_home_does_not_prove_that_the_internet_works() {
        let s = Sample { target_local: true, ..sample(OK, Down, OK) };
        assert_eq!(locate(&s), Some(Place::Provider));
        assert_eq!(locate(&Sample { internet: Unknown, ..s }), None);
    }

    #[test]
    fn a_fault_needs_several_failures_in_a_row() {
        let mut v = PathView::default();
        for _ in 0..FAULT_SAMPLES - 1 {
            v.push(sample(OK, Down, Down));
            assert_eq!(v.fault(), None);
        }
        v.push(sample(OK, Down, Down));
        assert_eq!(v.fault(), Some(Place::Provider));
        for _ in 0..WINDOW_MIN {
            v.push(sample(OK, OK, OK));
            assert_eq!((v.fault(), v.slow_part()), (None, None));
        }
    }

    fn slow(make: impl Fn(usize) -> Sample) -> Option<Place> {
        let mut v = PathView::default();
        (0..WINDOW).for_each(|i| v.push(make(i)));
        v.slow_part()
    }

    #[test]
    fn losses_and_delays_are_pinned_to_the_first_bad_part() {
        let lossy = |i: usize| if i % 10 == 0 { Alive(1000.0) } else { OK };
        assert_eq!(slow(|_| sample(OK, OK, OK)), None);
        assert_eq!(slow(|i| sample(lossy(i), lossy(i), lossy(i))), Some(Place::Local));
        assert_eq!(slow(|i| sample(OK, lossy(i), lossy(i))), Some(Place::Provider));
        assert_eq!(slow(|i| sample(Unknown, lossy(i), lossy(i))), Some(Place::Network));
        assert_eq!(slow(|_| sample(OK, OK, Ping(400.0))), Some(Place::Target));
        // Routers often answer their own pings late.
        assert_eq!(slow(|i| sample(lossy(i), OK, OK)), None);
        // One lost ping, or a host that never answers pings, is no fault.
        assert_eq!(slow(|i| sample(OK, OK, if i == 5 { Down } else { OK })), None);
        assert_eq!(slow(|_| sample(OK, OK, Alive(20.0))), None);
    }

    #[test]
    fn default_routes_of_all_systems() {
        let head = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n";
        let wifi = "wlan0\t00000000\t0101A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n";
        let lan = "eth0\t00000000\tFE2BA8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n";
        let subnet = "eth0\t002BA8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n";
        let vpn = "tun0\t00000000\t00000000\t0001\t0\t0\t50\t00000000\t0\t0\t0\n";
        let on = |interface: &str| Some(interface.to_string());
        let addr = |s: &str| Gateway::Addr(s.parse().unwrap());
        assert_eq!(parse_linux(&format!("{head}{wifi}{lan}{subnet}")), (addr("192.168.43.254"), on("eth0")));
        assert_eq!(parse_linux(&format!("{head}{wifi}{subnet}")), (addr("192.168.1.1"), on("wlan0")));
        assert_eq!(parse_linux(&format!("{head}{lan}{vpn}")), (Gateway::Hidden, on("tun0")));
        assert_eq!(parse_linux(&format!("{head}{subnet}")), (Gateway::None, None));

        let win = "Active Routes:\n  0.0.0.0  0.0.0.0  192.168.1.1  192.168.1.23  35\n\
                   0.0.0.0  0.0.0.0  10.0.0.1  10.0.0.9  25\nPersistent Routes:\n  0.0.0.0  0.0.0.0  10.9.9.9  Default\n";
        assert_eq!(parse_windows(win), (addr("10.0.0.1"), on("10.0.0.9")));
        assert_eq!(
            parse_windows("  0.0.0.0  0.0.0.0  Auf Verbindung  10.8.0.2  5\n"),
            (Gateway::Hidden, on("10.8.0.2"))
        );
        assert_eq!(parse_windows("Active Routes:\n  None\n"), (Gateway::None, None));

        let mac = "   route to: default\n    gateway: 192.168.1.1\n  interface: en0\n";
        assert_eq!(parse_macos(mac, ""), (addr("192.168.1.1"), on("en0")));
        assert_eq!(parse_macos("  interface: utun3\n", ""), (Gateway::Hidden, on("utun3")));
        assert_eq!(parse_macos("", "route: writing to routing socket: not in table"), (Gateway::None, None));
    }

    #[tokio::test]
    async fn a_refused_connection_is_an_answer() {
        assert!(reach(IpAddr::V4(Ipv4Addr::LOCALHOST), 1).await.up());
    }
}
