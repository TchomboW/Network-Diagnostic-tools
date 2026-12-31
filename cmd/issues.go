package main

import (
	"fmt"
	"net"
	neturl "net/url"
	"strings"
)

// resolverTestName is looked up when the target is an IP address, which needs
// no lookup itself and would otherwise leave DNS untested.
const resolverTestName = "example.com"

// lossErrorPct matches the Rust engine's threshold.
const lossErrorPct = 5.0

// wantsResolverTest is false for loopback and local addresses: an isolated LAN
// may have no DNS at all.
func wantsResolverTest(host string) bool {
	ip := net.ParseIP(host)
	return ip != nil && !ip.IsLoopback() && !ip.IsPrivate() &&
		!ip.IsLinkLocalUnicast() && !ip.IsUnspecified()
}

// judge looks at all checks together, so that one cause gives one issue.
// Notes are context (a blocked ping on a live host) and never affect the exit
// code. Same rules as rust_engine/src/issues.rs.
func judge(rep *Report, noSpeed bool) (issues, notes []string) {
	issues = []string{} // empty array, never null — JSON consumers expect []
	if !noSpeed {
		defer func() {
			if rep.Speed.Error != "" {
				issues = append(issues, "speed test failed: "+rep.Speed.Error)
			} else if rep.Speed.DownloadMbps <= 0 {
				issues = append(issues, "speed test failed")
			}
		}()
	}

	if !rep.DNS.OK {
		if rep.DNS.TestName == "" {
			// No address: everything else can only fail for the same reason.
			return append(issues, "DNS resolution failed: "+rep.DNS.Error), nil
		}
		issues = append(issues, fmt.Sprintf("DNS test lookup of %s failed: %s", rep.DNS.TestName, rep.DNS.Error))
	}

	httpOK := rep.HTTP.Error == ""
	p := &rep.Ping
	lost := p.Sent - p.Received
	switch {
	case p.Sent > 0 && p.Received == 0:
		// A refused connection is an answer too.
		if !rep.TCP.OK && !httpOK && !isRefused(rep.TCP.Error) {
			return append(issues, fmt.Sprintf("no response to ping (%s), TCP or HTTP", p.Mode)), nil
		}
		notes = append(notes, fmt.Sprintf("no ping reply (%s), but the host is up", p.Mode))
	case lost >= 2 && p.LossPct >= lossErrorPct:
		issues = append(issues, fmt.Sprintf("ping %.1f%% loss (%d of %d)", p.LossPct, lost, p.Sent))
	case lost > 0:
		issues = append(issues, fmt.Sprintf("minor ping loss (%d of %d, may be chance)", lost, p.Sent))
	}
	if p.JitterMs > jitterIssueMs {
		issues = append(issues, fmt.Sprintf("jitter %.0fms exceeds %.0fms", p.JitterMs, jitterIssueMs))
	}

	if !rep.TCP.OK {
		issues = append(issues, fmt.Sprintf("TCP :%d failed: %s", rep.TCP.Port, rep.TCP.Error))
	}
	switch {
	case !httpOK:
		// A closed port was already reported above.
		if rep.TCP.OK || urlPort(rep.HTTP.URL) != fmt.Sprint(rep.TCP.Port) {
			issues = append(issues, "HTTP request failed: "+rep.HTTP.Error)
		}
	case rep.HTTP.Status >= 500:
		issues = append(issues, fmt.Sprintf("HTTP server error %d", rep.HTTP.Status))
	case rep.HTTP.Status >= 400:
		// A 4xx proves the server works; it only matters for a requested URL.
		if strings.Contains(rep.Target, "/") {
			issues = append(issues, fmt.Sprintf("HTTP client error %d", rep.HTTP.Status))
		} else {
			notes = append(notes, fmt.Sprintf("web server is up, but answers HTTP %d", rep.HTTP.Status))
		}
	}
	return issues, notes
}

func isRefused(e string) bool { return strings.Contains(strings.ToLower(e), "refused") }

func urlPort(raw string) string {
	u, err := neturl.Parse(raw)
	if err != nil {
		return ""
	}
	if p := u.Port(); p != "" {
		return p
	}
	if u.Scheme == "http" {
		return "80"
	}
	return "443"
}
