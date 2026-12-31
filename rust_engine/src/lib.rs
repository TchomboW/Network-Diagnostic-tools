//! network_tool — fast, portable network diagnostics.
//!
//! Single static binary: ICMP ping (loss/jitter), DNS (TTL cache), TCP connect,
//! HTTP TTFB, Cloudflare speed test, issue detection, TUI and web dashboard.
//!
//! Design rules:
//! - Every check runs concurrently; wall time ≈ slowest check, not the sum.
//! - Every check degrades gracefully: results carry `error` fields, never panics.
//! - Raw ICMP when the OS allows it; labeled TCP-connect fallback otherwise
//!   (the Go original's UDP fallback measured local syscall time, not RTT).
//! - No CDN dependencies anywhere: the web UI is fully embedded.

pub mod ai;
pub mod bench;
pub mod config;
pub mod dns;
pub mod engine;
pub mod history;
pub mod http;
pub mod icmp;
pub mod issues;
pub mod link;
pub mod path;
pub mod report;
pub mod speed;
pub mod tcp;
pub mod tui;
pub mod web;

pub use engine::{Engine, EngineConfig};
pub use report::{FlatMetrics, HttpReport, Report, SpeedReport};