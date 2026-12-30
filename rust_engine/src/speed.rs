//! Throughput test against Cloudflare's speed endpoints (parity with the Go
//! original: __down with a byte budget, __up with a fixed payload).
//!
//! Improvements: streamed counting (no giant buffers), a hard deadline so a
//! stalled link can never hang a monitoring run, and independent error
//! reporting per direction.

use crate::http::describe;
use crate::report::{round2, SpeedReport};
use futures_util::StreamExt;
use std::time::{Duration, Instant};

const DOWN_URL: &str = "https://speed.cloudflare.com/__down";
const UP_URL: &str = "https://speed.cloudflare.com/__up";

fn skipped() -> SpeedReport {
    SpeedReport {
        skipped: true,
        download_mbps: 0.0,
        upload_mbps: 0.0,
        download_bytes: 0,
        upload_bytes: 0,
        error: None,
    }
}

pub async fn run(
    client: &reqwest::Client,
    bytes_down: u64,
    bytes_up: u64,
    deadline: Duration,
) -> SpeedReport {
    let mut report = SpeedReport {
        skipped: false,
        ..skipped()
    };

    // ---- Download: stream and count ------------------------------------
    if bytes_down > 0 {
        let start = Instant::now();
        let dl = async {
            let resp = client
                .get(format!("{DOWN_URL}?bytes={bytes_down}"))
                .send()
                .await?
                .error_for_status()?;
            let mut stream = resp.bytes_stream();
            let mut total: u64 = 0;
            while let Some(chunk) = stream.next().await {
                total += chunk?.len() as u64;
            }
            Ok::<u64, reqwest::Error>(total)
        };
        match tokio::time::timeout(deadline, dl).await {
            Ok(Ok(bytes)) => {
                let secs = start.elapsed().as_secs_f64().max(1e-9);
                report.download_bytes = bytes;
                report.download_mbps = round2(bytes as f64 * 8.0 / 1_000_000.0 / secs);
            }
            Ok(Err(e)) => report.error = Some(format!("download: {}", describe(&e))),
            Err(_) => report.error = Some(format!("download: exceeded {:?} deadline", deadline)),
        }
    }

    // ---- Upload: POST a zero-filled payload -----------------------------
    if bytes_up > 0 {
        let start = Instant::now();
        let payload = vec![0u8; bytes_up as usize];
        let ul = async {
            let resp = client
                .post(UP_URL)
                .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                .body(payload)
                .send()
                .await?
                .error_for_status()?;
            resp.bytes().await?;
            Ok::<(), reqwest::Error>(())
        };
        match tokio::time::timeout(deadline, ul).await {
            Ok(Ok(())) => {
                let secs = start.elapsed().as_secs_f64().max(1e-9);
                report.upload_bytes = bytes_up;
                report.upload_mbps = round2(bytes_up as f64 * 8.0 / 1_000_000.0 / secs);
            }
            Ok(Err(e)) => {
                let msg = format!("upload: {}", describe(&e));
                report.error = Some(match report.error {
                    Some(prev) => format!("{prev}; {msg}"),
                    None => msg,
                });
            }
            Err(_) => {
                let msg = format!("upload: exceeded {:?} deadline", deadline);
                report.error = Some(match report.error {
                    Some(prev) => format!("{prev}; {msg}"),
                    None => msg,
                });
            }
        }
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skipped_report_is_zeroed() {
        let s = skipped();
        assert!(s.skipped);
        assert_eq!(s.download_mbps, 0.0);
        assert!(s.error.is_none());
    }
}