use super::*;
use crate::{
    auth::{cookie, Session},
    session::{ReviewData, ViewState},
    storage::{AppError, Command, PortableMeta},
};
use serde_json::json;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Presence {
    user: crate::storage::User,
    analysis_id: String,
    view_id: String,
    cluster: Option<String>,
    pub(super) seen: i64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Heartbeat {
    view_id: String,
    cluster: Option<String>,
}

pub(super) fn error_response(error: &anyhow::Error) -> Response<BoxBody> {
    if crate::storage::retryable(error) {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "The database is busy. Your pending change can be retried.",
        );
    }
    let status = match error.downcast_ref::<AppError>() {
        Some(AppError::Unauthorized) => StatusCode::UNAUTHORIZED,
        Some(AppError::Forbidden) => StatusCode::FORBIDDEN,
        Some(AppError::Conflict(_) | AppError::Archived) => StatusCode::CONFLICT,
        Some(AppError::Missing(_)) => StatusCode::NOT_FOUND,
        Some(AppError::Busy) => StatusCode::SERVICE_UNAVAILABLE,
        None => StatusCode::BAD_REQUEST,
    };
    json_error(status, error.to_string())
}
pub(super) async fn authorize(request: &Request<Incoming>, state: &mut WebState) -> Result<()> {
    let cookies = request
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let session = state.inner.auth.session(cookies).await?;
    anyhow::ensure!(session.role.permits(request.method(), request.uri().path()), AppError::Forbidden);
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        check_csrf(request, &session)?;
    }
    state.user = Some(session.user);
    state.role = session.role;
    Ok(())
}
fn check_csrf(request: &Request<Incoming>, session: &Session) -> Result<()> {
    if request
        .headers()
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        != Some(session.csrf.as_str())
    {
        return Err(AppError::Forbidden.into());
    }
    Ok(())
}
pub(super) async fn auth_route(
    request: Request<Incoming>,
    state: WebState,
) -> Result<Response<BoxBody>> {
    if matches!(request.uri().path(), "/auth/login" | "/login")
        && state.inner.auth.allowlist.is_some()
    {
        if request.method() == Method::GET {
            static PAGE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
            return Ok(Response::builder()
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .header(header::CACHE_CONTROL, "no-store")
                .body(full_body(
                    super::with_base(include_str!("../web_assets/email-login.html"), &PAGE)
                        .as_bytes()
                        .to_vec(),
                ))?);
        }
        if request.method() == Method::POST {
            // Custom headers require a same-origin request or an approved CORS preflight.
            // This server does not grant cross-origin login requests.
            if request
                .headers()
                .get("x-requested-with")
                .and_then(|h| h.to_str().ok())
                != Some("same-origin")
            {
                return Err(AppError::Forbidden.into());
            }
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct EmailLogin {
                email: String,
            }
            let bytes = http_body_util::Limited::new(request.into_body(), 4096)
                .collect()
                .await
                .map_err(|_| anyhow::anyhow!("Invalid sign-in request"))?
                .to_bytes();
            let login: EmailLogin = serde_json::from_slice(&bytes)?;
            let cookie = state.inner.auth.email_login(&login.email).await?;
            return Ok(Response::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CACHE_CONTROL, "no-store")
                .header(header::SET_COOKIE, cookie)
                .body(full_body(b"{\"signedIn\":true}".to_vec()))?);
        }
    }
    let cookies = request
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let (location, cookie_value) = match (request.method(), request.uri().path()) {
        (&Method::GET, "/auth/login" | "/login") => state.inner.auth.login()?,
        (&Method::GET, "/auth/callback") => {
            let query = parse_query(request.uri().query());
            let token = state
                .inner
                .auth
                .callback(
                    query.get("state").context("Missing login state")?,
                    query.get("code").context("Login was not completed")?,
                    cookie(cookies, "login_state").unwrap_or(""),
                )
                .await?;
            ("/".into(), token)
        }
        (&Method::POST, "/auth/logout") => {
            let session = state.inner.auth.session(cookies).await?;
            check_csrf(&request, &session)?;
            state.inner.auth.logout(cookies).await?;
            ("/".into(), state.inner.auth.session_cookie("", 0))
        }
        _ => return Ok(json_error(StatusCode::NOT_FOUND, "Not found")),
    };
    // Paths in the app are published under its prefix; the Entra sign-in URL is absolute.
    let location = if location.starts_with('/') {
        format!("{}{location}", crate::config::base_path())
    } else {
        location
    };
    Ok(Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header(header::LOCATION, location)
        .header(header::SET_COOKIE, cookie_value)
        .header(header::CACHE_CONTROL, "no-store")
        .body(full_body(Vec::new()))?)
}
pub(super) fn handles(path: &str) -> bool {
    matches!(
        path,
        "/api/me" | "/api/users" | "/api/analyses" | "/api/changes" | "/api/jobs"
    ) || path == "/api/series"
        || path.starts_with("/api/series/")
        || path.starts_with("/api/dashboard/")
        || path.starts_with("/api/analyses/")
        || path.starts_with("/api/jobs/")
            && (path.ends_with("/save-central")
                || path.ends_with("/cancel")
                || path.ends_with("/resubmit")
                || path.ends_with("/review/save")
                || path.ends_with("/review/prepare")
                || path.ends_with("/review/commit"))
}
pub(super) async fn prepare(request: &Request<Incoming>, state: &mut WebState) -> Result<()> {
    let path = request.uri().path();
    let user = state.user.as_ref().context("Sign in required")?;
    if let Some(tail) = path.strip_prefix("/api/sources/") {
        let sid = tail.split('/').next().unwrap();
        let sources = state.inner.sources.lock().unwrap();
        if sources.get(sid).is_none_or(|s| s.owner != user.id) {
            return Err(AppError::Forbidden.into());
        }
    }
    if let Some(tail) = path.strip_prefix("/api/jobs/") {
        let jid = tail.split('/').next().unwrap();
        // An operator may cancel any user's job without gaining access to its contents.
        if state.role == crate::auth::Role::SysAdmin && tail.ends_with("/cancel") {
            return Ok(());
        }
        state.request_job = Some(jobs_runtime::prepare(state, jid).await?);
    }
    Ok(())
}
pub(super) async fn body<T: serde::de::DeserializeOwned>(request: Request<Incoming>) -> Result<T> {
    let bytes = http_body_util::Limited::new(request.into_body(), 16 * 1024 * 1024)
        .collect()
        .await
        .map_err(|e| anyhow::anyhow!("Request too large or incomplete: {e}"))?
        .to_bytes();
    Ok(serde_json::from_slice(&bytes)?)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InitialSave {
    command_id: String,
    name: String,
    view: ViewState,
}
pub(super) async fn route(
    request: Request<Incoming>,
    state: WebState,
) -> Result<Response<BoxBody>> {
    let uri = request.uri().clone();
    let path = uri.path();
    let method = request.method().clone();
    let user = state.user.as_ref().context("Sign in required")?.clone();
    let store = &state.inner.store;
    if path == "/api/series" || path.starts_with("/api/series/") {
        return super::trends::route(request, state).await;
    }
    if path.starts_with("/api/dashboard/") {
        if path == "/api/dashboard/preferences" {
            if method == Method::GET {
                return json_response(StatusCode::OK, &store.dashboard_preferences(&user).await?);
            }
            if method == Method::POST {
                let value: serde_json::Value = body(request).await?;
                store.save_dashboard_preferences(&user, &value).await?;
                return json_response(StatusCode::OK, &json!({"saved":true}));
            }
        }
        if method == Method::GET && path == "/api/dashboard/data" {
            let query = parse_query(uri.query());
            let offset = query
                .get("offset")
                .map(|v| v.parse::<i64>())
                .transpose()?
                .unwrap_or(0);
            return json_response(StatusCode::OK, &store.dashboard_page(&user, offset).await?);
        }
        if method == Method::GET && path == "/api/dashboard/analyses" {
            let offset = parse_query(uri.query())
                .get("offset")
                .map(|v| v.parse::<i64>())
                .transpose()?
                .unwrap_or(0);
            return json_response(StatusCode::OK, &store.dashboard_analyses(offset).await?);
        }
        if method == Method::GET && path == "/api/dashboard/assigned" {
            let offset = parse_query(uri.query())
                .get("offset")
                .map(|v| v.parse::<i64>())
                .transpose()?
                .unwrap_or(0);
            return json_response(
                StatusCode::OK,
                &store.dashboard_assigned(&user, offset).await?,
            );
        }
        if method == Method::GET && path == "/api/dashboard/assigned-all" {
            let offset = parse_query(uri.query())
                .get("offset")
                .map(|v| v.parse::<i64>())
                .transpose()?
                .unwrap_or(0);
            return json_response(StatusCode::OK, &store.all_assigned(offset).await?);
        }
        anyhow::bail!("Unknown dashboard operation");
    }
    match (method.clone(), path) {
        (Method::GET, "/api/me") => {
            let session = state
                .inner
                .auth
                .session(
                    request
                        .headers()
                        .get(header::COOKIE)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or(""),
                )
                .await?;
            return json_response(StatusCode::OK, &session);
        }
        (Method::GET, "/api/users") => return json_response(StatusCode::OK, &store.users().await?),
        (Method::GET, "/api/jobs") => {
            let all = parse_query(uri.query()).get("scope").is_some_and(|s| s == "all");
            anyhow::ensure!(!all || state.role == crate::auth::Role::SysAdmin, AppError::Forbidden);
            let mut jobs = if all {
                crate::jobs::list_all(store).await?
            } else {
                crate::jobs::list(store, &user.id).await?
            };
            for job in &mut jobs {
                if job.metadata["summary"].is_object() {
                    continue;
                }
                // Older retained jobs acquire their summary once, without changing artifacts.
                let summary = if let Some(name) = &job.artifact {
                    state.inner.artifacts.load(name).await.map(|a| {
                        crate::jobs::source_summary(
                            &a.run.source,
                            Some(a.run.processed_incidents.len()),
                        )
                    })
                } else if let Some(name) = &job.input {
                    if name != &format!("{}.json", job.id) {
                        continue;
                    }
                    let path = store.root.join("inputs").join(name);
                    tokio::task::spawn_blocking(move || {
                        anyhow::ensure!(
                            std::fs::metadata(&path)?.len() <= 2 * 1024 * 1024 * 1024,
                            "Job input too large"
                        );
                        let input: crate::jobs::Input = serde_json::from_reader(
                            std::io::BufReader::new(std::fs::File::open(path)?),
                        )?;
                        Ok::<_, anyhow::Error>(crate::jobs::source_summary(&input.source, None))
                    })
                    .await?
                } else {
                    continue;
                };
                if let Ok(summary) = summary {
                    job.metadata = crate::jobs::save_summary(store, &job.id, summary).await?;
                }
            }
            if !all {
                return json_response(StatusCode::OK, &jobs);
            }
            let names = store.user_names().await?;
            let jobs: Vec<_> = jobs
                .into_iter()
                .map(|job| {
                    let owner = json!({"id":job.owner,"name":names.get(&job.owner).cloned().unwrap_or_default()});
                    let mut value = serde_json::to_value(job).unwrap_or_default();
                    value["ownerUser"] = owner;
                    value
                })
                .collect();
            return json_response(StatusCode::OK, &jobs);
        }
        (Method::GET, "/api/analyses") => {
            let query = parse_query(uri.query());
            return json_response(
                StatusCode::OK,
                &store
                    .list(
                        query.get("search").map(String::as_str).unwrap_or(""),
                        query.get("archived").is_some_and(|s| s == "true"),
                    )
                    .await?,
            );
        }
        (Method::GET, "/api/changes") => return changes(request, state).await,
        _ => {}
    }
    if let Some(tail) = path.strip_prefix("/api/jobs/") {
        let (jid, operation) = tail.split_once('/').context("Invalid job route")?;
        if operation == "cancel" && method == Method::POST {
            crate::jobs::cancel(store, &user, state.role == crate::auth::Role::SysAdmin, jid).await?;
            return json_response(StatusCode::OK, &json!({"cancelled":true}));
        }
        if operation == "resubmit" && method == Method::POST {
            let old = crate::jobs::get(store, jid).await?;
            anyhow::ensure!(
                matches!(old.state.as_str(), "failed" | "cancelled"),
                "Only failed or cancelled jobs can be resubmitted"
            );
            let input = old.input.context("This job has no clustering input")?;
            anyhow::ensure!(input == format!("{jid}.json"), "Invalid input reference");
            let path = store.root.join("inputs").join(input);
            let input = tokio::task::spawn_blocking(move || {
                serde_json::from_reader::<_, crate::jobs::Input>(std::io::BufReader::new(
                    std::fs::File::open(path)?,
                ))
                .map_err(anyhow::Error::from)
            })
            .await??;
            let job_id = crate::jobs::enqueue(store, &user, input).await?;
            return json_response(StatusCode::ACCEPTED, &StartAnalysisResponse { job_id });
        }
        anyhow::ensure!(
            operation == "save-central" && method == Method::POST,
            "Review replacement is no longer supported"
        );
        let payload: InitialSave = body(request).await?;
        let job = review_api::find_job(&state, jid)?;
        let (run, review, mut meta) = {
            let mut locked = job.lock().unwrap();
            anyhow::ensure!(!locked.publishing, "Initial save already in progress");
            let run = locked
                .result
                .clone()
                .context("Clustering is not complete")?;
            let review = locked.review.clone().context("Review is not ready")?;
            locked.publishing = true;
            let mut meta = locked.metadata.clone();
            meta.read_only_comments = locked.imported_comments.iter().cloned().collect();
            meta.source_job = Some(jid.into());
            (run, review, meta)
        };
        // Keep publication alive when the browser disconnects. The user can retry the same command.
        let state = state.clone();
        let jid = jid.to_owned();
        let aid = tokio::spawn(async move {
            let result = async {
                let mut view = payload.view;
                view.sanitize(&run);
                meta.summaries = crate::storage::Store::entity_summaries(&run);
                meta.column_types=run.column_types.clone();
                let artifact = state
                    .inner
                    .artifacts
                    .publish(run, review.clone(), view.clone(), meta.clone())
                    .await?;
                state
                    .inner
                    .store
                    .create(
                        &user,
                        &payload.command_id,
                        &payload.name,
                        &artifact,
                        crate::storage::InitialReview {
                            review: &review,
                            view: &view,
                            metadata: &meta,
                        },
                    )
                    .await
            }
            .await;
            if let Ok(job) = review_api::find_job(&state, &jid) {
                let mut locked = job.lock().unwrap();
                locked.publishing = false;
                if result.is_ok() {
                    locked.central = true;
                }
            }
            result
        })
        .await??;
        return json_response(StatusCode::CREATED, &json!({"id":aid}));
    }
    let tail = path
        .strip_prefix("/api/analyses/")
        .context("Unknown route")?;
    let (aid, operation) = tail.split_once('/').unwrap_or((tail, "review"));
    match (method, operation) {
        (Method::POST, "delete") => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Delete {
                command_id: String,
                expected: u64,
            }
            let payload: Delete = body(request).await?;
            let outcome = store
                .delete_analysis(
                    &user,
                    state.role == crate::auth::Role::SysAdmin,
                    aid,
                    &payload.command_id,
                    payload.expected,
                )
                .await?;
            if let Some(name) = outcome["artifact"].as_str() {
                state.inner.artifacts.remove(name).await?;
            }
            json_response(StatusCode::OK, &json!({"deleted":true}))
        }
        (Method::POST, "regenerate-titles") => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Regenerate {
                command_id: String,
                expected: u64,
            }
            let payload: Regenerate = body(request).await?;
            let admin = state.role == crate::auth::Role::SysAdmin;
            // Fail fast before the expensive part; the store checks again when it commits.
            let info = store.check_regenerate_titles(&user, admin, aid, payload.expected).await?;
            let loaded = state.inner.artifacts.load(&info.artifact).await?;
            let style = state.inner.config.label_style;
            let source = loaded.clone();
            let (run, changed) = tokio::task::spawn_blocking(move || {
                let mut run = (*source.run).clone();
                let changed = crate::labels::relabel(&mut run, style);
                (run, changed)
            })
            .await?;
            if changed == 0 {
                return json_response(StatusCode::OK, &json!({"changed":0,"version":info.version}));
            }
            let mut review = loaded.review.clone();
            review.fingerprint = crate::session::fingerprint(&run)?;
            let mut meta = loaded.metadata.clone();
            meta.summaries = crate::storage::Store::entity_summaries(&run);
            let artifact = state
                .inner
                .artifacts
                .publish(Arc::new(run), review.clone(), loaded.view.clone(), meta.clone())
                .await?;
            let outcome = store
                .regenerate_titles(
                    &user,
                    admin,
                    aid,
                    &payload.command_id,
                    payload.expected,
                    &artifact,
                    &review.fingerprint,
                    &meta.summaries,
                )
                .await?;
            if let Some(name) = outcome["replaced"].as_str() {
                state.inner.artifacts.remove(name).await?;
            }
            json_response(StatusCode::OK, &json!({"changed":changed,"version":outcome["version"]}))
        }
        (Method::POST, "restructure") => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Restructure {
                command_id: String,
                expected: u64,
                change: crate::restructure::Change,
            }
            let payload: Restructure = body(request).await?;
            let admin = state.role == crate::auth::Role::SysAdmin;
            // Fail fast before the expensive part; the store checks again when it commits.
            let info = store.check_restructure(&user, admin, aid, payload.expected).await?;
            let loaded = state.inner.artifacts.load(&info.artifact).await?;
            let style = state.inner.config.label_style;
            let change = payload.change;
            let view = loaded.view.clone();
            let (run, review, meta, entry) = tokio::task::spawn_blocking(move || {
                super::review_api::restructured(&loaded.run, &loaded.review, &loaded.metadata, &change, style)
            })
            .await??;
            let plan = entry.plan.clone();
            let artifact = state
                .inner
                .artifacts
                .publish(Arc::new(run), review.clone(), view, meta.clone())
                .await?;
            let outcome = store
                .restructure(
                    &user,
                    admin,
                    aid,
                    &payload.command_id,
                    payload.expected,
                    &artifact,
                    &review.fingerprint,
                    &meta.summaries,
                    &plan,
                    (entry.kind, entry.before, entry.after),
                )
                .await?;
            if let Some(name) = outcome["replaced"].as_str() {
                state.inner.artifacts.remove(name).await?;
            }
            json_response(StatusCode::OK, &outcome)
        }
        (Method::POST, "presence") => {
            let heartbeat: Heartbeat = body(request).await?;
            uuid::Uuid::parse_str(&heartbeat.view_id)?;
            let info = store.analysis(aid).await?;
            if let Some(cluster) = &heartbeat.cluster {
                let loaded = state.inner.artifacts.load(&info.artifact).await?;
                anyhow::ensure!(
                    loaded
                        .run
                        .clusters
                        .iter()
                        .any(|c| c.id.0.to_string() == *cluster),
                    "Cluster not found"
                );
            }
            let mut presence = state.inner.presence.lock().unwrap();
            let now = crate::storage::now();
            presence.retain(|_, p| now - p.seen < 60);
            presence.insert(
                format!("{}:{}", user.id, heartbeat.view_id),
                Presence {
                    user,
                    analysis_id: aid.into(),
                    view_id: heartbeat.view_id,
                    cluster: heartbeat.cluster,
                    seen: now,
                },
            );
            json_response(
                StatusCode::OK,
                &presence
                    .values()
                    .filter(|p| p.analysis_id == aid)
                    .collect::<Vec<_>>(),
            )
        }
        (Method::GET, "review") => json_response(StatusCode::OK, &store.review(aid, &user).await?),
        (Method::GET, "result") => {
            let info = store.analysis(aid).await?;
            let artifact = state.inner.artifacts.load(&info.artifact).await?;
            let (run, static_columns) = super::static_api::enriched_cached(&state, &artifact.run).await?;
            let bytes = tokio::task::spawn_blocking(move || {
                serde_json::to_vec(&super::rows_api::summary(&run, static_columns))
            })
            .await??;
            Ok(Response::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CACHE_CONTROL, "no-store")
                .body(full_body(bytes))?)
        }
        (Method::POST, "rows") => {
            let query: super::rows_api::Query = body(request).await?;
            let info = store.analysis(aid).await?;
            let artifact = state.inner.artifacts.load(&info.artifact).await?;
            // Joined static columns can be filtered, sorted and shown like the analysis' own.
            let (run, _) = super::static_api::enriched_cached(&state, &artifact.run).await?;
            rows_response(run, query).await
        }
        (Method::POST, "commands") => {
            let cmd: Command = body(request).await?;
            if cmd.action["type"]=="columnTypes" {
                let info=store.analysis(aid).await?;let artifact=state.inner.artifacts.load(&info.artifact).await?;
                let columns:Vec<crate::columns::ColumnType>=serde_json::from_value(cmd.action["columns"].clone())?;
                anyhow::ensure!(columns.len()==artifact.run.source.headers.len(),"Column type count does not match analysis");
            }
            match store.command(aid.into(), user.clone(), cmd).await {
                Ok(outcome) => json_response(
                    StatusCode::OK,
                    &json!({"outcome":outcome,"snapshot":store.review(aid,&user).await?}),
                ),
                Err(e)
                    if matches!(
                        e.downcast_ref::<AppError>(),
                        Some(AppError::Conflict(_) | AppError::Archived)
                    ) =>
                {
                    json_response(
                        StatusCode::CONFLICT,
                        &json!({"error":e.to_string(),"snapshot":store.review(aid,&user).await?}),
                    )
                }
                Err(e) => Err(e),
            }
        }
        (Method::POST, "view") => {
            // Rejected view saves are retried silently by the browser, so record why.
            let mut view: ViewState = body(request).await.inspect_err(|error| {
                tracing::warn!(analysis_id = aid, %error, "Personal view rejected");
            })?;
            let info = store.analysis(aid).await?;
            let artifact = state.inner.artifacts.load(&info.artifact).await?;
            // Joined static columns are valid view targets (filters, order, pivot fields).
            let (run, _) = super::static_api::enriched(&state, &artifact.run).await?;
            view.sanitize(&run);
            store.save_view(aid, &user, &view).await?;
            json_response(StatusCode::OK, &json!({"saved":true}))
        }
        (Method::POST, "incidents/export") => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Export {
                row_indices: Vec<usize>,
            }
            let payload: Export = body(request).await?;
            let snapshot = store.review(aid, &user).await?;
            let info = store.analysis(aid).await?;
            let artifact = state.inner.artifacts.load(&info.artifact).await?;
            let review: ReviewData = serde_json::from_value(snapshot["review"].clone())?;
            let (run, _) = super::static_api::enriched(&state, &artifact.run).await?;
            let bytes = tokio::task::spawn_blocking(move || {
                crate::io::export_analysis_bytes_with_labels(
                    &run,
                    Some(&payload.row_indices),
                    Some(&review.annotations),
                )
            })
            .await??;
            excel_response(bytes, "clustered_incidents.xlsx")
        }
        (Method::POST, "cluster-view/export") => {
            let payload: ClusterViewExportRequest = body(request).await?;
            let snapshot = store.review(aid, &user).await?;
            let info = store.analysis(aid).await?;
            let artifact = state.inner.artifacts.load(&info.artifact).await?;
            let review: ReviewData = serde_json::from_value(snapshot["review"].clone())?;
            let metadata = portable(&snapshot)?;
            let (run, _) = super::static_api::enriched(&state, &artifact.run).await?;
            let bytes = tokio::task::spawn_blocking(move || {
                review_api::cluster_workbook_collaborative(
                    &run,
                    &review,
                    payload,
                    Some(&metadata),
                )
            })
            .await??;
            excel_response(bytes, "cluster_view.xlsx")
        }
        (Method::POST, "reanalyze") => {
            let info = store.analysis(aid).await?;
            let artifact = state.inner.artifacts.load(&info.artifact).await?;
            let mut run = (*artifact.run).clone();
            run.column_types = store.column_types(aid, &run).await?;
            super::stage_reanalysis(&state, Arc::new(run), Some(&info.name), request).await
        }
        (Method::POST, "pivot" | "pivot/export") => {
            let streaming = operation == "pivot"
                && request
                    .headers()
                    .get("accept")
                    .is_some_and(|v| v == "application/x-ndjson");
            let payload: PivotRequest = body(request).await?;
            let info = store.analysis(aid).await?;
            let artifact = state.inner.artifacts.load(&info.artifact).await?;
            let mut run=(*artifact.run).clone();run.column_types=store.column_types(aid,&run).await?;
            let (run, _) = super::static_api::enriched(&state, &Arc::new(run)).await?;
            if streaming {
                return pivot_stream(run, payload);
            }
            let pivot =
                tokio::task::spawn_blocking(move || build_pivot_response(&run, payload))
                    .await??;
            if operation == "pivot" {
                json_response(StatusCode::OK, &pivot)
            } else {
                let bytes =
                    tokio::task::spawn_blocking(move || build_pivot_workbook(&pivot)).await??;
                excel_response(bytes, "pivot.xlsx")
            }
        }
        (Method::POST, "session/save") => {
            let mut view: ViewState = body(request).await?;
            let snapshot = store.review(aid, &user).await?;
            let info = store.analysis(aid).await?;
            let artifact = state.inner.artifacts.load(&info.artifact).await?;
            view.sanitize(&artifact.run);
            let review: ReviewData = serde_json::from_value(snapshot["review"].clone())?;
            let metadata = portable(&snapshot)?;
            let bytes = tokio::task::spawn_blocking(move || {
                crate::session::encode_portable(&artifact.run, &review, &view, &metadata)
            })
            .await??;
            Ok(Response::builder()
                .header(header::CONTENT_TYPE, "application/octet-stream")
                .header(
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"incident_analysis.icas\"",
                )
                .body(full_body(bytes))?)
        }
        _ => Ok(json_error(StatusCode::NOT_FOUND, "Not found")),
    }
}
fn portable(snapshot: &serde_json::Value) -> Result<PortableMeta> {
    let mut meta = PortableMeta::default();
    if let Some(columns)=snapshot.get("columnTypes").filter(|v|!v.is_null()){meta.column_types=serde_json::from_value(columns.clone())?;}
    if let Some(reviewers) = snapshot["reviewers"].as_object() {
        for (key, value) in reviewers {
            if value["value"].is_null() {
                continue;
            }
            meta.reviewers
                .insert(key.clone(), serde_json::from_value(value["value"].clone())?);
        }
    }
    meta.audit = serde_json::from_value(snapshot["audit"].clone())?;
    Ok(meta)
}
async fn changes(request: Request<Incoming>, state: WebState) -> Result<Response<BoxBody>> {
    let cookies = request
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let previous = request
        .headers()
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v >= 0);
    // Subscribe before reading the cursor, so nothing published in between is missed;
    // anything both stored and broadcast is skipped by its sequence.
    let receiver = state.inner.store.subscribe();
    let current = state.inner.store.delivery_cursor().await?;
    let after = previous.filter(|v| *v <= current).unwrap_or(current);
    let ready = stream::once(async move {
        Ok::<_, Infallible>(Frame::data(Bytes::from(format!(
            "id: {after}\nevent: ready\ndata: {{}}\n\n"
        ))))
    });
    let changes = ChangeStream {
        user: state.user.as_ref().map(|u| u.id.clone()).unwrap_or_default(),
        admin: state.role == crate::auth::Role::SysAdmin,
        state,
        cookies,
        receiver,
        after,
        catch_up: after < current,
        heartbeat: tokio::time::interval_at(
            tokio::time::Instant::now() + CHANGE_HEARTBEAT,
            CHANGE_HEARTBEAT,
        ),
    };
    let stream = stream::unfold(changes, |mut changes| async move {
        let frame = changes.next_frame().await?;
        Some((Ok::<_, Infallible>(Frame::data(Bytes::from(frame))), changes))
    });
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache, no-transform")
        .header("x-accel-buffering", "no")
        .body(BodyExt::boxed(StreamBody::new(ready.chain(stream))))?)
}
/// How often an idle change stream sends a heartbeat and re-checks the sign-in.
const CHANGE_HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(10);
/// Stored deliveries returned per catch-up read (the LIMIT in `Store::events`).
const CATCH_UP_PAGE: usize = 100;

/// One browser's change stream. Every stream shares the store's broadcast, so an idle
/// stream costs no database reads; the stored delivery log is read only to catch up after
/// connecting late or falling behind.
struct ChangeStream {
    state: WebState,
    cookies: String,
    user: String,
    admin: bool,
    receiver: tokio::sync::broadcast::Receiver<Arc<crate::storage::Change>>,
    after: i64,
    catch_up: bool,
    heartbeat: tokio::time::Interval,
}
impl ChangeStream {
    fn visible(&self, change: &crate::storage::Change) -> bool {
        match &change.audience {
            crate::storage::Audience::Everyone => true,
            crate::storage::Audience::OwnerAndAdmins(owner) => self.admin || *owner == self.user,
        }
    }
    /// The next frame to send, or None once the sign-in ended or the server is stopping.
    async fn next_frame(&mut self) -> Option<String> {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            if self.catch_up {
                match self.state.inner.store.events(self.after).await {
                    Ok(events) => {
                        self.catch_up = events.len() == CATCH_UP_PAGE;
                        if !events.is_empty() {
                            let mut frame = String::new();
                            for event in events {
                                self.after = event["sequence"].as_i64().unwrap_or(self.after);
                                frame.push_str(&format!("id: {}\ndata: {event}\n\n", self.after));
                            }
                            return Some(frame);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Change delivery will retry");
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                        return Some(": retry\n\n".into());
                    }
                }
            }
            tokio::select! {
                received = self.receiver.recv() => match received {
                    Ok(change) => match change.sequence {
                        Some(sequence) if sequence <= self.after => {}
                        Some(sequence) if sequence > self.after + 1 => self.catch_up = true,
                        Some(sequence) => {
                            self.after = sequence;
                            return Some(format!("id: {sequence}\ndata: {}\n\n", change.value));
                        }
                        // Live changes have no id, so they never move the browser's resume point.
                        None if self.visible(&change) => return Some(format!("data: {}\n\n", change.value)),
                        None => {}
                    },
                    // Stored changes are re-read; lost live ones make the browser refresh its panes.
                    Err(RecvError::Lagged(_)) => {
                        self.catch_up = true;
                        return Some("event: resync\ndata: {}\n\n".into());
                    }
                    Err(RecvError::Closed) => return None,
                },
                _ = self.heartbeat.tick() => {
                    if self.state.inner.auth.session(&self.cookies).await.is_err() {
                        return None;
                    }
                    return Some(": heartbeat\n\n".into());
                }
            }
        }
    }
}
/// Moves stored changes into the delivery log every 100 ms and announces maintenance
/// starting or ending. This is the only regular database read behind the change streams.
pub(super) fn start_publisher(store: Arc<crate::storage::Store>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut paused = crate::migration::paused();
        loop {
            if crate::migration::paused() != paused {
                paused = !paused;
                store.announce(
                    crate::storage::Audience::Everyone,
                    json!({"resourceKind":"maintenance","change":{"kind":"maintenance","paused":paused}}),
                );
            }
            if let Err(error) = store.publish().await {
                tracing::warn!(%error,"Durable publication will retry");
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    })
}
