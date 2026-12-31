// Command network_tool (Go engine) — cross-platform network diagnostics.
//
// v0.2.0-go: parallel check execution, real ICMP with labeled TCP-connect
// fallback, jitter/loss stats, cached DNS, deadline-bound speed tests,
// JSON output and health-check exit codes. Output format mirrors the Rust
// engine so both engines are drop-in comparable.
package main

import (
	"bytes"
	"context"
	"embed"
	"encoding/json"
	"flag"
	"fmt"
	"html/template"
	"io"
	"io/fs"
	"math"
	"net"
	"net/http"
	"os"
	"os/signal"
	"runtime"
	"strings"
	"sync"
	"syscall"
	"time"

	"network_tool/utils"
)

//go:embed web/static web/templates
var webFS embed.FS

const (
	staticDir     = "web/static"
	templatesDir  = "web/templates"
	engineVersion = "v0.2.0"
	jitterIssueMs = 50.0 // matches Rust engine issue threshold
)

// dnsCache is process-wide: repeated runs (watch/monitor) skip DNS after TTL.
var dnsCache *utils.DNSCache

// ---------- result types (JSON-tagged; shared by CLI report and --json) ----------

type PingResult struct {
	Mode     string    `json:"mode"` // "icmp" | "tcp-fallback"
	Sent     int       `json:"sent"`
	Received int       `json:"received"`
	LossPct  float64   `json:"loss_pct"`
	MinMs    float64   `json:"min_ms,omitempty"`
	AvgMs    float64   `json:"avg_ms,omitempty"`
	MaxMs    float64   `json:"max_ms,omitempty"`
	JitterMs float64   `json:"jitter_ms,omitempty"`
	RTTsMs   []float64 `json:"rtts_ms,omitempty"`
}

type DNSResult struct {
	OK        bool     `json:"ok"`
	ResolveMs float64  `json:"resolve_ms"`
	Cached    bool     `json:"cached"`
	IPs       []string `json:"ips,omitempty"`
	// TestName is set for IP targets: the name looked up to test the resolver.
	TestName string `json:"test_name,omitempty"`
	Error    string `json:"error,omitempty"`
}

type TCPResult struct {
	Port   int     `json:"port"`
	OK     bool    `json:"ok"`
	DialMs float64 `json:"dial_ms,omitempty"`
	Error  string  `json:"error,omitempty"`
}

type HTTPResult struct {
	URL        string  `json:"url"`
	Status     int     `json:"status,omitempty"`
	TTFBMs     float64 `json:"ttfb_ms,omitempty"`
	TLSVersion string  `json:"tls_version,omitempty"`
	Error      string  `json:"error,omitempty"`
}

type SpeedResult struct {
	DownloadMbps float64 `json:"download_mbps,omitempty"`
	UploadMbps   float64 `json:"upload_mbps,omitempty"`
	Error        string  `json:"error,omitempty"`
}

type Report struct {
	Engine    string      `json:"engine"`
	Target    string      `json:"target"`
	Timestamp string      `json:"timestamp"`
	WallMs    float64     `json:"wall_ms"`
	Parallel  bool        `json:"parallel"`
	DNS       DNSResult   `json:"dns"`
	Ping      PingResult  `json:"ping"`
	TCP       TCPResult   `json:"tcp"`
	HTTP      HTTPResult  `json:"http"`
	Speed     SpeedResult `json:"speed"`
	Issues    []string    `json:"issues"`
	Notes     []string    `json:"notes,omitempty"` // context, not problems
}

type runCfg struct {
	count         int
	timeout       time.Duration
	speedDeadline time.Duration
	noSpeed       bool
}

// ---------- web monitor compatibility types ----------

type Metrics struct {
	Latency       float64 `json:"latency"`
	Jitter        float64 `json:"jitter"`
	Loss          float64 `json:"loss"`
	TCP           float64 `json:"tcp"`
	DNS           float64 `json:"dns"`
	HTTP          float64 `json:"http"`
	DownloadSpeed float64 `json:"download_speed"`
	UploadSpeed   float64 `json:"upload_speed"`
	IssueDetected bool    `json:"issue_detected"`
	IssueSummary  string  `json:"issue_summary"`
}

type Monitor struct {
	mu      sync.RWMutex
	Metrics Metrics
	Target  string
	Paused  bool
}

// ---------- main ----------

func main() {
	webMode := flag.Bool("web", false, "Run in web dashboard mode")
	port := flag.String("port", "8080", "Web server port")
	target := flag.String("target", "8.8.8.8", "Target host to monitor (IP, hostname, or URL)")
	interval := flag.Duration("interval", 5*time.Second, "Monitoring interval")
	duration := flag.Duration("duration", 0, "Run for duration then exit (0 = infinite)")
	count := flag.Int("count", 4, "Ping probes per run")
	timeout := flag.Duration("timeout", 5*time.Second, "Per-check timeout")
	speedDeadline := flag.Duration("speed-timeout", 20*time.Second, "Deadline per speed-test direction")
	once := flag.Bool("once", false, "Run one diagnostic, print, exit (exit 0 clean / 2 issues)")
	jsonOut := flag.Bool("json", false, "JSON report (implies one-shot)")
	noSpeed := flag.Bool("no-speed", false, "Skip the bandwidth test")
	verbose := flag.Bool("verbose", false, "Verbose output (per-probe RTTs, cache stats)")
	version := flag.Bool("version", false, "Print version and exit")
	flag.Parse()

	if *version {
		fmt.Printf("network_tool (Go engine) %s\n", engineVersion)
		fmt.Printf("%s %s/%s\n", runtime.Version(), runtime.GOOS, runtime.GOARCH)
		os.Exit(0)
	}

	dnsCache = utils.NewDNSCache()
	dnsCache.SetTTL(60 * time.Second)

	cfg := runCfg{count: *count, timeout: *timeout, speedDeadline: *speedDeadline, noSpeed: *noSpeed}

	if *webMode {
		startWebServer(*target, *port, *interval)
		return
	}

	host, _ := splitTarget(*target)
	if err := validateTarget(host); err != nil {
		fmt.Fprintf(os.Stderr, "Error: %v\n", err)
		os.Exit(1)
	}

	// One-shot (explicit or via --json): report + health-check exit code.
	if *once || *jsonOut {
		rep := runDiagnosticsParallel(*target, cfg)
		if *jsonOut {
			b, _ := json.MarshalIndent(&rep, "", " ")
			fmt.Println(string(b))
		} else {
			printReport(&rep, *verbose)
		}
		os.Exit(exitCodeFor(rep.Issues))
	}

	// Watch mode (default): periodic full diagnostics until signal/duration.
	fmt.Printf("=== Network Diagnostic Tool (Go engine %s) ===\n", engineVersion)
	fmt.Printf("Target: %s · Interval: %s · Platform: %s/%s\n\n", *target, *interval, runtime.GOOS, runtime.GOARCH)

	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, syscall.SIGINT, syscall.SIGTERM)
	ticker := time.NewTicker(*interval)
	defer ticker.Stop()

	startTime := time.Now()
	runCount := 0
	for {
		select {
		case sig := <-sigCh:
			fmt.Printf("\nReceived %v, shutting down...\n", sig)
			return
		default:
		}
		if *duration > 0 && time.Since(startTime) >= *duration {
			fmt.Printf("\nDuration %s reached. Exiting.\n", *duration)
			return
		}

		runCount++
		fmt.Printf("\n--- Run #%d (%s) ---\n", runCount, time.Now().Format("15:04:05"))
		rep := runDiagnosticsParallel(*target, cfg)
		printReport(&rep, *verbose)

		select {
		case sig := <-sigCh:
			fmt.Printf("\nReceived %v, shutting down...\n", sig)
			return
		case <-ticker.C:
		}
	}
}

func exitCodeFor(issues []string) int {
	if len(issues) > 0 {
		return 2
	}
	return 0
}

// ---------- target handling ----------

// splitTarget separates a target into the bare hostname/IP (for DNS+ping)
// and the request URL (for HTTP). Accepts IP, hostname, host:port, or URL.
func splitTarget(t string) (host, url string) {
	h := t
	if i := strings.Index(t, "://"); i >= 0 {
		rest := t[i+3:]
		if j := strings.IndexAny(rest, "/?#"); j >= 0 {
			rest = rest[:j]
		}
		h = rest
		url = t // keep the original URL incl. path
	}
	if strings.Count(h, ":") == 1 && !strings.HasPrefix(h, "[") {
		h = h[:strings.Index(h, ":")] // strip port (IPv6 literals start with '[')
	}
	if url == "" {
		if net.ParseIP(h) != nil && !wantsResolverTest(h) {
			url = "http://" + h // local devices rarely have a valid certificate
		} else {
			url = "https://" + h
		}
	}
	return h, url
}

func validateTarget(host string) error {
	if host == "" {
		return fmt.Errorf("target cannot be empty")
	}
	if net.ParseIP(host) != nil {
		return nil
	}
	if _, err := net.LookupHost(host); err != nil {
		return fmt.Errorf("invalid target: %s", host)
	}
	return nil
}

// ---------- parallel orchestration ----------

// runDiagnosticsParallel resolves DNS once (cached), then fans out
// ping / TCP / HTTP / speed concurrently. Wall time ≈ slowest check.
func runDiagnosticsParallel(target string, cfg runCfg) Report {
	t0 := time.Now()
	host, url := splitTarget(target)

	dnsRes := runDNSReport(host)
	ip := firstIP(dnsRes, host)

	var (
		pingRes PingResult
		tcpRes  TCPResult
		httpRes HTTPResult
		spdRes  SpeedResult
		testRes *DNSResult
		wg      sync.WaitGroup
	)
	wg.Add(4)
	go func() { defer wg.Done(); testRes = runResolverTest(host) }()
	go func() { defer wg.Done(); pingRes = runPing(host, ip, cfg.count, cfg.timeout) }()
	go func() { defer wg.Done(); tcpRes = runTCPCheck(ip, 443, cfg.timeout) }()
	go func() { defer wg.Done(); httpRes = runHTTPCheck(url, cfg.timeout) }()
	if !cfg.noSpeed {
		wg.Add(1)
		go func() { defer wg.Done(); spdRes = runSpeedCheck(7500000, 512*1024, cfg.speedDeadline) }()
	} else {
		spdRes = SpeedResult{}
	}
	wg.Wait()
	if testRes != nil {
		dnsRes = *testRes
		dnsRes.IPs = []string{host}
	}

	rep := Report{
		Engine:    "go",
		Target:    target,
		Timestamp: t0.UTC().Format(time.RFC3339),
		WallMs:    round2(float64(time.Since(t0).Microseconds()) / 1000.0),
		Parallel:  true,
		DNS:       dnsRes,
		Ping:      pingRes,
		TCP:       tcpRes,
		HTTP:      httpRes,
		Speed:     spdRes,
	}
	rep.Issues, rep.Notes = judge(&rep, cfg.noSpeed)
	return rep
}

// ---------- checks ----------

func runDNSReport(host string) DNSResult {
	if net.ParseIP(host) != nil {
		return DNSResult{OK: true, IPs: []string{host}}
	}
	cached := dnsCache.IsCached(host)
	t0 := time.Now()
	ip, ok := dnsCache.Resolve(host)
	elapsed := round2(float64(time.Since(t0).Microseconds()) / 1000.0)
	if !ok {
		return DNSResult{OK: false, ResolveMs: elapsed, Cached: cached, Error: "lookup failed"}
	}
	ips := []string{ip}
	if all, err := net.LookupIP(host); err == nil && len(all) > 0 {
		ips = ips[:0]
		for _, a := range all {
			ips = append(ips, a.String())
		}
	}
	return DNSResult{OK: true, ResolveMs: elapsed, Cached: cached, IPs: ips}
}

// runResolverTest looks up a known name when the target is a public IP
// address; nil when the target does not need it.
func runResolverTest(host string) *DNSResult {
	if !wantsResolverTest(host) {
		return nil
	}
	res := runDNSReport(resolverTestName)
	res.TestName = resolverTestName
	return &res
}

func firstIP(d DNSResult, fallback string) string {
	if len(d.IPs) > 0 {
		return d.IPs[0]
	}
	return fallback
}

func runPing(host, ip string, count int, timeout time.Duration) PingResult {
	if res, ok := rawICMPPing(ip, count, timeout); ok {
		return res
	}
	return tcpFallbackPing(ip, count, timeout)
}

// rawICMPPing sends real ICMP echo requests and matches replies by id/seq.
// Returns ok=false when raw sockets are unavailable (not root / no CAP_NET_RAW).
func rawICMPPing(ip string, count int, timeout time.Duration) (PingResult, bool) {
	conn, err := net.ListenPacket("ip4:icmp", "0.0.0.0")
	if err != nil {
		return PingResult{}, false
	}
	defer conn.Close()

	id := uint16(os.Getpid() & 0xFFFF)
	res := PingResult{Mode: "icmp", Sent: count}
	lat := make([]float64, 0, count)
	buf := make([]byte, 1500)

	for seq := 1; seq <= count; seq++ {
		deadline := time.Now().Add(timeout)
		conn.SetWriteDeadline(deadline)
		t0 := time.Now()
		if _, werr := conn.WriteTo(buildEchoRequest(id, uint16(seq)), &net.IPAddr{IP: net.ParseIP(ip)}); werr != nil {
			continue
		}
		conn.SetReadDeadline(deadline)
		for {
			n, _, rerr := conn.ReadFrom(buf)
			if rerr != nil {
				break // timeout or error → this probe is lost
			}
			if echoReplyMatches(buf[:n], id, uint16(seq)) {
				lat = append(lat, round2(float64(time.Since(t0).Microseconds())/1000.0))
				break
			}
		}
	}
	fillPingStats(&res, lat)
	return res, true
}

// tcpFallbackPing measures real TCP-connect RTT to :443, explicitly labeled
// so consumers never mistake it for ICMP. (The old UDP-probe fallback
// measured local syscalls — ~0 ms — which was worse than useless.)
func tcpFallbackPing(ip string, count int, timeout time.Duration) PingResult {
	res := PingResult{Mode: "tcp-fallback", Sent: count}
	lat := make([]float64, 0, count)
	addr := net.JoinHostPort(ip, "443")
	for i := 0; i < count; i++ {
		t0 := time.Now()
		c, err := net.DialTimeout("tcp", addr, timeout)
		if err == nil {
			c.Close()
			lat = append(lat, round2(float64(time.Since(t0).Microseconds())/1000.0))
		}
	}
	fillPingStats(&res, lat)
	return res
}

func fillPingStats(res *PingResult, lat []float64) {
	res.Received = len(lat)
	if res.Sent > 0 {
		res.LossPct = round2(100.0 * float64(res.Sent-len(lat)) / float64(res.Sent))
	}
	if len(lat) == 0 {
		return
	}
	sum, mn, mx := 0.0, lat[0], lat[0]
	for _, v := range lat {
		sum += v
		if v < mn {
			mn = v
		}
		if v > mx {
			mx = v
		}
	}
	res.MinMs, res.MaxMs, res.AvgMs = round2(mn), round2(mx), round2(sum/float64(len(lat)))
	res.RTTsMs = append(res.RTTsMs, lat...)
	if len(lat) > 1 {
		j := 0.0
		for i := 1; i < len(lat); i++ {
			j += math.Abs(lat[i] - lat[i-1])
		}
		res.JitterMs = round2(j / float64(len(lat)-1))
	}
}

func runTCPCheck(ip string, port int, timeout time.Duration) TCPResult {
	res := TCPResult{Port: port}
	t0 := time.Now()
	c, err := net.DialTimeout("tcp", net.JoinHostPort(ip, fmt.Sprint(port)), timeout)
	res.DialMs = round2(float64(time.Since(t0).Microseconds()) / 1000.0)
	if err != nil {
		res.Error = err.Error()
		return res
	}
	c.Close()
	res.OK = true
	return res
}

var defaultTransport = &http.Transport{
	Proxy:                 http.ProxyFromEnvironment,
	DialContext:           (&net.Dialer{Timeout: 30 * time.Second}).DialContext,
	ForceAttemptHTTP2:     true, // a custom DialContext turns it off; some servers need it
	IdleConnTimeout:       90 * time.Second,
	TLSHandshakeTimeout:   10 * time.Second,
	ExpectContinueTimeout: 1 * time.Second,
}

func runHTTPCheck(url string, timeout time.Duration) HTTPResult {
	res := HTTPResult{URL: url}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()

	req, err := http.NewRequestWithContext(ctx, "GET", url, nil)
	if err != nil {
		res.Error = err.Error()
		return res
	}
	client := &http.Client{Transport: defaultTransport}
	t0 := time.Now()
	resp, err := client.Do(req)
	res.TTFBMs = round2(float64(time.Since(t0).Microseconds()) / 1000.0)
	if err != nil {
		res.Error = err.Error()
		return res
	}
	defer resp.Body.Close()
	res.Status = resp.StatusCode
	if resp.TLS != nil {
		res.TLSVersion = tlsName(resp.TLS.Version)
	}
	return res
}

func (s *SpeedResult) addError(e string) {
	if s.Error != "" {
		e = s.Error + "; " + e
	}
	s.Error = e
}

// runSpeedCheck streams fixed-size payloads from Cloudflare with a hard
// deadline per direction — a stalled link can no longer hang a run.
func runSpeedCheck(downBytes, upBytes int, deadline time.Duration) SpeedResult {
	var res SpeedResult

	ctx, cancel := context.WithTimeout(context.Background(), deadline)
	defer cancel()
	req, _ := http.NewRequestWithContext(ctx, "GET",
		fmt.Sprintf("https://speed.cloudflare.com/__down?bytes=%d", downBytes), nil)
	resp, err := (&http.Client{Transport: defaultTransport}).Do(req)
	if err != nil {
		res.Error = "download: " + err.Error()
		return res
	}
	if resp.StatusCode >= 400 {
		resp.Body.Close()
		res.Error = "download: HTTP " + resp.Status
		return res
	}
	var got int
	buf := make([]byte, 32768)
	t0 := time.Now()
	for {
		n, rerr := resp.Body.Read(buf)
		got += n
		if rerr != nil {
			if rerr != io.EOF {
				res.Error = "download: " + rerr.Error()
			}
			break
		}
	}
	elapsed := time.Since(t0).Seconds()
	resp.Body.Close()
	if got > 0 && elapsed > 0 {
		res.DownloadMbps = round2(float64(got) * 8 / 1e6 / elapsed)
	}

	ctx2, cancel2 := context.WithTimeout(context.Background(), deadline)
	defer cancel2()
	req2, _ := http.NewRequestWithContext(ctx2, "POST", "https://speed.cloudflare.com/__up",
		bytes.NewReader(make([]byte, upBytes)))
	req2.Header.Set("Content-Type", "application/octet-stream")
	t1 := time.Now()
	resp2, err := (&http.Client{Transport: defaultTransport}).Do(req2)
	if err != nil {
		res.addError("upload: " + err.Error())
		return res
	}
	resp2.Body.Close()
	if resp2.StatusCode >= 400 {
		res.addError("upload: HTTP " + resp2.Status)
		return res
	}
	if upElapsed := time.Since(t1).Seconds(); upElapsed > 0 {
		res.UploadMbps = round2(float64(upBytes) * 8 / 1e6 / upElapsed)
	}
	return res
}

// ---------- ICMP helpers ----------

func icmpChecksum(b []byte) uint16 {
	data := make([]byte, len(b))
	copy(data, b)
	if len(data)%2 == 1 {
		data = append(data, 0)
	}
	var sum uint32
	for i := 0; i < len(data); i += 2 {
		sum += uint32(data[i])<<8 | uint32(data[i+1])
	}
	for sum>>16 != 0 {
		sum = (sum & 0xFFFF) + (sum >> 16)
	}
	return ^uint16(sum)
}

func buildEchoRequest(id, seq uint16) []byte {
	pkt := make([]byte, 64) // 8-byte header + 56-byte payload
	pkt[0], pkt[1] = 8, 0   // echo request; checksum zeroed for computation
	pkt[4], pkt[5] = byte(id>>8), byte(id)
	pkt[6], pkt[7] = byte(seq>>8), byte(seq)
	for i := 8; i < len(pkt); i++ {
		pkt[i] = byte(0x41 + (i % 26))
	}
	ck := icmpChecksum(pkt)
	pkt[2], pkt[3] = byte(ck>>8), byte(ck)
	return pkt
}

// echoReplyMatches verifies an echo reply by type AND id/seq. Scans offset
// 20 as well: raw IP sockets on some platforms deliver the IPv4 header first.
func echoReplyMatches(b []byte, id, seq uint16) bool {
	for _, off := range []int{0, 20} {
		if len(b) >= off+8 && b[off] == 0 && b[off+1] == 0 &&
			uint16(b[off+4])<<8|uint16(b[off+5]) == id &&
			uint16(b[off+6])<<8|uint16(b[off+7]) == seq {
			return true
		}
	}
	return false
}

// ---------- output ----------

func printReport(rep *Report, verbose bool) {
	p := &rep.Ping
	if p.Received > 0 {
		fmt.Printf("[PING ] %d/%d probes, %.1f%% loss | min %.1f / avg %.1f / max %.1f ms | jitter %.1f ms (%s)\n",
			p.Received, p.Sent, p.LossPct, p.MinMs, p.AvgMs, p.MaxMs, p.JitterMs, p.Mode)
	} else {
		fmt.Printf("[PING ] 0/%d probes replied (%s)\n", p.Sent, p.Mode)
	}
	if verbose && len(p.RTTsMs) > 0 {
		fmt.Printf("        probe RTTs: %v\n", p.RTTsMs)
	}
	d := &rep.DNS
	if d.OK {
		cached := ""
		if d.Cached {
			cached = " (cached)"
		}
		name := rep.Target
		if d.TestName != "" {
			name = "resolver test " + d.TestName
		}
		fmt.Printf("[DNS  ] %s in %.1f ms -> %s%s\n", name, d.ResolveMs, strings.Join(d.IPs, ", "), cached)
	} else {
		fmt.Printf("[DNS  ] FAILED: %s\n", d.Error)
	}
	t := &rep.TCP
	if t.OK {
		fmt.Printf("[TCP  ] :%d OK in %.1f ms\n", t.Port, t.DialMs)
	} else {
		fmt.Printf("[TCP  ] :%d FAILED (%s)\n", t.Port, t.Error)
	}
	h := &rep.HTTP
	if h.Error == "" {
		tls := ""
		if h.TLSVersion != "" {
			tls = " TLS " + h.TLSVersion
		}
		fmt.Printf("[HTTP ] %d — TTFB %.1f ms%s\n", h.Status, h.TTFBMs, tls)
	} else {
		fmt.Printf("[HTTP ] FAILED: %s\n", h.Error)
	}
	s := &rep.Speed
	if s.DownloadMbps > 0 || s.UploadMbps > 0 {
		fmt.Printf("[SPEED] down %.2f Mbps / up %.2f Mbps\n", s.DownloadMbps, s.UploadMbps)
	} else if s.Error != "" {
		fmt.Printf("[SPEED] skipped/failed: %s\n", s.Error)
	}
	if len(rep.Issues) == 0 {
		fmt.Println("[CHECK] no issues")
	} else {
		fmt.Printf("[CHECK] %d issue(s): %s\n", len(rep.Issues), strings.Join(rep.Issues, "; "))
	}
	for _, n := range rep.Notes {
		fmt.Printf("        note: %s\n", n)
	}
	if verbose {
		fmt.Printf("        dns cache stats: %v\n", dnsCache.GetStats())
	}
	fmt.Printf("        total %.2f s wall (checks ran in parallel)\n", rep.WallMs/1000.0)
}

func round2(v float64) float64 { return math.Round(v*100) / 100 }

// tlsName maps the TLS protocol version constants to human-readable names
// (0x0304 = TLS 1.3, etc.) so reports don't print raw hex like "TLS 304".
func tlsName(v uint16) string {
	switch v {
	case 0x0304:
		return "1.3"
	case 0x0303:
		return "1.2"
	case 0x0301:
		return "1.0"
	case 0x0300:
		return "SSL 3.0"
	default:
		return fmt.Sprintf("%04X", v)
	}
}

// ---------- web dashboard ----------

func startWebServer(target, port string, interval time.Duration) {
	monitor := &Monitor{Target: target, Paused: false}
	go monitorDiagnostics(monitor, interval)

	http.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/" {
			handleIndex(w, r, monitor)
			return
		}
		if strings.HasPrefix(r.URL.Path, "/api/") {
			handleAPI(w, r, monitor)
			return
		}
		handleStatic(w, r)
	})

	addr := fmt.Sprintf(":%s", port)
	fmt.Printf("Web dashboard starting on %s\n", addr)
	fmt.Printf("Open http://localhost%s in your browser\n", addr)

	go func() {
		if err := http.ListenAndServe(addr, nil); err != nil {
			fmt.Printf("Server failed: %v\n", err)
			os.Exit(1)
		}
	}()

	sigCh := make(chan os.Signal, 1)
	signal.Notify(sigCh, syscall.SIGINT, syscall.SIGTERM)
	<-sigCh
	fmt.Printf("\nShutting down server...\n")
	os.Exit(0)
}

func monitorDiagnostics(m *Monitor, interval time.Duration) {
	// Run once immediately so the dashboard has data before the first tick.
	publishMetrics(m)
	ticker := time.NewTicker(interval)
	defer ticker.Stop()
	for range ticker.C {
		if m.Paused {
			continue
		}
		publishMetrics(m)
	}
}

func publishMetrics(m *Monitor) {
	m.mu.Lock()
	m.Metrics = runMetricsParallel(m.Target)
	m.mu.Unlock()
}

// runMetricsParallel: same fan-out as the CLI but 1 ping probe and a bounded
// 1 MB speed probe, so a 5 s tick stays light. Fixes the old unit bug where
// DownloadSpeed carried ContentLength (bytes) instead of Mbps, and fills
// Jitter/Loss which were always zero.
func runMetricsParallel(target string) Metrics {
	var m Metrics
	host, url := splitTarget(target)

	dnsRes := runDNSReport(host)
	ip := firstIP(dnsRes, host)

	var (
		pingRes PingResult
		tcpRes  TCPResult
		httpRes HTTPResult
		spdRes  SpeedResult
		testRes *DNSResult
		wg      sync.WaitGroup
	)
	wg.Add(5)
	go func() { defer wg.Done(); testRes = runResolverTest(host) }()
	go func() { defer wg.Done(); pingRes = runPing(host, ip, 1, 3*time.Second) }()
	go func() { defer wg.Done(); tcpRes = runTCPCheck(ip, 443, 3*time.Second) }()
	go func() { defer wg.Done(); httpRes = runHTTPCheck(url, 5*time.Second) }()
	go func() { defer wg.Done(); spdRes = runSpeedCheck(1000000, 128*1024, 8*time.Second) }()
	wg.Wait()
	if testRes != nil {
		dnsRes = *testRes
		dnsRes.IPs = []string{host}
	}

	issues, _ := judge(&Report{
		Target: target, DNS: dnsRes, Ping: pingRes, TCP: tcpRes, HTTP: httpRes, Speed: spdRes,
	}, false)

	m.Latency = pingRes.AvgMs
	m.Jitter = pingRes.JitterMs
	m.Loss = pingRes.LossPct
	m.DNS = dnsRes.ResolveMs
	m.TCP = tcpRes.DialMs
	m.HTTP = httpRes.TTFBMs
	m.DownloadSpeed = spdRes.DownloadMbps
	m.UploadSpeed = spdRes.UploadMbps
	m.IssueDetected = len(issues) > 0
	m.IssueSummary = strings.Join(issues, "; ")
	return m
}

func handleIndex(w http.ResponseWriter, r *http.Request, m *Monitor) {
	templatesFS, _ := fs.Sub(webFS, templatesDir)
	tmpl, err := template.ParseFS(templatesFS, "index.html")
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	m.mu.RLock()
	data := struct{ Target string }{Target: m.Target}
	m.mu.RUnlock()
	tmpl.Execute(w, data)
}

func handleAPI(w http.ResponseWriter, r *http.Request, m *Monitor) {
	switch r.URL.Path {
	case "/api/metrics":
		m.mu.RLock()
		writeJSON(m.Metrics, w)
		m.mu.RUnlock()
	case "/api/set-target":
		if r.Method == "POST" {
			var req struct{ Target string }
			json.NewDecoder(r.Body).Decode(&req)
			m.mu.Lock()
			m.Target = req.Target
			m.mu.Unlock()
		}
	case "/api/toggle-pause":
		if r.Method == "POST" {
			m.mu.Lock()
			m.Paused = !m.Paused
			m.mu.Unlock()
		}
	default:
		http.NotFound(w, r)
	}
}

func writeJSON(m Metrics, w http.ResponseWriter) {
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(m)
}

func handleStatic(w http.ResponseWriter, r *http.Request) {
	staticFS, _ := fs.Sub(webFS, staticDir)
	http.FileServer(http.FS(staticFS)).ServeHTTP(w, r)
}
