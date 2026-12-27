//! Bookmarks of the Files page: starred files and folders across roots, pinned above the tree.
//!
//! A JSON file, not a table — the module keeps no rows of its own (ADR 0024 §4). The path comes from
//! `TW_FILES_BOOKMARKS`; unset = the feature is off (an empty list, no star, nothing imported). The file holds
//! `{"items": [{root, path, title?, dir, added}]}`, is read on every request (it stays tiny) and rewritten
//! atomically (temp file beside it + rename) under one lock, so two clicks never lose each other's change.
//!
//! [`import`] pulls the `file` and `folder` items of Obsidian's `.obsidian/bookmarks.json` from every Obsidian
//! root, groups flattened, merged by (root, path): re-running it adds only what is new. Obsidian's file is only
//! ever read. A bookmark whose target no longer resolves (gone, renamed, blocked) is listed as `missing`.

use crate::access::NotFound;
use crate::{Files, obsidian_root};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Obsidian's bookmark store, relative to an Obsidian root.
pub const OBSIDIAN_FILE: &str = ".obsidian/bookmarks.json";

/// One bookmark. `(root, path)` is its identity; `path` is root-relative with `/`, no leading or trailing slash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub root: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub dir: bool,
    /// Epoch seconds.
    pub added: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default)]
    items: Vec<Bookmark>,
}

/// Why a bookmark request failed: the read refusal (→ 404, also "feature off"), or the store file itself
/// (unreadable, corrupt, not writable → 500 — never answered with an empty list a later write would overwrite).
#[derive(Debug, PartialEq, Eq)]
pub enum BmErr {
    NotFound,
    Store(String),
}

impl From<NotFound> for BmErr {
    fn from(_: NotFound) -> Self {
        BmErr::NotFound
    }
}

pub struct Store {
    path: Option<PathBuf>,
    lock: Mutex<()>,
}

impl Store {
    pub fn new(path: Option<PathBuf>) -> Self {
        Store { path, lock: Mutex::new(()) }
    }

    /// `TW_FILES_BOOKMARKS` → the store; unset or empty = off.
    pub fn from_env() -> Self {
        Self::new(std::env::var("TW_FILES_BOOKMARKS").ok().filter(|s| !s.trim().is_empty()).map(PathBuf::from))
    }

    pub fn enabled(&self) -> bool {
        self.path.is_some()
    }

    fn load(&self) -> Result<Vec<Bookmark>, BmErr> {
        let Some(path) = &self.path else { return Ok(Vec::new()) };
        match std::fs::read(path) {
            Ok(b) => serde_json::from_slice::<StoreFile>(&b)
                .map(|s| s.items)
                .map_err(|e| BmErr::Store(format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(BmErr::Store(format!("{}: {e}", path.display()))),
        }
    }

    fn save(&self, items: Vec<Bookmark>) -> Result<(), BmErr> {
        let Some(path) = &self.path else { return Err(BmErr::NotFound) };
        let err = |e: &dyn std::fmt::Display| BmErr::Store(format!("{}: {e}", path.display()));
        let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
        let body = serde_json::to_vec_pretty(&StoreFile { items }).map_err(|e| err(&e))?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| err(&e))?;
        tmp.write_all(&body).map_err(|e| err(&e))?;
        tmp.as_file().sync_all().map_err(|e| err(&e))?;
        tmp.persist(path).map_err(|e| err(&e.error))?;
        Ok(())
    }

    /// Read, change, write — under the lock. `change` returns whether it changed anything (no write otherwise).
    fn update<R>(&self, change: impl FnOnce(&mut Vec<Bookmark>) -> (bool, R)) -> Result<R, BmErr> {
        if !self.enabled() {
            return Err(BmErr::NotFound);
        }
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut items = self.load()?;
        let (changed, r) = change(&mut items);
        if changed {
            self.save(items)?;
        }
        Ok(r)
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `/a/b/` → `a/b`: the form tree paths and Obsidian paths share.
fn norm(path: &str) -> String {
    path.trim().trim_matches('/').to_string()
}

/// `GET /bookmarks` — `{enabled, items: [{root, path, title?, dir, added, missing}]}` in stored order. `dir` is
/// re-read from disk while the target resolves; `missing` = unknown root, gone or blocked.
pub fn list(f: &Files) -> Result<Value, BmErr> {
    let items = f.bookmarks.load()?;
    let out: Vec<Value> = items
        .into_iter()
        .map(|b| {
            let target = f.root(&b.root).and_then(|r| r.resolve(&b.path)).ok();
            let dir = target.as_ref().map(|t| t.is_dir()).unwrap_or(b.dir);
            json!({
                "root": b.root, "path": b.path, "title": b.title, "dir": dir, "added": b.added,
                "missing": target.is_none(),
            })
        })
        .collect();
    Ok(json!({ "enabled": f.bookmarks.enabled(), "items": out }))
}

/// `POST /bookmarks {root, path, title?}` — star an existing file or folder (resolved like every read, so a
/// blocked or absent path is the same 404). Starring it again only updates a given title. Answers [`list`].
pub fn add(f: &Files, root: &str, path: &str, title: Option<&str>) -> Result<Value, BmErr> {
    let path = norm(path);
    let target = f.root(root)?.resolve(&path)?;
    let title = title.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string);
    let fresh = Bookmark { root: root.to_string(), path, title, dir: target.is_dir(), added: now() };
    f.bookmarks.update(|items| match items.iter_mut().find(|b| b.root == fresh.root && b.path == fresh.path) {
        Some(b) if fresh.title.is_some() && b.title != fresh.title => {
            b.title = fresh.title;
            (true, ())
        }
        Some(_) => (false, ()),
        None => {
            items.push(fresh);
            (true, ())
        }
    })?;
    list(f)
}

/// `DELETE /bookmarks?root&path` — unstar; no resolve, so a missing target can be dropped. Answers [`list`].
pub fn remove(f: &Files, root: &str, path: &str) -> Result<Value, BmErr> {
    let path = norm(path);
    f.bookmarks.update(|items| {
        let n = items.len();
        items.retain(|b| !(b.root == root && b.path == path));
        (items.len() != n, ())
    })?;
    list(f)
}

/// The bookmarks of one Obsidian `bookmarks.json` for root `key`: `file` and `folder` items, groups flattened in
/// order; `url`, `search`, `heading`, `block`, `graph` and anything unknown are counted as skipped. `ctime` (ms)
/// becomes `added`; a missing one is `now`.
pub fn obsidian_items(doc: &Value, key: &str, now: u64) -> (Vec<Bookmark>, usize) {
    fn walk(items: &[Value], key: &str, now: u64, out: &mut Vec<Bookmark>, skipped: &mut usize) {
        for it in items {
            match it["type"].as_str() {
                Some("group") => walk(it["items"].as_array().map(Vec::as_slice).unwrap_or(&[]), key, now, out, skipped),
                Some(t @ ("file" | "folder")) => {
                    let path = norm(it["path"].as_str().unwrap_or(""));
                    if path.is_empty() {
                        *skipped += 1;
                        continue;
                    }
                    out.push(Bookmark {
                        root: key.to_string(),
                        path,
                        title: it["title"].as_str().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string),
                        dir: t == "folder",
                        added: it["ctime"].as_u64().map(|ms| ms / 1000).unwrap_or(now),
                    });
                }
                _ => *skipped += 1,
            }
        }
    }
    let (mut out, mut skipped) = (Vec::new(), 0);
    walk(doc["items"].as_array().map(Vec::as_slice).unwrap_or(&[]), key, now, &mut out, &mut skipped);
    (out, skipped)
}

/// Merge `incoming` into `items` by (root, path): a known bookmark keeps the earlier `added` and gains a title
/// only when it has none; a new one is appended. Returns (added, changed).
pub fn merge(items: &mut Vec<Bookmark>, incoming: Vec<Bookmark>) -> (usize, bool) {
    let (mut added, mut changed) = (0, false);
    for b in incoming {
        match items.iter_mut().find(|x| x.root == b.root && x.path == b.path) {
            Some(x) => {
                if b.added < x.added {
                    x.added = b.added;
                    changed = true;
                }
                if x.title.is_none() && b.title.is_some() {
                    x.title = b.title;
                    changed = true;
                }
            }
            None => {
                items.push(b);
                added += 1;
                changed = true;
            }
        }
    }
    (added, changed)
}

/// `POST /bookmarks/import` — merge Obsidian's bookmarks of every Obsidian root (a root without the file is
/// passed over). Off → `{enabled: false, added: 0}`. Answers [`list`] plus `added` and `skipped`.
pub fn import(f: &Files) -> Result<Value, BmErr> {
    if !f.bookmarks.enabled() {
        return Ok(json!({ "enabled": false, "items": [], "added": 0, "skipped": 0 }));
    }
    let (mut incoming, mut skipped) = (Vec::new(), 0);
    for root in f.roots.iter().filter(|r| obsidian_root(&r.key)) {
        let Ok(file) = root.resolve(OBSIDIAN_FILE) else { continue };
        let bytes = std::fs::read(&file).map_err(|e| BmErr::Store(format!("{}: {e}", file.display())))?;
        let doc: Value = serde_json::from_slice(&bytes).map_err(|e| BmErr::Store(format!("{}: {e}", file.display())))?;
        let (items, s) = obsidian_items(&doc, &root.key, now());
        incoming.extend(items);
        skipped += s;
    }
    let added = f.bookmarks.update(|items| {
        let (added, changed) = merge(items, incoming);
        (changed, added)
    })?;
    let mut out = list(f)?;
    out["added"] = json!(added);
    out["skipped"] = json!(skipped);
    Ok(out)
}
