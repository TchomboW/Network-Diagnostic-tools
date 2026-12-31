# network_tool — Rust engine v0.3.1

Fast, portable network diagnostics as a **single static binary**: real ICMP ping
(loss/jitter), DNS with TTL cache, TCP connectivity, HTTP TTFB, Cloudflare speed
test — in CLI, TUI and web-dashboard form. Built to replace the sequential Go
original with a fully parallel engine (~44 % less CPU in measured windows) and
an honest, machine-readable report.

## Quick start

```bash
cargo build --release          # → target/release/network_tool
cargo test                     # 86 loopback-only tests (no internet needed)
cargo clippy --all-targets     # lint gate: must stay warning-free

./target/release/network_tool -t example.com          # one-shot
./target/release/network_tool --watch -i 10s          # monitoring loop
./target/release/network_tool --tui                   # interactive dashboard
./target/release/network_tool --web --port 8080       # browser dashboard
./target/release/network_tool --bench 10              # timing benchmark
./target/release/network_tool -t 8.8.8.8 --json       # NDJSON/JSON output
```

Exit codes: `0` clean · `2` issues detected · `1` usage error.

## Module map

| Module | Responsibility |
|---|---|
| `main.rs` | clap CLI, mode dispatch (run/watch/tui/web/bench), human + JSON rendering |
| `engine.rs` | parallel orchestration: DNS → (ping as soon as IP lands) ∥ TCP ∥ HTTP ∥ speed |
| `icmp.rs` | raw ICMP via the `ping` crate, RFC 3550-style jitter, labeled TCP fallback |
| `dns.rs` | resolver + TTL cache (hit/miss stats), IP-literal short-circuit |
| `tcp.rs` | TCP connect latency to a probe port |
| `http.rs` | status + TTFB (headers), scheme normalization |
| `speed.rs` | streamed Cloudflare `__down`/`__up` with a hard deadline |
| `issues.rs` | judges all checks together: one finding per cause, with advice |
| `path.rs` | "Where's the problem?": probes router, internet and target, locates the fault |
| `link.rs` | names the connection in use: Wi-Fi, Ethernet, mobile, VPN |
| `history.rs` | outage history: records to a local JSONL file, summary for `h` and `--history` |
| `report.rs` | JSON schema: full `Report` + Go-compatible flat `Metrics` |
| `tui.rs` | ratatui dashboard: button bar, metric grid, baseline, issues, recommendations, event log |
| `web.rs` | axum API (`/api/metrics|report|history|set-target|toggle-pause`) + embedded UI |
| `ai.rs` | "Ask AI": question without target names, Kilo AI request, browser fallback |
| `bench.rs` | N-run benchmark with min/avg/p95/max table |
| `config.rs` | target normalization (URL/IPv6/zone/brackets), duration parsing |

`web_ui/` (HTML/CSS/JS, zero dependencies) is compiled into the binary via
`include_str!` — the dashboard works offline.

## Design notes

- **Parallel, not sequential.** All checks run concurrently; total wall time is
  bounded by the slowest check (normally the speed test), not their sum. Ping
  waits only for DNS (instant from cache on later runs).
- **Honest fallbacks.** When raw ICMP isn't permitted (unprivileged
  Windows/Linux), latency comes from real TCP handshakes, labeled
  `tcp-fallback` — never the old UDP-probe illusion (~0 ms local syscalls).
- **Never hangs.** Every check has a timeout; the speed test has a hard
  deadline; stalled links degrade into reported errors, not frozen runs.
- **Stable schema.** `--json` keeps the Go flat-metrics shape (drop-in for
  existing dashboards) and adds a full structured report.
- **Tests need no internet.** Unit + integration tests bind loopback only;
  the live-internet test is `#[ignore]`d (`cargo test -- --ignored`).

## Cross-building portable binaries

`.cargo/config.toml` wires mingw linkers with `+crt-static`, so the Windows
`.exe` has **zero external dependencies** (only Kernel32/bcrypt/UCRT API sets
that ship with Windows 10/11):

```bash
# from macOS or Linux
brew install mingw-w64                        # or: apt install mingw-w64
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
# → target/x86_64-pc-windows-gnu/release/network_tool.exe  (~5.7 MB)
```

Release assets for all platforms are built by `.github/workflows/release.yml`
on any `v*` tag push. Linux ARM64 can be built with any
`aarch64-unknown-linux-gnu` cross toolchain (e.g. `cargo-zigbuild`).