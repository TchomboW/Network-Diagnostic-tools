//! DNS resolution with a TTL cache (parity: Go's utils/dns_cache.go, minus
//! the sharding — a single mutex map is plenty at diagnostic-tool scale, and
//! tokio's Mutex avoids blocking the runtime).

use crate::report::{round2, DnsReport};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

#[derive(Clone)]
struct Entry {
    ips: Vec<IpAddr>,
    /// How long the real lookup took.
    elapsed_ms: f64,
    expires: Instant,
}

pub struct DnsCache {
    ttl: Duration,
    inner: Mutex<HashMap<String, Entry>>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl DnsCache {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            inner: Mutex::new(HashMap::new()),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.hits.load(Ordering::Relaxed), self.misses.load(Ordering::Relaxed))
    }

    async fn get(&self, host: &str) -> Option<(Vec<IpAddr>, f64)> {
        let guard = self.inner.lock().await;
        let entry = guard.get(host)?;
        if Instant::now() < entry.expires {
            Some((entry.ips.clone(), entry.elapsed_ms))
        } else {
            None
        }
    }

    async fn put(&self, host: &str, ips: Vec<IpAddr>, elapsed_ms: f64) {
        let mut guard = self.inner.lock().await;
        guard.insert(
            host.to_string(),
            Entry { ips, elapsed_ms, expires: Instant::now() + self.ttl },
        );
    }
}

/// Name looked up to test the resolver when the target is an IP address.
pub const TEST_NAME: &str = "example.com";

/// Whether an IP target should also get a resolver test. Loopback and local
/// addresses do not: an isolated LAN may have no DNS at all.
pub fn wants_resolver_test(host: &str) -> bool {
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            !(ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified())
        }
        Ok(IpAddr::V6(ip)) => {
            let first = ip.segments()[0];
            let local = first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80;
            !(ip.is_loopback() || ip.is_unspecified() || local)
        }
        Err(_) => false,
    }
}

/// Resolve `host` to IPs, using the cache when fresh. IP literals skip
/// resolution entirely. Blocking getaddrinfo runs on the blocking pool.
pub async fn resolve(host: &str, cache: &DnsCache, timeout: Duration) -> DnsReport {
    if host.parse::<IpAddr>().is_ok() {
        return DnsReport {
            ok: true,
            elapsed_ms: 0.0,
            ips: vec![host.to_string()],
            cached: true,
            test_name: None,
            error: None,
        };
    }

    if let Some((ips, elapsed_ms)) = cache.get(host).await {
        cache.hits.fetch_add(1, Ordering::Relaxed);
        return DnsReport {
            ok: true,
            elapsed_ms,
            ips: ips.iter().map(|i| i.to_string()).collect(),
            cached: true,
            test_name: None,
            error: None,
        };
    }
    cache.misses.fetch_add(1, Ordering::Relaxed);

    let h = host.to_string();
    let start = Instant::now();
    let lookup = tokio::task::spawn_blocking(move || {
        let res = (h.as_str(), 0u16).to_socket_addrs();
        res.map(|iter| iter.map(|sa| sa.ip()).collect::<Vec<IpAddr>>())
            .map_err(|e| e.to_string())
    });

    match tokio::time::timeout(timeout, lookup).await {
        Ok(Ok(Ok(ips))) => {
            let elapsed_ms = round2(start.elapsed().as_secs_f64() * 1000.0);
            // Dedupe, preserve order
            let mut seen = HashSet::new();
            let uniq: Vec<IpAddr> = ips.into_iter().filter(|i| seen.insert(*i)).collect();
            if uniq.is_empty() {
                return DnsReport {
                    ok: false,
                    elapsed_ms,
                    ips: vec![],
                    cached: false,
                    test_name: None,
                    error: Some("no addresses returned".into()),
                };
            }
            cache.put(host, uniq.clone(), elapsed_ms).await;
            DnsReport {
                ok: true,
                elapsed_ms,
                ips: uniq.iter().map(|i| i.to_string()).collect(),
                cached: false,
                test_name: None,
                error: None,
            }
        }
        Ok(Ok(Err(e))) => DnsReport {
            ok: false,
            elapsed_ms: round2(start.elapsed().as_secs_f64() * 1000.0),
            ips: vec![],
            cached: false,
            test_name: None,
            error: Some(e),
        },
        Ok(Err(_join)) => DnsReport {
            ok: false,
            elapsed_ms: round2(start.elapsed().as_secs_f64() * 1000.0),
            ips: vec![],
            cached: false,
            test_name: None,
            error: Some("resolver task panicked".into()),
        },
        Err(_elapsed) => DnsReport {
            ok: false,
            elapsed_ms: round2(timeout.as_secs_f64() * 1000.0),
            ips: vec![],
            cached: false,
            test_name: None,
            error: Some(format!("resolution timed out after {:?}", timeout)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ip_literal_short_circuits() {
        let cache = DnsCache::new(Duration::from_secs(60));
        let r = resolve("8.8.8.8", &cache, Duration::from_secs(2)).await;
        assert!(r.ok);
        assert!(r.cached);
        assert_eq!(r.ips, vec!["8.8.8.8"]);
        assert_eq!(r.elapsed_ms, 0.0);
    }

    #[test]
    fn resolver_test_is_for_public_ip_targets_only() {
        for host in ["8.8.8.8", "2606:4700::1111"] {
            assert!(wants_resolver_test(host), "{host}");
        }
        for host in ["example.com", "127.0.0.1", "192.168.1.1", "10.0.0.1", "169.254.1.1", "::1", "fd00::1", "fe80::1"] {
            assert!(!wants_resolver_test(host), "{host}");
        }
    }

    #[tokio::test]
    async fn localhost_resolves_and_caches() {
        let cache = DnsCache::new(Duration::from_secs(60));
        let t = Duration::from_secs(5);
        let r1 = resolve("localhost", &cache, t).await;
        assert!(r1.ok, "localhost must resolve offline: {:?}", r1.error);
        assert!(!r1.cached);
        let r2 = resolve("localhost", &cache, t).await;
        assert!(r2.ok);
        assert!(r2.cached, "second lookup must hit the cache");
        assert_eq!(r2.elapsed_ms, r1.elapsed_ms, "a slow lookup must stay visible");
        let (hits, misses) = cache.stats();
        assert_eq!(hits, 1);
        assert_eq!(misses, 1);
    }

    #[tokio::test]
    async fn expired_entry_is_re_resolved() {
        let cache = DnsCache::new(Duration::from_millis(1));
        let t = Duration::from_secs(5);
        let r1 = resolve("localhost", &cache, t).await;
        assert!(r1.ok);
        tokio::time::sleep(Duration::from_millis(20)).await;
        let r2 = resolve("localhost", &cache, t).await;
        assert!(r2.ok);
        assert!(!r2.cached, "expired entry must miss");
    }

    #[tokio::test]
    async fn nonexistent_host_fails_gracefully() {
        let cache = DnsCache::new(Duration::from_secs(60));
        let r = resolve("this-host-does-not-exist.invalid", &cache, Duration::from_secs(3)).await;
        assert!(!r.ok);
        assert!(r.error.is_some());
        assert!(r.ips.is_empty());
    }
}