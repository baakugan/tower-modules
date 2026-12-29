//! Apply finished runs to their subject row, inside the run's own app (ADR 0017), one undo batch.
//!
//! `replace` swaps the file of the strip picture the run was made from (matched by file, so a reorder does
//! not matter; a picture already holding this result counts as the same target) — `source_changed` when it
//! is gone. `append` adds the result last. A subject without an image strip gets the result as a document.
//! Nothing is deleted: the kernel undo points a swapped picture back at its old file and removes an add.

use anyhow::Result;
use lab_engine::wire::{Run, RunStatus};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::path::Path;
use tower_core::schema::registry;
use tower_core::{Db, write};
use tower_files::Store;

use crate::{Caller, CodedError, RunOut};

/// How a result lands on its row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum As {
    Replace,
    Append,
}

impl As {
    pub fn parse(s: &str) -> Result<As> {
        match s {
            "replace" => Ok(As::Replace),
            "append" => Ok(As::Append),
            _ => anyhow::bail!("as must be replace or append, not '{s}'"),
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            As::Replace => "replace",
            As::Append => "append",
        }
    }
}

/// A result picture as the JPEG a row stores: alpha flattened on white, quality 92.
pub fn to_jpeg(bytes: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory(bytes).map_err(|e| anyhow::anyhow!("result picture unreadable: {e}"))?;
    let rgb = lab_engine::flatten_white(img.to_rgba8());
    let mut buf = std::io::Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 92).encode_image(&rgb)?;
    Ok(buf.into_inner())
}

/// A finished run of `app` + its primary output bytes → the [`RunOut`] apply and subject actions take.
/// Refuses another app's run, an unfinished run and a run without a subject row.
pub fn run_out(app: &str, run: Run, output: &[u8]) -> Result<RunOut> {
    if run.app != app {
        return Err(CodedError::err("run_other_subject", json!({"run": run.id})));
    }
    if run.status != RunStatus::Done {
        return Err(CodedError::bare("apply_not_done"));
    }
    if run.subject.is_none() {
        return Err(CodedError::bare("apply_no_target"));
    }
    Ok(RunOut { bytes: to_jpeg(output)?, run })
}

/// Put every result on the ONE subject row they share, in one transaction and one undo batch; a row the
/// caller may not see answers `subject_gone`. Returns `{entity, id, batch, as, files, run_ids}`.
pub fn apply(db: &Db, data: &Path, outs: &[RunOut], as_: As, who: Caller) -> Result<Value> {
    let actor = who.actor;
    let first = outs.first().ok_or_else(|| CodedError::bare("images_empty"))?;
    let subj = first.run.subject.clone().ok_or_else(|| CodedError::bare("apply_no_target"))?;
    let mut sources = std::collections::HashSet::new();
    for o in outs {
        let s = o.run.subject.as_ref().ok_or_else(|| CodedError::bare("apply_no_target"))?;
        if s.entity != subj.entity || s.row != subj.row {
            return Err(CodedError::err("run_other_subject", json!({"run": o.run.id})));
        }
        if as_ == As::Replace && !sources.insert(o.run.source_sha.as_str()) {
            return Err(CodedError::bare("image_duplicate"));
        }
    }
    let e = registry().get(&subj.entity).ok_or_else(|| CodedError::bare("subject_gone"))?;
    let strip = e.image_table.clone().filter(|_| e.has_images);
    let ids: Vec<i64> = outs.iter().map(|o| o.run.id).collect();
    let label = match ids.as_slice() {
        [one] => format!("lab apply run {one} ({})", as_.as_str()),
        _ => format!("lab apply runs {ids:?} ({})", as_.as_str()),
    };
    let (batch, files) = db.write(|c| {
        let tx = c.transaction()?;
        who.gate(&tx, &e.key)?;
        if crate::subjects::label(&tx, &e, subj.row)?.is_none() {
            return Err(CodedError::bare("subject_gone"));
        }
        let store = Store::new(data);
        let b = write::new_batch(&tx, actor, &label)?;
        let mut files = Vec::with_capacity(outs.len());
        for o in outs {
            let name = format!("{}-{}-lab-{}.jpg", subj.entity, subj.row, o.run.id);
            let st = store.put(&tx, &o.bytes, Some(&name), None)?;
            files.push(format!("{}.{}", st.sha, st.ext));
            let Some((t, own)) = &strip else {
                write::add_document(&tx, b, actor, &subj.entity, subj.row, st.id, &name)?;
                continue;
            };
            match as_ {
                As::Append => {
                    write::add_row_image(&tx, b, actor, &subj.entity, subj.row, st.id, None)?;
                }
                As::Replace => {
                    let hit: Option<(i64, i64)> = tx
                        .query_row(
                            &format!(
                                "SELECT pi.id, pi.file_id FROM {t} pi JOIN files f ON f.id = pi.file_id \
                                 WHERE pi.{own} = ?1 AND f.sha256 IN (?2, ?3) ORDER BY pi.position, pi.id LIMIT 1"
                            ),
                            rusqlite::params![subj.row, o.run.source_sha, st.sha],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()?;
                    let (pi, cur) = hit.ok_or_else(|| CodedError::bare("source_changed"))?;
                    if cur != st.id {
                        write::swap_image_file(&tx, b, actor, &subj.entity, pi, st.id)?;
                    }
                }
            }
        }
        tx.commit()?;
        Ok((b, files))
    })?;
    Ok(json!({"entity": subj.entity, "id": subj.row, "batch": batch, "as": as_.as_str(), "files": files, "run_ids": ids}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{self, Fixture, TESTER, code};

    /// Strip entity: replace swaps exactly the source picture (position kept, undo restores the old file),
    /// append adds one; a source that left the strip answers `source_changed`.
    #[test]
    fn apply_on_an_image_strip_entity() {
        let t = Fixture::new("apply-strip");
        let g = t.gadget("Lamp", &[b"one", b"two"]);
        let two = testkit::sha(&testkit::png(b"two"));
        let out = run_out(testkit::APP, testkit::done_run(7, "gadgets", g, &two), &testkit::png(b"result")).unwrap();

        let v = apply(&t.db, &t.dir, std::slice::from_ref(&out), As::Replace, TESTER).unwrap();
        assert_eq!((v["entity"].as_str(), v["id"].as_i64()), (Some("gadgets"), Some(g)));
        let shas = t.strip("gadgets", g);
        assert_eq!(shas.len(), 2, "replace keeps the picture count");
        assert_eq!(shas[0], testkit::sha(&testkit::png(b"one")), "the other picture is untouched");
        assert_ne!(shas[1], two, "position 1 now holds the result");
        assert_eq!(t.orig_name(&shas[1]).as_deref(), Some(format!("gadgets-{g}-lab-7.jpg").as_str()));
        // applying the same result again hits the same picture (it holds the result now)
        apply(&t.db, &t.dir, std::slice::from_ref(&out), As::Replace, TESTER).unwrap();
        assert_eq!(t.strip("gadgets", g).len(), 2);

        t.undo(v["batch"].as_i64().unwrap());
        assert_eq!(t.strip("gadgets", g)[1], two, "undo points the picture back at its old file");

        let v = apply(&t.db, &t.dir, std::slice::from_ref(&out), As::Append, TESTER).unwrap();
        assert_eq!(t.strip("gadgets", g).len(), 3, "append adds one");
        assert!(v["batch"].as_i64().is_some());

        let gone = run_out(testkit::APP, testkit::done_run(8, "gadgets", g, "0000"), &testkit::png(b"r2")).unwrap();
        let e = apply(&t.db, &t.dir, &[gone], As::Replace, TESTER).unwrap_err();
        assert_eq!(code(&e).as_deref(), Some("source_changed"));

        let e = apply(&t.db, &t.dir, std::slice::from_ref(&out), As::Append, Caller::user(testkit::GUEST)).unwrap_err();
        assert_eq!(code(&e).as_deref(), Some("subject_gone"), "a row the user may not see");
        assert_eq!(t.strip("gadgets", g).len(), 3, "nothing was written");
    }

    /// Document entity: the result is attached as a document; refusals carry their codes.
    #[test]
    fn apply_on_a_document_entity_and_refusals() {
        let t = Fixture::new("apply-doc");
        let n = t.note("Memo", &[b"pic"], &[]);
        let src = testkit::sha(&testkit::png(b"pic"));
        let out = run_out(testkit::APP, testkit::done_run(3, "notes", n, &src), &testkit::png(b"res")).unwrap();
        apply(&t.db, &t.dir, std::slice::from_ref(&out), As::Replace, TESTER).unwrap();
        assert_eq!(t.documents("notes", n), [format!("notes-{n}-lab-3.jpg")]);

        let mut other = testkit::done_run(4, "notes", n, &src);
        other.app = "app-b".into();
        assert_eq!(code(&run_out(testkit::APP, other, &testkit::png(b"x")).err().unwrap()).as_deref(), Some("run_other_subject"));
        let mut pending = testkit::done_run(5, "notes", n, &src);
        pending.status = RunStatus::Running;
        assert_eq!(code(&run_out(testkit::APP, pending, &testkit::png(b"x")).err().unwrap()).as_deref(), Some("apply_not_done"));
        let mut upload = testkit::done_run(6, "notes", n, &src);
        upload.subject = None;
        assert_eq!(code(&run_out(testkit::APP, upload, &testkit::png(b"x")).err().unwrap()).as_deref(), Some("apply_no_target"));

        let g = t.gadget("Lamp", &[b"one"]);
        let a = run_out(testkit::APP, testkit::done_run(9, "notes", n, &src), &testkit::png(b"a")).unwrap();
        let b = run_out(testkit::APP, testkit::done_run(10, "gadgets", g, &src), &testkit::png(b"b")).unwrap();
        assert_eq!(code(&apply(&t.db, &t.dir, &[a, b], As::Append, TESTER).unwrap_err()).as_deref(), Some("run_other_subject"));
        let a = run_out(testkit::APP, testkit::done_run(11, "gadgets", g, &src), &testkit::png(b"a")).unwrap();
        let b = run_out(testkit::APP, testkit::done_run(12, "gadgets", g, &src), &testkit::png(b"b")).unwrap();
        assert_eq!(code(&apply(&t.db, &t.dir, &[a, b], As::Replace, TESTER).unwrap_err()).as_deref(), Some("image_duplicate"));
    }
}
