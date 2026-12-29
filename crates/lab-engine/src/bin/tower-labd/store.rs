//! The daemon's own state under `TOWER_LAB_DATA`: `lab.db` (runs, events, files), source files by content hash
//! (`files/<aa>/<sha>.<ext>`) and run outputs (`runs/<id>/`). Times are local wall-clock `YYYY-MM-DDTHH:MM:SS`,
//! the same clock the apps' legacy rows use.

use crate::err::{self, Refusal};
use lab_engine::wire::{Coded, ImportReq, ImportResp, MemSnapshot, Output, Run, RunQuery, RunStatus, Subject};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS runs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  app TEXT NOT NULL,
  actor TEXT NOT NULL,
  subject_entity TEXT,
  subject_row INTEGER,
  subject_label TEXT,
  image_pos INTEGER NOT NULL DEFAULT 0,
  source_sha TEXT NOT NULL,
  tool TEXT NOT NULL,
  engine TEXT NOT NULL,
  recipe TEXT NOT NULL,
  recipe_version TEXT NOT NULL,
  params_json TEXT NOT NULL,
  status TEXT NOT NULL,
  phase_code TEXT,
  phase_args_json TEXT,
  error_code TEXT,
  error_args_json TEXT,
  outputs_json TEXT NOT NULL DEFAULT '[]',
  group_key TEXT,
  from_run INTEGER,
  attempts INTEGER NOT NULL DEFAULT 0,
  legacy_ref TEXT UNIQUE,
  created_at TEXT NOT NULL,
  started_at TEXT,
  finished_at TEXT,
  deleted_at TEXT
);
CREATE INDEX IF NOT EXISTS runs_subject ON runs (app, subject_entity, subject_row);
CREATE INDEX IF NOT EXISTS runs_created ON runs (created_at);
CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY,
  at TEXT NOT NULL,
  kind TEXT NOT NULL,
  engine TEXT,
  run_id INTEGER,
  reason_json TEXT,
  mem_json TEXT
);
CREATE TABLE IF NOT EXISTS files (
  sha TEXT PRIMARY KEY,
  ext TEXT NOT NULL,
  bytes INTEGER NOT NULL,
  created_at TEXT NOT NULL
);
";

const COLS: &str = "id, app, actor, subject_entity, subject_row, subject_label, image_pos, source_sha, tool, engine, recipe, \
    recipe_version, params_json, status, phase_code, phase_args_json, error_code, error_args_json, outputs_json, group_key, \
    from_run, attempts, legacy_ref, created_at, started_at, finished_at, deleted_at";

pub fn now() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// A `since` value (RFC3339 or `YYYY-MM-DD HH:MM:SS` / `…T…`) on the store's clock.
pub fn normalize_since(s: &str) -> Option<String> {
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(t.with_timezone(&chrono::Local).format("%Y-%m-%dT%H:%M:%S").to_string());
    }
    let t = s.trim().replacen(' ', "T", 1);
    chrono::NaiveDateTime::parse_from_str(&t, "%Y-%m-%dT%H:%M:%S").ok().map(|_| t)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn mime_of(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "glb" => "model/gltf-binary",
        "gltf" => "model/gltf+json",
        "obj" => "model/obj",
        "stl" => "model/stl",
        _ => "application/octet-stream",
    }
}

pub fn valid_sha(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn valid_ext(s: &str) -> bool {
    (1..=5).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Exactly one normal path component: no separator, `.`, `..` or empty name.
fn plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    !name.contains('/') && matches!((parts.next(), parts.next()), (Some(std::path::Component::Normal(_)), None))
}

/// Describe a stored output file.
pub fn describe(path: &Path, name: &str, primary: bool) -> anyhow::Result<Output> {
    let bytes = std::fs::read(path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    let dims = image::image_dimensions(path).ok();
    Ok(Output {
        name: name.to_string(),
        mime: mime_of(ext).to_string(),
        sha: sha256_hex(&bytes),
        bytes: bytes.len() as u64,
        width: dims.map(|d| d.0),
        height: dims.map(|d| d.1),
        primary,
    })
}

/// One run row to insert.
pub struct NewRow {
    pub app: String,
    pub actor: String,
    pub subject: Option<Subject>,
    pub image_pos: i64,
    pub source_sha: String,
    pub tool: String,
    pub engine: String,
    pub recipe: String,
    pub recipe_version: String,
    pub params: Value,
    pub status: RunStatus,
    pub phase: Option<Coded>,
    pub group: Option<String>,
    pub from_run: Option<i64>,
}

pub struct Store {
    conn: Mutex<Connection>,
    pub dir: PathBuf,
}

fn coded_of(code: Option<String>, args: Option<String>) -> Option<Coded> {
    code.map(|c| Coded { code: c, args: args.and_then(|a| serde_json::from_str(&a).ok()).unwrap_or_else(|| json!({})) })
}

fn run_of(r: &rusqlite::Row) -> rusqlite::Result<Run> {
    let entity: Option<String> = r.get(3)?;
    let row: Option<i64> = r.get(4)?;
    let subject = match (entity, row) {
        (Some(entity), Some(row)) => Some(Subject { entity, row, label: r.get::<_, Option<String>>(5)?.unwrap_or_default() }),
        _ => None,
    };
    let status: String = r.get(13)?;
    Ok(Run {
        id: r.get(0)?,
        app: r.get(1)?,
        actor: r.get(2)?,
        subject,
        image_pos: r.get(6)?,
        source_sha: r.get(7)?,
        tool: r.get(8)?,
        engine: r.get(9)?,
        recipe: r.get(10)?,
        recipe_version: r.get(11)?,
        params: serde_json::from_str(&r.get::<_, String>(12)?).unwrap_or(Value::Null),
        status: RunStatus::parse(&status).unwrap_or(RunStatus::Error),
        phase: coded_of(r.get(14)?, r.get(15)?),
        error: coded_of(r.get(16)?, r.get(17)?),
        outputs: serde_json::from_str(&r.get::<_, String>(18)?).unwrap_or_default(),
        group: r.get(19)?,
        from_run: r.get(20)?,
        attempts: r.get(21)?,
        legacy_ref: r.get(22)?,
        created_at: r.get(23)?,
        started_at: r.get(24)?,
        finished_at: r.get(25)?,
        deleted_at: r.get(26)?,
        readonly: false,
    })
}

fn args_json(c: Option<&Coded>) -> (Option<&str>, Option<String>) {
    (c.map(|c| c.code.as_str()), c.map(|c| c.args.to_string()))
}

impl Store {
    pub fn open(dir: &Path) -> anyhow::Result<Store> {
        std::fs::create_dir_all(dir.join("files"))?;
        // uploads a dead daemon was receiving
        for e in std::fs::read_dir(dir.join("files"))?.flatten() {
            if e.file_name().to_string_lossy().starts_with(".upload-") {
                let _ = std::fs::remove_file(e.path());
            }
        }
        std::fs::create_dir_all(dir.join("runs"))?;
        let conn = Connection::open(dir.join("lab.db"))?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Store { conn: Mutex::new(conn), dir: dir.to_path_buf() })
    }

    fn with<T>(&self, f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
        let mut c = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut c)
    }

    // ── files ──

    pub fn file_path(&self, sha: &str, ext: &str) -> PathBuf {
        self.dir.join("files").join(&sha[..2]).join(format!("{sha}.{ext}"))
    }

    pub fn file_ext(&self, sha: &str) -> rusqlite::Result<Option<String>> {
        self.with(|c| c.query_row("SELECT ext FROM files WHERE sha = ?", [sha], |r| r.get(0)).optional())
    }

    /// Where an upload lands while it streams in (same filesystem as `files/`, so adopting it is a rename).
    pub fn upload_path(&self) -> PathBuf {
        self.dir.join("files").join(format!(".upload-{:016x}.part", rand::random::<u64>()))
    }

    /// Move a received upload (`got` = the sha256 of its `len` bytes) under its sha. Idempotent; the temp file is
    /// gone afterwards either way.
    pub fn adopt_file(&self, sha: &str, ext: &str, tmp: &Path, got: &str, len: u64) -> Result<(), Refusal> {
        let res = self.adopt(sha, ext, tmp, got, len);
        let _ = std::fs::remove_file(tmp);
        res
    }

    fn adopt(&self, sha: &str, ext: &str, tmp: &Path, got: &str, len: u64) -> Result<(), Refusal> {
        if got != sha {
            return Err(Refusal::bad(err::file_missing(sha), format!("body sha256 is {got}")));
        }
        if self.file_ext(sha)?.is_some() {
            return Ok(());
        }
        let path = self.file_path(sha, ext);
        std::fs::create_dir_all(path.parent().expect("files/<aa>")).map_err(Refusal::internal)?;
        std::fs::rename(tmp, &path).map_err(Refusal::internal)?;
        self.with(|c| c.execute("INSERT OR IGNORE INTO files (sha, ext, bytes, created_at) VALUES (?, ?, ?, ?)", params![sha, ext, len as i64, now()]))?;
        Ok(())
    }

    pub fn run_dir(&self, id: i64) -> PathBuf {
        self.dir.join("runs").join(id.to_string())
    }

    // ── runs ──

    /// Insert rows in one transaction; returns their ids in order.
    pub fn insert(&self, rows: &[NewRow]) -> rusqlite::Result<Vec<i64>> {
        self.with(|c| {
            let tx = c.transaction()?;
            let ts = now();
            let mut ids = Vec::with_capacity(rows.len());
            for r in rows {
                let (pc, pa) = args_json(r.phase.as_ref());
                let s = r.subject.as_ref();
                let done = matches!(r.status, RunStatus::Done);
                tx.execute(
                    "INSERT INTO runs (app, actor, subject_entity, subject_row, subject_label, image_pos, source_sha, tool, engine, recipe, \
                     recipe_version, params_json, status, phase_code, phase_args_json, group_key, from_run, created_at, started_at, finished_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?19)",
                    params![
                        r.app,
                        r.actor,
                        s.map(|s| &s.entity),
                        s.map(|s| s.row),
                        s.map(|s| &s.label),
                        r.image_pos,
                        r.source_sha,
                        r.tool,
                        r.engine,
                        r.recipe,
                        r.recipe_version,
                        r.params.to_string(),
                        r.status.as_str(),
                        pc,
                        pa,
                        r.group,
                        r.from_run,
                        ts,
                        done.then_some(&ts),
                    ],
                )?;
                ids.push(tx.last_insert_rowid());
            }
            tx.commit()?;
            Ok(ids)
        })
    }

    pub fn get(&self, id: i64) -> rusqlite::Result<Option<Run>> {
        self.with(|c| c.query_row(&format!("SELECT {COLS} FROM runs WHERE id = ?"), [id], run_of).optional())
    }

    pub fn list(&self, q: &RunQuery) -> rusqlite::Result<Vec<Run>> {
        let mut sql = format!("SELECT {COLS} FROM runs WHERE 1 = 1");
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        let mut put = |cond: &str, v: rusqlite::types::Value| {
            sql.push_str(cond);
            args.push(v);
        };
        if let Some(v) = &q.app {
            put(" AND app = ?", v.clone().into());
        }
        if let Some(v) = &q.entity {
            put(" AND subject_entity = ?", v.clone().into());
        }
        if let Some(v) = q.row {
            put(" AND subject_row = ?", v.into());
        }
        if let Some(v) = &q.status {
            put(" AND status = ?", v.clone().into());
        }
        if let Some(v) = &q.group {
            put(" AND group_key = ?", v.clone().into());
        }
        if let Some(v) = q.since.as_deref().and_then(normalize_since) {
            put(" AND max(created_at, COALESCE(finished_at, created_at)) >= ?", v.into());
        }
        if !q.deleted {
            sql.push_str(" AND deleted_at IS NULL");
        }
        sql.push_str(" ORDER BY id DESC LIMIT ?");
        args.push(q.limit.unwrap_or(100).clamp(1, 5000).into());
        self.with(|c| c.prepare(&sql)?.query_map(rusqlite::params_from_iter(args), run_of)?.collect())
    }

    /// Runs waiting or running ahead of (and including) `id`.
    pub fn position(&self, id: i64) -> rusqlite::Result<i64> {
        self.with(|c| c.query_row("SELECT COUNT(*) FROM runs WHERE status IN ('pending','running') AND id <= ?", [id], |r| r.get(0)))
    }

    pub fn next_pending(&self) -> rusqlite::Result<Option<Run>> {
        self.with(|c| c.query_row(&format!("SELECT {COLS} FROM runs WHERE status = 'pending' ORDER BY id LIMIT 1"), [], run_of).optional())
    }

    pub fn count(&self, status: RunStatus) -> rusqlite::Result<i64> {
        self.with(|c| c.query_row("SELECT COUNT(*) FROM runs WHERE status = ?", [status.as_str()], |r| r.get(0)))
    }

    pub fn status_of(&self, id: i64) -> Option<RunStatus> {
        self.with(|c| c.query_row("SELECT status FROM runs WHERE id = ?", [id], |r| r.get::<_, String>(0)).optional())
            .ok()
            .flatten()
            .and_then(|s| RunStatus::parse(&s))
    }

    pub fn set_phase(&self, id: i64, phase: Option<&Coded>) -> rusqlite::Result<()> {
        let (pc, pa) = args_json(phase);
        self.with(|c| c.execute("UPDATE runs SET phase_code = ?, phase_args_json = ? WHERE id = ?", params![pc, pa, id]))?;
        Ok(())
    }

    /// Every pending run but `keep` (the one being admitted) gets `phase`; with None each gets `queued {pos}`.
    pub fn set_pending_phases(&self, phase: Option<&Coded>, keep: Option<i64>) -> rusqlite::Result<()> {
        self.with(|c| {
            let tx = c.transaction()?;
            let ids: Vec<i64> = tx.prepare("SELECT id FROM runs WHERE status = 'pending' ORDER BY id")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            let running: i64 = tx.query_row("SELECT COUNT(*) FROM runs WHERE status = 'running'", [], |r| r.get(0))?;
            for (i, id) in ids.iter().enumerate().filter(|(_, id)| Some(**id) != keep) {
                let p = phase.cloned().unwrap_or_else(|| err::queued(running + i as i64 + 1));
                tx.execute("UPDATE runs SET phase_code = ?, phase_args_json = ? WHERE id = ?", params![p.code, p.args.to_string(), id])?;
            }
            tx.commit()
        })
    }

    /// pending → running. False when the run left `pending` meanwhile (cancelled).
    pub fn mark_running(&self, id: i64, phase: &Coded) -> rusqlite::Result<bool> {
        let n = self.with(|c| {
            c.execute(
                "UPDATE runs SET status = 'running', started_at = ?, phase_code = ?, phase_args_json = ? WHERE id = ? AND status = 'pending'",
                params![now(), phase.code, phase.args.to_string(), id],
            )
        })?;
        Ok(n == 1)
    }

    pub fn finish_done(&self, id: i64, outputs: &[Output]) -> rusqlite::Result<bool> {
        let n = self.with(|c| {
            c.execute(
                "UPDATE runs SET status = 'done', phase_code = NULL, phase_args_json = NULL, error_code = NULL, error_args_json = NULL, \
                 outputs_json = ?, finished_at = ? WHERE id = ? AND status = 'running'",
                params![serde_json::to_string(outputs).unwrap_or_else(|_| "[]".into()), now(), id],
            )
        })?;
        Ok(n == 1)
    }

    /// pending/running → error. False when the run had already left those states.
    pub fn fail(&self, id: i64, e: &Coded) -> rusqlite::Result<bool> {
        let n = self.with(|c| {
            c.execute(
                "UPDATE runs SET status = 'error', error_code = ?, error_args_json = ?, phase_code = NULL, phase_args_json = NULL, finished_at = ? \
                 WHERE id = ? AND status IN ('pending','running')",
                params![e.code, e.args.to_string(), now(), id],
            )
        })?;
        Ok(n == 1)
    }

    /// running → pending for one fresh attempt; the second failure of a run is final.
    pub fn retry_or_fail(&self, id: i64, e: &Coded) -> rusqlite::Result<bool> {
        let attempts: i64 = self.with(|c| c.query_row("SELECT attempts FROM runs WHERE id = ?", [id], |r| r.get(0)))?;
        if attempts >= 1 {
            self.fail(id, e)?;
            return Ok(false);
        }
        self.with(|c| c.execute("UPDATE runs SET status = 'pending', attempts = attempts + 1, started_at = NULL WHERE id = ? AND status = 'running'", [id]))?;
        Ok(true)
    }

    /// pending/running → cancelled; returns the status before (None = no such run).
    pub fn cancel(&self, id: i64) -> rusqlite::Result<Option<RunStatus>> {
        self.with(|c| {
            let tx = c.transaction()?;
            let st: Option<String> = tx.query_row("SELECT status FROM runs WHERE id = ?", [id], |r| r.get(0)).optional()?;
            let Some(st) = st.and_then(|s| RunStatus::parse(&s)) else { return Ok(None) };
            if matches!(st, RunStatus::Pending | RunStatus::Running) {
                tx.execute(
                    "UPDATE runs SET status = 'cancelled', error_code = 'cancelled', error_args_json = '{}', phase_code = NULL, phase_args_json = NULL, \
                     finished_at = ? WHERE id = ?",
                    params![now(), id],
                )?;
            }
            tx.commit()?;
            Ok(Some(st))
        })
    }

    /// Soft delete; runs deleted more than 7 days ago are purged for good (row + output folder).
    pub fn soft_delete(&self, id: i64) -> rusqlite::Result<bool> {
        let cutoff = (chrono::Local::now() - chrono::Duration::days(7)).format("%Y-%m-%dT%H:%M:%S").to_string();
        let (n, old) = self.with(|c| {
            let tx = c.transaction()?;
            let n = tx.execute("UPDATE runs SET deleted_at = ? WHERE id = ? AND deleted_at IS NULL", params![now(), id])?;
            let old: Vec<i64> = tx.prepare("SELECT id FROM runs WHERE deleted_at < ?")?.query_map([&cutoff], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            tx.execute("DELETE FROM runs WHERE deleted_at < ?", [&cutoff])?;
            tx.commit()?;
            Ok((n, old))
        })?;
        for id in old {
            let _ = std::fs::remove_dir_all(self.run_dir(id));
        }
        Ok(n == 1)
    }

    pub fn restore(&self, id: i64) -> rusqlite::Result<bool> {
        Ok(self.with(|c| c.execute("UPDATE runs SET deleted_at = NULL WHERE id = ?", [id]))? == 1)
    }

    pub fn set_outputs(&self, id: i64, outputs: &[Output]) -> rusqlite::Result<()> {
        self.with(|c| c.execute("UPDATE runs SET outputs_json = ? WHERE id = ?", params![serde_json::to_string(outputs).unwrap_or_default(), id]))?;
        Ok(())
    }

    /// Runs a dead daemon left `running` get one fresh attempt (or fail when they already had one).
    pub fn startup_reset(&self) -> rusqlite::Result<usize> {
        let ids: Vec<i64> = self.with(|c| c.prepare("SELECT id FROM runs WHERE status = 'running'")?.query_map([], |r| r.get(0))?.collect())?;
        for &id in &ids {
            self.retry_or_fail(id, &err::engine_crashed("tower-labd restarted"))?;
        }
        Ok(ids.len())
    }

    pub fn event(&self, kind: &str, engine: Option<&str>, run: Option<i64>, reason: Option<&Coded>, mem: Option<&MemSnapshot>) {
        let r = reason.map(|c| json!(c).to_string());
        let m = mem.map(|m| json!(m).to_string());
        let res = self.with(|c| c.execute("INSERT INTO events (at, kind, engine, run_id, reason_json, mem_json) VALUES (?, ?, ?, ?, ?, ?)", params![now(), kind, engine, run, r, m]));
        if let Err(e) = res {
            eprintln!("tower-labd: event {kind}: {e}");
        }
    }

    /// Legacy rows of an app's old lab table, idempotent on `legacy_ref`. Output bytes must be stored first.
    /// A row whose outputs are still missing (an earlier import failed while linking them) is linked again.
    pub fn import(&self, req: &ImportReq) -> Result<ImportResp, Refusal> {
        let mut todo = Vec::new();
        let mut repair = Vec::new();
        let mut skipped = 0;
        for r in &req.runs {
            if !matches!(r.status, RunStatus::Done | RunStatus::Error | RunStatus::Cancelled) {
                return Err(Refusal::bad(err::engine_failed("legacy runs are finished"), format!("{}: status {}", r.legacy_ref, r.status.as_str())));
            }
            for o in &r.outputs {
                if !plain_name(&o.name) {
                    return Err(Refusal::bad(err::engine_failed("output name is not a plain file name"), format!("{}: output {:?}", r.legacy_ref, o.name)));
                }
                if self.file_ext(&o.sha)?.is_none() {
                    return Err(Refusal::bad(err::file_missing(&o.sha), format!("{}: output {} not stored", r.legacy_ref, o.name)));
                }
            }
            let existing: Option<(i64, String)> =
                self.with(|c| c.query_row("SELECT id, outputs_json FROM runs WHERE legacy_ref = ?", [&r.legacy_ref], |x| Ok((x.get(0)?, x.get(1)?))).optional())?;
            match existing {
                Some((id, outs)) if outs == "[]" && !r.outputs.is_empty() => repair.push((id, r)),
                Some(_) => skipped += 1,
                None => todo.push(r),
            }
        }
        let ids = self.with(|c| {
            let tx = c.transaction()?;
            let mut ids = Vec::with_capacity(todo.len());
            for r in &todo {
                let s = r.subject.as_ref();
                let (ec, ea) = match &r.error {
                    Some(m) => (Some("engine_failed"), Some(json!({ "message": m }).to_string())),
                    None => (None, None),
                };
                tx.execute(
                    "INSERT INTO runs (app, actor, subject_entity, subject_row, subject_label, image_pos, source_sha, tool, engine, recipe, \
                     recipe_version, params_json, status, error_code, error_args_json, group_key, attempts, legacy_ref, created_at, started_at, \
                     finished_at, deleted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, 'legacy', ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
                    params![
                        r.app,
                        r.actor,
                        s.map(|s| &s.entity),
                        s.map(|s| s.row),
                        s.map(|s| &s.label),
                        r.image_pos,
                        r.source_sha,
                        r.tool,
                        r.engine,
                        r.params.to_string(),
                        r.status.as_str(),
                        ec,
                        ea,
                        r.group,
                        r.attempts,
                        r.legacy_ref,
                        r.created_at,
                        r.started_at,
                        r.finished_at,
                        r.deleted_at,
                    ],
                )?;
                ids.push(tx.last_insert_rowid());
            }
            for r in &todo {
                if let Some(f) = &r.from_run_ref {
                    tx.execute("UPDATE runs SET from_run = (SELECT id FROM runs WHERE legacy_ref = ?1) WHERE legacy_ref = ?2", params![f, r.legacy_ref])?;
                }
            }
            tx.commit()?;
            Ok(ids)
        })?;
        for (id, r) in ids.iter().copied().zip(todo).chain(repair.iter().copied()) {
            let dir = self.run_dir(id);
            std::fs::create_dir_all(&dir).map_err(Refusal::internal)?;
            let mut outs = Vec::with_capacity(r.outputs.len());
            for o in &r.outputs {
                let ext = self.file_ext(&o.sha)?.unwrap_or_else(|| o.ext.clone());
                let src = self.file_path(&o.sha, &ext);
                let dst = dir.join(&o.name);
                if !dst.exists() && std::fs::hard_link(&src, &dst).is_err() {
                    std::fs::copy(&src, &dst).map_err(Refusal::internal)?;
                }
                outs.push(describe(&dst, &o.name, o.primary)?);
            }
            self.set_outputs(id, &outs)?;
        }
        Ok(ImportResp { imported: (ids.len() + repair.len()) as i64, skipped })
    }
}
