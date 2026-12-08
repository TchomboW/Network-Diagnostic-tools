# Network Diagnostic Tools

Cross-platform network diagnostics: **real ICMP ping** (loss + jitter), DNS resolution with TTL cache, TCP connectivity, HTTP time-to-first-byte, and Cloudflare-backed speed tests — with a CLI, an interactive **TUI**, and a **self-contained web dashboard**.

Three implementations live here:

| | Status | Notes |
|---|---|---|
| **Rust engine** (`rust_engine/`) | ✅ **flagship, v0.2.0** | Fast, fully parallel, single static binary, TUI + web dashboard + JSON + benchmark mode |
| Go (`cmd/`, `pkg/`) | 🟡 legacy | Original implementation; checks run sequentially, ping falls back to UDP probes without root |
| Python (`network-diagnostic.py`) | 🟡 minimal | Stdlib-only quick checker |

## Download — Windows 11 (no installation)

Single static `.exe`. Download, double-click (or run in Terminal). No runtime, no installer, no DLLs — the C runtime is linked in.

| Platform | Architecture | Download |
|---|---|---|
| **Windows** | x86_64 | [network_tool-windows-amd64.exe](https://github.com/TchomboW/Network-Diagnostic-tools/releases/latest/download/network_tool-windows-amd64.exe) — bare exe, no zip |
| macOS | Apple Silicon | [network_tool-darwin-arm64.tar.gz](https://github.com/TchomboW/Network-Diagnostic-tools/releases/latest/download/network_tool-darwin-arm64.tar.gz) |
| macOS | Intel | [network_tool-darwin-amd64.tar.gz](https://github.com/TchomboW/Network-Diagnostic-tools/releases/latest/download/network_tool-darwin-amd64.tar.gz) |
| Linux | x86_64 | [network_tool-linux-amd64.tar.gz](https://github.com/TchomboW/Network-Diagnostic-tools/releases/latest/download/network_tool-linux-amd64.tar.gz) |
| Linux | ARM64 | build with an `aarch64-unknown-linux-gnu` cross toolchain (see `rust_engine/README.md`) |

> **ICMP note:** true raw-socket ICMP needs elevation on Windows/Linux (run the terminal *as Administrator*, or grant `CAP_NET_RAW` on Linux). Without it the tool still works and reports latency via a **TCP handshake fallback, explicitly labeled `tcp-fallback`** — a real round trip, unlike the old UDP-probe numbers which measured local syscalls (~0 ms). macOS works unprivileged.

```powershell
# Windows: one-shot check, then watch mode
.\network_tool.exe -t example.com
.\network_tool.exe --watch -i 10s
.\network_tool.exe --tui          # interactive dashboard
.\network_tool.exe --web          # http://localhost:8080
```

## Usage (Rust engine)

```
network_tool [OPTIONS]

Modes (pick one):
  (default)            one diagnostic run, then exit
  --watch              keep running every --interval (or --duration Ns then exit)
  --tui                interactive terminal dashboard (q quit · p pause · r run now)
  --web [--port P]     browser dashboard at http://localhost:P (default 8080)
  --bench N            run N full diagnostics, print min/avg/p95/max timing table

Checks:
  -t, --target HOST    IP, hostname or URL          (default: 8.8.8.8)
  -c, --count N        ping probes per run          (default: 4)
      --interval D     watch interval, e.g. 10s     (default: 5s)
  -d, --duration D     stop watch after D           (default: 0 = infinite)
      --timeout D      per-check timeout            (default: 5s)
      --tcp-port N     TCP probe port               (default: 443)
      --no-speed       skip the bandwidth test
      --speed-bytes N  speed-test download size     (default: 7500000)

Output:
      --json           JSON report (single: pretty object; watch: NDJSON lines)
  -v, --verbose        per-probe RTTs, cache stats, issue details
  -h, --version        help / version
```

**Exit codes:** `0` clean · `2` issues detected (single run) · `1` usage error — script- and health-check-friendly.

### Example

```
$ network_tool -t cloudflare.com
--- Run #1 (2026-12-08T07:24:00Z) ---
[PING ] 4/4 probes, 0.0% loss | min 6.9 / avg 67.8 / max 127.5 ms | jitter 55.0 ms (icmp)
[DNS  ] cloudflare.com in 22.4 ms -> 104.16.132.229, 104.16.133.229
[TCP  ] :443 OK in 30.3 ms
[HTTP ] 200 OK — TTFB 930.1 ms (https://cloudflare.com)
[SPEED] down 9.91 Mbps / up 20.73 Mbps
[CHECK] 1 issue(s): jitter 55ms exceeds 50ms
        total 6.26 s wall (checks ran in parallel)
```

### Web dashboard API

The Rust dashboard is **fully self-contained** (no CDN, works offline) and adds endpoints beyond the Go original:

| Endpoint | Method | Purpose |
|---|---|---|
| `/api/metrics` | GET | Flat metrics (Go-compatible schema) |
| `/api/report` | GET | **New:** full structured report |
| `/api/history?n=60` | GET | **New:** recent runs for charts |
| `/api/set-target` | POST | Change target (`{"target":"…"}`), triggers immediate run |
| `/api/toggle-pause` | POST | Pause/resume monitoring (optionally `{"pause":true/false}`) |

## What the Rust rewrite improves

| Area | Go original | Rust engine |
|---|---|---|
| Check execution | Sequential (ping → DNS → TCP → HTTP → speed) | **All parallel**; ping starts the moment DNS lands (cached afterwards) |
| Ping without root | UDP "probe" — measures local syscalls, ~0 ms | Real ICMP where permitted; otherwise labeled **TCP-connect fallback** (real RTT) |
| Jitter / loss | Not computed in CLI path | RFC 3550-style jitter + loss % on every run |
| DNS | Resolved every time | **TTL cache** (60 s) with hit/miss stats |
| Speed test | Blocks until done, no deadline | Streamed counting + hard deadline — a stalled link can't hang a run |
| TUI | Promised in README, never shipped | **Shipped** (ratatui): live panels, sparklines, event log, pause/run-now |
| Web UI | htmx + Chart.js from CDN | **Zero dependencies**, offline-capable, plus report/history APIs |
| Machine-readable output | None | `--json` (pretty or NDJSON) + exit codes |
| Benchmarking | None | `--bench N` with min/avg/p95/max table |
| Binary (Windows) | ~13.8 MB | **~5.7 MB static**, zero DLL dependencies |
| CPU time (measured) | 5.96 s per 60 s window | **3.36 s per 60 s window (−44 %)** |

### Measured benchmark — 2026-12-08, M2 Max, target 8.8.8.8

60-second monitoring windows, same target, both binaries back-to-back (speed test included — it dominates wall time on both):

```
Go original : 24 full runs / 60.7 s   (user 1.38 s + sys 4.58 s CPU)
Rust engine : 24 full runs / 62.2 s   (user 0.86 s + sys 2.51 s CPU)  → −44 % CPU
```

Internal `--bench 5` breakdown (ms): ping avg 26–58, DNS 0 (cached), TCP 9–16, HTTP TTFB 17–96 — all concurrent; total run time is bounded by the Cloudflare speed test, as designed.

## Build from source

### Rust (flagship)

```bash
cd rust_engine
cargo build --release            # native → target/release/network_tool
cargo test                       # 35 tests, loopback-only (no internet needed)
cargo clippy --all-targets       # must be warning-free

# Portable Windows .exe from macOS/Linux (needs: brew/apt mingw-w64 + rustup target add x86_64-pc-windows-gnu)
make -f Makefile rust-windows    # or: cargo build --release --target x86_64-pc-windows-gnu
# .cargo/config.toml links a static CRT → the .exe has zero external dependencies
```

### Go (legacy)

```bash
make build          # → ./bin/network_tool
go test ./...
```

### Python

```bash
python3 network-diagnostic.py google.com --interval 5 --count 3
```

## Architecture

```
Network-Diagnostic-tools/
├── rust_engine/               # ★ Rust engine v0.2.0 (see rust_engine/README.md)
│   ├── src/
│   │   ├── main.rs            # CLI: clap flags, modes, exit codes
│   │   ├── engine.rs          # parallel orchestration (JoinSet-style futures)
│   │   ├── icmp.rs            # raw ICMP + labeled TCP fallback + jitter/loss stats
│   │   ├── dns.rs             # resolver with TTL cache
│   │   ├── tcp.rs  http.rs  speed.rs
│   │   ├── issues.rs          # threshold-based issue detection
│   │   ├── report.rs          # JSON schema (Go-compatible flat metrics + full report)
│   │   ├── tui.rs             # ratatui dashboard
│   │   ├── web.rs             # axum API + embedded UI
│   │   ├── bench.rs           # timing benchmark mode
│   │   └── config.rs          # target normalization, duration parsing
│   ├── web_ui/                # self-contained HTML/CSS/JS (compiled into the binary)
│   └── tests/integration.rs   # end-to-end loopback tests
├── cmd/ pkg/ network/ utils/  # Go implementation (legacy)
├── network-diagnostic.py      # Python implementation (minimal)
├── web/                       # Go dashboard assets
└── docs/                      # API reference + planning docs
```

## Testing

```bash
cd rust_engine && cargo test && cargo clippy --all-targets   # Rust: 35 tests + lint gate
go test ./...                                                  # Go
cargo test -- --ignored                                        # Rust live-internet test (optional)
```

All Rust unit/integration tests run against loopback only — CI and offline machines pass without internet.

## License

MIT — see [LICENSE](LICENSE). The distributed binaries statically link 224 third-party crates (all permissive — MIT/Apache-2.0, BSD, Zlib, ISC, Unicode-3.0, CDLA); their full notices ship in [THIRD-PARTY-LICENSES.md](THIRD-PARTY-LICENSES.md).