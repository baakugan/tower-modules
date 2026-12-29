//! The loopback HTTP API (no auth, the tower-queued rule). Every non-2xx body is a `wire::ApiError`.

use crate::blocking;
use crate::daemon::Daemon;
use crate::err::{self, Refusal};
use crate::store::{mime_of, valid_ext, valid_sha};
use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use lab_engine::wire::{ApiError, Created, Health, ImportReq, ImportResp, NewRun, Run, RunList, RunQuery, TransformReq};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

type App = Arc<Daemon>;

/// The largest body: an upload (full-size original, 3D model) — the app frontends' limit, half the unit's MemoryMax.
const MAX_BODY: u64 = 512 << 20;

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(ApiError { error: self.coded, message: self.message })).into_response()
    }
}

type Res<T> = Result<T, Refusal>;

fn body<T: DeserializeOwned>(b: &Bytes) -> Res<T> {
    serde_json::from_slice(b).map_err(|e| Refusal::bad(err::engine_failed(&format!("bad request body: {e}")), "bad request body"))
}

fn missing(id: i64) -> Refusal {
    Refusal::not_found(err::run_missing(id), format!("no run {id}"))
}

pub fn router(d: App) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/status", get(status))
        .route("/engines", get(engines))
        .route("/files/{sha}", get(file_head).put(file_put))
        .route("/runs", post(create).get(list))
        .route("/runs/{id}", get(one).delete(delete))
        .route("/runs/{id}/out", get(out_primary))
        .route("/runs/{id}/out/{name}", get(out_named))
        .route("/runs/{id}/cancel", post(cancel))
        .route("/runs/{id}/restore", post(restore))
        .route("/transform", post(transform))
        .route("/engine/release", post(release))
        .route("/import", post(import))
        .layer(DefaultBodyLimit::max(MAX_BODY as usize))
        .with_state(d)
}

async fn health() -> Json<Health> {
    Json(Health { ok: true, version: env!("CARGO_PKG_VERSION").into() })
}

async fn status(State(d): State<App>) -> Json<lab_engine::wire::Status> {
    Json(d.status())
}

async fn engines(State(d): State<App>) -> Json<lab_engine::wire::Engines> {
    Json(d.engines())
}

/// GET and HEAD: 200 when the file is stored.
async fn file_head(State(d): State<App>, Path(sha): Path<String>) -> StatusCode {
    match d.store.file_ext(&sha) {
        Ok(Some(_)) => StatusCode::OK,
        _ => StatusCode::NOT_FOUND,
    }
}

#[derive(Deserialize)]
struct ExtQ {
    ext: String,
}

/// Streamed to disk while hashing: no upload is ever held in memory whole.
async fn file_put(State(d): State<App>, Path(sha): Path<String>, Query(q): Query<ExtQ>, body: Body) -> Res<StatusCode> {
    let ext = q.ext.to_ascii_lowercase();
    if !valid_sha(&sha) || !valid_ext(&ext) {
        return Err(Refusal::bad(err::file_missing(&sha), "sha must be 64 lowercase hex, ext 1–5 lowercase letters/digits"));
    }
    if d.store.file_ext(&sha)?.is_some() {
        return Ok(StatusCode::OK);
    }
    let tmp = d.store.upload_path();
    let (got, len) = match receive(body, &tmp, MAX_BODY).await {
        Ok(v) => v,
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e);
        }
    };
    blocking(move || d.store.adopt_file(&sha, &ext, &tmp, &got, len)).await?;
    Ok(StatusCode::OK)
}

/// Write the body to `tmp`; its sha256 and length. Refuses (413) past `max` bytes.
pub async fn receive(mut body: Body, tmp: &std::path::Path, max: u64) -> Res<(String, u64)> {
    let mut f = tokio::fs::File::create(tmp).await.map_err(Refusal::internal)?;
    let mut hash = Sha256::new();
    let mut len = 0u64;
    while let Some(frame) = std::future::poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)).await {
        let frame = frame.map_err(|e| Refusal::bad(err::engine_failed(&format!("upload broke off: {e}")), "upload broke off"))?;
        let Ok(data) = frame.into_data() else { continue };
        len += data.len() as u64;
        if len > max {
            return Err(Refusal { status: 413, coded: err::engine_failed(&format!("upload larger than {max} bytes")), message: "upload too large".into() });
        }
        hash.update(&data);
        f.write_all(&data).await.map_err(Refusal::internal)?;
    }
    f.flush().await.map_err(Refusal::internal)?;
    Ok((hex::encode(hash.finalize()), len))
}

async fn create(State(d): State<App>, b: Bytes) -> Res<(StatusCode, Json<Created>)> {
    let req: NewRun = body(&b)?;
    Ok((StatusCode::CREATED, Json(d.create(&req)?)))
}

/// Query form of [`RunQuery`] (`deleted=0|1`).
#[derive(Deserialize)]
struct ListQ {
    app: Option<String>,
    entity: Option<String>,
    row: Option<i64>,
    status: Option<String>,
    group: Option<String>,
    since: Option<String>,
    limit: Option<i64>,
    deleted: Option<String>,
}

async fn list(State(d): State<App>, Query(q): Query<ListQ>) -> Res<Json<RunList>> {
    let rq = RunQuery {
        app: q.app,
        entity: q.entity,
        row: q.row,
        status: q.status,
        group: q.group,
        since: q.since,
        limit: q.limit,
        deleted: matches!(q.deleted.as_deref(), Some("1" | "true")),
    };
    Ok(Json(RunList { runs: d.store.list(&rq)? }))
}

async fn one(State(d): State<App>, Path(id): Path<i64>) -> Res<Json<Run>> {
    Ok(Json(d.store.get(id)?.ok_or_else(|| missing(id))?))
}

async fn serve_output(d: &Daemon, id: i64, name: Option<&str>) -> Res<Response> {
    let run = d.store.get(id)?.ok_or_else(|| missing(id))?;
    let o = run
        .outputs
        .iter()
        .find(|o| name.map_or(o.primary, |n| o.name == n))
        .ok_or_else(|| Refusal::not_found(err::run_not_done(id), format!("run {id} has no output {}", name.unwrap_or("(primary)"))))?;
    let bytes = tokio::fs::read(d.store.run_dir(id).join(&o.name)).await.map_err(Refusal::internal)?;
    let ext = o.name.rsplit_once('.').map_or("", |(_, e)| e);
    Ok(([(header::CONTENT_TYPE, mime_of(ext))], bytes).into_response())
}

async fn out_primary(State(d): State<App>, Path(id): Path<i64>) -> Res<Response> {
    serve_output(&d, id, None).await
}

async fn out_named(State(d): State<App>, Path((id, name)): Path<(i64, String)>) -> Res<Response> {
    serve_output(&d, id, Some(&name)).await
}

async fn cancel(State(d): State<App>, Path(id): Path<i64>) -> Res<Json<Value>> {
    let s = d.cancel(id).await?;
    Ok(Json(json!({ "status": s })))
}

async fn delete(State(d): State<App>, Path(id): Path<i64>) -> Res<Json<Value>> {
    d.delete(id).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn restore(State(d): State<App>, Path(id): Path<i64>) -> Res<Json<Value>> {
    d.restore(id)?;
    Ok(Json(json!({ "ok": true })))
}

async fn transform(State(d): State<App>, b: Bytes) -> Res<(StatusCode, Json<Created>)> {
    let req: TransformReq = body(&b)?;
    Ok((StatusCode::CREATED, Json(blocking(move || d.transform(&req)).await?)))
}

#[derive(Deserialize)]
struct WaitQ {
    wait: Option<u64>,
}

#[derive(Deserialize)]
struct ReleaseBody {
    waiter: Option<Waiter>,
}

#[derive(Deserialize)]
struct Waiter {
    holder: Option<String>,
}

async fn release(State(d): State<App>, Query(q): Query<WaitQ>, b: Bytes) -> Response {
    // no body (the gate's hook) = a waiter appeared now
    let holder = serde_json::from_slice::<ReleaseBody>(&b).ok().and_then(|r| r.waiter).and_then(|w| w.holder);
    match d.release(Duration::from_secs(q.wait.unwrap_or(0).min(300)), holder).await {
        Ok(()) => Json(json!({ "stopped": true })).into_response(),
        Err(hold_s_left) => (StatusCode::CONFLICT, Json(json!({ "busy": true, "hold_s_left": hold_s_left }))).into_response(),
    }
}

async fn import(State(d): State<App>, b: Bytes) -> Res<Json<ImportResp>> {
    let req: ImportReq = body(&b)?;
    Ok(Json(blocking(move || d.store.import(&req)).await?))
}
