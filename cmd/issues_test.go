package main

import (
	"strings"
	"testing"
)

func healthy() Report {
	return Report{
		Target: "8.8.8.8",
		DNS:    DNSResult{OK: true, IPs: []string{"8.8.8.8"}},
		Ping:   PingResult{Mode: "icmp", Sent: 4, Received: 4, AvgMs: 10},
		TCP:    TCPResult{Port: 443, OK: true},
		HTTP:   HTTPResult{URL: "https://8.8.8.8", Status: 200},
		Speed:  SpeedResult{DownloadMbps: 50, UploadMbps: 10},
	}
}

func TestJudge(t *testing.T) {
	const timeout = "i/o timeout"
	noPing := func(r *Report) { r.Ping.Received, r.Ping.LossPct = 0, 100 }
	failTCP := func(r *Report, e string) { r.TCP.OK, r.TCP.Error = false, e }
	failHTTP := func(r *Report, e string) { r.HTTP.Status, r.HTTP.Error = 0, e }

	cases := []struct {
		name   string
		change func(*Report)
		issues []string // expected substrings, one per issue
		notes  []string
	}{
		{"healthy", func(r *Report) {}, nil, nil},
		{"unknown name", func(r *Report) {
			r.DNS = DNSResult{Error: "no such host"}
			noPing(r)
			failTCP(r, "x")
			failHTTP(r, "x")
		}, []string{"DNS resolution failed: no such host"}, nil},
		{"broken resolver, IP target", func(r *Report) {
			r.DNS.OK, r.DNS.TestName, r.DNS.Error = false, "example.com", "x"
			r.HTTP.Status = 503
		}, []string{"DNS test lookup", "server error 503"}, nil},
		{"nothing answers", func(r *Report) {
			noPing(r)
			failTCP(r, timeout)
			failHTTP(r, timeout)
		}, []string{"no response"}, nil},
		{"ping blocked", noPing, nil, []string{"host is up"}},
		{"port refused", func(r *Report) {
			noPing(r)
			failTCP(r, "connect: connection refused")
			failHTTP(r, "connect: connection refused")
		}, []string{"TCP :443 failed"}, []string{"host is up"}},
		{"HTTP on another port", func(r *Report) {
			r.HTTP.URL = "http://8.8.8.8"
			failTCP(r, timeout)
			failHTTP(r, timeout)
		}, []string{"TCP :443 failed", "HTTP request failed"}, nil},
		{"one lost ping", func(r *Report) { r.Ping.Received, r.Ping.LossPct = 3, 25 }, []string{"minor ping loss"}, nil},
		{"real loss", func(r *Report) { r.Ping.Received, r.Ping.LossPct = 2, 50 }, []string{"50.0% loss"}, nil},
		{"404 on bare host", func(r *Report) { r.HTTP.Status = 404 }, nil, []string{"HTTP 404"}},
		{"404 on URL", func(r *Report) { r.HTTP.Status, r.Target = 404, "https://8.8.8.8/x" }, []string{"client error 404"}, nil},
		{"upload failed", func(r *Report) { r.Speed.Error = "upload: x" }, []string{"speed test failed: upload"}, nil},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			r := healthy()
			c.change(&r)
			issues, notes := judge(&r, false)
			match(t, "issues", issues, c.issues)
			match(t, "notes", notes, c.notes)
			if issues == nil {
				t.Error("issues must be [] in JSON, not null")
			}
		})
	}
}

func match(t *testing.T, what string, got, want []string) {
	t.Helper()
	if len(got) != len(want) {
		t.Fatalf("%s = %q, want %q", what, got, want)
	}
	for i := range want {
		if !strings.Contains(got[i], want[i]) {
			t.Errorf("%s[%d] = %q, want %q", what, i, got[i], want[i])
		}
	}
}

func TestSkippedSpeedTestIsNoIssue(t *testing.T) {
	r := healthy()
	r.Speed = SpeedResult{}
	if issues, _ := judge(&r, true); len(issues) != 0 {
		t.Errorf("unexpected %q", issues)
	}
}

func TestWantsResolverTest(t *testing.T) {
	for host, want := range map[string]bool{
		"8.8.8.8": true, "2606:4700::1111": true, "example.com": false,
		"127.0.0.1": false, "192.168.1.1": false, "169.254.1.1": false, "::1": false, "fe80::1": false,
	} {
		if got := wantsResolverTest(host); got != want {
			t.Errorf("%s: got %v", host, got)
		}
	}
}

func TestSplitTargetScheme(t *testing.T) {
	for target, want := range map[string]string{
		"8.8.8.8": "https://8.8.8.8", "192.168.1.1": "http://192.168.1.1",
		"example.com": "https://example.com", "http://8.8.8.8/x": "http://8.8.8.8/x",
	} {
		if _, url := splitTarget(target); url != want {
			t.Errorf("%s: got %s, want %s", target, url, want)
		}
	}
}
