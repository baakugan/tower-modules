//! Building labd requests from this app's data — shared by the HTTP routes and the MCP tools.
//!
//! A new run (or a flip) names its sources as positions on a subject row, an uploaded file of the app's
//! store, or a finished run (Nachbessern / chained flips). [`sources`] turns that into the wire subject +
//! source pictures; [`ensure_files`] hands any picture labd does not hold yet to `PUT /files/{sha}`.

use anyhow::Result;
use lab_engine::client::LabClient;
use lab_engine::wire::{Created, NewRun, Run, RunList, RunQuery, SourceImage, Subject, TransformReq};
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};
use std::path::Path;
use tower_core::Db;
use tower_files::Store;

use crate::{Caller, CodedError, LabInstance, RunOut, apply, lab_err, subjects};

/// Where a run's pictures come from.
#[derive(Debug, Clone, Default)]
pub struct Sources {
    /// A subject row of this app.
    pub subject: Option<(String, i64)>,
    /// Picture positions on the subject (empty = the cover).
    pub images: Vec<i64>,
    /// A file of the app's store by sha (an upload); the run then has no subject.
    pub upload: Option<String>,
    /// A finished run whose output is the source.
    pub from_run: Option<i64>,
}

/// The wire subject + source pictures of `src`. `from_subject` = the subject of `src.from_run` (see [`own_run`]).
/// A subject the caller may not see answers `subject_gone`.
pub fn sources(db: &Db, who: Caller, src: &Sources, from_subject: Option<Subject>) -> Result<(Option<Subject>, Vec<SourceImage>)> {
    if src.from_run.is_some() {
        if src.images.len() > 1 || src.upload.is_some() {
            return Err(CodedError::bare("multi_not_allowed"));
        }
        if let Some(s) = &from_subject {
            db.read(|c| who.gate(c, &s.entity))?;
        }
        return Ok((from_subject, Vec::new()));
    }
    if let Some(sha) = &src.upload {
        let ext: String = db
            .read(|c| Ok(c.query_row("SELECT ext FROM files WHERE sha256 = ?", [sha], |r| r.get(0)).optional()?))?
            .ok_or_else(|| CodedError::err("file_missing", json!({"sha": sha})))?;
        return Ok((None, vec![SourceImage { pos: 0, sha: sha.clone(), ext }]));
    }
    let (ekey, row) = src.subject.as_ref().ok_or_else(|| CodedError::bare("upload_required"))?;
    let r = subjects::resolve(db, who, ekey, *row)?;
    if r.images.is_empty() {
        return Err(CodedError::bare("images_empty"));
    }
    let positions = if src.images.is_empty() { vec![0] } else { src.images.clone() };
    let mut seen = std::collections::HashSet::new();
    let mut images = Vec::with_capacity(positions.len());
    for p in positions {
        if !seen.insert(p) {
            return Err(CodedError::bare("image_duplicate"));
        }
        let im = r.image(p).ok_or_else(|| CodedError::bare("source_changed"))?;
        images.push(SourceImage { pos: p, sha: im.sha.clone(), ext: im.ext.clone() });
    }
    Ok((Some(r.subject()), images))
}

/// Hand every picture labd does not hold yet to it (bytes from the app's file store).
pub async fn ensure_files(lab: &LabClient, data: &Path, images: &[SourceImage]) -> Result<()> {
    let store = Store::new(data);
    for im in images {
        if lab.has_file(&im.sha).await.map_err(lab_err)? {
            continue;
        }
        let path = store.original_path(&im.sha, &im.ext);
        let bytes = tokio::fs::read(&path).await.map_err(|_| CodedError::err("file_missing", json!({"sha": im.sha})))?;
        lab.put_file(&im.sha, &im.ext, bytes).await.map_err(lab_err)?;
    }
    Ok(())
}

/// A run this app may act on: its own (another app's run is view-only here).
pub async fn own_run(lab: &LabClient, app: &str, id: i64) -> Result<Run> {
    let run = lab.get(id).await.map_err(lab_err)?;
    if run.app != app {
        return Err(CodedError::err("run_other_subject", json!({"run": id})));
    }
    Ok(run)
}

/// A new run as the page and the MCP tool ask for it.
pub struct RunReq {
    pub src: Sources,
    pub tool: String,
    /// None = the tool's configured engine
    pub engine: Option<String>,
    pub params: Map<String, Value>,
}

/// Queue a run at labd: resolve the sources, hand labd the pictures it lacks, create.
pub async fn create(db: &Db, data: &Path, inst: &LabInstance, who: Caller<'_>, req: RunReq) -> Result<Created> {
    let lab = inst.client();
    let from_subject = match req.src.from_run {
        Some(id) => own_run(&lab, inst.app, id).await?.subject,
        None => None,
    };
    let (subject, images) = sources(db, who, &req.src, from_subject)?;
    ensure_files(&lab, data, &images).await?;
    let run = NewRun { app: inst.app.to_string(), actor: who.actor.to_string(), subject, images, tool: req.tool, engine: req.engine, from_run: req.src.from_run, params: req.params };
    lab.create(&run).await.map_err(lab_err)
}

/// A local transform at labd (`flip_h` | `flip_v` | `crop_square` inside `bx`), done at once without the engine;
/// `src.from_run` = transform that run's output.
pub async fn transform(db: &Db, data: &Path, inst: &LabInstance, who: Caller<'_>, src: Sources, op: String, bx: Option<[u16; 4]>) -> Result<Created> {
    let lab = inst.client();
    let from_subject = match src.from_run {
        Some(id) => own_run(&lab, inst.app, id).await?.subject,
        None => None,
    };
    let (subject, images) = sources(db, who, &src, from_subject)?;
    ensure_files(&lab, data, &images).await?;
    let req = TransformReq { app: inst.app.to_string(), actor: who.actor.to_string(), subject, op, images, run_id: src.from_run, r#box: bx };
    lab.transform(&req).await.map_err(lab_err)
}

/// Own finished runs with their primary output bytes (the input of [`outs`]).
pub async fn fetch(inst: &LabInstance, ids: &[i64]) -> Result<Vec<(Run, Vec<u8>)>> {
    let lab = inst.client();
    let mut v = Vec::with_capacity(ids.len());
    for &id in ids {
        let run = own_run(&lab, inst.app, id).await?;
        if run.status != lab_engine::wire::RunStatus::Done {
            return Err(CodedError::bare("apply_not_done"));
        }
        let (_, bytes) = lab.out(id, None).await.map_err(lab_err)?;
        v.push((run, bytes));
    }
    Ok(v)
}

/// Fetched runs → the JPEGs a row stores (CPU work: call it off the async threads).
pub fn outs(app: &str, fetched: Vec<(Run, Vec<u8>)>) -> Result<Vec<RunOut>> {
    fetched.into_iter().map(|(run, bytes)| apply::run_out(app, run, &bytes)).collect()
}

/// Mark another app's run view-only (the history may show it, nothing here may change it).
pub fn mark(app: &str, run: &mut Run) {
    run.readonly = run.app != app;
}

/// The history: this app's runs, or every app's with `all_apps`; other apps' runs come marked view-only.
pub async fn list(lab: &LabClient, app: &str, mut q: RunQuery, all_apps: bool) -> Result<RunList> {
    q.app = (!all_apps).then(|| app.to_string());
    let mut l = lab.list(&q).await.map_err(lab_err)?;
    l.runs.iter_mut().for_each(|r| mark(app, r));
    Ok(l)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{self, Fixture};

    fn code(e: anyhow::Error) -> String {
        e.downcast_ref::<CodedError>().map(|c| c.0.code.clone()).unwrap_or_else(|| e.to_string())
    }

    #[test]
    fn sources_by_position_upload_and_from_run() {
        let t = Fixture::new("sources");
        let g = t.gadget("Lamp", &[b"a", b"b"]);
        let s = Sources { subject: Some(("gadgets".into(), g)), images: vec![1, 0], ..Default::default() };
        let (subj, imgs) = sources(&t.db, testkit::TESTER, &s, None).unwrap();
        assert_eq!(subj.unwrap().label, "Lamp");
        assert_eq!(imgs.iter().map(|i| i.pos).collect::<Vec<_>>(), [1, 0]);
        assert_eq!(imgs[0].sha, testkit::sha(&testkit::png(b"b")));
        let cover = Sources { subject: Some(("gadgets".into(), g)), ..Default::default() };
        assert_eq!(sources(&t.db, testkit::TESTER, &cover, None).unwrap().1[0].pos, 0, "no position = the cover");

        let dup = Sources { subject: Some(("gadgets".into(), g)), images: vec![1, 1], ..Default::default() };
        assert_eq!(code(sources(&t.db, testkit::TESTER, &dup, None).unwrap_err()), "image_duplicate");
        let far = Sources { subject: Some(("gadgets".into(), g)), images: vec![5], ..Default::default() };
        assert_eq!(code(sources(&t.db, testkit::TESTER, &far, None).unwrap_err()), "source_changed");
        let bare = t.gadget("Empty", &[]);
        assert_eq!(code(sources(&t.db, testkit::TESTER, &Sources { subject: Some(("gadgets".into(), bare)), ..Default::default() }, None).unwrap_err()), "images_empty");
        assert_eq!(code(sources(&t.db, testkit::TESTER, &Sources::default(), None).unwrap_err()), "upload_required");

        let up = t.upload(b"up");
        let (subj, imgs) = sources(&t.db, testkit::TESTER, &Sources { upload: Some(up.clone()), ..Default::default() }, None).unwrap();
        assert!(subj.is_none());
        assert_eq!((imgs[0].sha.as_str(), imgs[0].ext.as_str()), (up.as_str(), "png"));
        assert_eq!(code(sources(&t.db, testkit::TESTER, &Sources { upload: Some("ff".into()), ..Default::default() }, None).unwrap_err()), "file_missing");

        let from = Subject { entity: "gadgets".into(), row: g, label: "Lamp".into() };
        let (subj, imgs) = sources(&t.db, testkit::TESTER, &Sources { from_run: Some(4), ..Default::default() }, Some(from.clone())).unwrap();
        assert_eq!(subj, Some(from.clone()));
        assert!(imgs.is_empty());
        let guest = Caller::user(testkit::GUEST);
        assert_eq!(code(sources(&t.db, guest, &Sources { from_run: Some(4), ..Default::default() }, Some(from)).unwrap_err()), "subject_gone", "a hidden subject behind a run");
        assert_eq!(code(sources(&t.db, guest, &cover, None).unwrap_err()), "subject_gone");
        assert_eq!(code(sources(&t.db, testkit::TESTER, &Sources { from_run: Some(4), images: vec![0, 1], ..Default::default() }, None).unwrap_err()), "multi_not_allowed");
    }
}
