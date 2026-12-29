//! Lab subjects: a row of any entity in this app, resolved to its label and its pictures.
//!
//! Pictures come from the entity's image strip (`schema::image_table`) in strip order; an entity without a
//! strip offers its image documents (files with pixel dimensions) in document order. The position in that
//! list is the `pos` a run records (0 = cover). Pipette tokens name a subject as `@<app>/<entity>:<id>`;
//! only the own app's tokens resolve (ADR 0017: a run applies only inside its own app).

use anyhow::{Result, anyhow};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{Value, json};
use tower_core::schema::{DynEntity, registry};
use tower_core::Db;

use crate::{Caller, CodedError};

/// One picture of a subject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubjectImage {
    pub pos: i64,
    pub sha: String,
    pub ext: String,
}

impl SubjectImage {
    /// The kernel's file name `<sha>.<ext>` (`/f/<name>`).
    pub fn name(&self) -> String {
        format!("{}.{}", self.sha, self.ext)
    }
}

/// A live row with its label and pictures.
#[derive(Debug, Clone, Serialize)]
pub struct Resolved {
    pub entity: String,
    pub row: i64,
    pub label: String,
    /// `true` = pictures from the image strip; `false` = image documents (apply attaches a document).
    pub strip: bool,
    pub images: Vec<SubjectImage>,
}

impl Resolved {
    pub fn subject(&self) -> lab_engine::wire::Subject {
        lab_engine::wire::Subject { entity: self.entity.clone(), row: self.row, label: self.label.clone() }
    }
    pub fn image(&self, pos: i64) -> Option<&SubjectImage> {
        self.images.iter().find(|i| i.pos == pos)
    }
}

fn entity(key: &str) -> Result<std::sync::Arc<DynEntity>> {
    registry().get(key).ok_or_else(|| CodedError::bare("subject_gone"))
}

/// The row's label (its title expression), `None` when the row is gone or in the trash.
pub fn label(c: &Connection, e: &DynEntity, row: i64) -> Result<Option<String>> {
    let sql = format!("SELECT {} FROM {} t WHERE t.id = ? AND t.deleted_at IS NULL", e.title_expr("t"), e.table);
    let v: Option<Option<String>> = c.query_row(&sql, [row], |r| r.get(0)).optional()?;
    Ok(v.map(|t| t.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| format!("{} #{row}", e.singular))))
}

/// The row's pictures in order: the image strip, else image documents. Returns (from the strip?, pictures).
pub fn images(c: &Connection, e: &DynEntity, row: i64) -> Result<(bool, Vec<SubjectImage>)> {
    let pick = |sql: &str, key: &dyn rusqlite::ToSql| -> Result<Vec<SubjectImage>> {
        let mut s = c.prepare(sql)?;
        let v = s.query_map([key], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v.into_iter().enumerate().map(|(i, (sha, ext))| SubjectImage { pos: i as i64, sha, ext }).collect())
    };
    if let Some((t, o)) = e.image_table.as_ref().filter(|_| e.has_images) {
        let sql = format!("SELECT f.sha256, f.ext FROM {t} pi JOIN files f ON f.id = pi.file_id WHERE pi.{o} = ? ORDER BY pi.position, pi.id");
        return Ok((true, pick(&sql, &row)?));
    }
    let mut s = c.prepare(
        "SELECT f.sha256, f.ext FROM documents d JOIN files f ON f.id = d.file_id \
         WHERE d.entity = ? AND d.row_id = ? AND d.deleted_at IS NULL AND f.width IS NOT NULL ORDER BY d.position, d.id",
    )?;
    let v = s.query_map(rusqlite::params![e.key, row], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((false, v.into_iter().enumerate().map(|(i, (sha, ext))| SubjectImage { pos: i as i64, sha, ext }).collect()))
}

/// `entity #row` with label and pictures; `subject_gone` when the entity is unknown, hidden from the caller
/// or the row is not live.
pub fn resolve(db: &Db, who: Caller, ekey: &str, row: i64) -> Result<Resolved> {
    let e = entity(ekey)?;
    db.read(|c| {
        who.gate(c, &e.key)?;
        let label = label(c, &e, row)?.ok_or_else(|| CodedError::bare("subject_gone"))?;
        let (strip, images) = images(c, &e, row)?;
        Ok(Resolved { entity: e.key.clone(), row, label, strip, images })
    })
}

/// A pipette token `@<app>/<entity>:<id>` of this app → (entity, row).
pub fn parse_token(app: &str, token: &str) -> Result<(String, i64)> {
    let rest = token.trim().strip_prefix('@').ok_or_else(|| anyhow!("not a token: '{token}' (expected @{app}/<entity>:<id>)"))?;
    let (tapp, rest) = rest.split_once('/').ok_or_else(|| anyhow!("not a token: '{token}' (expected @{app}/<entity>:<id>)"))?;
    if tapp != app {
        anyhow::bail!("token '{token}' names app '{tapp}' — only @{app}/… rows can be a subject here");
    }
    let (ekey, id) = rest.split_once(':').ok_or_else(|| anyhow!("not a token: '{token}' (expected @{app}/<entity>:<id>)"))?;
    let id = id.parse::<i64>().map_err(|_| anyhow!("token '{token}': '{id}' is not a row id"))?;
    Ok((ekey.to_string(), id))
}

/// A subject argument: a token string or `{entity, row}` (also `{entity, id}`).
pub fn subject_arg(app: &str, v: &Value) -> Result<(String, i64)> {
    if let Some(s) = v.as_str() {
        return parse_token(app, s);
    }
    let e = v["entity"].as_str().ok_or_else(|| anyhow!("subject must be a token \"@{app}/<entity>:<id>\" or {{entity, row}}"))?;
    let row = v["row"].as_i64().or_else(|| v["id"].as_i64()).ok_or_else(|| anyhow!("subject {{entity, row}}: row (integer) required"))?;
    Ok((e.to_string(), row))
}

/// The entities a subject can be picked from: every entity with an image strip the caller may see, in
/// registry order.
pub fn pickable(db: &Db, who: Caller) -> Result<Vec<Value>> {
    db.read(|c| {
        Ok(registry()
            .entities
            .iter()
            .filter(|e| e.has_images && e.image_table.is_some() && who.sees(c, &e.key))
            .map(|e| json!({"key": e.key, "label": e.label, "singular": e.singular, "icon": e.icon}))
            .collect())
    })
}

/// Rows of `ekey` whose title matches `q` (the kernel's relation picker), `{id, t, cover}`.
pub fn pick(db: &Db, who: Caller, ekey: &str, q: &str, limit: usize) -> Result<Vec<Value>> {
    let e = entity(ekey)?;
    db.read(|c| {
        who.gate(c, &e.key)?;
        tower_core::query::candidates(c, &e, q, limit)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit;

    #[test]
    fn tokens_of_the_own_app_resolve() {
        assert_eq!(parse_token("app-a", "@app-a/gadgets:12").unwrap(), ("gadgets".to_string(), 12));
        assert!(parse_token("app-a", "@app-b/gadgets:12").unwrap_err().to_string().contains("only @app-a/"));
        assert!(parse_token("app-a", "gadgets:12").is_err());
        assert!(parse_token("app-a", "@app-a/gadgets:x").is_err());
        assert_eq!(subject_arg("app-a", &json!({"entity": "notes", "row": 3})).unwrap(), ("notes".to_string(), 3));
        assert_eq!(subject_arg("app-a", &json!("@app-a/notes:4")).unwrap(), ("notes".to_string(), 4));
    }

    /// Two entity kinds: one with an image strip (pictures in strip order), one with image documents only
    /// (a non-image document is skipped). A trashed row is gone.
    #[test]
    fn subjects_resolve_on_both_entity_kinds() {
        let t = testkit::Fixture::new("subjects");
        let g = t.gadget("Lamp", &[b"g-one", b"g-two"]);
        let n = t.note("Memo", &[b"n-pic"], &[b"n-pdf"]);

        let r = resolve(&t.db, testkit::TESTER, "gadgets", g).unwrap();
        assert_eq!(r.label, "Lamp");
        assert!(r.strip);
        assert_eq!(r.images.iter().map(|i| i.pos).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(r.images[0].sha, testkit::sha(&testkit::png(b"g-one")));

        let r = resolve(&t.db, testkit::TESTER, "notes", n).unwrap();
        assert_eq!(r.label, "Memo");
        assert!(!r.strip);
        assert_eq!(r.images.len(), 1, "only the image document is a picture");
        assert_eq!(r.images[0].sha, testkit::sha(&testkit::png(b"n-pic")));

        t.trash("gadgets", g);
        let e = resolve(&t.db, testkit::TESTER, "gadgets", g).unwrap_err();
        assert_eq!(testkit::code(&e).as_deref(), Some("subject_gone"));
        assert!(resolve(&t.db, testkit::TESTER, "nope", 1).is_err());
        assert_eq!(pickable(&t.db, testkit::TESTER).unwrap().iter().map(|e| e["key"].as_str().unwrap().to_string()).collect::<Vec<_>>(), ["gadgets"]);
    }

    /// ADR 0052 §5: a user without the fixture module's permission sees its entities as missing — no
    /// picker entry, no rows to pick, `subject_gone` on resolve; an MCP session is not gated.
    #[test]
    fn a_hidden_entity_answers_like_a_missing_one() {
        let t = testkit::Fixture::new("subjects-gate");
        let g = t.gadget("Lamp", &[b"one"]);
        let guest = Caller::user(testkit::GUEST);
        assert!(pickable(&t.db, guest).unwrap().is_empty());
        assert_eq!(testkit::code(&resolve(&t.db, guest, "gadgets", g).unwrap_err()).as_deref(), Some("subject_gone"));
        assert_eq!(testkit::code(&pick(&t.db, guest, "gadgets", "", 20).unwrap_err()).as_deref(), Some("subject_gone"));
        let mcp = Caller::mcp("mcp:default");
        assert_eq!(resolve(&t.db, mcp, "gadgets", g).unwrap().label, "Lamp");
        assert_eq!(pick(&t.db, mcp, "gadgets", "", 20).unwrap().len(), 1);
    }
}
