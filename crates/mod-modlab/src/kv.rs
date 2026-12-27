//! `modlab_kv`: one JSON key-value namespace per experiment — the only persistence an experiment has. A namespace
//! whose experiment folder is gone is an orphan; only an orphan may be dropped as a whole.
//!
//! A write the user should be able to take back is journaled as an undo step (ADR 0062) under [`KV_ENTITY`]:
//! `put_undoable` / `del_undoable` / `del_many_undoable`, `?undo=true` on the shell routes, and every orphan drop.

use anyhow::{anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::sync::Arc;
use tower_core::Db;
use tower_core::undo::{TableUndo, keep_if_used};

/// Largest stored value: its JSON text, in bytes.
pub const MAX_VALUE: usize = 1 << 20;

/// Pseudo-entity of `modlab_kv` rows in the undo journal (ADR 0062).
pub const KV_ENTITY: &str = "_modlab_kv";
/// The undo hook of [`KV_ENTITY`]: a row put back whole on its primary key (registered by `ModlabModule::undo_hooks`).
pub static KV_UNDO: TableUndo = TableUndo::new(KV_ENTITY, "modlab_kv", &["slug", "key"]);

/// `^[A-Za-z0-9._-]{1,128}$`
pub fn valid_key(k: &str) -> bool {
    (1..=128).contains(&k.len()) && k.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn check_key(k: &str) -> anyhow::Result<()> {
    if !valid_key(k) {
        bail!("bad key {k:?}: must match ^[A-Za-z0-9._-]{{1,128}}$");
    }
    Ok(())
}

/// One experiment's namespace. Calls block on SQLite: from async code run them in `spawn_blocking`.
#[derive(Clone)]
pub struct Kv {
    db: Arc<Db>,
    slug: String,
}

impl Kv {
    pub fn new(db: Arc<Db>, slug: &str) -> Kv {
        Kv { db, slug: slug.to_string() }
    }

    pub fn get(&self, key: &str) -> anyhow::Result<Option<Value>> {
        check_key(key)?;
        let s: Option<String> =
            self.db.read(|c| Ok(c.query_row("SELECT value FROM modlab_kv WHERE slug = ? AND key = ?", params![self.slug, key], |r| r.get(0)).optional()?))?;
        s.map(|s| serde_json::from_str(&s).map_err(|e| anyhow!("stored value {}/{key} is not JSON: {e}", self.slug))).transpose()
    }

    /// Store `value` (any JSON, its text ≤ [`MAX_VALUE`] bytes).
    pub fn put(&self, key: &str, value: &Value) -> anyhow::Result<()> {
        let text = checked_value(key, value)?;
        self.db.write(|c| self.upsert(c, key, &text))
    }

    /// [`Kv::put`] as an undo step of `actor` (labelled `label`): undo puts back the previous value, or removes the
    /// key when it was new. Returns the batch, None when the row did not change.
    pub fn put_undoable(&self, key: &str, value: &Value, actor: &str, label: &str) -> anyhow::Result<Option<i64>> {
        let text = checked_value(key, value)?;
        self.db.write(|c| {
            let tx = c.transaction()?;
            let before = KV_UNDO.snap(&tx, &[&self.slug, &key])?;
            // the same value again is no step (the upsert would only move updated_at)
            if before.as_ref().is_some_and(|b| b["value"] == text.as_str()) {
                return Ok(None);
            }
            self.upsert(&tx, key, &text)?;
            let batch = KV_UNDO.step(&tx, actor, label, &[&self.slug, &key], before, false)?;
            tx.commit()?;
            Ok(batch)
        })
    }

    fn upsert(&self, c: &Connection, key: &str, text: &str) -> anyhow::Result<()> {
        c.execute(
            "INSERT INTO modlab_kv (slug, key, value) VALUES (?, ?, ?)
             ON CONFLICT (slug, key) DO UPDATE SET value = excluded.value, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')",
            params![self.slug, key, text],
        )?;
        Ok(())
    }

    /// Delete one key; false when it was not there.
    pub fn del(&self, key: &str) -> anyhow::Result<bool> {
        check_key(key)?;
        self.db.write(|c| Ok(c.execute("DELETE FROM modlab_kv WHERE slug = ? AND key = ?", params![self.slug, key])? > 0))
    }

    /// [`Kv::del`] as an undo step of `actor`. Returns the batch, None when the key was not there.
    pub fn del_undoable(&self, key: &str, actor: &str, label: &str) -> anyhow::Result<Option<i64>> {
        self.del_many_undoable(&[key], actor, label)
    }

    /// Delete several keys as ONE undo step of `actor` (undo brings every one back). Returns the batch, None when
    /// none of them was there.
    pub fn del_many_undoable(&self, keys: &[&str], actor: &str, label: &str) -> anyhow::Result<Option<i64>> {
        keys.iter().try_for_each(|k| check_key(k))?;
        self.db.write(|c| {
            let tx = c.transaction()?;
            let batch = tower_core::write::new_batch(&tx, actor, label)?;
            for key in keys {
                delete_recorded(&tx, batch, actor, &self.slug, key)?;
            }
            let batch = keep_if_used(&tx, batch)?;
            tx.commit()?;
            Ok(batch)
        })
    }

    /// The keys, sorted: `[{key, bytes, updated_at}]` (values via [`Kv::get`]).
    pub fn list(&self) -> anyhow::Result<Vec<Value>> {
        self.db.read(|c| {
            let mut s = c.prepare("SELECT key, length(CAST(value AS BLOB)), updated_at FROM modlab_kv WHERE slug = ? ORDER BY key")?;
            let v = s
                .query_map([&self.slug], |r| Ok(json!({"key": r.get::<_, String>(0)?, "bytes": r.get::<_, i64>(1)?, "updated_at": r.get::<_, String>(2)?})))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(v)
        })
    }
}

/// The JSON text of `value` for `key`, refused for a bad key or a text over [`MAX_VALUE`].
fn checked_value(key: &str, value: &Value) -> anyhow::Result<String> {
    check_key(key)?;
    let text = value.to_string();
    if text.len() > MAX_VALUE {
        bail!("value of {key} is {} bytes, more than the {MAX_VALUE} allowed", text.len());
    }
    Ok(text)
}

/// Delete row (`slug`, `key`) and journal it into `batch`.
fn delete_recorded(tx: &Connection, batch: i64, actor: &str, slug: &str, key: &str) -> anyhow::Result<()> {
    let before = KV_UNDO.snap(tx, &[&slug, &key])?;
    tx.execute("DELETE FROM modlab_kv WHERE slug = ? AND key = ?", params![slug, key])?;
    KV_UNDO.record(tx, batch, actor, &[&slug, &key], before)?;
    Ok(())
}

/// Namespaces whose slug is not in `known`: `[{slug, keys, updated_at}]`, sorted by slug.
pub fn orphans(db: &Db, known: &[&str]) -> anyhow::Result<Vec<Value>> {
    db.read(|c| {
        let mut s = c.prepare("SELECT slug, COUNT(*), MAX(updated_at) FROM modlab_kv GROUP BY slug ORDER BY slug")?;
        let v = s
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v.into_iter().filter(|(s, ..)| !known.contains(&s.as_str())).map(|(slug, keys, at)| json!({"slug": slug, "keys": keys, "updated_at": at})).collect())
    })
}

/// Drop the whole namespace of an orphaned `slug` (refused for a slug in `known`) as ONE undo step of `actor`
/// (labelled `label`): undo brings every key back. Returns the number of keys removed and the batch.
pub fn drop_orphan(db: &Db, slug: &str, known: &[&str], actor: &str, label: &str) -> anyhow::Result<(usize, i64)> {
    if known.contains(&slug) {
        bail!("experiment {slug} exists: its stored data goes with its folder, not from here");
    }
    db.write(|c| {
        let tx = c.transaction()?;
        let keys: Vec<String> = tx.prepare("SELECT key FROM modlab_kv WHERE slug = ?")?.query_map([slug], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        if keys.is_empty() {
            bail!("no stored data for {slug} (not found)");
        }
        let batch = tower_core::write::new_batch(&tx, actor, label)?;
        for key in &keys {
            delete_recorded(&tx, batch, actor, slug, key)?;
        }
        tx.commit()?;
        Ok((keys.len(), batch))
    })
}
