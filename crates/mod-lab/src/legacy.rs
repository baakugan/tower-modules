//! The one-shot import of the old per-app run table into the machine-wide lab engine (ADR 0066).
//!
//! Until 2026-12 every app ran its own lab worker over its own `lab_runs` table, with output pictures under
//! `<data>/lab/runs/<run_id>/`. At startup, if that table still exists, every row — soft-deleted ones too —
//! and every file of its run folder go to labd's `POST /import` with `legacy_ref = "<app>:<run_id>"`
//! (idempotent: a ref labd already holds is skipped). Only a full acknowledgement drops `lab_runs` +
//! `lab_state` and removes the run folders; on any failure everything stays and the next start retries.
//!
//! This file is the one place the old product-shaped columns (`artikel_no`, `product_id`) may be named.

use anyhow::{Context, Result};
use lab_engine::client::LabClient;
use lab_engine::wire::{ImportOutput, ImportReq, ImportResp, ImportRun, RunStatus, Subject};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower_core::schema::registry;
use tower_core::{Db, Migration};

use crate::{LabInstance, lab_err, subjects};

/// The old table's migrations, verbatim. They stay registered because existing DBs record them; a fresh DB
/// gets an empty table that the import drops on the next start.
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        name: "001_lab_runs",
        sql: "CREATE TABLE lab_runs (
  run_id INTEGER PRIMARY KEY,
  artikel_no INTEGER NOT NULL,
  product_id INTEGER NOT NULL,
  mode TEXT NOT NULL,
  params_json TEXT NOT NULL DEFAULT '{}',
  source_sha TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending',
  phase TEXT,
  error TEXT,
  output_path TEXT,
  actor TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL,
  started_at TEXT,
  finished_at TEXT
);
CREATE INDEX ix_lab_runs_status ON lab_runs(status);
CREATE INDEX ix_lab_runs_artikel ON lab_runs(artikel_no);
CREATE TABLE lab_state (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);",
    },
    Migration { name: "002_lab_runs_deleted", sql: "ALTER TABLE lab_runs ADD COLUMN deleted_at TEXT;" },
    Migration {
        name: "003_lab_tools",
        sql: "ALTER TABLE lab_runs RENAME COLUMN mode TO tool;
UPDATE lab_runs SET tool = 'freisteller' WHERE tool = 'nobg';
UPDATE lab_runs SET tool = 'bearbeiten' WHERE tool = 'edit';
UPDATE lab_runs SET tool = 'umfaerben' WHERE tool = 'color';",
    },
    Migration {
        name: "004_lab_subject",
        sql: "ALTER TABLE lab_runs ADD COLUMN subject_entity TEXT NOT NULL DEFAULT 'products';
ALTER TABLE lab_runs ADD COLUMN subject_id INTEGER;
UPDATE lab_runs SET subject_id = product_id;",
    },
    Migration { name: "005_lab_outputs", sql: "ALTER TABLE lab_runs ADD COLUMN outputs_json TEXT;" },
];

/// The tool id of an old row: migration 003 renamed the three first mode names, the mapping here holds for any
/// row that still carries one.
fn tool_of(tool: &str) -> &str {
    match tool {
        "nobg" => "freisteller",
        "edit" => "bearbeiten",
        "color" => "umfaerben",
        t => t,
    }
}

/// The engine the old worker used for a tool (it recorded none for flips and factorize runs).
fn engine_of(tool: &str, params: &Value) -> String {
    match tool {
        "flip" => "flip".into(),
        "factorize" => "factorize-blender".into(),
        _ => params["engine"].as_str().unwrap_or("flux3-klein").into(),
    }
}

/// A queued or running row of the old worker can never finish: it imports as cancelled.
fn status_of(s: &str) -> RunStatus {
    match s {
        "done" => RunStatus::Done,
        "error" => RunStatus::Error,
        _ => RunStatus::Cancelled,
    }
}

/// The old run folder of `run_id`.
fn run_dir(data: &Path, run_id: i64) -> PathBuf {
    data.join("lab").join("runs").join(run_id.to_string())
}

struct Row {
    run_id: i64,
    tool: String,
    params: Value,
    source_sha: String,
    status: String,
    error: Option<String>,
    output_path: Option<String>,
    actor: String,
    attempts: i64,
    created_at: String,
    started_at: Option<String>,
    finished_at: Option<String>,
    deleted_at: Option<String>,
    subject_entity: String,
    subject_id: Option<i64>,
}

fn has_table(db: &Db) -> Result<bool> {
    db.read(|c| Ok(c.query_row("SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'lab_runs'", [], |r| r.get(0))?))
}

fn rows(db: &Db) -> Result<Vec<Row>> {
    db.read(|c| {
        let mut s = c.prepare(
            "SELECT run_id, tool, params_json, source_sha, status, error, output_path, actor, attempts, created_at, started_at, finished_at, \
             deleted_at, subject_entity, subject_id FROM lab_runs ORDER BY run_id",
        )?;
        let v = s
            .query_map([], |r| {
                let p: String = r.get(2)?;
                Ok(Row {
                    run_id: r.get(0)?,
                    tool: r.get(1)?,
                    params: serde_json::from_str(&p).unwrap_or(Value::Null),
                    source_sha: r.get(3)?,
                    status: r.get(4)?,
                    error: r.get(5)?,
                    output_path: r.get(6)?,
                    actor: r.get(7)?,
                    attempts: r.get(8)?,
                    created_at: r.get(9)?,
                    started_at: r.get(10)?,
                    finished_at: r.get(11)?,
                    deleted_at: r.get(12)?,
                    subject_entity: r.get(13)?,
                    subject_id: r.get(14)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v)
    })
}

/// The subject of an old row: a row of a registered entity (label as it reads today, or `<Singular> #<id>`
/// when the row is gone), `None` for an upload run.
fn subject_of(db: &Db, r: &Row) -> Result<Option<Subject>> {
    let Some(row) = r.subject_id.filter(|id| *id > 0) else { return Ok(None) };
    let Some(e) = registry().get(&r.subject_entity) else { return Ok(None) };
    let label = db.read(|c| subjects::label(c, &e, row))?.unwrap_or_else(|| format!("{} #{row}", e.singular));
    Ok(Some(Subject { entity: e.key.clone(), row, label }))
}

/// Every file of the run's folder (the primary = the old `output_path`), hashed and handed to labd.
async fn outputs(lab: &LabClient, data: &Path, r: &Row) -> Result<Vec<ImportOutput>> {
    let dir = run_dir(data, r.run_id);
    let primary = r.output_path.as_deref().and_then(|p| Path::new(p).file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "out.png".into());
    let Ok(mut rd) = tokio::fs::read_dir(&dir).await else { return Ok(Vec::new()) };
    let mut out = Vec::new();
    while let Some(ent) = rd.next_entry().await? {
        if !ent.file_type().await?.is_file() {
            continue;
        }
        let name = ent.file_name().to_string_lossy().into_owned();
        if name == "job.json" {
            continue;
        }
        let bytes = tokio::fs::read(ent.path()).await.with_context(|| format!("read {}", ent.path().display()))?;
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_else(|| "bin".into());
        if !lab.has_file(&sha).await.map_err(lab_err)? {
            lab.put_file(&sha, &ext, bytes).await.map_err(lab_err)?;
        }
        out.push(ImportOutput { primary: name == primary, name, sha, ext });
    }
    out.sort_by(|a, b| b.primary.cmp(&a.primary).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

fn drop_old(db: &Db, data: &Path) -> Result<()> {
    db.write(|c| Ok(c.execute_batch("DROP TABLE lab_runs; DROP TABLE lab_state;")?))?;
    let dir = data.join("lab").join("runs");
    if dir.is_dir() {
        std::fs::remove_dir_all(&dir).with_context(|| format!("remove {}", dir.display()))?;
    }
    Ok(())
}

/// Import the old table of `app` into labd. `None` = nothing left to import (no table).
pub async fn import(db: &Db, data: &Path, app: &str, lab: &LabClient) -> Result<Option<ImportResp>> {
    if !has_table(db)? {
        return Ok(None);
    }
    let rows = rows(db)?;
    if rows.is_empty() {
        drop_old(db, data)?;
        return Ok(Some(ImportResp { imported: 0, skipped: 0 }));
    }
    let mut runs = Vec::with_capacity(rows.len());
    for r in &rows {
        let tool = tool_of(&r.tool);
        runs.push(ImportRun {
            legacy_ref: format!("{app}:{}", r.run_id),
            app: app.to_string(),
            actor: r.actor.clone(),
            subject: subject_of(db, r)?,
            image_pos: r.params["image"].as_i64().unwrap_or(0),
            source_sha: r.source_sha.clone(),
            tool: tool.to_string(),
            engine: engine_of(tool, &r.params),
            status: status_of(&r.status),
            error: r.error.clone(),
            outputs: outputs(lab, data, r).await?,
            group: r.params["group"].as_str().map(String::from),
            from_run_ref: r.params["from_run"].as_i64().map(|f| format!("{app}:{f}")),
            attempts: r.attempts,
            created_at: r.created_at.clone(),
            started_at: r.started_at.clone(),
            finished_at: r.finished_at.clone(),
            deleted_at: r.deleted_at.clone(),
            params: r.params.clone(),
        });
    }
    let resp = lab.import(&ImportReq { runs }).await.map_err(lab_err)?;
    let acked = resp.imported + resp.skipped;
    anyhow::ensure!(acked == rows.len() as i64, "labd acknowledged {acked} of {} legacy runs — keeping the old table", rows.len());
    drop_old(db, data)?;
    Ok(Some(resp))
}

/// Run [`import`] once, on its own thread, right after the server mounts the module.
pub fn start(db: Arc<Db>, data: PathBuf, inst: LabInstance) {
    let spawned = std::thread::Builder::new().name("lab-legacy-import".into()).spawn(move || {
        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(e) => return tracing::warn!("lab: legacy import not started: {e}"),
        };
        match rt.block_on(import(&db, &data, inst.app, &inst.client())) {
            Ok(Some(r)) => tracing::info!("lab: legacy runs imported into the lab engine ({} new, {} already there); old table dropped", r.imported, r.skipped),
            Ok(None) => {}
            Err(e) => tracing::warn!("lab: legacy import failed, old runs kept for the next start: {e:#}"),
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("lab: legacy import not started: {e}");
    }
}

#[cfg(all(test, feature = "web"))]
mod tests {
    use super::*;
    use crate::testkit::{self, Fixture};
    use axum::extract::{Path as AxPath, State};
    use axum::routing::{head, post};
    use axum::{Json, Router};
    use std::sync::Mutex;

    /// A fake labd: `/files/{sha}` HEAD + PUT and `/import`, recording what it got. `short` = acknowledge
    /// one run less than sent.
    #[derive(Default)]
    struct Fake {
        files: Mutex<Vec<String>>,
        import: Mutex<Option<ImportReq>>,
        short: bool,
    }

    async fn serve_fake(fake: Arc<Fake>) -> (String, impl Future<Output = ()>) {
        async fn has(State(f): State<Arc<Fake>>, AxPath(sha): AxPath<String>) -> axum::http::StatusCode {
            if f.files.lock().unwrap().contains(&sha) { axum::http::StatusCode::OK } else { axum::http::StatusCode::NOT_FOUND }
        }
        async fn put(State(f): State<Arc<Fake>>, AxPath(sha): AxPath<String>, body: axum::body::Bytes) -> axum::http::StatusCode {
            assert_eq!(format!("{:x}", Sha256::digest(&body)), sha, "the bytes match their sha");
            f.files.lock().unwrap().push(sha);
            axum::http::StatusCode::OK
        }
        async fn imp(State(f): State<Arc<Fake>>, Json(req): Json<ImportReq>) -> Json<ImportResp> {
            let n = req.runs.len() as i64 - i64::from(f.short);
            *f.import.lock().unwrap() = Some(req);
            Json(ImportResp { imported: n, skipped: 0 })
        }
        let app = Router::new().route("/files/{sha}", head(has).put(put)).route("/import", post(imp)).with_state(fake);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        (url, async move { axum::serve(l, app).await.unwrap() })
    }

    /// Old rows: a done run on a gadget with its output, a soft-deleted chained one, an upload run and a
    /// queued row the old worker left behind.
    fn seed(t: &Fixture, g: i64) {
        t.db.write(|c| {
            let ins = "INSERT INTO lab_runs (run_id, artikel_no, product_id, tool, params_json, source_sha, status, error, output_path, actor, attempts, created_at, finished_at, deleted_at, subject_entity, subject_id) \
                       VALUES (?, 0, ?, ?, ?, 'src', ?, ?, ?, 'philip', 1, '2026-11-20T10:00:00', NULL, ?, ?, ?)";
            let p = |id: i64| run_dir(&t.dir, id).join("out.png").display().to_string();
            c.execute(ins, rusqlite::params![1, g, "freisteller", r#"{"image":1,"engine":"flux3-klein"}"#, "done", None::<String>, p(1), None::<String>, "gadgets", g])?;
            c.execute(ins, rusqlite::params![2, g, "flip", r#"{"from_run":1,"group":"g1"}"#, "done", None::<String>, p(2), Some("2026-12-01T00:00:00"), "gadgets", g])?;
            c.execute(ins, rusqlite::params![3, 0, "factorize", "{}", "error", Some("Blender failed"), None::<String>, None::<String>, "upload", 0])?;
            c.execute(ins, rusqlite::params![4, g, "color", "{}", "pending", None::<String>, None::<String>, None::<String>, "gadgets", g])?;
            Ok(())
        })
        .unwrap();
        for (id, files) in [(1, vec!["out.png"]), (2, vec!["out.png"]), (3, vec!["sheet.png", "frame_0.png", "job.json"])] {
            let d = run_dir(&t.dir, id);
            std::fs::create_dir_all(&d).unwrap();
            for f in files {
                std::fs::write(d.join(f), testkit::png(format!("{id}{f}").as_bytes())).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn legacy_rows_and_outputs_import_then_the_table_goes() {
        let t = Fixture::new("legacy-ok");
        let g = t.gadget("Lamp", &[b"a"]);
        seed(&t, g);
        let fake = Arc::new(Fake::default());
        let (url, server) = serve_fake(fake.clone()).await;
        let run = async {
            let r = import(&t.db, &t.dir, testkit::APP, &LabClient::new(&url)).await.unwrap().unwrap();
            assert_eq!(r.imported, 4);
        };
        tokio::select! { _ = server => unreachable!(), _ = run => {} }

        let req = fake.import.lock().unwrap().take().unwrap();
        let refs: Vec<&str> = req.runs.iter().map(|r| r.legacy_ref.as_str()).collect();
        assert_eq!(refs, ["app-a:1", "app-a:2", "app-a:3", "app-a:4"], "every row, the soft-deleted one too");
        let r1 = &req.runs[0];
        assert_eq!(r1.subject.as_ref().map(|s| (s.entity.as_str(), s.row, s.label.as_str())), Some(("gadgets", g, "Lamp")));
        assert_eq!((r1.image_pos, r1.engine.as_str(), r1.status), (1, "flux3-klein", RunStatus::Done));
        assert_eq!(r1.outputs.len(), 1);
        assert!(r1.outputs[0].primary && r1.outputs[0].name == "out.png");
        let r2 = &req.runs[1];
        assert_eq!((r2.from_run_ref.as_deref(), r2.group.as_deref(), r2.engine.as_str()), (Some("app-a:1"), Some("g1"), "flip"));
        assert!(r2.deleted_at.is_some());
        let r3 = &req.runs[2];
        assert!(r3.subject.is_none(), "an upload run has no subject");
        assert_eq!((r3.status, r3.error.as_deref(), r3.engine.as_str()), (RunStatus::Error, Some("Blender failed"), "factorize-blender"));
        assert_eq!(r3.outputs.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), ["frame_0.png", "sheet.png"], "job.json stays behind");
        assert_eq!(req.runs[3].status, RunStatus::Cancelled, "a queued row of the old worker cannot finish");
        assert_eq!(req.runs[3].tool, "umfaerben", "a legacy mode name imports as its tool id");
        assert_eq!(fake.files.lock().unwrap().len(), 4, "every output file went to labd once");

        assert!(!has_table(&t.db).unwrap(), "lab_runs is dropped after the full ack");
        assert!(!t.dir.join("lab").join("runs").exists(), "the old run folders are removed");
        assert!(import(&t.db, &t.dir, testkit::APP, &LabClient::new(&url)).await.unwrap().is_none(), "nothing left on the next start");
    }

    #[tokio::test]
    async fn a_partial_ack_or_no_labd_keeps_everything() {
        let t = Fixture::new("legacy-keep");
        let g = t.gadget("Lamp", &[b"a"]);
        seed(&t, g);
        let fake = Arc::new(Fake { short: true, ..Default::default() });
        let (url, server) = serve_fake(fake).await;
        let run = async { import(&t.db, &t.dir, testkit::APP, &LabClient::new(&url)).await.unwrap_err() };
        let e = tokio::select! { _ = server => unreachable!(), e = run => e };
        assert!(e.to_string().contains("acknowledged 3 of 4"), "{e}");
        assert!(has_table(&t.db).unwrap() && run_dir(&t.dir, 1).join("out.png").exists());

        // nothing listening: the import fails, nothing is dropped
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = format!("http://{}", l.local_addr().unwrap());
        drop(l);
        assert!(import(&t.db, &t.dir, testkit::APP, &LabClient::new(&dead)).await.is_err());
        assert_eq!(rows(&t.db).unwrap().len(), 4);
    }

    #[tokio::test]
    async fn an_empty_old_table_is_dropped_without_labd() {
        let t = Fixture::new("legacy-empty");
        let dead = LabClient::new("http://127.0.0.1:9");
        assert_eq!(import(&t.db, &t.dir, testkit::APP, &dead).await.unwrap(), Some(ImportResp { imported: 0, skipped: 0 }));
        assert!(!has_table(&t.db).unwrap());
    }
}
