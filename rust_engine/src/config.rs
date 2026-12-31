//! Target normalization and duration parsing.

use std::time::Duration;

/// Strip scheme, path, port and brackets from a user-provided target.
///
/// Accepts: "8.8.8.8", "example.com", "https://example.com/path?q=1",
/// "http://[::1]:8080/x", "1.1.1.1:53".
/// Returns a bare host (no scheme, no port, no path), lowercased,
/// trailing dot removed. IPv6 keeps its colons but loses brackets/zone.
pub fn normalize_host(target: &str) -> String {
    let mut s = target.trim().to_string();

    // Strip scheme
    for prefix in ["https://", "http://"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
            break;
        }
    }

    // Cut at first '/', '?' or '#'
    if let Some(idx) = s.find(['/', '?', '#']) {
        s = s[..idx].to_string();
    }

    // Bracketed IPv6: [::1] or [::1]:port
    if s.starts_with('[') {
        if let Some(end) = s.find(']') {
            let inner = s[1..end].to_string();
            return strip_zone(&inner);
        }
        return s;
    }

    // Bare host: a trailing :<digits> is a port and gets stripped — but only
    // when the host part has no other colon; a colon before the tail means
    // this is already a bare IPv6 literal ("fe80::1", "::1") and must stay.
    if let Some(pos) = s.rfind(':') {
        let tail = &s[pos + 1..];
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) && !s[..pos].contains(':') {
            s = s[..pos].to_string();
        }
    }

    strip_zone(&s).trim_end_matches('.').to_lowercase()
}

fn strip_zone(s: &str) -> String {
    match s.find('%') {
        Some(i) => s[..i].to_string(),
        None => s.to_string(),
    }
}

/// Parse human durations: "30", "30s", "500ms", "1m", "1m30s", "2h", "7d".
/// Bare numbers mean seconds. Returns None on garbage.
pub fn parse_duration(input: &str) -> Option<Duration> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(secs) = s.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }

    let chars: Vec<char> = s.chars().collect();
    let mut total_secs = 0u64;
    let mut total_ms = 0u64;
    let mut num = String::new();
    let mut matched_any = false;
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_digit() {
            num.push(c);
            i += 1;
            continue;
        }
        if num.is_empty() {
            return None;
        }
        let val: u64 = num.parse().ok()?;
        num.clear();

        if c == 'm' && i + 1 < chars.len() && chars[i + 1] == 's' {
            total_ms += val;
            matched_any = true;
            i += 2;
            continue;
        }
        match c {
            'm' => {
                total_secs += val * 60;
                matched_any = true;
            }
            's' => {
                total_secs += val;
                matched_any = true;
            }
            'h' => {
                total_secs += val * 3600;
                matched_any = true;
            }
            'd' => {
                total_secs += val * 86_400;
                matched_any = true;
            }
            _ => return None,
        }
        i += 1;
    }

    // Trailing digits without a unit ("5s3") are invalid
    if !num.is_empty() || !matched_any {
        return None;
    }
    Some(Duration::from_secs(total_secs) + Duration::from_millis(total_ms))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        assert_eq!(normalize_host("8.8.8.8"), "8.8.8.8");
        assert_eq!(normalize_host("https://example.com/path?q=1"), "example.com");
        assert_eq!(normalize_host("http://Example.COM:8080/x"), "example.com");
        assert_eq!(normalize_host("1.1.1.1:53"), "1.1.1.1");
        assert_eq!(normalize_host("[::1]:443"), "::1");
        assert_eq!(normalize_host("fe80::1%en0"), "fe80::1");
        assert_eq!(normalize_host("example.com."), "example.com");
        assert_eq!(normalize_host("  example.com  "), "example.com");
    }

    #[test]
    fn ipv6_without_brackets_kept() {
        assert_eq!(normalize_host("fe80::1"), "fe80::1");
        assert_eq!(normalize_host("::1"), "::1");
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30"), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("5s"), Some(Duration::from_secs(5)));
        assert_eq!(parse_duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(parse_duration("1m"), Some(Duration::from_secs(60)));
        assert_eq!(parse_duration("1m30s"), Some(Duration::from_secs(90)));
        assert_eq!(parse_duration("2h"), Some(Duration::from_secs(7200)));
        assert_eq!(parse_duration("7d"), Some(Duration::from_secs(604_800)));
        assert_eq!(parse_duration("90s500ms"), Some(Duration::from_millis(90_500)));
        assert_eq!(parse_duration("garbage"), None);
        assert_eq!(parse_duration(""), None);
        assert_eq!(parse_duration("s5"), None);
        assert_eq!(parse_duration("5s3"), None);
    }
}