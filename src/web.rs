use crate::config::AppConfig;
mod jobs_runtime;
mod admin;
mod review_api;
mod rows_api;
mod shared;
mod static_api;
#[cfg(test)]
mod shared_tests;
mod trends;
use crate::io::{import_source, import_xlsx_sheet, list_worksheets};
use crate::model::{AnalysisRun, ColumnMapping, LabelTermPolicy, RunSettings, SourceTable};
use crate::progress::ProgressUpdate;
use crate::schema::{suggest_mapping, validate_mapping};
use anyhow::{Context, Result};
use bytes::Bytes;
use futures_util::{stream, StreamExt};
use http::{Method, StatusCode};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use rust_xlsxwriter::Workbook;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use url::form_urlencoded;

type BoxBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

const INDEX_HTML: &str = include_str!("web_assets/index.html");
const APP_CSS: &str = include_str!("web_assets/app.css");
const APP_JS: &str = include_str!("web_assets/app.js");
const ANALYSIS_JS: &str = include_str!("web_assets/analysis.js");
const API_JS: &str = include_str!("web_assets/api.js");
const MAPPING_JS: &str = include_str!("web_assets/mapping.js");
const RESULTS_JS: &str = include_str!("web_assets/results.js");
const SOURCE_JS: &str = include_str!("web_assets/source.js");
const STATE_JS: &str = include_str!("web_assets/state.js");
const UI_JS: &str = include_str!("web_assets/ui.js");
const UTILS_JS: &str = include_str!("web_assets/utils.js");
const EXCEL_CELL_CHAR_LIMIT: usize = 32_767;
const EXCEL_TRUNCATION_SUFFIX: &str = "...";

#[derive(Clone)]
struct WebState {
    inner: Arc<AppState>,
    user: Option<crate::storage::User>,
    role: crate::auth::Role,
    request_job: Option<Arc<Mutex<AnalysisJob>>>,
}

struct AppState {
    heavy_requests: Arc<tokio::sync::Semaphore>,
    sources: Mutex<HashMap<String, StoredSource>>,
    jobs: Mutex<HashMap<String, Arc<Mutex<AnalysisJob>>>>,
    config: AppConfig,
    store: Arc<crate::storage::Store>,
    auth: crate::auth::Auth,
    artifacts: crate::artifacts::Artifacts,
    presence: Mutex<HashMap<String, shared::Presence>>,
    static_data: static_api::StaticState,
}

#[derive(Clone)]
struct StoredSource {
    owner: String,
    file_name: String,
    path: PathBuf,
    worksheets: Vec<String>,
    source: SourceTable,
    /// Set for a re-analysis of some records: the job made from it is kept this many days.
    retention_days: Option<u32>,
}

/// A job re-analysing records of another analysis is kept one day, unless saved centrally.
const REANALYSIS_RETENTION_DAYS: u32 = 1;

struct AnalysisJob {
    owner: String,
    central: bool,
    publishing: bool,
    metadata: crate::storage::PortableMeta,
    imported_comments: HashSet<String>,
    status: JobStatus,
    message: String,
    started_at: Instant,
    finished_at: Option<Instant>,
    progress_log: Vec<ProgressEvent>,
    result: Option<Arc<AnalysisRun>>,
    review: Option<crate::session::ReviewData>,
    view: crate::session::ViewState,
    error: Option<String>,
    events: broadcast::Sender<ProgressEvent>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum JobStatus {
    Running,
    Finished,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProgressEvent {
    kind: String,
    elapsed_ms: u128,
    message: String,
    progress: Option<ProgressUpdate>,
    result_summary: Option<AnalysisSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SourceResponse {
    column_types:Vec<crate::columns::ColumnType>,
    source_id: String,
    file_name: String,
    worksheets: Vec<String>,
    selected_worksheet: Option<String>,
    headers: Vec<String>,
    row_count: usize,
    preview_rows: Vec<Vec<String>>,
    suggested_mapping: ColumnMapping,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AnalysisSummary {
    clusters: usize,
    processed_incidents: usize,
    ignored_rows: usize,
    unclustered_incidents: usize,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartAnalysisRequest {
    #[serde(default)]
    column_types: Vec<crate::columns::ColumnType>,
    source_id: String,
    mapping: ColumnMapping,
    settings: RunSettings,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StartAnalysisResponse {
    job_id: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct JobSnapshot {
    status: JobStatus,
    message: String,
    elapsed_ms: u128,
    progress_log: Vec<ProgressEvent>,
    result_summary: Option<AnalysisSummary>,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PivotRequest {
    row_indices: Vec<usize>,
    row_columns: Vec<usize>,
    column_columns: Vec<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClusterViewExportRequest {
    drilldown_row_indices: Option<Vec<usize>>,
    #[serde(default)]
    workflow_states: Vec<crate::workflow::ReviewStatus>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PivotResponse {
    record_count: usize,
    headers: Vec<String>,
    rows: Vec<PivotResponseRow>,
    numeric_columns: Vec<usize>,
    column_filter_values: Vec<Vec<Vec<String>>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PivotResponseRow {
    cells: Vec<String>,
    /// The row's label for every label column, also where `cells` leaves a label blank
    /// because it repeats the row above. Empty for the total row.
    labels: Vec<String>,
    total: bool,
    row_indices: Vec<usize>,
    row_filter_values: Vec<Vec<String>>,
}

#[derive(Debug, Serialize)]
struct ErrorResponse {
    error: String,
}

pub async fn serve(address: SocketAddr, config: AppConfig) -> Result<()> {
    let runtime = crate::config::RuntimeConfig::from_env()?;
    let store = crate::storage::Store::open(runtime.data_dir, runtime.database_writers).await?;
    crate::jobs::startup_cleanup(&store).await?;
    let auth = crate::auth::Auth::from_env(store.clone()).await?;
    let artifacts = crate::artifacts::Artifacts::new(store.root.clone(), runtime.cache_bytes);
    store.backfill_dashboard(&artifacts).await?;
    let listener = TcpListener::bind(address).await?;
    let state = WebState {
        request_job: None,
        user: None,
        role: crate::auth::Role::default(),
        inner: Arc::new(AppState {
            heavy_requests: Arc::new(tokio::sync::Semaphore::new(crate::config::number(
                "APP_HEAVY_REQUESTS",
                2,
                1,
                8,
            )?)),
            sources: Mutex::new(HashMap::new()),
            jobs: Mutex::new(HashMap::new()),
            config,
            store,
            auth,
            artifacts,
            presence: Mutex::new(HashMap::new()),
            static_data: Default::default(),
        }),
    };
    tracing::info!("web UI listening on http://{address}");
    if crate::logging::log_headers() {
        tracing::warn!(
            base_path = crate::config::base_path(),
            "APP_LOG_HEADERS is on: every request's headers are logged; turn it off after diagnosis"
        );
    }
    crate::jobs::interrupted(&state.inner.store).await?;
    let supervisor = tokio::spawn(jobs_runtime::supervise(state.clone()));
    let trend_supervisor = tokio::spawn(trends::supervise(state.clone()));
    let publisher = shared::start_publisher(state.inner.store.clone());
    let telemetry = start_telemetry(state.inner.clone());
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    let mut connections = tokio::task::JoinSet::new();
    let mut maintenance_tick = tokio::time::interval(std::time::Duration::from_millis(250));

    loop {
        let accepted = tokio::select! {
            accepted=listener.accept()=>accepted,
            _=maintenance_tick.tick()=>{
                if !crate::migration::paused() { continue; }
                let Ok(_drained) = crate::migration::coordinator().gate.try_write() else { continue; };
                supervisor.abort(); trend_supervisor.abort(); publisher.abort(); telemetry.abort();
                let _=supervisor.await; let _=trend_supervisor.await; let _=publisher.await; let _=telemetry.await;
                connections.abort_all(); while connections.join_next().await.is_some() {}
                return Ok(());
            },
            _=&mut shutdown=>{supervisor.abort();trend_supervisor.abort();publisher.abort();telemetry.abort();let _=supervisor.await;let _=trend_supervisor.await;let _=publisher.await;let _=telemetry.await;connections.abort_all();while connections.join_next().await.is_some() {} return Ok(());}
        };
        let (stream, _) = accepted?;
        let state = state.clone();
        while connections.try_join_next().is_some() {}
        connections.spawn(async move {
            let io = TokioIo::new(stream);
            if let Err(err) = hyper::server::conn::http1::Builder::new()
                .serve_connection(io, service_fn(move |request| route(request, state.clone())))
                .await
            {
                tracing::warn!(%err, "HTTP connection failed");
            }
        });
    }
}

fn start_telemetry(state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let result = async {
                let c = state.store.connect().await?;
                let queued_jobs =
                    crate::storage::scalar(&c, "SELECT COUNT(*) FROM jobs WHERE state='queued'")
                        .await?;
                let running_jobs =
                    crate::storage::scalar(&c, "SELECT COUNT(*) FROM jobs WHERE state='running'")
                        .await?;
                let pending_publications =
                    crate::storage::scalar(&c, "SELECT COUNT(*) FROM outbox WHERE published=0")
                        .await?;
                let cached_bytes = state.artifacts.cached_bytes().await;
                let active_views = {
                    let mut presence = state.presence.lock().unwrap();
                    presence.retain(|_, p| p.seen > crate::storage::now() - 60);
                    presence.len()
                };
                let free_disk_bytes = fs2::available_space(&state.store.root)?;
                tracing::info!(
                    queued_jobs,
                    running_jobs,
                    pending_publications,
                    cached_bytes,
                    active_views,
                    free_disk_bytes,
                    available_writers = state.store.writers.available_permits(),
                    available_heavy_requests = state.heavy_requests.available_permits(),
                    "Application runtime metrics"
                );
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if let Err(error) = result {
                tracing::warn!(%error, "Runtime metrics unavailable");
            }
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    })
}

/// Behind a reverse proxy that passes the published prefix on (APP_BASE_PATH), requests are
/// handled as if the app were at the root; a proxy that strips the prefix needs nothing.
fn strip_base_path(request: &mut Request<Incoming>) {
    let base = crate::config::base_path();
    let Some(rest) = (!base.is_empty()).then(|| request.uri().path().strip_prefix(base)).flatten() else {
        return;
    };
    if !rest.is_empty() && !rest.starts_with('/') {
        return;
    }
    let path = if rest.is_empty() { "/" } else { rest };
    let target = match request.uri().query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };
    if let Ok(uri) = target.parse() {
        *request.uri_mut() = uri;
    }
}

/// An HTML page with `<base href>` set to the published prefix, so its relative links
/// (styles, scripts, API calls) resolve inside the app wherever it is published.
pub(crate) fn with_base(html: &'static str, page: &'static std::sync::OnceLock<String>) -> &'static str {
    page.get_or_init(|| {
        html.replacen(
            "<head>",
            &format!("<head><base href=\"{}/\" />", crate::config::base_path()),
            1,
        )
    })
}

async fn route(
    mut request: Request<Incoming>,
    state: WebState,
) -> Result<Response<BoxBody>, Infallible> {
    // Logged before the prefix is removed, to show what the proxy really sent.
    static REQUESTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let logged = crate::logging::log_headers()
        .then(|| REQUESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    if let Some(request_no) = logged {
        tracing::info!(
            request_no,
            method = %request.method(),
            path = request.uri().path(),
            headers = %crate::logging::describe_headers(request.headers()),
            "Request headers"
        );
    }
    strip_base_path(&mut request);
    let started = std::time::Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    tracing::trace!(%method, %path, "HTTP request received");
    let response = match handle(request, state).await {
        Ok(response) => response,
        Err(err) => {
            let response = shared::error_response(&err);
            if response.status().is_server_error() {
                tracing::error!(%method, %path, error = %err, "HTTP request failed");
            }
            response
        }
    };
    if let Some(request_no) = logged {
        tracing::info!(
            request_no,
            status = response.status().as_u16(),
            headers = %crate::logging::describe_headers(response.headers()),
            "Response headers"
        );
    }
    if crate::logging::routine_response(&method, &path, response.status()) {
        tracing::trace!(%method, %path, status = response.status().as_u16(), elapsed_ms = started.elapsed().as_millis(), "HTTP response ready");
    } else {
        tracing::debug!(%method, %path, status = response.status().as_u16(), elapsed_ms = started.elapsed().as_millis(), "HTTP response ready");
    }
    Ok(response)
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("Cannot register SIGTERM");
        tokio::select! {_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn handle(request: Request<Incoming>, mut state: WebState) -> Result<Response<BoxBody>> {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let path = uri.path();
    let _admission = if !path.starts_with("/api/admin/") && path != "/api/maintenance" {
        if crate::migration::paused() && (path.starts_with("/api/") || path.starts_with("/auth/") || path == "/login") {
            return Ok(json_error(StatusCode::SERVICE_UNAVAILABLE, "Maintenance in progress. Save drafts after service resumes."));
        }
        let guard = crate::migration::coordinator().gate.read().await;
        if crate::migration::paused() { return Ok(json_error(StatusCode::SERVICE_UNAVAILABLE, "Maintenance in progress")); }
        Some(guard)
    } else { None };
    let mut _heavy_permit = None;
    if path.starts_with("/auth/") || path == "/login" {
        return shared::auth_route(request, state).await;
    }
    if path.starts_with("/api/") {
        shared::authorize(&request, &mut state).await?;
        if path.starts_with("/api/admin/") { return admin::route(request,state).await; }
        if path.starts_with("/api/static-data") { return static_api::route(request, state).await; }
        if path == "/api/maintenance" { return json_response(StatusCode::OK,&serde_json::json!({"maintenance":crate::migration::paused()})); }
        if matches!(path, "/api/import" | "/api/sessions" | "/api/analyze")
            || [
                "/export",
                "/pivot",
                "/result",
                "/session/save",
                "/save-central",
                "/worksheet",
                "/regenerate-titles",
                "/reanalyze",
            ]
            .iter()
            .any(|suffix| path.ends_with(suffix))
        {
            _heavy_permit = Some(
                state
                    .inner
                    .heavy_requests
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| crate::storage::AppError::Busy)?,
            );
        }
        shared::prepare(&request, &mut state).await?;
        if shared::handles(path) {
            return shared::route(request, state).await;
        }
    }

    match (method, path) {
        (Method::GET, "/admin.js") => Ok(text_response(StatusCode::OK,"text/javascript",include_str!("web_assets/admin.js"))),
        (Method::GET, "/healthz") => {
            let c = state.inner.store.connect().await?;
            crate::storage::scalar(&c, "SELECT 1").await?;
            json_response(StatusCode::OK, &serde_json::json!({"status":"ok"}))
        }
        (Method::GET, "/") => {
            static PAGE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
            Ok(text_response(
                StatusCode::OK,
                "text/html; charset=utf-8",
                with_base(INDEX_HTML, &PAGE),
            ))
        }
        (Method::GET, "/app.css") => Ok(text_response(
            StatusCode::OK,
            "text/css; charset=utf-8",
            APP_CSS,
        )),
        (Method::GET, "/app.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            APP_JS,
        )),
        (Method::GET, "/analysis.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            ANALYSIS_JS,
        )),
        (Method::GET, "/api.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            API_JS,
        )),
        (Method::GET, "/mapping.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            MAPPING_JS,
        )),
        (Method::GET, "/results.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            RESULTS_JS,
        )),
        (Method::GET, "/source.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            SOURCE_JS,
        )),
        (Method::GET, "/state.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            STATE_JS,
        )),
        (Method::GET, "/ui.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            UI_JS,
        )),
        (Method::GET, "/utils.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            UTILS_JS,
        )),
        (Method::GET, "/jobs-view.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_str!("web_assets/jobs-view.js"),
        )),
        (Method::GET, "/series.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_str!("web_assets/series.js"),
        )),
        (Method::GET, "/series-chart.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_str!("web_assets/series-chart.js"),
        )),
        (Method::GET, "/target-navigation.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_str!("web_assets/target-navigation.js"),
        )),
        (Method::GET, "/list-ui.js") => Ok(text_response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("web_assets/list-ui.js"))),
        (Method::GET, "/catalog.js") => Ok(text_response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("web_assets/catalog.js"))),
        (Method::GET, "/guided.js") => Ok(text_response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("web_assets/guided.js"))),
        (Method::GET, "/static-data.js") => Ok(text_response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("web_assets/static-data.js"))),
        (Method::GET, "/dashboard.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_str!("web_assets/dashboard.js"),
        )),
        (Method::GET, "/columns.js") => Ok(text_response(StatusCode::OK,"text/javascript",include_str!("web_assets/columns.js"))),
        (Method::GET, "/filter-values.js") => Ok(text_response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("web_assets/filter-values.js"))),
        (Method::GET, "/pivot.js") => Ok(text_response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("web_assets/pivot.js"))),
        (Method::GET, "/cluster-edit.js") => Ok(text_response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("web_assets/cluster-edit.js"))),
        (Method::GET, "/row-dialogs.js") => Ok(text_response(StatusCode::OK, "text/javascript; charset=utf-8", include_str!("web_assets/row-dialogs.js"))),
        (Method::GET, "/reviewers.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_str!("web_assets/reviewers.js"),
        )),
        (Method::GET, "/workflow.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_str!("web_assets/workflow.js"),
        )),
        (Method::GET, "/view-state.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_str!("web_assets/view-state.js"),
        )),
        (Method::GET, "/collaboration.js") => Ok(text_response(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            include_str!("web_assets/collaboration.js"),
        )),
        (_, path) if review_api::handles(path) => review_api::route(path, request, state).await,
        (Method::POST, "/api/import") => import_endpoint(request, state).await,
        (Method::POST, "/api/sessions") => restore_session_endpoint(request, state).await,
        (Method::POST, "/api/analyze") => start_analysis_endpoint(request, state).await,
        (Method::POST, path)
            if path.starts_with("/api/sources/") && path.ends_with("/worksheet") =>
        {
            worksheet_endpoint(&uri, state).await
        }
        (Method::GET, path) if path.starts_with("/api/jobs/") && path.ends_with("/events") => {
            let cookies = request
                .headers()
                .get(header::COOKIE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            events_endpoint(path, state, cookies)
        }
        (Method::GET, path) if path.starts_with("/api/jobs/") && path.ends_with("/result") => {
            result_endpoint(path, state).await
        }
        (Method::POST, path) if path.starts_with("/api/jobs/") && path.ends_with("/reanalyze") => {
            reanalyze_endpoint(path, request, state).await
        }
        (Method::POST, path) if path.starts_with("/api/jobs/") && path.ends_with("/rows") => {
            rows_endpoint(path, request, state).await
        }
        (Method::POST, path)
            if path.starts_with("/api/jobs/") && path.ends_with("/cluster-view/export") =>
        {
            cluster_view_export_endpoint(path, request, state).await
        }
        (Method::POST, path)
            if path.starts_with("/api/jobs/") && path.ends_with("/pivot/export") =>
        {
            pivot_export_endpoint(path, request, state).await
        }
        (Method::POST, path) if path.starts_with("/api/jobs/") && path.ends_with("/pivot") => {
            pivot_endpoint(path, request, state).await
        }
        (Method::GET, path) if path.starts_with("/api/jobs/") && path.ends_with("/export") => {
            export_endpoint(path, state).await
        }
        (Method::GET, path) if path.starts_with("/api/jobs/") => job_endpoint(path, state),
        _ => Ok(json_error(StatusCode::NOT_FOUND, "not found")),
    }
}

async fn import_endpoint(request: Request<Incoming>, state: WebState) -> Result<Response<BoxBody>> {
    let query = parse_query(request.uri().query());
    let file_name = query
        .get("filename")
        .cloned()
        .filter(|name| !name.trim().is_empty())
        .context("filename query parameter is required")?;
    let body = http_body_util::Limited::new(request.into_body(), 128 * 1024 * 1024)
        .collect()
        .await
        .map_err(|e| anyhow::anyhow!("Upload is too large or incomplete: {e}"))?
        .to_bytes();
    anyhow::ensure!(!body.is_empty(), "uploaded file is empty");

    let source_id = state.next_id("source");
    let extension = Path::new(&file_name)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("dat");
    let path = state
        .inner
        .store
        .root
        .join("inputs")
        .join(format!("upload-{source_id}.{extension}"));
    std::fs::write(&path, &body).with_context(|| format!("failed to write {}", path.display()))?;

    let parse_path = path.clone();
    let (worksheets, source) = tokio::task::spawn_blocking(move || {
        let worksheets = if is_excel(&parse_path) {
            list_worksheets(&parse_path)?
        } else {
            Vec::new()
        };
        let source = if let Some(sheet) = worksheets.first() {
            import_xlsx_sheet(&parse_path, sheet)?
        } else {
            import_source(&parse_path)?
        };
        anyhow::ensure!(
            source.rows.len() <= 200_000 && source.headers.len() <= 512,
            "Source exceeds 200,000 rows or 512 columns"
        );
        Ok::<_, anyhow::Error>((worksheets, source))
    })
    .await??;

    let stored = StoredSource {
        owner: state.user.as_ref().context("Sign in required")?.id.clone(),
        file_name,
        path,
        worksheets,
        source,
        retention_days: None,
    };
    let response = source_response(&source_id, &stored);
    keep_source(&state, source_id, stored)?;
    json_response(StatusCode::OK, &response)
}

/// Keeps one source per user (the latest) until an analysis is started from it.
fn keep_source(state: &WebState, source_id: String, stored: StoredSource) -> Result<()> {
    let mut sources = state.inner.sources.lock().expect("source state poisoned");
    sources.retain(|_, s| s.owner != stored.owner);
    anyhow::ensure!(
        sources.len() < 50,
        "Too many active source uploads. Retry later."
    );
    sources.insert(source_id, stored);
    Ok(())
}

#[derive(Deserialize)]
struct ReanalyzeRequest {
    rows: Vec<usize>,
}

/// "Re-analyze": the records shown in the details table become the source of a new
/// analysis, with the mapping, settings and column types of `run`; `name` (of the analysis
/// or its file) names the new source. The browser continues on the Analysis step, so the
/// settings can be changed before starting.
async fn stage_reanalysis(
    state: &WebState,
    run: Arc<AnalysisRun>,
    name: Option<&str>,
    request: Request<Incoming>,
) -> Result<Response<BoxBody>> {
    let owner = state.user.as_ref().context("Sign in required")?.id.clone();
    let body = http_body_util::Limited::new(request.into_body(), 16 * 1024 * 1024)
        .collect()
        .await
        .map_err(|e| anyhow::anyhow!("Request too large or incomplete: {e}"))?
        .to_bytes();
    let payload: ReanalyzeRequest = serde_json::from_slice(&body)?;
    let rows: BTreeSet<usize> = payload.rows.into_iter().collect();
    anyhow::ensure!(!rows.is_empty(), "No records are shown to re-analyze.");
    anyhow::ensure!(
        rows.last().is_some_and(|&last| last < run.source.rows.len()),
        "A record is not part of this analysis."
    );
    let file_name = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => format!("Re-analysis of {}", name.replace(['/', '\\'], "-")),
        None => format!("Re-analysis of {} records", rows.len()),
    };
    let source = SourceTable {
        source_path: None,
        worksheet_name: None,
        headers: run.source.headers.clone(),
        rows: rows.iter().map(|&row| run.source.rows[row].clone()).collect(),
    };
    let stored = StoredSource {
        owner,
        file_name,
        path: PathBuf::new(),
        worksheets: Vec::new(),
        source,
        retention_days: Some(REANALYSIS_RETENTION_DAYS),
    };
    let source_id = state.next_id("source");
    let mut response = serde_json::to_value(source_response(&source_id, &stored))?;
    if run.column_types.len() == run.source.headers.len() {
        response["columnTypes"] = serde_json::to_value(&run.column_types)?;
    }
    response["mapping"] = serde_json::to_value(&run.mapping)?;
    // The run's terms include the configured ones, added again when the analysis starts.
    let mut settings = run.settings.clone();
    settings.label_terms = own_label_terms(&state.inner.config.label_terms, &settings.label_terms);
    response["settings"] = serde_json::to_value(&settings)?;
    response["retentionDays"] = REANALYSIS_RETENTION_DAYS.into();
    keep_source(state, source_id, stored)?;
    json_response(StatusCode::OK, &response)
}

async fn reanalyze_endpoint(path: &str, request: Request<Incoming>, state: WebState) -> Result<Response<BoxBody>> {
    let job_id = path
        .trim_start_matches("/api/jobs/")
        .trim_end_matches("/reanalyze")
        .trim_end_matches('/');
    let run = review_api::find_job(&state, job_id)?
        .lock()
        .expect("job state poisoned")
        .result
        .clone()
        .context("Analysis result is not ready.")?;
    // The file the job analysed, as recorded with the job or in the run.
    let recorded = crate::jobs::get(&state.inner.store, job_id)
        .await
        .ok()
        .and_then(|job| job.metadata["summary"]["sourceFileName"].as_str().map(str::to_owned));
    let name = recorded.or_else(|| {
        run.source
            .source_path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
    });
    stage_reanalysis(&state, run, name.as_deref(), request).await
}

async fn worksheet_endpoint(uri: &http::Uri, state: WebState) -> Result<Response<BoxBody>> {
    let path = uri.path();
    let source_id = path
        .trim_start_matches("/api/sources/")
        .trim_end_matches("/worksheet")
        .trim_end_matches('/');
    let query = parse_query(uri.query());
    let sheet = query
        .get("sheet")
        .context("sheet query parameter is required")?;

    let input = {
        let sources = state.inner.sources.lock().expect("source state poisoned");
        let stored = sources.get(source_id).context("source not found")?;
        anyhow::ensure!(
            stored.worksheets.contains(sheet),
            "worksheet was not found in the uploaded workbook"
        );
        stored.path.clone()
    };
    let sheet = sheet.clone();
    let source = tokio::task::spawn_blocking(move || import_xlsx_sheet(&input, &sheet)).await??;
    anyhow::ensure!(
        source.rows.len() <= 200_000 && source.headers.len() <= 512,
        "Source exceeds the row or column limit"
    );
    let mut sources = state.inner.sources.lock().expect("source state poisoned");
    let stored = sources.get_mut(source_id).context("source not found")?;
    stored.source = source;
    let response = source_response(source_id, stored);
    json_response(StatusCode::OK, &response)
}

async fn start_analysis_endpoint(
    request: Request<Incoming>,
    state: WebState,
) -> Result<Response<BoxBody>> {
    let body = http_body_util::Limited::new(request.into_body(), 16 * 1024 * 1024)
        .collect()
        .await
        .map_err(|e| anyhow::anyhow!("Request too large or incomplete: {e}"))?
        .to_bytes();
    let mut payload: StartAnalysisRequest = serde_json::from_slice(&body)?;
    let (source, retention_days) = {
        let sources = state.inner.sources.lock().expect("source state poisoned");
        sources
            .get(&payload.source_id)
            .filter(|stored| state.user.as_ref().is_some_and(|u| u.id == stored.owner))
            .map(|stored| {
                let mut source = stored.source.clone();
                source.source_path = Some(PathBuf::from(
                    stored
                        .file_name
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or(&stored.file_name),
                ));
                (source, stored.retention_days)
            })
            .context("source not found")?
    };
    anyhow::ensure!(payload.column_types.is_empty()||payload.column_types.len()==source.headers.len(),"Column type count does not match source");
    validate_mapping(&payload.mapping, &source)?;
    payload.settings.label_terms = merge_label_term_policy(
        &state.inner.config.label_terms,
        &payload.settings.label_terms,
    );

    let job_id = crate::jobs::enqueue(
        &state.inner.store,
        state.user.as_ref().context("Sign in required")?,
        crate::jobs::Input {
            column_types: payload.column_types,
            source,
            mapping: payload.mapping,
            settings: payload.settings,
            label_style: state.inner.config.label_style,
            retention_days,
        },
    )
    .await?;
    let (sender, _) = broadcast::channel(128);
    let job = Arc::new(Mutex::new(AnalysisJob {
        owner: state.user.as_ref().context("Sign in required")?.id.clone(),
        central: false,
        publishing: false,
        metadata: Default::default(),
        imported_comments: Default::default(),
        status: JobStatus::Running,
        message: "Clustering queued.".to_owned(),
        started_at: Instant::now(),
        finished_at: None,
        progress_log: Vec::new(),
        result: None,
        review: None,
        view: Default::default(),
        error: None,
        events: sender.clone(),
    }));
    state
        .inner
        .jobs
        .lock()
        .expect("job state poisoned")
        .insert(job_id.clone(), job.clone());

    json_response(StatusCode::ACCEPTED, &StartAnalysisResponse { job_id })
}

fn merge_label_term_policy(system: &LabelTermPolicy, run: &LabelTermPolicy) -> LabelTermPolicy {
    LabelTermPolicy {
        boosted: merge_terms(&system.boosted, &run.boosted),
        suppressed: merge_terms(&system.suppressed, &run.suppressed),
        excluded: merge_terms(&system.excluded, &run.excluded),
    }
}

/// The terms of `run` that are not in the configured policy (the inverse of the merge).
fn own_label_terms(system: &LabelTermPolicy, run: &LabelTermPolicy) -> LabelTermPolicy {
    let own = |system: &[String], run: &[String]| {
        run.iter()
            .filter(|term| !system.iter().any(|s| s.trim() == term.trim()))
            .cloned()
            .collect()
    };
    LabelTermPolicy {
        boosted: own(&system.boosted, &run.boosted),
        suppressed: own(&system.suppressed, &run.suppressed),
        excluded: own(&system.excluded, &run.excluded),
    }
}

fn merge_terms(left: &[String], right: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::<String>::new();
    left.iter()
        .chain(right)
        .filter_map(|term| {
            let term = term.trim();
            if term.is_empty() || !seen.insert(term.to_owned()) {
                None
            } else {
                Some(term.to_owned())
            }
        })
        .collect()
}

async fn restore_session_endpoint(
    request: Request<Incoming>,
    state: WebState,
) -> Result<Response<BoxBody>> {
    review_api::restore(request, state).await
}

fn events_endpoint(path: &str, state: WebState, cookies: String) -> Result<Response<BoxBody>> {
    let job_id = path
        .trim_start_matches("/api/jobs/")
        .trim_end_matches("/events")
        .trim_end_matches('/');
    let (snapshot, receiver) = {
        let jobs = state.inner.jobs.lock().expect("job state poisoned");
        let job = jobs.get(job_id).context("job not found")?;
        let job = job.lock().expect("job state poisoned");
        (snapshot_from_job(&job), job.events.subscribe())
    };

    let status_kind = snapshot.status_kind().to_owned();
    let elapsed_ms = snapshot.elapsed_ms;
    let message = snapshot.message.clone();
    let initial_events = snapshot
        .progress_log
        .into_iter()
        .chain(std::iter::once(ProgressEvent {
            kind: status_kind,
            elapsed_ms,
            message,
            progress: None,
            result_summary: snapshot.result_summary,
        }));

    let initial = stream::iter(initial_events.map(sse_frame));
    let live = stream::unfold(
        (receiver, state, cookies),
        |(mut receiver, state, cookies)| async move {
            if state.inner.auth.session(&cookies).await.is_err() {
                return None;
            }
            match tokio::time::timeout(std::time::Duration::from_secs(5), receiver.recv()).await {
                Ok(Ok(event)) => Some((sse_frame(event), (receiver, state, cookies))),
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => Some((
                    sse_frame(ProgressEvent {
                        kind: "status".to_owned(),
                        elapsed_ms: 0,
                        message: "Progress stream lagged; latest job state is still available."
                            .to_owned(),
                        progress: None,
                        result_summary: None,
                    }),
                    (receiver, state, cookies),
                )),
                Ok(Err(broadcast::error::RecvError::Closed)) => None,
                Err(_) => Some((
                    Ok(Frame::data(Bytes::from_static(b": heartbeat\n\n"))),
                    (receiver, state, cookies),
                )),
            }
        },
    );

    let body = BodyExt::boxed(StreamBody::new(initial.chain(live)));
    let mut response = Response::new(body);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    Ok(response)
}

fn job_endpoint(path: &str, state: WebState) -> Result<Response<BoxBody>> {
    let job_id = path.trim_start_matches("/api/jobs/").trim_end_matches('/');
    let jobs = state.inner.jobs.lock().expect("job state poisoned");
    let job = jobs.get(job_id).context("job not found")?;
    let job = job.lock().expect("job state poisoned");
    json_response(StatusCode::OK, &snapshot_from_job(&job))
}

async fn result_endpoint(path: &str, state: WebState) -> Result<Response<BoxBody>> {
    let id = path
        .trim_start_matches("/api/jobs/")
        .trim_end_matches("/result");
    let job = review_api::find_job(&state, id)?;
    let analysis = job
        .lock()
        .expect("job state poisoned")
        .result
        .clone()
        .context("Analysis result is not ready.")?;
    tokio::task::spawn_blocking(move || json_response(StatusCode::OK, &rows_api::summary(&analysis, 0))).await?
}

async fn rows_endpoint(
    path: &str,
    request: Request<Incoming>,
    state: WebState,
) -> Result<Response<BoxBody>> {
    let id = path
        .trim_start_matches("/api/jobs/")
        .trim_end_matches("/rows");
    let query: rows_api::Query = shared::body(request).await?;
    let job = review_api::find_job(&state, id)?;
    let analysis = job
        .lock()
        .expect("job state poisoned")
        .result
        .clone()
        .context("Analysis result is not ready.")?;
    rows_response(analysis, query).await
}

/// Answers a row query off the async runtime; the answer borrows the analysis until it is written.
async fn rows_response(analysis: Arc<AnalysisRun>, query: rows_api::Query) -> Result<Response<BoxBody>> {
    tokio::task::spawn_blocking(move || json_response(StatusCode::OK, &rows_api::answer(&analysis, query)?)).await?
}

async fn pivot_endpoint(
    path: &str,
    request: Request<Incoming>,
    state: WebState,
) -> Result<Response<BoxBody>> {
    let job_id = path
        .trim_start_matches("/api/jobs/")
        .trim_end_matches("/pivot")
        .trim_end_matches('/');
    let streaming = request
        .headers()
        .get("accept")
        .is_some_and(|v| v == "application/x-ndjson");
    let body = request.into_body().collect().await?.to_bytes();
    let payload: PivotRequest = serde_json::from_slice(&body)?;
    let job = review_api::find_job(&state, job_id)?;
    let analysis = job
        .lock()
        .expect("job state poisoned")
        .result
        .clone()
        .context("Analysis result is not ready.")?;
    if streaming {
        return pivot_stream(analysis, payload);
    }
    let response =
        tokio::task::spawn_blocking(move || build_pivot_response(&analysis, payload)).await??;
    json_response(StatusCode::OK, &response)
}

async fn export_endpoint(path: &str, state: WebState) -> Result<Response<BoxBody>> {
    let id = path
        .trim_start_matches("/api/jobs/")
        .trim_end_matches("/export");
    let job = review_api::find_job(&state, id)?;
    let (analysis, review, _) = review_api::snapshot(&job)?;
    let bytes = tokio::task::spawn_blocking(move || {
        crate::io::export_analysis_bytes_with_labels(&analysis, None, Some(&review.annotations))
    })
    .await??;
    excel_response(bytes, "clustered_incidents.xlsx")
}

async fn cluster_view_export_endpoint(
    path: &str,
    request: Request<Incoming>,
    state: WebState,
) -> Result<Response<BoxBody>> {
    let job_id = path
        .trim_start_matches("/api/jobs/")
        .trim_end_matches("/cluster-view/export")
        .trim_end_matches('/');
    let body = request.into_body().collect().await?.to_bytes();
    let payload: ClusterViewExportRequest = serde_json::from_slice(&body)?;
    let job = review_api::find_job(&state, job_id)?;
    let (analysis, review, _) = review_api::snapshot(&job)?;
    let bytes = tokio::task::spawn_blocking(move || {
        review_api::cluster_workbook(&analysis, &review, payload)
    })
    .await??;
    excel_response(bytes, "cluster_view.xlsx")
}

async fn pivot_export_endpoint(
    path: &str,
    request: Request<Incoming>,
    state: WebState,
) -> Result<Response<BoxBody>> {
    let job_id = path
        .trim_start_matches("/api/jobs/")
        .trim_end_matches("/pivot/export")
        .trim_end_matches('/');
    let body = request.into_body().collect().await?.to_bytes();
    let payload: PivotRequest = serde_json::from_slice(&body)?;
    let job = review_api::find_job(&state, job_id)?;
    let (analysis, _, _) = review_api::snapshot(&job)?;
    let bytes = tokio::task::spawn_blocking(move || {
        let pivot = build_pivot_response(&analysis, payload)?;
        build_pivot_workbook(&pivot)
    })
    .await??;
    excel_response(bytes, "pivot.xlsx")
}

fn filtered_export_count(row_indices: &[usize], drilldown_rows: Option<&HashSet<usize>>) -> usize {
    match drilldown_rows {
        Some(rows) => row_indices
            .iter()
            .filter(|row_index| rows.contains(row_index))
            .count(),
        None => row_indices.len(),
    }
}

fn build_pivot_workbook(pivot: &PivotResponse) -> Result<Vec<u8>> {
    let mut workbook = Workbook::new();
    let worksheet = workbook.add_worksheet();
    worksheet.set_name("Pivot")?;
    let numeric_columns = pivot
        .numeric_columns
        .iter()
        .copied()
        .collect::<HashSet<_>>();

    for (column, header) in pivot.headers.iter().enumerate() {
        worksheet.write_string(0, column as u16, truncate_for_excel(header))?;
    }

    for (row_index, row) in pivot.rows.iter().enumerate() {
        let worksheet_row = (row_index + 1) as u32;
        for (column, cell) in row.cells.iter().enumerate() {
            if numeric_columns.contains(&column) {
                worksheet.write_number(
                    worksheet_row,
                    column as u16,
                    cell.parse::<f64>().unwrap_or_default(),
                )?;
            } else {
                worksheet.write_string(worksheet_row, column as u16, truncate_for_excel(cell))?;
            }
        }
    }

    Ok(workbook.save_to_buffer()?)
}

fn excel_response(bytes: Vec<u8>, filename: &str) -> Result<Response<BoxBody>> {
    let mut response = Response::new(full_body(bytes));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))?,
    );
    Ok(response)
}

fn pivot_stream(analysis: Arc<AnalysisRun>, payload: PivotRequest) -> Result<Response<BoxBody>> {
    let (tx, rx) = tokio::sync::mpsc::channel::<serde_json::Value>(8);
    tokio::task::spawn_blocking(move || {
        let progress = |phase: &str, completed: usize, total: usize| {
            let _=tx.try_send(serde_json::json!({"type":"progress","phase":phase,"completed":completed,"total":total}));
        };
        let result = build_pivot_with_progress(&analysis, payload, &progress);
        let message = match result {
            Ok(result) => serde_json::json!({"type":"result","result":result}),
            Err(error) => serde_json::json!({"type":"error","error":error.to_string()}),
        };
        let _ = tx.blocking_send(message);
    });
    let stream = stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|value| {
            (
                Ok::<_, Infallible>(Frame::data(Bytes::from(format!("{value}\n")))),
                rx,
            )
        })
    });
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "application/x-ndjson")
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Accel-Buffering", "no")
        .body(BodyExt::boxed(StreamBody::new(stream)))?)
}

fn build_pivot_response(analysis: &AnalysisRun, request: PivotRequest) -> Result<PivotResponse> {
    build_pivot_with_progress(analysis, request, &|_, _, _| {})
}
fn build_pivot_with_progress(
    analysis: &AnalysisRun,
    request: PivotRequest,
    progress: &dyn Fn(&str, usize, usize),
) -> Result<PivotResponse> {
    let column_count = analysis.source.headers.len();
    validate_pivot_columns(&request.row_columns, column_count)?;
    validate_pivot_columns(&request.column_columns, column_count)?;
    let row_columns = request.row_columns;
    let column_columns = request
        .column_columns
        .into_iter()
        .filter(|column| !row_columns.contains(column))
        .collect::<Vec<_>>();
    let mut pivot = PivotAccumulator::default();

    progress("Summarizing records", 0, request.row_indices.len());
    for (index, row_index) in request.row_indices.iter().copied().enumerate() {
        if index % 512 == 0 {
            progress("Summarizing records", index, request.row_indices.len());
        }
        let Some(row) = analysis.source.rows.get(row_index) else {
            continue;
        };
        let interpreted:Vec<_>=row.iter().enumerate().map(|(i,v)|crate::columns::pivot_value(v,analysis.column_types.get(i))).collect();
        let row_key = pivot_key(&interpreted, &row_columns, "Count");
        let column_key = pivot_key(&interpreted, &column_columns, "Count");
        let row_filter_values = pivot_filter_values(row, &row_columns);
        let column_filter_values = pivot_filter_values(row, &column_columns);
        pivot.add(
            row_index,
            row_key,
            column_key,
            row_filter_values,
            column_filter_values,
        );
    }

    progress("Arranging groups", 0, 0);
    Ok(pivot.into_response_progress(
        request.row_indices.len(),
        &analysis.source.headers,
        &row_columns,
        &column_columns,
        progress,
    ))
}

fn validate_pivot_columns(columns: &[usize], column_count: usize) -> Result<()> {
    for column in columns {
        anyhow::ensure!(
            *column < column_count,
            "pivot column index {column} is out of range"
        );
    }
    Ok(())
}

#[derive(Default)]
struct PivotAccumulator {
    row_keys: BTreeSet<Vec<String>>,
    column_keys: BTreeSet<Vec<String>>,
    counts: BTreeMap<(Vec<String>, Vec<String>), usize>,
    row_totals: BTreeMap<Vec<String>, usize>,
    row_prefix_totals: BTreeMap<Vec<String>, usize>,
    column_totals: BTreeMap<Vec<String>, usize>,
    row_members: BTreeMap<Vec<String>, Vec<usize>>,
    row_filter_values: BTreeMap<Vec<String>, Vec<BTreeSet<String>>>,
    column_filter_values: BTreeMap<Vec<String>, Vec<BTreeSet<String>>>,
    all_members: Vec<usize>,
    grand_total: usize,
}

impl PivotAccumulator {
    fn add(
        &mut self,
        row_index: usize,
        row_key: Vec<String>,
        column_key: Vec<String>,
        row_filter_values: Vec<String>,
        column_filter_values: Vec<String>,
    ) {
        self.row_keys.insert(row_key.clone());
        self.column_keys.insert(column_key.clone());
        *self
            .counts
            .entry((row_key.clone(), column_key.clone()))
            .or_default() += 1;
        *self.row_totals.entry(row_key.clone()).or_default() += 1;
        for prefix_len in 1..=row_key.len() {
            *self
                .row_prefix_totals
                .entry(row_key[..prefix_len].to_vec())
                .or_default() += 1;
        }
        *self.column_totals.entry(column_key.clone()).or_default() += 1;
        add_pivot_filter_values(&mut self.row_filter_values, &row_key, row_filter_values);
        add_pivot_filter_values(
            &mut self.column_filter_values,
            &column_key,
            column_filter_values,
        );
        self.row_members.entry(row_key).or_default().push(row_index);
        self.all_members.push(row_index);
        self.grand_total += 1;
    }

    #[cfg(test)]
    fn into_response(
        self,
        _record_count: usize,
        headers: &[String],
        row_columns: &[usize],
        column_columns: &[usize],
    ) -> PivotResponse {
        self.into_response_progress(
            _record_count,
            headers,
            row_columns,
            column_columns,
            &|_, _, _| {},
        )
    }
    fn into_response_progress(
        mut self,
        _record_count: usize,
        headers: &[String],
        row_columns: &[usize],
        column_columns: &[usize],
        progress: &dyn Fn(&str, usize, usize),
    ) -> PivotResponse {
        if self.row_keys.is_empty() {
            self.row_keys.insert(vec!["Count".to_owned()]);
        }
        if self.column_keys.is_empty() {
            self.column_keys.insert(vec!["Count".to_owned()]);
        }

        let mut row_keys = self.row_keys.into_iter().collect::<Vec<_>>();
        row_keys.sort_by(|left, right| {
            compare_pivot_row_order(left, right, &self.row_prefix_totals, &self.row_totals)
        });
        let mut column_keys = self.column_keys.into_iter().collect::<Vec<_>>();
        column_keys.sort_by(|left, right| {
            self.column_totals
                .get(right)
                .copied()
                .unwrap_or_default()
                .cmp(&self.column_totals.get(left).copied().unwrap_or_default())
                .then_with(|| left.cmp(right))
        });
        let column_filter_values = if column_columns.is_empty() {
            Vec::new()
        } else {
            column_keys
                .iter()
                .map(|key| {
                    pivot_filter_value_sets(self.column_filter_values.get(key).map(Vec::as_slice))
                })
                .collect()
        };
        let mut response_headers =
            pivot_headers(headers, row_columns, column_columns, &column_keys);
        let numeric_start = if row_columns.is_empty() {
            1
        } else {
            row_columns.len()
        };
        let mut numeric_columns = (numeric_start..response_headers.len()).collect::<Vec<_>>();
        if column_columns.is_empty() && !response_headers.is_empty() {
            numeric_columns = vec![response_headers.len() - 1];
        }

        let mut rows = Vec::with_capacity(row_keys.len() + usize::from(!row_columns.is_empty()));
        let mut previous_row_key: Option<&[String]> = None;
        for (index, row_key) in row_keys.iter().enumerate() {
            if index % 64 == 0 {
                progress("Building pivot rows", index, row_keys.len());
            }
            let mut cells = display_row_key(row_key, previous_row_key, row_columns.is_empty());
            let labels = display_row_key(row_key, None, row_columns.is_empty());
            for column_key in &column_keys {
                cells.push(
                    self.counts
                        .get(&(row_key.clone(), column_key.clone()))
                        .copied()
                        .unwrap_or_default()
                        .to_string(),
                );
            }
            if !column_columns.is_empty() {
                cells.push(
                    self.row_totals
                        .get(row_key)
                        .copied()
                        .unwrap_or_default()
                        .to_string(),
                );
            }
            rows.push(PivotResponseRow {
                cells,
                labels,
                total: false,
                row_indices: self.row_members.get(row_key).cloned().unwrap_or_default(),
                row_filter_values: if row_columns.is_empty() {
                    Vec::new()
                } else {
                    pivot_filter_value_sets(self.row_filter_values.get(row_key).map(Vec::as_slice))
                },
            });
            previous_row_key = Some(row_key);
        }

        if !row_columns.is_empty() {
            let mut total_cells = vec![String::new(); row_columns.len().saturating_sub(1)];
            total_cells.insert(0, "Total".to_owned());
            if column_columns.is_empty() {
                total_cells.push(self.grand_total.to_string());
            } else {
                for column_key in &column_keys {
                    total_cells.push(
                        self.column_totals
                            .get(column_key)
                            .copied()
                            .unwrap_or_default()
                            .to_string(),
                    );
                }
                total_cells.push(self.grand_total.to_string());
            }
            rows.push(PivotResponseRow {
                cells: total_cells,
                labels: Vec::new(),
                total: true,
                row_indices: self.all_members.clone(),
                row_filter_values: Vec::new(),
            });
        }

        if response_headers.is_empty() {
            response_headers.push("Count".to_owned());
            numeric_columns.push(0);
        }

        PivotResponse {
            record_count: self.grand_total,
            headers: response_headers,
            rows,
            numeric_columns,
            column_filter_values,
        }
    }
}

fn add_pivot_filter_values(
    values_by_key: &mut BTreeMap<Vec<String>, Vec<BTreeSet<String>>>,
    key: &[String],
    values: Vec<String>,
) {
    let filter_values = values_by_key
        .entry(key.to_vec())
        .or_insert_with(|| vec![BTreeSet::new(); values.len()]);
    filter_values
        .iter_mut()
        .zip(values)
        .for_each(|(selected, value)| {
            selected.insert(value);
        });
}

fn pivot_filter_value_sets(values: Option<&[BTreeSet<String>]>) -> Vec<Vec<String>> {
    values
        .map(|values| {
            values
                .iter()
                .map(|selected| selected.iter().cloned().collect())
                .collect()
        })
        .unwrap_or_default()
}

fn pivot_headers(
    headers: &[String],
    row_columns: &[usize],
    column_columns: &[usize],
    column_keys: &[Vec<String>],
) -> Vec<String> {
    let mut response_headers = if row_columns.is_empty() {
        vec!["Summary".to_owned()]
    } else {
        row_columns
            .iter()
            .map(|column| headers[*column].clone())
            .collect::<Vec<_>>()
    };
    if column_columns.is_empty() {
        response_headers.push("Count".to_owned());
    } else {
        response_headers.extend(column_keys.iter().map(|key| key.join(" / ")));
        response_headers.push("Total".to_owned());
    }
    response_headers
}

fn pivot_key(row: &[String], columns: &[usize], fallback: &str) -> Vec<String> {
    if columns.is_empty() {
        return vec![fallback.to_owned()];
    }
    columns
        .iter()
        .map(|column| {
            row.get(*column)
                .map(|value| {
                    let value = value.trim();
                    if value.is_empty() {
                        "(blank)".to_owned()
                    } else {
                        value.to_owned()
                    }
                })
                .unwrap_or_else(|| "(blank)".to_owned())
        })
        .collect()
}

fn pivot_filter_values(row: &[String], columns: &[usize]) -> Vec<String> {
    columns
        .iter()
        .map(|column| row.get(*column).cloned().unwrap_or_default())
        .collect()
}

fn compare_pivot_row_order(
    left: &[String],
    right: &[String],
    prefix_totals: &BTreeMap<Vec<String>, usize>,
    row_totals: &BTreeMap<Vec<String>, usize>,
) -> std::cmp::Ordering {
    let common_len = left.len().min(right.len());
    for index in 0..common_len {
        let left_prefix = &left[..=index];
        let right_prefix = &right[..=index];
        if left_prefix == right_prefix {
            continue;
        }
        let left_total = prefix_totals.get(left_prefix).copied().unwrap_or_default();
        let right_total = prefix_totals.get(right_prefix).copied().unwrap_or_default();
        return right_total
            .cmp(&left_total)
            .then_with(|| left_prefix.cmp(right_prefix));
    }

    row_totals
        .get(right)
        .copied()
        .unwrap_or_default()
        .cmp(&row_totals.get(left).copied().unwrap_or_default())
        .then_with(|| left.cmp(right))
}

fn display_row_key(
    row_key: &[String],
    previous_row_key: Option<&[String]>,
    summary_row: bool,
) -> Vec<String> {
    if summary_row {
        return vec![row_key.join(" / ")];
    }
    row_key
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let repeated_parent_path = previous_row_key.is_some_and(|previous| {
                previous.len() > index
                    && previous[..=index]
                        .iter()
                        .zip(&row_key[..=index])
                        .all(|(left, right)| left == right)
            });
            if repeated_parent_path {
                String::new()
            } else {
                value.clone()
            }
        })
        .collect()
}

fn record_progress(job: &Arc<Mutex<AnalysisJob>>, progress: ProgressUpdate) {
    let mut job = job.lock().expect("job state poisoned");
    let event = ProgressEvent {
        kind: "progress".to_owned(),
        elapsed_ms: job.started_at.elapsed().as_millis(),
        message: format!("{}: {}", progress.stage, progress.detail),
        progress: Some(progress),
        result_summary: None,
    };
    job.message = event.message.clone();
    job.progress_log.push(event.clone());
    if job.progress_log.len() > 80 {
        job.progress_log.remove(0);
    }
    let _ = job.events.send(event);
}

fn record_finished(job: &Arc<Mutex<AnalysisJob>>, result: Result<crate::session::LoadedSession>) {
    let mut job = job.lock().expect("job state poisoned");
    job.finished_at = Some(Instant::now());
    match result {
        Ok(loaded) => {
            let crate::session::LoadedSession {
                run,
                review,
                view,
                metadata,
            } = loaded;
            let summary = analysis_summary(&run);
            job.status = JobStatus::Finished;
            job.message = format!(
                "Analysis complete: {} clusters, {} ignored rows.",
                summary.clusters, summary.ignored_rows
            );
            job.review = Some(review);
            job.view = view;
            job.metadata = metadata;
            job.result = Some(Arc::new(run));
            let _ = job.events.send(ProgressEvent {
                kind: "finished".to_owned(),
                elapsed_ms: elapsed_ms(&job),
                message: job.message.clone(),
                progress: None,
                result_summary: Some(summary),
            });
        }
        Err(err) => {
            job.status = JobStatus::Failed;
            job.message = format!("Analysis failed: {err}");
            job.error = Some(err.to_string());
            let _ = job.events.send(ProgressEvent {
                kind: "failed".to_owned(),
                elapsed_ms: elapsed_ms(&job),
                message: job.message.clone(),
                progress: None,
                result_summary: None,
            });
        }
    }
}

fn snapshot_from_job(job: &AnalysisJob) -> JobSnapshot {
    JobSnapshot {
        status: job.status,
        message: job.message.clone(),
        elapsed_ms: elapsed_ms(job),
        progress_log: job.progress_log.clone(),
        result_summary: job.result.as_deref().map(analysis_summary),
        error: job.error.clone(),
    }
}

impl JobSnapshot {
    fn status_kind(&self) -> &'static str {
        match self.status {
            JobStatus::Running => "status",
            JobStatus::Finished => "finished",
            JobStatus::Failed => "failed",
        }
    }
}

fn source_response(source_id: &str, stored: &StoredSource) -> SourceResponse {
    SourceResponse {
        column_types: crate::columns::infer(&stored.source),
        source_id: source_id.to_owned(),
        file_name: stored.file_name.clone(),
        worksheets: stored.worksheets.clone(),
        selected_worksheet: stored.source.worksheet_name.clone(),
        headers: stored.source.headers.clone(),
        row_count: stored.source.row_count(),
        preview_rows: stored.source.rows.iter().take(50).cloned().collect(),
        suggested_mapping: suggest_mapping(&stored.source.headers),
    }
}

fn analysis_summary(run: &AnalysisRun) -> AnalysisSummary {
    AnalysisSummary {
        clusters: run.clusters.iter().filter(|c| c.id.0 != 0).count(),
        processed_incidents: run.processed_incidents.len(),
        ignored_rows: run.ignored_rows.len(),
        unclustered_incidents: run.unclustered_row_indices.len(),
    }
}

fn elapsed_ms(job: &AnalysisJob) -> u128 {
    job.finished_at
        .map(|finished_at| finished_at.duration_since(job.started_at))
        .unwrap_or_else(|| job.started_at.elapsed())
        .as_millis()
}

impl WebState {
    fn next_id(&self, prefix: &str) -> String {
        let id = crate::storage::id();
        format!("{prefix}-{id}")
    }
}

fn parse_query(query: Option<&str>) -> HashMap<String, String> {
    form_urlencoded::parse(query.unwrap_or_default().as_bytes())
        .into_owned()
        .collect()
}

fn is_excel(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("xlsx" | "xlsm" | "xls")
    )
}

fn sse_frame(event: ProgressEvent) -> Result<Frame<Bytes>, Infallible> {
    let json = serde_json::to_string(&event).unwrap_or_else(|err| {
        format!(
            "{{\"kind\":\"failed\",\"elapsedMs\":0,\"message\":\"failed to serialize event: {err}\",\"progress\":null,\"resultSummary\":null}}"
        )
    });
    Ok(Frame::data(Bytes::from(format!("data: {json}\n\n"))))
}

fn json_response<T: Serialize>(status: StatusCode, value: &T) -> Result<Response<BoxBody>> {
    let body = serde_json::to_vec(value)?;
    let mut response = Response::builder()
        .status(status)
        .body(full_body(body))
        .expect("response builder should be valid");
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    Ok(response)
}

fn json_error(status: StatusCode, error: impl Into<String>) -> Response<BoxBody> {
    json_response(
        status,
        &ErrorResponse {
            error: error.into(),
        },
    )
    .expect("error response should serialize")
}

fn text_response(
    status: StatusCode,
    content_type: &'static str,
    body: &'static str,
) -> Response<BoxBody> {
    let mut response = Response::builder()
        .status(status)
        .body(full_body(body))
        .expect("response builder should be valid");
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

fn truncate_for_excel(value: &str) -> Cow<'_, str> {
    if value.chars().count() <= EXCEL_CELL_CHAR_LIMIT {
        return Cow::Borrowed(value);
    }

    let truncated = value
        .chars()
        .take(EXCEL_CELL_CHAR_LIMIT - EXCEL_TRUNCATION_SUFFIX.chars().count())
        .collect::<String>();

    Cow::Owned(format!("{truncated}{EXCEL_TRUNCATION_SUFFIX}"))
}

fn full_body(body: impl Into<Bytes>) -> BoxBody {
    Full::new(body.into()).boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pivot_response_preserves_exact_values_for_detail_filters() {
        let mut pivot = PivotAccumulator::default();
        pivot.add(
            0,
            vec!["Open".to_owned()],
            vec!["Zurich".to_owned()],
            vec![" Open ".to_owned()],
            vec!["Zurich".to_owned()],
        );
        pivot.add(
            1,
            vec!["Open".to_owned()],
            vec!["Zurich".to_owned()],
            vec!["Open".to_owned()],
            vec!["Zurich".to_owned()],
        );

        let response =
            pivot.into_response(2, &["Status".to_owned(), "City".to_owned()], &[0], &[1]);

        assert_eq!(
            response.rows[0].row_filter_values,
            vec![vec![" Open ".to_owned(), "Open".to_owned()]]
        );
        assert_eq!(
            response.column_filter_values,
            vec![vec![vec!["Zurich".to_owned()]]]
        );
    }

    #[test]
    fn pivot_rows_carry_labels_that_repeat_the_row_above() {
        let mut pivot = PivotAccumulator::default();
        for (index, city) in ["Bern", "Zurich"].into_iter().enumerate() {
            let key = vec!["Open".to_owned(), city.to_owned()];
            pivot.add(index, key.clone(), vec!["Count".to_owned()], key, vec![]);
        }

        let headers = ["Status".to_owned(), "City".to_owned()];
        let response = pivot.into_response(2, &headers, &[0, 1], &[]);

        assert_eq!(response.rows[1].cells[..2], ["", "Zurich"]);
        assert_eq!(response.rows[1].labels, ["Open", "Zurich"]);
        assert!(response.rows[2].total && response.rows[2].labels.is_empty());
    }
}

#[cfg(test)]
mod enhancement_tests {
    use super::*;
    use crate::fixtures;
    #[test]
    fn pivot_reports_real_counts_and_preserves_results() -> Result<()> {
        let run=fixtures::run(1200);
        let updates=Mutex::new(vec![]);
        let request=||PivotRequest {row_indices:(0..1200).collect(),row_columns:vec![2],column_columns:vec![]};
        let actual=build_pivot_with_progress(&run,request(),&|phase,done,total|updates.lock().unwrap().push((phase.to_owned(),done,total)))?;
        assert_eq!(serde_json::to_value(actual)?,serde_json::to_value(build_pivot_response(&run,request())?)?);
        let updates=updates.into_inner().unwrap();
        assert!(updates.iter().any(|(phase,done,total)|phase=="Summarizing records"&&*done==1024&&*total==1200));
        assert!(updates.iter().any(|(phase,_,total)|phase=="Building pivot rows"&&*total==2));
        Ok(())
    }
    #[tokio::test]
    async fn streamed_pivot_delivers_progress_then_result() -> Result<()> {
        let run=Arc::new(fixtures::run(1200));
        let response=pivot_stream(run,PivotRequest{row_indices:(0..1200).collect(),row_columns:vec![2],column_columns:vec![]})?;
        assert_eq!(response.headers()[header::CONTENT_TYPE],"application/x-ndjson");
        let bytes=response.into_body().collect().await?.to_bytes();
        let values=String::from_utf8(bytes.to_vec())?.lines().map(serde_json::from_str::<serde_json::Value>).collect::<std::result::Result<Vec<_>,_>>()?;
        assert!(values.iter().any(|v|v["type"]=="progress"));
        assert_eq!(values.last().unwrap()["result"]["recordCount"],1200);
        Ok(())
    }
}
