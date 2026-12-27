//! Newsletter drafts (migration 004): every state of subject + text + pick is a row, so nothing typed or written is
//! lost. `writer` rows are what a writer run returned and never change; `edit` rows are the operator's states — the
//! newest live one is the working copy, saved in place while the operator types; a save that comes more than
//! [`FORK_AFTER_S`] after the row's last save forks a new row, so the older state stays; `import` rows hold the old
//! single template. Delete is soft (undo: [`restore`]); rows deleted more than [`PURGE_DAYS`] ago are purged.

use crate::newsletter::{self, Conflict};
use anyhow::{Result, anyhow};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};
use tower_core::now;
use tower_core::undo::{AuditEntry, UndoHook};

/// Seconds after its last save an edit row stops taking saves in place: the next save forks a new row.
pub const FORK_AFTER_S: i64 = 30 * 60;
/// Days a deleted draft can still be restored.
pub const PURGE_DAYS: i64 = 30;
/// Most subject candidates one draft keeps.
pub const MAX_SUBJECTS: usize = 5;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DraftRow {
    pub id: i64,
    pub created_at: String,
    pub updated_at: String,
    pub source: String,
    pub agent: Option<String>,
    pub brief: Option<String>,
    pub subject: String,
    pub subjects: Vec<String>,
    pub text: String,
    pub featured: Vec<i64>,
    pub parent_id: Option<i64>,
}

/// What a draft holds: subject, text, pick and (writer rows, copies) the subject candidates.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Content {
    pub subject: String,
    pub text: String,
    pub featured: Vec<i64>,
    pub subjects: Vec<String>,
}

const COLS: &str = "id, created_at, updated_at, source, agent, brief, subject, subjects, text, featured, parent_id";

fn row(r: &rusqlite::Row) -> rusqlite::Result<DraftRow> {
    let (subjects, featured): (String, String) = (r.get(7)?, r.get(9)?);
    Ok(DraftRow {
        id: r.get(0)?,
        created_at: r.get(1)?,
        updated_at: r.get(2)?,
        source: r.get(3)?,
        agent: r.get(4)?,
        brief: r.get(5)?,
        subject: r.get(6)?,
        subjects: serde_json::from_str(&subjects).unwrap_or_default(),
        text: r.get(8)?,
        featured: serde_json::from_str(&featured).unwrap_or_default(),
        parent_id: r.get(10)?,
    })
}

fn validate(x: &Content) -> Result<()> {
    let one_line = |s: &str| !s.contains('\n') && !s.contains('\r') && s.chars().count() <= crate::render::MAX_SUBJECT;
    anyhow::ensure!(one_line(&x.subject), "subject must be one line of at most {} characters", crate::render::MAX_SUBJECT);
    anyhow::ensure!(x.text.chars().count() <= newsletter::MAX_TEXT, "text too large (> {} characters)", newsletter::MAX_TEXT);
    anyhow::ensure!(x.featured.len() <= newsletter::MAX_FEATURED, "at most {} items", newsletter::MAX_FEATURED);
    anyhow::ensure!(x.subjects.len() <= MAX_SUBJECTS && x.subjects.iter().all(|s| one_line(s)), "at most {MAX_SUBJECTS} one-line subject candidates");
    Ok(())
}

/// A live row by id.
pub fn get(c: &Connection, id: i64) -> Result<Option<DraftRow>> {
    Ok(c.query_row(&format!("SELECT {COLS} FROM mail_nl_draft WHERE id = ?1 AND deleted_at IS NULL"), [id], row).optional()?)
}

fn must(c: &Connection, id: i64) -> Result<DraftRow> {
    get(c, id)?.ok_or_else(|| anyhow!("draft {id} not found"))
}

/// The working copy: the newest live `edit` row.
pub fn working(c: &Connection) -> Result<Option<DraftRow>> {
    Ok(c.query_row(&format!("SELECT {COLS} FROM mail_nl_draft WHERE source = 'edit' AND deleted_at IS NULL ORDER BY updated_at DESC, id DESC LIMIT 1"), [], row).optional()?)
}

fn insert(c: &Connection, source: &str, agent: Option<&str>, brief: Option<&str>, x: &Content, parent: Option<i64>) -> Result<i64> {
    c.execute(
        "INSERT INTO mail_nl_draft (created_at, updated_at, source, agent, brief, subject, subjects, text, featured, parent_id) VALUES (?1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![now(), source, agent, brief, x.subject.trim(), serde_json::to_string(&x.subjects)?, x.text, serde_json::to_string(&x.featured)?, parent],
    )?;
    Ok(c.last_insert_rowid())
}

/// Store a writer result (never changed afterwards); the subject is the first candidate.
pub fn insert_writer(c: &Connection, agent: &str, brief: &str, subjects: &[String], text: &str, featured: &[i64]) -> Result<i64> {
    let x = Content { subject: subjects.first().cloned().unwrap_or_default(), text: text.to_string(), featured: featured.to_vec(), subjects: subjects.iter().take(MAX_SUBJECTS).cloned().collect() };
    validate(&x)?;
    insert(c, "writer", Some(agent), Some(brief), &x, None)
}

/// A new working copy: a copy of the live row `from` (any source; parent = `from`), else `content`.
pub fn create(c: &Connection, from: Option<i64>, content: Option<Content>) -> Result<DraftRow> {
    let (x, parent) = match from {
        Some(id) => {
            let s = must(c, id)?;
            (Content { subject: s.subject, text: s.text, featured: s.featured, subjects: s.subjects }, Some(id))
        }
        None => (content.unwrap_or_default(), None),
    };
    validate(&x)?;
    let id = insert(c, "edit", None, None, &x, parent)?;
    must(c, id)
}

/// Save subject, text and pick into the edit row `id`: in place, or — when its last save is older than
/// FORK_AFTER_S — as a new edit row (parent = id), so the older state stays. A save never changes `subjects`.
pub fn save(c: &Connection, id: i64, x: &Content) -> Result<DraftRow> {
    let cur = must(c, id)?;
    if cur.source != "edit" {
        return Err(Conflict("only edited drafts can be changed".into()).into());
    }
    let x = Content { subject: x.subject.trim().to_string(), text: x.text.clone(), featured: x.featured.clone(), subjects: cur.subjects.clone() };
    validate(&x)?;
    if cur.subject == x.subject && cur.text == x.text && cur.featured == x.featured {
        return Ok(cur);
    }
    let age = crate::store::ts_secs(&now()).zip(crate::store::ts_secs(&cur.updated_at)).map(|(a, b)| a - b).unwrap_or(0);
    if age > FORK_AFTER_S {
        let nid = insert(c, "edit", None, None, &x, Some(id))?;
        return must(c, nid);
    }
    c.execute("UPDATE mail_nl_draft SET subject = ?2, text = ?3, featured = ?4, updated_at = ?5 WHERE id = ?1", params![id, x.subject, x.text, serde_json::to_string(&x.featured)?, now()])?;
    must(c, id)
}

/// [`create`] as an undo step of `actor` (a deliberate copy or take-over, not the editor's first autosave): undo
/// soft-deletes the new row. Returns the row and the batch.
pub fn create_step(c: &mut Connection, from: Option<i64>, content: Option<Content>, actor: &str) -> Result<(DraftRow, Option<i64>)> {
    let tx = c.transaction()?;
    let d = create(&tx, from, content)?;
    let b = life_step(&tx, actor, &format!("new draft #{}", d.id), d.id, Some(now()), None)?;
    tx.commit()?;
    Ok((d, b))
}

/// Soft-delete a live row as an undo step of `actor` (undo restores it); rows deleted more than PURGE_DAYS ago are
/// purged. Returns the batch.
pub fn delete(c: &mut Connection, id: i64, actor: &str) -> Result<Option<i64>> {
    let tx = c.transaction()?;
    let at = now();
    anyhow::ensure!(tx.execute("UPDATE mail_nl_draft SET deleted_at = ?2 WHERE id = ?1 AND deleted_at IS NULL", params![id, at])? == 1, "draft {id} not found");
    let b = life_step(&tx, actor, &format!("delete draft #{id}"), id, None, Some(at))?;
    let cutoff = (chrono::Local::now() - chrono::Duration::days(PURGE_DAYS)).format("%Y-%m-%dT%H:%M:%S").to_string();
    tx.execute("DELETE FROM mail_nl_draft WHERE deleted_at IS NOT NULL AND deleted_at < ?1", [cutoff])?;
    tx.commit()?;
    Ok(b)
}

/// Bring a deleted row back, as an undo step of `actor` (undo deletes it again). Returns the row and the batch (None
/// when it was live already).
pub fn restore(c: &mut Connection, id: i64, actor: &str) -> Result<(DraftRow, Option<i64>)> {
    let tx = c.transaction()?;
    let was: Option<String> = tx.query_row("SELECT deleted_at FROM mail_nl_draft WHERE id = ?1", [id], |r| r.get(0)).optional()?.flatten();
    tx.execute("UPDATE mail_nl_draft SET deleted_at = NULL WHERE id = ?1", [id])?;
    let d = must(&tx, id)?;
    let b = life_step(&tx, actor, &format!("restore draft #{id}"), id, was, None)?;
    tx.commit()?;
    Ok((d, b))
}

// ── undo (ADR 0062) ────────────────────────────────────────────────────────────────────────────

/// Pseudo-entity of a draft's life: create, delete and restore are undo steps; an entry's `old`/`new` is the row's
/// `deleted_at` (null = live).
pub const UNDO_ENTITY: &str = "_mail_nl_draft";

fn life_step(c: &Connection, actor: &str, label: &str, id: i64, old: Option<String>, new: Option<String>) -> Result<Option<i64>> {
    tower_core::undo::step(c, actor, label, UNDO_ENTITY, id, "life", None, &json!(old), &json!(new), false)
}

/// Undo of a draft step puts back only whether the row is live, never subject or text: the editor saves into the
/// working copy in place without a step (the textarea's own undo covers typing), so putting a whole row back would
/// throw away what was typed since. A row undone into the trash gets a fresh `deleted_at`, so it keeps the full
/// PURGE_DAYS.
pub struct Life;

impl UndoHook for Life {
    fn entity(&self) -> &'static str {
        UNDO_ENTITY
    }

    fn revert(&self, tx: &Transaction, batch: i64, actor: &str, e: &AuditEntry) -> Result<bool> {
        let Some(cur) = tx.query_row("SELECT deleted_at FROM mail_nl_draft WHERE id = ?1", [e.row_id], |r| r.get::<_, Option<String>>(0)).optional()? else {
            return Ok(false); // purged
        };
        let want = (!e.old.is_null()).then(now);
        if cur.is_some() == want.is_some() {
            return Ok(false);
        }
        tx.execute("UPDATE mail_nl_draft SET deleted_at = ?2 WHERE id = ?1", params![e.row_id, want])?;
        tower_core::write::audit_pub(tx, batch, actor, UNDO_ENTITY, e.row_id, "life", None, &json!(cur), &json!(want))?;
        Ok(true)
    }
}

/// The page's list: live rows, last changed first — `{drafts: [row + working], total, working_id}`.
pub fn list(c: &Connection, limit: usize, offset: usize) -> Result<Value> {
    let wid = working(c)?.map(|w| w.id);
    let total: i64 = c.query_row("SELECT COUNT(*) FROM mail_nl_draft WHERE deleted_at IS NULL", [], |r| r.get(0))?;
    let mut s = c.prepare(&format!("SELECT {COLS} FROM mail_nl_draft WHERE deleted_at IS NULL ORDER BY updated_at DESC, id DESC LIMIT ?1 OFFSET ?2"))?;
    let rows = s.query_map(params![limit as i64, offset as i64], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    let drafts: Vec<Value> = rows
        .into_iter()
        .map(|d| {
            let cur = Some(d.id) == wid;
            let mut v = json!(d);
            v["working"] = json!(cur);
            v
        })
        .collect();
    Ok(json!({"drafts": drafts, "total": total, "working_id": wid}))
}

/// The old template's text as an `import` row (legacy import), unless a live row already has this text.
pub fn import_text(c: &Connection, text: &str) -> Result<bool> {
    let dup = c.query_row("SELECT 1 FROM mail_nl_draft WHERE text = ?1 AND deleted_at IS NULL", [text], |_| Ok(())).optional()?.is_some();
    if dup || text.trim().is_empty() {
        return Ok(false);
    }
    insert(c, "import", None, None, &Content { text: text.to_string(), ..Default::default() }, None)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    #[test]
    fn drafts_writer_rows_stay_edits_save_in_place_and_fork() {
        let t = testutil::db();
        let wid = t.db.write(|c| insert_writer(c, "sonnet", "Herbst", &["A".into(), "B".into()], "Text", &[7])).unwrap();
        assert!(t.db.write(|c| save(c, wid, &Content { subject: "x".into(), ..Default::default() })).unwrap_err().to_string().contains("only edited"));
        let w = t.db.write(|c| create(c, Some(wid), None)).unwrap();
        assert_eq!((w.source.as_str(), w.parent_id, w.subject.as_str(), w.subjects.len(), w.featured.clone()), ("edit", Some(wid), "A", 2, vec![7]));
        let s = t.db.write(|c| save(c, w.id, &Content { subject: "B".into(), text: "Neu".into(), ..Default::default() })).unwrap();
        assert_eq!((s.id, s.text.as_str(), s.subjects.len(), s.featured.len()), (w.id, "Neu", 2, 0), "in place; the candidates stay");
        // more than 30 minutes after its last save the next save forks: the older state stays
        t.db.write(|c| Ok(c.execute("UPDATE mail_nl_draft SET updated_at = '2000-01-01T00:00:00' WHERE id = ?", [w.id])?)).unwrap();
        let f = t.db.write(|c| save(c, w.id, &Content { subject: "B".into(), text: "Neuer".into(), ..Default::default() })).unwrap();
        assert_ne!(f.id, w.id);
        assert_eq!((f.parent_id, f.subjects.len()), (Some(w.id), 2));
        assert_eq!(t.db.read(|c| get(c, w.id)).unwrap().unwrap().text, "Neu");
        assert_eq!(t.db.read(working).unwrap().unwrap().id, f.id);
        assert_eq!(t.db.read(|c| get(c, wid)).unwrap().unwrap().text, "Text", "writer rows never change");
        t.db.write(|c| delete(c, wid, "philip")).unwrap();
        assert!(t.db.read(|c| get(c, wid)).unwrap().is_none());
        assert_eq!(t.db.read(|c| list(c, 30, 0)).unwrap()["total"].as_i64(), Some(2));
        t.db.write(|c| restore(c, wid, "philip")).unwrap();
        let l = t.db.read(|c| list(c, 30, 0)).unwrap();
        assert_eq!((l["total"].as_i64(), l["working_id"].as_i64(), l["drafts"][0]["working"].as_bool()), (Some(3), Some(f.id), Some(true)));
        assert!(t.db.write(|c| create(c, None, Some(Content { featured: vec![1; 9], ..Default::default() }))).is_err());
    }

    #[test]
    fn migration_004_seeds_drafts_and_stops_legacy_runs() {
        let c = Connection::open_in_memory().unwrap();
        for m in &crate::MIGRATIONS[..3] {
            c.execute_batch(m.sql).unwrap();
        }
        c.execute_batch(
            "INSERT INTO mail_template (kind, name, text, prev_text, updated_at) VALUES ('newsletter', 'newsletter', 'Neu', 'Alt', '2026-12-20T10:00:00');
             INSERT INTO mail_setting (key, value, updated_at) VALUES ('newsletter_subject', 'Winter', '2026-12-20T10:00:00'), ('newsletter_featured', '[7,3]', '2026-12-20T10:00:00');
             INSERT INTO mail_nl_campaign (created_at, created_by, identity, content_key, subject, body, digest, recipients, state) VALUES ('2026-12-21T17:31:00', 'philip', 'zeitwerk', 'k', 'S', 'B', 'd', 371, 'running');",
        )
        .unwrap();
        c.execute_batch(crate::MIGRATIONS[3].sql).unwrap();
        let rows: Vec<(String, String, String, String)> =
            c.prepare("SELECT source, subject, text, featured FROM mail_nl_draft ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(rows, vec![("import".into(), "".into(), "Alt".into(), "[]".into()), ("edit".into(), "Winter".into(), "Neu".into(), "[7,3]".into())]);
        let (state, note): (String, String) = c.query_row("SELECT state, note FROM mail_nl_campaign", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((state.as_str(), note.contains("(004)")), ("stopped", true));
        let left: i64 = c.query_row("SELECT (SELECT COUNT(*) FROM mail_setting WHERE key IN ('newsletter_subject', 'newsletter_featured')) + (SELECT COUNT(*) FROM mail_template WHERE kind = 'newsletter')", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }
}