//! `/api/m/lab/*`: the page's routes. Engine work is proxied to labd with this app and the signed-in user
//! filled in (`app`, `actor`); subjects, uploads and apply stay in the app. Errors answer
//! `{error, code?, args?}` — `code` from `lab_engine::codes`, rendered by the page as `lab.err.<code>`.

use axum::extract::{DefaultBodyLimit, Multipart, Path as AxPath, Query, State};
use axum::http::StatusCode;
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use lab_engine::wire::{Created, RunQuery};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::sync::Arc;

use tower_core::module::Host;
use tower_core::module::web::User;
use tower_files::Store;

use crate::apply::{self, As};
use crate::runs::{self, Sources};
use crate::{Caller, CodedError, LabInstance, lab_err, legacy, subjects};

type S = State<Arc<Host>>;
type Inst = Extension<Arc<LabInstance>>;
type R<T> = Result<T, LabErr>;

/// Ceiling for one uploaded file on `/upload`. The kernel caps every request body at 40 MB, and an
/// over-limit multipart body fails mid-parse instead of answering 413; a 3D model is easily 150 MB, so
/// `/upload` raises the cap for itself alone ([`upload_routes`]).
pub const MAX_UPLOAD: usize = 512 * 1024 * 1024;

/// A route error: a lab code (422; `engine_unreachable` 424; a missing run 404) or a plain message (400).
/// Never 502–504: the kernel's service worker reads those as "server offline".
pub struct LabErr(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for LabErr {
    fn from(e: E) -> Self {
        LabErr(e.into())
    }
}

impl IntoResponse for LabErr {
    fn into_response(self) -> Response {
        if let Some(c) = self.0.downcast_ref::<CodedError>() {
            let st = match c.0.code.as_str() {
                "engine_unreachable" => StatusCode::FAILED_DEPENDENCY,
                "run_missing" => StatusCode::NOT_FOUND,
                _ => StatusCode::UNPROCESSABLE_ENTITY,
            };
            return (st, Json(json!({"error": c.to_string(), "code": c.0.code, "args": c.0.args}))).into_response();
        }
        (StatusCode::BAD_REQUEST, Json(json!({"error": format!("{:#}", self.0)}))).into_response()
    }
}

/// Await blocking work (DB writes, image encoding) off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> R<T> {
    Ok(tokio::task::spawn_blocking(f).await.map_err(|e| anyhow::anyhow!("lab task failed: {e}"))??)
}

/// Routes relative to `/api/m/lab`; the mount hook starts the one-shot legacy import.
pub fn routes(host: Arc<Host>, inst: Arc<LabInstance>) -> Router {
    legacy::start(host.db.clone(), host.data.clone(), *inst);
    Router::new()
        .route("/meta", get(meta))
        .route("/status", get(status))
        .route("/engines", get(engines))
        .route("/subjects/{entity}", get(pick))
        .route("/subjects/{entity}/{row}", get(subject))
        .route("/runs", get(list).post(create))
        .route("/runs/{id}", get(one).delete(delete))
        .route("/runs/{id}/restore", post(restore))
        .route("/runs/{id}/cancel", post(cancel))
        .route("/runs/{id}/out", get(out))
        .route("/runs/{id}/out/{name}", get(out_named))
        .route("/runs/{id}/action/{action}", post(action))
        .route("/apply", post(apply_runs))
        .route("/transform", post(transform))
        .route("/info", get(info))
        .merge(upload_routes())
        .layer(Extension(inst))
        .with_state(host)
}

/// `/upload` with its own body limit (see [`MAX_UPLOAD`]); inside the module router, so it replaces the
/// kernel's 40 MB for this route only.
fn upload_routes() -> Router<Arc<Host>> {
    Router::new().route("/upload", post(upload)).layer(DefaultBodyLimit::max(MAX_UPLOAD))
}

// ── static facts + subjects ─────────────────────────────────────────────────────────────────────

/// This app, its subject actions and the entities the user can pick a subject from.
async fn meta(State(h): S, Extension(u): Extension<User>, Extension(inst): Inst) -> R<Json<Value>> {
    let actions: Vec<Value> = inst.subject_actions.iter().map(|a| json!({"id": a.id, "entity": a.entity, "label_key": a.label_key, "tools": a.tools})).collect();
    Ok(Json(json!({"app": inst.app, "actions": actions, "entities": subjects::pickable(&h.db, Caller::user(&u.name))?})))
}

#[derive(Deserialize)]
struct PickQ {
    #[serde(default)]
    q: String,
}

async fn pick(State(h): S, Extension(u): Extension<User>, AxPath(entity): AxPath<String>, Query(q): Query<PickQ>) -> R<Json<Value>> {
    Ok(Json(json!({"rows": subjects::pick(&h.db, Caller::user(&u.name), &entity, &q.q, 20)?})))
}

async fn subject(State(h): S, Extension(u): Extension<User>, AxPath((entity, row)): AxPath<(String, i64)>) -> R<Json<subjects::Resolved>> {
    Ok(Json(subjects::resolve(&h.db, Caller::user(&u.name), &entity, row)?))
}

// ── engine facts ────────────────────────────────────────────────────────────────────────────────

async fn status(Extension(inst): Inst) -> R<Json<lab_engine::wire::Status>> {
    Ok(Json(inst.client().status().await.map_err(lab_err)?))
}

async fn engines(Extension(inst): Inst) -> R<Json<lab_engine::wire::Engines>> {
    Ok(Json(inst.client().engines().await.map_err(lab_err)?))
}

// ── runs ────────────────────────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ListQ {
    entity: Option<String>,
    row: Option<i64>,
    status: Option<String>,
    group: Option<String>,
    since: Option<String>,
    limit: Option<i64>,
    #[serde(default)]
    deleted: bool,
    /// every app's runs (other apps' come view-only)
    #[serde(default)]
    all_apps: bool,
}

/// The history; this app's runs on rows the user may not see are left out.
async fn list(State(h): S, Extension(u): Extension<User>, Extension(inst): Inst, Query(q): Query<ListQ>) -> R<Json<lab_engine::wire::RunList>> {
    let rq = RunQuery { app: None, entity: q.entity, row: q.row, status: q.status, group: q.group, since: q.since, limit: Some(q.limit.unwrap_or(60).clamp(1, 500)), deleted: q.deleted };
    let mut l = runs::list(&inst.client(), inst.app, rq, q.all_apps).await?;
    let who = Caller::user(&u.name);
    h.db.read(|c| {
        l.runs.retain(|r| r.readonly || r.subject.as_ref().is_none_or(|s| who.sees(c, &s.entity)));
        Ok(())
    })?;
    Ok(Json(l))
}

async fn one(Extension(inst): Inst, AxPath(id): AxPath<i64>) -> R<Json<lab_engine::wire::Run>> {
    let mut run = inst.client().get(id).await.map_err(lab_err)?;
    runs::mark(inst.app, &mut run);
    Ok(Json(run))
}

#[derive(Deserialize)]
struct SubjectIn {
    entity: String,
    row: i64,
}

/// Where a request's pictures come from (`POST /runs`, `POST /transform`).
#[derive(Deserialize)]
struct SourcesIn {
    subject: Option<SubjectIn>,
    #[serde(default)]
    images: Vec<i64>,
    upload_sha: Option<String>,
    #[serde(alias = "run_id")]
    from_run: Option<i64>,
}

impl SourcesIn {
    fn into_sources(self) -> Sources {
        Sources { subject: self.subject.map(|s| (s.entity, s.row)), images: self.images, upload: self.upload_sha, from_run: self.from_run }
    }
}

#[derive(Deserialize)]
struct RunIn {
    #[serde(flatten)]
    src: SourcesIn,
    tool: String,
    engine: Option<String>,
    #[serde(default)]
    params: Map<String, Value>,
}

async fn create(State(h): S, Extension(u): Extension<User>, Extension(inst): Inst, Json(b): Json<RunIn>) -> R<Json<Created>> {
    let req = runs::RunReq { src: b.src.into_sources(), tool: b.tool, engine: b.engine, params: b.params };
    Ok(Json(runs::create(&h.db, &h.data, &inst, Caller::user(&u.name), req).await?))
}

#[derive(Deserialize)]
struct TransformIn {
    #[serde(flatten)]
    src: SourcesIn,
    op: String,
    r#box: Option<[u16; 4]>,
}

async fn transform(State(h): S, Extension(u): Extension<User>, Extension(inst): Inst, Json(b): Json<TransformIn>) -> R<Json<Created>> {
    Ok(Json(runs::transform(&h.db, &h.data, &inst, Caller::user(&u.name), b.src.into_sources(), b.op, b.r#box).await?))
}

async fn cancel(Extension(inst): Inst, AxPath(id): AxPath<i64>) -> R<Json<Value>> {
    let lab = inst.client();
    runs::own_run(&lab, inst.app, id).await?;
    Ok(Json(json!({"status": lab.cancel(id).await.map_err(lab_err)?})))
}

async fn delete(Extension(inst): Inst, AxPath(id): AxPath<i64>) -> R<Json<Value>> {
    let lab = inst.client();
    runs::own_run(&lab, inst.app, id).await?;
    lab.delete(id).await.map_err(lab_err)?;
    Ok(Json(json!({"deleted": id})))
}

async fn restore(Extension(inst): Inst, AxPath(id): AxPath<i64>) -> R<Json<Value>> {
    let lab = inst.client();
    runs::own_run(&lab, inst.app, id).await?;
    lab.restore(id).await.map_err(lab_err)?;
    Ok(Json(json!({"restored": id})))
}

#[derive(Deserialize)]
struct OutQ {
    /// `jpg` (flattened on white, as a row stores it) | `png` — as a download
    dl: Option<String>,
}

/// The primary output: inline (privately cacheable) or as a named download.
async fn out(Extension(inst): Inst, AxPath(id): AxPath<i64>, Query(q): Query<OutQ>) -> R<Response> {
    let lab = inst.client();
    let (mime, bytes) = lab.out(id, None).await.map_err(lab_err)?;
    let Some(dl) = q.dl else { return Ok(bytes_response(&mime, bytes, None)) };
    let run = lab.get(id).await.map_err(lab_err)?;
    let base = match &run.subject {
        Some(s) => format!("{}-{}-lab-{id}", s.entity, s.row),
        None => format!("image-lab-{id}"),
    };
    match dl.as_str() {
        "jpg" | "jpeg" => {
            let jpg = blocking(move || apply::to_jpeg(&bytes)).await?;
            Ok(bytes_response("image/jpeg", jpg, Some(format!("{base}.jpg"))))
        }
        "png" => Ok(bytes_response(&mime, bytes, Some(format!("{base}.png")))),
        other => Err(anyhow::anyhow!("dl must be jpg or png, not '{other}'").into()),
    }
}

async fn out_named(Extension(inst): Inst, AxPath((id, name)): AxPath<(i64, String)>) -> R<Response> {
    let (mime, bytes) = inst.client().out(id, Some(&name)).await.map_err(lab_err)?;
    Ok(bytes_response(&mime, bytes, None))
}

fn bytes_response(mime: &str, bytes: Vec<u8>, download: Option<String>) -> Response {
    let mut b = Response::builder().status(StatusCode::OK).header(CONTENT_TYPE, mime);
    b = match download {
        Some(name) => b.header(CONTENT_DISPOSITION, format!("attachment; filename=\"{name}\"")),
        None => b.header(CACHE_CONTROL, "private, max-age=86400"),
    };
    b.body(axum::body::Body::from(bytes)).expect("response")
}

// ── apply + subject actions ─────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ApplyIn {
    run_ids: Vec<i64>,
    #[serde(rename = "as")]
    as_: String,
}

/// Several finished runs of one subject onto that row, one undo batch.
async fn apply_runs(State(h): S, Extension(u): Extension<User>, Extension(inst): Inst, Json(b): Json<ApplyIn>) -> R<Json<Value>> {
    let as_ = As::parse(&b.as_)?;
    let fetched = runs::fetch(&inst, &b.run_ids).await?;
    let (db, data, app, user) = (h.db.clone(), h.data.clone(), inst.app, u.name.clone());
    let v = blocking(move || apply::apply(&db, &data, &runs::outs(app, fetched)?, as_, Caller::user(&user))).await?;
    emit(&h, &v, &u.name);
    Ok(Json(v))
}

/// `POST /runs/{id}/action/{action}`: an app-registered subject action on a finished run; the JSON body
/// (none = `{}`) is the action's arguments.
async fn action(State(h): S, Extension(u): Extension<User>, Extension(inst): Inst, AxPath((id, action)): AxPath<(i64, String)>, body: axum::body::Bytes) -> R<Json<Value>> {
    let args: Value = if body.is_empty() { json!({}) } else { serde_json::from_slice(&body).map_err(|e| anyhow::anyhow!("action args: {e}"))? };
    let fetched = runs::fetch(&inst, &[id]).await?;
    let (db, data, app, user) = (h.db.clone(), h.data.clone(), inst.app, u.name.clone());
    let inst2 = inst.clone();
    let v = blocking(move || {
        let out = runs::outs(app, fetched)?.pop().expect("one run");
        inst2.run_action(&db, &data, Caller::user(&user), &action, &out, &args)
    })
    .await?;
    emit(&h, &v, &u.name);
    Ok(Json(v))
}

/// Live refresh for a write result `{entity, id, batch}`.
fn emit(h: &Host, v: &Value, actor: &str) {
    if let (Some(e), Some(id)) = (v["entity"].as_str(), v["id"].as_i64()) {
        h.emit(e, &[id], actor, v["batch"].as_i64());
    }
}

// ── uploads + the info line ─────────────────────────────────────────────────────────────────────

/// Model formats kept under their own extension (the store would sniff them as `bin`).
const MODEL_EXTS: &[&str] = &["glb", "gltf", "obj", "fbx", "stl"];

/// `POST /upload` (multipart field `image`): into the app's file store (the tray shows it from there);
/// labd gets the bytes when a run first uses it.
async fn upload(State(h): S, mut mp: Multipart) -> R<Json<Value>> {
    let too_big = |e: axum::extract::multipart::MultipartError| LabErr(anyhow::anyhow!("upload: {e} (max {} MB per file)", MAX_UPLOAD >> 20));
    let mut stored = None;
    while let Some(field) = mp.next_field().await.map_err(too_big)? {
        let fname = field.file_name().map(String::from);
        let bytes = field.bytes().await.map_err(too_big)?;
        if bytes.is_empty() {
            continue;
        }
        let (db, store) = (h.db.clone(), Store::new(&h.data));
        stored = Some(
            blocking(move || {
                let model = fname.as_deref().and_then(|n| n.rsplit_once('.')).is_some_and(|(_, e)| MODEL_EXTS.contains(&e.to_ascii_lowercase().as_str()));
                let st = db.write(|c| if model { store.put_document(c, &bytes, fname.as_deref()) } else { store.put(c, &bytes, fname.as_deref(), None) })?;
                Ok(json!({"sha": st.sha, "ext": st.ext, "model": model}))
            })
            .await?,
        );
    }
    stored.map(Json).ok_or_else(|| anyhow::anyhow!("no file in field 'image'").into())
}

#[derive(Deserialize)]
struct InfoQ {
    sha: Option<String>,
    run: Option<i64>,
}

/// Pixel size + data size of what the stage shows: a stored file (`sha`) or a run's output (`run`, plus the
/// size of the JPEG apply would store).
async fn info(State(h): S, Extension(inst): Inst, Query(q): Query<InfoQ>) -> R<Json<Value>> {
    if let Some(id) = q.run {
        let lab = inst.client();
        let run = lab.get(id).await.map_err(lab_err)?;
        let o = run.outputs.iter().find(|o| o.primary).ok_or_else(|| CodedError::bare("apply_not_done"))?;
        let (_, bytes) = lab.out(id, None).await.map_err(lab_err)?;
        let jpg = blocking(move || Ok(apply::to_jpeg(&bytes)?.len())).await?;
        let format = o.name.rsplit_once('.').map(|(_, e)| e.to_string()).unwrap_or_default();
        return Ok(Json(json!({"w": o.width, "h": o.height, "bytes": o.bytes, "format": format, "jpg_bytes": jpg, "name": o.name})));
    }
    let sha = q.sha.ok_or_else(|| anyhow::anyhow!("sha or run required"))?;
    let v = h.db.read(|c| {
        use rusqlite::OptionalExtension;
        Ok(c.query_row("SELECT ext, bytes, width, height, orig_name FROM files WHERE sha256 = ?", [&sha], |r| {
            let (ext, orig): (String, Option<String>) = (r.get(0)?, r.get(4)?);
            let name = orig.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| format!("{sha}.{ext}"));
            Ok(json!({"w": r.get::<_, Option<i64>>(2)?, "h": r.get::<_, Option<i64>>(3)?, "bytes": r.get::<_, i64>(1)?, "format": ext, "name": name}))
        })
        .optional()?)
    })?;
    Ok(Json(v.ok_or_else(|| CodedError::err("file_missing", json!({"sha": sha})))?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{self, Fixture};
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    const MB: usize = 1024 * 1024;

    fn host(t: &Fixture) -> Arc<Host> {
        Arc::new(Host { db: t.db.clone(), data: t.dir.clone(), events: tokio::sync::broadcast::channel(8).0 })
    }

    fn router(t: &Fixture) -> Router {
        router_for(host(t), testkit::INST, "tester")
    }

    fn router_for(h: Arc<Host>, inst: LabInstance, user: &str) -> Router {
        Router::new()
            .merge(routes(h, Arc::new(inst)))
            .layer(DefaultBodyLimit::max(40 * MB))
            .layer(Extension(User { name: user.into(), csrf: String::new() }))
    }

    async fn send(r: &Router, req: Request<Body>) -> (StatusCode, Value) {
        let res = r.clone().oneshot(req).await.expect("router");
        let st = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("body");
        (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// A 3D model over the kernel's 40 MB body limit uploads (the route raises the cap for itself) and is
    /// stored under its own extension.
    #[tokio::test]
    async fn a_model_over_the_kernel_body_limit_uploads() {
        let t = Fixture::new("proxy-upload");
        let b = "----labtestboundary";
        let mut body = format!("--{b}\r\nContent-Disposition: form-data; name=\"image\"; filename=\"model.glb\"\r\nContent-Type: model/gltf-binary\r\n\r\n").into_bytes();
        body.extend_from_slice(b"glTF\x02\x00\x00\x00");
        body.extend(std::iter::repeat_n(0x47u8, 48 * MB));
        body.extend_from_slice(format!("\r\n--{b}--\r\n").as_bytes());
        let req = Request::post("/upload").header("content-type", format!("multipart/form-data; boundary={b}")).body(Body::from(body)).unwrap();
        let (st, v) = send(&router(&t), req).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let sha = v["sha"].as_str().unwrap();
        assert_eq!((v["ext"].as_str(), v["model"].as_bool()), (Some("glb"), Some(true)));
        assert!(t.dir.join("files").join(&sha[..2]).join(format!("{sha}.glb")).exists());
    }

    /// A fake labd answering `/runs` (one own run, one of another app), `/runs/{id}` and `/runs/{id}/out`.
    async fn fake_labd(runs: Vec<lab_engine::wire::Run>, out: Vec<u8>) -> (String, impl Future<Output = ()>) {
        use axum::extract::Path as P;
        let mut other = runs[0].clone();
        other.id = 99;
        other.app = "app-b".into();
        let list = lab_engine::wire::RunList { runs: runs.iter().cloned().chain([other]).collect() };
        let by_id = list.clone();
        let app = Router::new()
            .route("/runs", get(move || { let l = list.clone(); async move { Json(l) } }))
            .route("/runs/{id}", get(move |P(id): P<i64>| { let r = by_id.runs.iter().find(|r| r.id == id).cloned().expect("known run"); async move { Json(r) } }))
            .route("/runs/{id}/out", get(move || { let b = out.clone(); async move { ([(CONTENT_TYPE, "image/png")], b) } }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        (url, async move { axum::serve(l, app).await.unwrap() })
    }

    /// Through the routes: the history marks another app's run view-only, apply lands the result on the
    /// subject row (one undo batch, a live refresh event), and an app's subject action runs on the result.
    #[tokio::test]
    async fn history_apply_and_subject_action_through_the_routes() {
        let t = Fixture::new("proxy-fake");
        let g = t.gadget("Lamp", &[b"one"]);
        let src = testkit::sha(&testkit::png(b"one"));
        let mut edit = testkit::done_run(8, "gadgets", g, &src);
        edit.tool = "bearbeiten".into();
        let (url, server) = fake_labd(vec![testkit::done_run(7, "gadgets", g, &src), edit], testkit::png(b"result")).await;
        // SAFETY: only this test reads MODLAB_FAKE_LAB_URL.
        unsafe { std::env::set_var("MODLAB_FAKE_LAB_URL", &url) };
        let h = host(&t);
        let mut events = h.events.subscribe();
        let fake = LabInstance { env_prefix: "MODLAB_FAKE", ..testkit::INST };
        let guest = router_for(h.clone(), fake, testkit::GUEST);
        let r = router_for(h, fake, "tester");
        let body = async {

        let (st, v) = send(&r, Request::get("/runs?all_apps=true").body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let ro: Vec<(i64, bool)> = v["runs"].as_array().unwrap().iter().map(|x| (x["id"].as_i64().unwrap(), x["readonly"].as_bool().unwrap_or(false))).collect();
        assert_eq!(ro, [(7, false), (8, false), (99, true)]);

        let post = |path: &str, body: Value| Request::post(path).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
        let (st, v) = send(&r, post("/apply", json!({"run_ids": [7], "as": "append"}))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!((v["entity"].as_str(), v["id"].as_i64()), (Some("gadgets"), Some(g)));
        assert_eq!(t.strip("gadgets", g).len(), 2, "append added the result");
        let ev: Value = serde_json::from_str(&events.try_recv().expect("a live refresh event")).unwrap();
        assert_eq!((ev["entity"].as_str(), ev["batch"].as_i64()), (Some("gadgets"), v["batch"].as_i64()));

        let (st, v) = send(&r, post("/runs/7/action/stamp", json!({"name": "Lamp 2"}))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(t.strip("gadgets", g).len(), 3, "the subject action ran on the result");
        assert_eq!(v["name"], "Lamp 2", "the body reached the action as its args");
        let (st, _) = send(&r, post("/runs/7/action/nope", json!({}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        // `stamp` is offered on freisteller results only: a bearbeiten result is refused with a code
        let (st, v) = send(&r, post("/runs/8/action/stamp", json!({}))).await;
        assert_eq!((st, v["code"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("tool_input_mismatch")));
        assert_eq!(t.strip("gadgets", g).len(), 3, "nothing was written");
        let (_, v) = send(&r, Request::get("/meta").body(Body::empty()).unwrap()).await;
        assert_eq!(v["actions"][0]["tools"], json!(["freisteller"]));

        // ADR 0052 §5: a user who may not see gadgets gets no history, picker entry, apply or action on them
        let (_, v) = send(&guest, Request::get("/runs?all_apps=true").body(Body::empty()).unwrap()).await;
        assert_eq!(v["runs"].as_array().unwrap().iter().map(|x| x["id"].as_i64().unwrap()).collect::<Vec<_>>(), [99]);
        let (_, v) = send(&guest, Request::get("/meta").body(Body::empty()).unwrap()).await;
        assert_eq!(v["entities"], json!([]));
        let (st, v) = send(&guest, post("/apply", json!({"run_ids": [7], "as": "append"}))).await;
        assert_eq!((st, v["code"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("subject_gone")));
        let (st, v) = send(&guest, post("/runs/7/action/stamp", json!({}))).await;
        assert_eq!((st, v["code"].as_str()), (StatusCode::UNPROCESSABLE_ENTITY, Some("subject_gone")));
        assert_eq!(t.strip("gadgets", g).len(), 3, "nothing was written");
        };
        tokio::select! { _ = server => unreachable!(), _ = body => {} }
        unsafe { std::env::remove_var("MODLAB_FAKE_LAB_URL") };
    }

    /// labd down: engine routes answer the code `engine_unreachable` (never a 5xx the service worker would
    /// read as offline); subject routes keep working without labd.
    #[tokio::test]
    async fn engine_routes_answer_a_code_when_labd_is_down() {
        // SAFETY: only this test reads MODLAB_TEST_LAB_URL.
        unsafe { std::env::set_var("MODLAB_TEST_LAB_URL", "http://127.0.0.1:9") };
        let t = Fixture::new("proxy-down");
        let g = t.gadget("Lamp", &[b"a"]);
        let r = router(&t);
        let (st, v) = send(&r, Request::get("/status").body(Body::empty()).unwrap()).await;
        assert_eq!((st, v["code"].as_str()), (StatusCode::FAILED_DEPENDENCY, Some("engine_unreachable")));
        let run = json!({"subject": {"entity": "gadgets", "row": g}, "tool": "freisteller"});
        let req = Request::post("/runs").header("content-type", "application/json").body(Body::from(run.to_string())).unwrap();
        assert_eq!(send(&r, req).await.1["code"], "engine_unreachable");
        let (st, v) = send(&r, Request::get(format!("/subjects/gadgets/{g}")).body(Body::empty()).unwrap()).await;
        assert_eq!((st, v["label"].as_str(), v["images"].as_array().map(Vec::len)), (StatusCode::OK, Some("Lamp"), Some(1)));
        let (_, v) = send(&r, Request::get("/meta").body(Body::empty()).unwrap()).await;
        assert_eq!((v["app"].as_str(), v["actions"][0]["id"].as_str()), (Some(testkit::APP), Some("stamp")));
        unsafe { std::env::remove_var("MODLAB_TEST_LAB_URL") };
    }
}
