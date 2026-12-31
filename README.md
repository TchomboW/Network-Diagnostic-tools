# Network Diagnostic Tools

Cross-platform network diagnostics: **real ICMP ping** (loss + jitter), DNS resolution with TTL cache, TCP connectivity, HTTP time-to-first-byte, and Cloudflare-backed speed tests. It says **where a fault is** (your Wi-Fi or cable, your provider or the target), shows whether you are on **Wi-Fi or Ethernet**, and keeps an **outage history** — with a CLI, an interactive **TUI**, and a **self-contained web dashboard**.

This repo ships **three implementations**:

| Implementation | Role | Status |
|---|---|---|
| **Rust engine** (`rust_engine/`, v0.3.1) | ★ primary — the released binary: parallel checks, single static executable, TUI + web + JSON + benchmark mode | released via CI |
| **Go engine** (`cmd/`, v0.2.0) | source implementation with the same core checks as Rust, but without fault location, the Wi-Fi/Ethernet label, outage history and Ask AI (parallel, real ICMP + labeled fallback, DNS cache, jitter/loss, JSON, exit codes, web dashboard) | source-maintained |
| **Python checker** (`network-diagnostic.py`) | minimal fast checker — single file, **stdlib only**, parallel checks, no speed test by design | source-maintained |

The retired v0.1.0 Go original remains in git history and in the [v0.1.0 release](https://github.com/TchomboW/Network-Diagnostic-tools/releases/tag/v0.1.0).

## Unreleased

**New: Where's the problem?** — `--tui` tests your router, the internet and the target side by side, and says which part is at fault. A single run shows it as `[PATH ]`. (Rust engine)

**New: outage history** — `--tui` records outages and latency in a file on your computer. Press `h`, or run `network_tool --history 7d`. (Rust engine)

**New: Ask AI** — press `a` in `--tui` for a short AI conclusion, shown in the dashboard. No account, key or local model needed: it uses the free models of the Kilo AI Gateway, which may log questions and use them to improve services. If that is unavailable, press `b` to open the same question in Google AI Mode, or paste it into any other AI. The question contains measurements and findings, never the target's name or address. Nothing is sent until you press `a`.

**New: Wi-Fi or Ethernet?** — every run and both dashboards show the connection in use, e.g. `Ethernet (eth0)`. It is `network` in the JSON, and `--tui` logs when it changes. Fault messages name it too ("your cable or router"), and the outage history shows which connection each outage began on. (Rust engine)

**More accurate issues and recommendations** (Rust and Go engines)

- One cause gives one issue: a name that does not resolve no longer also reports ping, TCP and HTTP failures
- A host that blocks ping but answers TCP or HTTP is a note, not "unreachable"
- A 4xx answer from a bare host is a note, because the server works; for an explicit URL it is still an issue
- A single lost ping is only a warning. `--tui` judges loss, latency and jitter over up to 60 live pings
- Failed speed tests are reported, and so is a failed Zscaler website test in `--tui`
- For public IP targets the resolver is tested with a lookup of `example.com`; before, DNS was not tested at all
- Rust: recommendations depend on the actual error, and are in the JSON as `advice`
- Go: public IP targets are checked over `https`, and HTTP/2 is allowed. The default target `8.8.8.8` no longer fails its HTTP check

Notes (`level: "info"` in the Rust JSON, `notes` in the Go JSON) do not affect the exit code, so some checks that used to exit `2` now exit `0`.

## What's new in v0.3.1

- **Smoother latency graph:** `--tui` now pings the target every second for the latency number and graph, instead of adding one averaged point per full check (every 5 seconds). The graph uses the full panel width, a missed reply shows as `×`, and it pauses during the speed test.

## What's new in v0.3.0

**New: classic terminal dashboard** — `--tui` now has the layout of the original Go dashboard (April 2026), running on the Rust engine.

- Button bar (Pause, Restart, Generate Report, Quit) that works with the mouse or Tab + Enter
- Panels for latency, jitter, packet loss, TCP, DNS, HTTP TTFB, download, upload, Zscaler and baseline speed
- Error samples, potential issues, recommendations and an event log
- The first good speed test becomes the **baseline**; a later result below 75 % of it is reported as an issue
- Compact layout for terminals shorter than 37 lines

**Improvements**

- New `--speed-interval` option: the dashboard repeats the speed test every 5 minutes by default instead of on every refresh, which uses far less data
- `r` runs every check immediately, even while paused
- A target that does not answer shows `NO REPLY` instead of a 0 ms latency

**Bug fixes**

- **False packet loss in the dashboard:** the speed test ran at the same time as the pings and could make a healthy connection look lossy. It now runs after them.
- **Frozen dashboard:** a stalled speed test could stop all updates for up to 2 minutes. It now gives up after 10 seconds per direction, and the header shows the elapsed time.

**Known limitations**

- The default single run, `--watch` and `--web` still run the speed test alongside the pings. Add `--no-speed` for accurate loss numbers.
- The Zscaler panel times the response of `www.zscaler.com`; it does not test a Zscaler tunnel or client.
- On connections slower than about 6 Mbps the dashboard's download test can time out. Use a smaller test, e.g. `--speed-bytes 1000000`.

## Download — Windows 11 (no installation)

Single static `.exe`. Download, double-click (or run in Terminal). No runtime, no installer, no DLLs — the C runtime is linked in.

| Platform | Architecture | Download |
|---|---|---|
| **Windows** | x86_64 | [network_tool-windows-amd64.exe](https://github.com/TchomboW/Network-Diagnostic-tools/releases/latest/download/network_tool-windows-amd64.exe) — bare exe, no zip |
| macOS | Apple Silicon | [network_tool-darwin-arm64.tar.gz](https://github.com/TchomboW/Network-Diagnostic-tools/releases/latest/download/network_tool-darwin-arm64.tar.gz) |
| macOS | Intel | [network_tool-darwin-amd64.tar.gz](https://github.com/TchomboW/Network-Diagnostic-tools/releases/latest/download/network_tool-darwin-amd64.tar.gz) |
| Linux | x86_64 | [network_tool-linux-amd64.tar.gz](https://github.com/TchomboW/Network-Diagnostic-tools/releases/latest/download/network_tool-linux-amd64.tar.gz) |
| Linux | ARM64 | build with an `aarch64-unknown-linux-gnu` cross toolchain (see `rust_engine/README.md`) |

> **ICMP note:** true raw-socket ICMP needs elevation on Windows/Linux (run the terminal *as Administrator*, or grant `CAP_NET_RAW` on Linux). Without it the tool still works and reports latency via a **TCP handshake fallback, explicitly labeled `tcp-fallback`** — a real round trip, unlike the retired v0.1.0 Go UDP-probe numbers which measured local syscalls (~0 ms). The current Go engine behaves identically (real ICMP where permitted, labeled fallback otherwise). macOS works unprivileged.

```powershell
# Windows: one-shot check, then watch mode
.\network_tool.exe -t example.com
.\network_tool.exe --watch -i 10s
.\network_tool.exe --tui          # interactive dashboard
.\network_tool.exe --web          # http://localhost:8080
```

## Usage

```
network_tool [OPTIONS]

Modes (pick one):
  (default)            one diagnostic run, then exit
  --watch              keep running every --interval (or --duration Ns then exit)
  --tui                interactive terminal dashboard (p pause · r run now · R restart · g report · h history · a ask AI · q quit)
  --web [--port P]     browser dashboard at http://localhost:P (default 8080)
  --history [PERIOD]   show outages recorded by --tui, e.g. 7d (default: 24h)
  --bench N            run N full diagnostics, print min/avg/p95/max timing table

Checks:
  -t, --target HOST    IP, hostname or URL          (default: 8.8.8.8)
  -c, --count N        ping probes per run          (default: 4)
      --interval D     watch interval, e.g. 10s     (default: 5s)
  -d, --duration D     stop watch after D           (default: 0 = infinite)
      --timeout D      per-check timeout            (default: 5s)
      --tcp-port N     TCP probe port               (default: 443)
      --no-speed       skip the bandwidth test
      --speed-interval D  how often --tui repeats the speed test (default: 5m)
      --speed-bytes N  speed-test download size     (default: 7500000)

      --no-history     do not record outages while --tui is open

Output:
      --json           JSON report (single: pretty object; watch: NDJSON lines)
  -v, --verbose        per-probe RTTs, cache stats, issue details
  -h, --version        help / version
```

**Exit codes:** `0` clean · `2` issues detected (single run) · `1` usage error — script- and health-check-friendly. The Go engine uses the same contract.

### Example

```
$ network_tool -t cloudflare.com
[PATH ] router 0.4 ms > internet 2.9 ms > target 7.1 ms

--- Run #1 (2026-12-08T07:24:00Z) ---
[NET  ] Wi-Fi (en0)
[PING ] 4/4 probes, 0.0% loss | min 6.9 / avg 67.8 / max 127.5 ms | jitter 55.0 ms (icmp)
[DNS  ] cloudflare.com in 22.4 ms -> 104.16.132.229, 104.16.133.229
[TCP  ] :443 OK in 30.3 ms
[HTTP ] 200 OK — TTFB 930.1 ms (https://cloudflare.com)
[SPEED] down 9.91 Mbps / up 20.73 Mbps
[CHECK] 1 issue(s): jitter 55ms exceeds 50ms
        total 6.26 s wall (checks ran in parallel)
```

### Terminal dashboard

```bash
network_tool --tui                         # full dashboard
network_tool --tui -t example.com          # another target
network_tool --tui --no-speed              # no bandwidth test
network_tool --tui --speed-interval 1m     # speed test every minute
```

| Key | Action |
|---|---|
| `p` | pause / resume |
| `r` | run every check now |
| `R` | restart the session and measure a new baseline |
| `g` | show the report |
| `h` | show the outage history of the last day and week |
| `a` | ask an AI about the results (`b` in the popup: ask in the browser instead) |
| `q` | quit |
| Tab / arrows + Enter, or mouse | use the buttons |

#### Where's the problem?

The line below the buttons shows every part of the way:

```
You > Router 1 ms > Internet DOWN > Target DOWN   Fault: your provider or modem
```

| Router | Internet | Target | Fault |
|---|---|---|---|
| no answer | no answer | no answer | your Wi-Fi or router (on a cable: [your cable or router](#wi-fi-or-ethernet)) |
| answers | no answer | no answer | your provider or modem |
| never answered | no answer | no answer | your router or provider (cannot be told apart) |
| any | answers | no answer | only the target, or its DNS name |

- "Answers" means a ping reply, or a TCP connection for hosts that block ping. "Internet" is `1.1.1.1`, with `8.8.8.8` as backup.
- A fault needs 3 failed samples in a row, about 5 seconds. Shorter drops only show up as packet loss.
- If everything answers but slowly or with losses, the line shows `Slow:` and the part where it starts.
- The router is found from the IPv4 default route. Behind a VPN it may show as `?`.

#### Wi-Fi or Ethernet?

Every mode shows which connection is being tested:

```
Network Monitoring Dashboard  example.com  Ethernet (enp0s31f6)  LIVE
```

| Where | What you see |
|---|---|
| `--tui` | in the header and the report (`g`); a change is logged: `network changed: Ethernet (eth0) -> Wi-Fi (wlan0)` |
| single run, `--watch` | `[NET  ] Ethernet (eth0)`, or `no connection found` |
| `--web` | in the top bar |
| `--json`, `/api/report` | `"network": {"kind": "ethernet", "name": "eth0"}`, or `null` without a connection |

`kind` is `wifi`, `ethernet`, `mobile`, `vpn` or `other` (e.g. a bridge). `name` is what the system calls the connection.

Faults at your end are worded to match:

| Connection | Fault | Advice when the router cannot be reached |
|---|---|---|
| Wi-Fi | your Wi-Fi or router | check that the Wi-Fi is connected, then restart the router |
| Ethernet | your cable or router | check that the cable is plugged in at both ends, then restart the router |
| Mobile | your mobile connection | check the signal and mobile data, then reconnect |
| other or unknown | your Wi-Fi, cable or router | check the Wi-Fi or cable, then restart the router |

- The connection is the one the IPv4 default route uses. If Wi-Fi and a cable are both connected, only the one in use is shown.
- It is read again with every check.
- An unplugged cable takes the default route away, so `--tui` words the fault for the last known connection.
- Some VPNs leave the default route alone; then the connection below the VPN is shown.
- The Wi-Fi network name (SSID) and signal strength are not shown.

#### Outage history

```
$ network_tool --history
=== Outage history, last 1 d ===
Watched for 9 h 12 min.
2 outages, 1 min 10 s in total, longest 40 s:
  Thu 31 Dec 03:12  30 s on Ethernet: your provider or modem
  Wed 30 Dec 21:04  40 s on Wi-Fi: your Wi-Fi or router
Internet ping 5 ms on average; slowest hour Wed 21:00: 48 ms.
Lost pings to the internet, outages included: 0.2%.
```

- Each outage names the connection that was in use when it began. Outages recorded by older versions do not have it.
- It is recorded only while `--tui` is open and not paused. Times are local. `--no-history` turns it off.
- It stays on your computer, for 90 days, and contains the names of your targets: `~/.local/state/network_tool/history.jsonl` on Linux, `~/Library/Application Support/network_tool/` on macOS, `%LOCALAPPDATA%\network_tool\` on Windows.

#### Ask AI

Press `a` once the first results are in. Example for a server with a closed port:

> The host is reachable, but port 443 is actively refusing connections, most likely because no service is listening there or a firewall is rejecting it. Check the server's web service status and whether it is bound to port 443.

- **Sent:** timings, loss, status codes, speed and the names of the findings, only when you press `a`. The target's name, address and URL and the raw error texts are left out.
- **Service:** the free models of the [Kilo AI Gateway](https://kilo.ai/docs/gateway). They may log questions and use them to improve services, are limited per IP address, and can change or end at any time.
- **No answer?** The popup shows the reason and the question. Press `b` to open it in Google AI Mode (the question is also copied), or paste it into any AI.
- AI answers can be wrong. The built-in issues and recommendations work offline and do not use AI.

#### How issues are judged

| Finding | Rule (Rust engine) |
|---|---|
| Unreachable | error if ping, TCP and HTTP all get no answer; if only ping fails, a note |
| Packet loss | error from 5 % with at least 2 lost pings, otherwise a warning |
| Latency / jitter | warning above 200 ms / 50 ms |
| DNS | error if it fails, warning above 500 ms |
| TCP | error if the port does not open |
| HTTP | error if it fails or answers 5xx; 4xx is a warning for an explicit URL, a note for a bare host |
| Speed | warning if the test fails; in `--tui` also below 75 % of the baseline |
| Zscaler website (`--tui`) | warning if it fails or takes over 2000 ms |

### Web dashboard API

The Rust dashboard is **fully self-contained** (no CDN, works offline):

| Endpoint | Method | Purpose |
|---|---|---|
| `/api/metrics` | GET | Flat metrics (schema-compatible with the Go dashboard) |
| `/api/report` | GET | Full structured report, including the connection in use (`network`) |
| `/api/history?n=60` | GET | Recent runs for charts |
| `/api/set-target` | POST | Change target (`{"target":"…"}`), triggers immediate run |
| `/api/toggle-pause` | POST | Pause/resume monitoring (optionally `{"pause":true/false}`) |

## Go engine (`cmd/`) — source build

Full-featured, mirroring the Rust engine: parallel check fan-out (wall time = slowest check, not the sum), real ICMP with id/seq reply matching and an explicitly labeled `tcp-fallback`, 60 s DNS TTL cache (`utils/`), jitter/loss stats, deadline-bound speed tests, `--json` + exit codes (0/1/2), and an embedded web dashboard (`-web`).

```bash
go build -o network_tool-go ./cmd            # CLI + web dashboard
go build -o ndt-tui -tags tui ./cmd/tui      # interactive TUI (build-tagged)

./network_tool-go -once -target example.com              # one-shot report
./network_tool-go -once -target example.com -json        # JSON (script/health-check use)
./network_tool-go -once -target example.com -no-speed    # skip bandwidth test (fast)
./network_tool-go -target example.com                    # watch mode (Ctrl-C to stop)
./network_tool-go -web -port 8080                        # dashboard
```

Flags: `-target -count -interval -duration -timeout -speed-timeout -once -json -no-speed -verbose -version -web -port`. Targets accept IP, hostname, `host:port`, or URL (scheme/path stripped for DNS/ping; the URL is kept for the HTTP check).

Measured 2026-12-08 (M2 Max, example.com): full run **3.7 s** (speed-test dominated), `-no-speed` run **0.06 s** — vs the v0.1.0 Go original's sequential checks. On a target with slow HTTP/DNS the gap widens: the old engine paid the *sum* of every check, the new one only the *max*.

Tests: `go test -race ./cmd` (issue rules) + `cd utils && go test -race ./...` (DNS cache suite, race-detector clean) + `go vet ./cmd/...`. CI (`.github/workflows/go.yml`) builds, vets, and race-tests both engines' entry points on push/PR.

## Python minimal checker (`network-diagnostic.py`)

Single file, **stdlib only** — no pip install, runs anywhere Python 3.8+ exists. Parallel checks via `ThreadPoolExecutor`, real ICMP where permitted with labeled TCP-connect fallback, TLS certificate CN extraction, HTTP TTFB, JSON output, exit codes 0/1/2. **No speed test by design** — it is the fast minimal checker; the Rust/Go engines own full diagnostics.

```bash
./network-diagnostic.py example.com                  # human-readable report
./network-diagnostic.py example.com --count 4 --json # JSON report
./network-diagnostic.py https://example.com/path     # URL targets normalized
```

Flags: `--count N --interval S --timeout S --tcp-port P --json`. Exit codes: `0` clean · `2` issues · `1` usage error.

## Why Rust is the primary engine (historical comparison)

The table below compares the **retired v0.1.0 Go original** with the Rust engine — the motivation for the rewrite. The current Go source (v0.2.0) has since adopted every fix listed here; Rust remains the release vehicle because of the single static ~5.7 MB binary with zero runtime dependencies.

| Area | Go original (v0.1.0) | Rust engine |
|---|---|---|
| Check execution | Sequential (ping → DNS → TCP → HTTP → speed) | **All parallel**; ping starts the moment DNS lands (cached afterwards) |
| Ping without root | UDP "probe" — measures local syscalls, ~0 ms | Real ICMP where permitted; otherwise labeled **TCP-connect fallback** (real RTT) |
| Jitter / loss | Not computed in CLI path | RFC 3550-style jitter + loss % on every run |
| DNS | Resolved every time | **TTL cache** (60 s) with hit/miss stats |
| Speed test | Blocks until done, no deadline | Streamed counting + hard deadline — a stalled link can't hang a run |
| TUI | Promised, never shipped | **Shipped** (ratatui): metric panels, speed baseline, recommendations, report, event log |
| Web UI | htmx + Chart.js from CDN | **Zero dependencies**, offline-capable, plus report/history APIs |
| Machine-readable output | None | `--json` (pretty or NDJSON) + exit codes |
| Benchmarking | None | `--bench N` with min/avg/p95/max table |
| Binary (Windows) | ~13.8 MB | **~5.7 MB static**, zero DLL dependencies |
| CPU time (measured) | 5.96 s per 60 s window | **3.36 s per 60 s window (−44 %)** |

Benchmark — 2026-12-08, M2 Max, target 8.8.8.8: 60-second monitoring windows, same target, both binaries back-to-back (speed test included — it dominates wall time on both):

```
Go original (v0.1.0) : 24 full runs / 60.7 s   (user 1.38 s + sys 4.58 s CPU)
Rust engine          : 24 full runs / 62.2 s   (user 0.86 s + sys 2.51 s CPU)  → −44 % CPU
```

Internal `--bench 5` breakdown (ms): ping avg 26–58, DNS 0 (cached), TCP 9–16, HTTP TTFB 17–96 — all concurrent; total run time is bounded by the Cloudflare speed test, as designed.

## Build from source

```bash
# Rust engine (primary)
cd rust_engine
cargo build --release            # native → target/release/network_tool
cargo test                       # 86 tests, loopback-only (no internet needed)
cargo clippy --all-targets       # must be warning-free

# Portable Windows .exe from macOS/Linux (needs: brew/apt mingw-w64 + rustup target add x86_64-pc-windows-gnu)
make rust-windows                # or: cargo build --release --target x86_64-pc-windows-gnu
# .cargo/config.toml links a static CRT → the .exe has zero external dependencies
```

Root `Makefile` targets: `make build` · `make test` · `make run ARGS="-t example.com"` · `make rust-windows` · `make go-build` · `make go-tui` · `make go-test` · `make go-run ARGS="-once -target example.com"` · `make py-smoke` · `make help`.

## Architecture

```
Network-Diagnostic-tools/
├── rust_engine/                    # ★ the released tool (see rust_engine/README.md)
│   ├── src/
│   │   ├── main.rs                 # CLI: clap flags, modes, exit codes
│   │   ├── engine.rs               # parallel orchestration (concurrent futures)
│   │   ├── icmp.rs                 # raw ICMP + labeled TCP fallback + jitter/loss stats
│   │   ├── dns.rs                  # resolver with TTL cache
│   │   ├── tcp.rs  http.rs  speed.rs
│   │   ├── issues.rs               # judges all checks together: one finding per cause
│   │   ├── path.rs                 # "Where's the problem?": router, internet, target
│   │   ├── link.rs                 # Wi-Fi or Ethernet: the connection in use
│   │   ├── history.rs              # outage history file and summary
│   │   ├── ai.rs                   # Ask AI
│   │   ├── report.rs               # JSON schema (flat metrics + full report)
│   │   ├── tui.rs                  # ratatui dashboard
│   │   ├── web.rs                  # axum API + embedded UI
│   │   ├── bench.rs                # timing benchmark mode
│   │   └── config.rs               # target normalization, duration parsing
│   ├── web_ui/                     # self-contained HTML/CSS/JS (compiled into the binary)
│   └── tests/integration.rs        # end-to-end loopback tests
├── cmd/                            # Go engine CLI (web dashboard embedded)
│   ├── main.go                     # parallel fan-out, ICMP+fallback, JSON, exit codes
│   ├── issues.go                   # the same issue rules for Go
│   ├── tui/                        # Go TUI — build with -tags tui
│   └── web/                        # dashboard static assets + template
├── utils/                          # Go DNS TTL cache (module network_tool/utils)
├── lib/  tools/                    # Go support modules (monitor lib, perf tools)
├── network-diagnostic.py           # Python minimal checker (stdlib only)
├── go.mod  go.sum                  # Go module graph (cmd + nested modules)
├── .github/workflows/
│   ├── release.yml                 # tag-triggered Rust release builds (all platforms)
│   ├── rust.yml                    # Rust lint, tests and a real run on Linux, Windows and macOS
│   └── go.yml                      # Go build/vet/race-test + Python syntax gate
├── Makefile                        # rust-* / go-* / py-smoke helpers
├── THIRD-PARTY-LICENSES.md         # notices for the 224 bundled crates
├── LICENSE                         # MIT
└── releases/                       # local & gitignored — verified official assets
```

## Testing

```bash
cd rust_engine && cargo test && cargo clippy --all-targets   # 86 tests + lint gate
cargo test -- --ignored                                        # live-internet test (optional)

go test -race ./cmd                                            # Go issue rules
cd utils && go test -race ./...                                # Go DNS cache suite (race-clean)
go vet ./cmd/...                                               # Go static analysis
go build -o /tmp/ndt-go ./cmd && go build -o /tmp/ndt-tui -tags tui ./cmd/tui
python3 -m py_compile network-diagnostic.py                    # Python syntax gate
```

CI (`.github/workflows/rust.yml`) runs the Rust lint and tests on Linux, Windows and macOS for every push that changes the engine, and checks that the program finds the connection in use there. It also builds the portable Windows `.exe`, runs it on Windows and keeps it for 14 days as a download of the run.

All Rust unit/integration tests run against loopback only — CI and offline machines pass without internet. The Go utils suite resolves IP literals only — also offline-safe.

## License

MIT — see [LICENSE](LICENSE). The distributed binaries statically link 224 third-party crates (all permissive — MIT/Apache-2.0, BSD, Zlib, ISC, Unicode-3.0, CDLA); their full notices ship in [THIRD-PARTY-LICENSES.md](THIRD-PARTY-LICENSES.md).