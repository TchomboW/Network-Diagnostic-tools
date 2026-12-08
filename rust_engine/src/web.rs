//! Embedded web dashboard: API parity with the Go original
//! (/api/metrics, /api/set-target, /api/toggle-pause) plus richer endpoints
//! (/api/report, /api/history). The UI is fully self-contained — no CDN,
//! works offline, served from strings compiled into the binary.

use crate::{
    engine::{Engine, EngineConfig},
    report::{utc_now_rfc3339, FlatMetrics, Report},
};
use axum::{
    extract::State,
    http::StatusCode,
    response::{Html, IntoResponse},
    routing::{get, post},
    Json, Router,
};
use serde_json::json;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

const INDEX_HTML: &str = include_str!("../web_ui/index.html");
const APP_JS: &str = include_str!("../web_ui/app.js");
const STYLE_CSS: &str = include_str!("../web_ui/style.css");

const HISTORY_CAP: usize = 120;

pub struct WebShared {
    pub engine: Engine,
    pub target: RwLock<String>,
    pub paused: RwLock<bool>,
    pub latest: RwLock<Option<Report>>,
    pub history: RwLock<VecDeque<Report>>,
}

impl WebShared {
    pub fn new(cfg: EngineConfig) -> Self {
        let target = cfg.target.clone();
        Self {
            engine: Engine::new(cfg),
            target: RwLock::new(target),
            paused: RwLock::new(false),
            latest: RwLock::new(None),
            history: RwLock::new(VecDeque::new()),
        }
    }

    async fn push_history(&self, r: Report) {
        let mut h = self.history.write().await;
        h.push_back(r);
        while h.len() > HISTORY_CAP {
            h.pop_front();
        }
    }
}

/// Bind-free entry: main creates the listener so tests can use port 0.
pub async fn serve(
    listener: tokio::net::TcpListener,
    cfg: EngineConfig,
    interval: Duration,
) -> std::io::Result<()> {
    let addr: SocketAddr = listener.local_addr()?;
    let state = Arc::new(WebShared::new(cfg));

    let monitor_state = state.clone();
    tokio::spawn(async move { monitor_loop(monitor_state, interval).await });

    let app = Router::new()
        .route("/", get(index))
        .route("/static/app.js", get(app_js))
        .route("/static/style.css", get(style_css))
        .route("/api/metrics", get(api_metrics))
        .route("/api/report", get(api_report))
        .route("/api/history", get(api_history))
        .route("/api/set-target", post(api_set_target))
        .route("/api/toggle-pause", post(api_toggle_pause))
        .with_state(state);

    eprintln!("web dashboard listening on http://{addr}");
    axum::serve(listener, app).await
}

async fn monitor_loop(state: Arc<WebShared>, interval: Duration) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if *state.paused.read().await {
            continue;
        }
        let target = state.target.read().await.clone();
        let r = state.engine.run_as(&target).await;
        *state.latest.write().await = Some(r.clone());
        state.push_history(r).await;
    }
}

// ---------- pages & static ----------

async fn index() -> Html<String> {
    Html(INDEX_HTML.to_string())
}

async fn app_js() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        APP_JS,
    )
}

async fn style_css() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLE_CSS,
    )
}

// ---------- API ----------

async fn api_metrics(State(state): State<Arc<WebShared>>) -> Json<FlatMetrics> {
    let guard = state.latest.read().await;
    match guard.as_ref() {
        Some(r) => Json(r.flat()),
        None => Json(FlatMetrics {
            latency: 0.0,
            jitter: 0.0,
            loss: 0.0,
            tcp: 0.0,
            dns: 0.0,
            http: 0.0,
            download_speed: 0.0,
            upload_speed: 0.0,
            issue_detected: false,
            issue_summary: format!("waiting for first run @ {}", utc_now_rfc3339()),
        }),
    }
}

async fn api_report(State(state): State<Arc<WebShared>>) -> impl IntoResponse {
    let guard = state.latest.read().await;
    match guard.as_ref() {
        Some(r) => (StatusCode::OK, Json(r.clone())).into_response(),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": "no data yet — first diagnostic run in progress"})),
        )
            .into_response(),
    }
}

async fn api_history(
    State(state): State<Arc<WebShared>>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Json<Vec<Report>> {
    let n: usize = q.get("n").and_then(|s| s.parse().ok()).unwrap_or(60).min(HISTORY_CAP);
    let h = state.history.read().await;
    let items: Vec<Report> = h.iter().rev().take(n).cloned().collect();
    // Newest first is friendliest for charts that reverse later; keep chronological
    Json(items.into_iter().rev().collect())
}

#[derive(serde::Deserialize)]
struct SetTargetBody {
    target: String,
}

async fn api_set_target(State(state): State<Arc<WebShared>>, body: bytes::Bytes) -> impl IntoResponse {
    let parsed: Result<SetTargetBody, _> = serde_json::from_slice(&body);
    let target = match parsed {
        Ok(b) => b.target.trim().to_string(),
        Err(_) => String::new(),
    };
    if target.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "target required (JSON body {\"target\": \"...\"})"})),
        )
            .into_response();
    }

    *state.target.write().await = target.clone();

    // Refresh immediately so the UI reacts without waiting for the next tick.
    let st = state.clone();
    let t = target.clone();
    tokio::spawn(async move {
        let r = st.engine.run_as(&t).await;
        *st.latest.write().await = Some(r.clone());
        st.push_history(r).await;
    });

    (StatusCode::OK, Json(json!({"ok": true, "target": target}))).into_response()
}

async fn api_toggle_pause(State(state): State<Arc<WebShared>>, body: bytes::Bytes) -> impl IntoResponse {
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    let next = match v.get("pause").and_then(|p| p.as_bool()) {
        Some(b) => b,
        None => !*state.paused.read().await, // bare toggle (Go parity)
    };
    *state.paused.write().await = next;
    Json(json!({"paused": next}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn api_smoke() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cfg = EngineConfig {
            target: "127.0.0.1".into(),
            count: 1,
            timeout: Duration::from_millis(800),
            tcp_port: 1,
            speed: false,
            ..Default::default()
        };
        tokio::spawn(async move {
            let _ = serve(listener, cfg, Duration::from_secs(3600)).await;
        });
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        // wait for server
        let mut up = false;
        for _ in 0..50 {
            if client.get(format!("{base}/api/metrics")).send().await.is_ok() {
                up = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(up, "server did not come up");

        let r = client.get(format!("{base}/")).send().await.unwrap();
        assert_eq!(r.status(), 200);
        assert!(r.text().await.unwrap().contains("Network"));

        let r = client.get(format!("{base}/static/app.js")).send().await.unwrap();
        assert_eq!(r.status(), 200);

        let r = client.get(format!("{base}/api/metrics")).send().await.unwrap();
        assert_eq!(r.status(), 200);
        let flat: FlatMetrics = r.json().await.unwrap();
        assert!(!flat.issue_summary.is_empty() || flat.latency == 0.0);

        // set-target rejects empty
        let r = client
            .post(format!("{base}/api/set-target"))
            .body(r#"{"target":""}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400);

        // set-target accepts and triggers a run
        let r = client
            .post(format!("{base}/api/set-target"))
            .body(r#"{"target":"127.0.0.1"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);

        // toggle-pause flips
        let r = client.post(format!("{base}/api/toggle-pause")).body("").send().await.unwrap();
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["paused"], true);
        let r = client.post(format!("{base}/api/toggle-pause")).body("").send().await.unwrap();
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["paused"], false);

        // report becomes available after the triggered run
        let mut got_report = false;
        for _ in 0..50 {
            let r = client.get(format!("{base}/api/report")).send().await.unwrap();
            if r.status() == 200 {
                let rep: Report = r.json().await.unwrap();
                assert_eq!(rep.host, "127.0.0.1");
                got_report = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(got_report, "no report produced after set-target");

        let r = client.get(format!("{base}/api/history?n=5")).send().await.unwrap();
        assert_eq!(r.status(), 200);
        let hist: Vec<Report> = r.json().await.unwrap();
        assert!(!hist.is_empty());
    }
}