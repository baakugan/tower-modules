//! TriebWerk module `files` — a file browser over configured roots that edits text files on the writable ones
//! (ADR 0024; editing: ADR 0039).
//!
//! Page `#files&r=<root>&p=<path>`: a lazy folder tree and a viewer that renders Markdown Obsidian-style and
//! code with syntax highlighting, all on the server. No tables, no entities, no MCP tool.
//!
//! Roots come from `TW_FILES_ROOTS=key=/path,…` (unset → "No roots configured"). Every client path goes
//! through [`access::Root::resolve`] (canonicalise + prefix check + block list); every refusal is a 404 —
//! for a write too, so a refused `PUT` never says a blocked file exists and never creates one.
//! A root may be written only when its key is in `TW_FILES_WRITABLE` (unset = read-only everywhere);
//! `TW_FILES_HOME=key:path` is the file a bare `#files` opens.
//!
//! Routes (nested under `/api/m/files`, behind the kernel's auth + CSRF):
//! - `GET /roots` — `{roots: [{key, label, obsidian, writable, abs}], home: {r, p} | null}`
//! - `GET /tree?r&p` — one folder level: dirs first, each group newest first (created, mtime as fallback);
//!   `ignored` = matched by .gitignore (shown dimmed)
//! - `GET /file?r&p` — `{kind: markdown|csv|code|text|image|pdf|canvas|binary|too_large, html?, frontmatter?, canvas?, size, mtime, …}`
//! - `GET /source?r&p` — `{text, sha, eol}` for the editor: text kinds on a writable root, else 404
//! - `PUT /file?r&p` — `{text, base}` rewrites one **existing** text file, and only while its bytes still hash
//!   to `base` (else 409 `{error:"changed", sha, mtime}`). Atomic (temp file in the same dir + rename), original
//!   mode kept. No create, rename or delete (ADR 0039 §1–§4). Each save is an undo step of the user (ADR 0062):
//!   journaled under [`UNDO_ENTITY`], answered with `batch`; [`FilesUndo`] puts the old text back.
//! - `GET /raw?r&p` — the bytes (images/PDF ≤ 5 MB; SVG and text as `text/plain`), `inline`, `nosniff`
//! - `GET /search?r&q&mode=name|text` — filename filter (index) or full text (`rg --json`), ≤ 200 hits
//! - `GET /style.css` — the syntax-theme classes for light and dark, in `@layer modules` (the module's own
//!   `ui/files.css` is served in `/modules.css`, ADR 0060)
//! - `GET /bookmarks` · `POST /bookmarks {root, path, title?}` · `DELETE /bookmarks?root&path` ·
//!   `POST /bookmarks/import` — the page's starred files and folders, a JSON file at `TW_FILES_BOOKMARKS`
//!   (unset = off); see [`bookmarks`]

pub mod access;
pub mod bookmarks;
pub mod index;
pub mod render;

use access::{NotFound, Root};
use index::Index;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tower_core::module::{Module, UiCss};
use tower_core::undo::{AuditEntry, UndoHook};

pub const ID: &str = "files";
/// Text above this is not rendered.
pub const TEXT_MAX: u64 = 2 * 1024 * 1024;
/// Raw images/PDF above this are refused.
pub const RAW_MAX: u64 = 5 * 1024 * 1024;
/// Entries per folder level before "N more".
pub const LEVEL_MAX: usize = 2000;
pub const SEARCH_MAX: usize = 200;
const INDEX_TTL: Duration = Duration::from_secs(60);
/// The `PUT /file` body cap: the largest legal JSON body holding a `TEXT_MAX` file. The kernel's app-wide limit
/// is 40 MB, so without this the write route would buffer anything that size before the module looks at it.
const WRITE_BODY_MAX: usize = 2 * TEXT_MAX as usize + 64 * 1024;

/// The module's runtime state: roots + one lazily built filename index per root.
pub struct Files {
    pub roots: Vec<Root>,
    /// Root keys `PUT /file` may write (`TW_FILES_WRITABLE`). Empty = the page is read-only everywhere.
    pub writable: HashSet<String>,
    /// What a bare `#files` opens (`TW_FILES_HOME=key:path`); [`roots_value`] only reports it while it resolves
    /// to a file, so a deleted or blocked home disappears instead of erroring on every page open.
    pub home: Option<(String, String)>,
    /// The page's bookmarks (`TW_FILES_BOOKMARKS`); off unless set.
    pub bookmarks: bookmarks::Store,
    indexes: Mutex<HashMap<String, (Instant, Arc<Index>)>>,
}

impl Files {
    pub fn new(roots: Vec<Root>, writable: &str, home: &str) -> Self {
        Files {
            roots,
            writable: parse_writable(writable),
            home: parse_home(home),
            bookmarks: bookmarks::Store::new(None),
            indexes: Mutex::new(HashMap::new()),
        }
    }

    pub fn from_env() -> Self {
        let mut f = Self::new(
            access::parse_roots(&std::env::var("TW_FILES_ROOTS").unwrap_or_default()),
            &std::env::var("TW_FILES_WRITABLE").unwrap_or_default(),
            &std::env::var("TW_FILES_HOME").unwrap_or_default(),
        );
        f.bookmarks = bookmarks::Store::from_env();
        f
    }

    pub fn root(&self, key: &str) -> Result<&Root, NotFound> {
        self.roots.iter().find(|r| r.key == key).ok_or(NotFound)
    }

    /// May files under this root be written? (ADR 0039 §2 — an unknown key is simply never writable.)
    pub fn is_writable(&self, key: &str) -> bool {
        self.writable.contains(key)
    }

    /// The root's filename index, rebuilt when older than [`INDEX_TTL`] (blocking: call off the async core).
    pub fn index(&self, root: &Root) -> Arc<Index> {
        if let Some((t, i)) = self.indexes.lock().unwrap().get(&root.key)
            && t.elapsed() < INDEX_TTL
        {
            return i.clone();
        }
        let i = Arc::new(Index::build(root));
        self.indexes.lock().unwrap().insert(root.key.clone(), (Instant::now(), i.clone()));
        i
    }
}

/// Is the root with this key an Obsidian vault? (Open in Obsidian, the bookmarks import.)
pub fn obsidian_root(key: &str) -> bool {
    key == "vault"
}

fn mtime(m: &std::fs::Metadata) -> Option<u64> {
    m.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// Creation time (epoch seconds) via `statx` `btime` — ext4/btrfs/xfs record it. `None` where the
/// filesystem does not (statx reports no `STATX_BTIME`) or off Linux; the tree then falls back to mtime.
#[cfg(target_os = "linux")]
fn created_secs(target: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(target.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statx = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statx(libc::AT_FDCWD, c.as_ptr(), 0, libc::STATX_BTIME, &mut st) };
    if rc != 0 || st.stx_mask & libc::STATX_BTIME == 0 || st.stx_btime.tv_sec <= 0 {
        return None;
    }
    Some(st.stx_btime.tv_sec as u64)
}

#[cfg(not(target_os = "linux"))]
fn created_secs(_target: &std::path::Path) -> Option<u64> {
    None
}

/// One folder level's order: dirs first, then within each group newest first (created, mtime as
/// fallback, ties by name) — the page opens with the newest things at the top.
fn sort_entries(entries: &mut [Value]) {
    entries.sort_by(|a, b| {
        let (ad, bd) = (a["dir"].as_bool().unwrap_or(false), b["dir"].as_bool().unwrap_or(false));
        bd.cmp(&ad).then_with(|| {
            let (ac, bc) = (a["created"].as_u64().unwrap_or(0), b["created"].as_u64().unwrap_or(0));
            bc.cmp(&ac).then_with(|| {
                let (an, bn) = (a["name"].as_str().unwrap_or(""), b["name"].as_str().unwrap_or(""));
                an.to_lowercase().cmp(&bn.to_lowercase()).then(an.cmp(bn))
            })
        })
    });
}

fn ext(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
}

/// Bytes of a readable preview for binary and too-large files.
const HEX_PREVIEW: usize = 256;

fn head_bytes(path: &Path, n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };
    let mut got = 0;
    while got < n {
        match f.read(&mut buf[got..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => got += k,
        }
    }
    buf.truncate(got);
    buf
}

/// Attach the first `HEX_PREVIEW` bytes of a file as rows of `{offset, bytes, ascii}`.
fn add_hex_preview(out: &mut Value, bytes: &[u8], total_len: u64) {
    let take = bytes.len().min(HEX_PREVIEW);
    let mut rows = Vec::new();
    for (i, chunk) in bytes[..take].chunks(16).enumerate() {
        let mut hex = String::with_capacity(47);
        for j in 0..16 {
            if j > 0 {
                hex.push_str(if j == 8 { "  " } else { " " });
            }
            match chunk.get(j) {
                Some(b) => hex.push_str(&format!("{b:02x}")),
                None => hex.push_str("  "),
            }
        }
        let ascii: String = chunk
            .iter()
            .map(|&b| if (0x20..=0x7e).contains(&b) { b as char } else { '.' })
            .collect();
        rows.push(json!({ "offset": format!("{:08x}", i * 16), "bytes": hex.trim_end(), "ascii": ascii }));
    }
    out["hex"] = Value::Array(rows);
    out["hex_truncated"] = json!(total_len > take as u64);
}

/// `TW_FILES_WRITABLE=vault,hermes` → the key set. Unset = empty = the whole page stays read-only, so a dev or
/// test server never gains a write surface by accident.
fn parse_writable(spec: &str) -> HashSet<String> {
    spec.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// `TW_FILES_HOME=vault:_daily/todo-list.md` → `(root key, root-relative path)`; `None` when malformed.
fn parse_home(spec: &str) -> Option<(String, String)> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }
    let (k, p) = spec.split_once(':')?;
    let (k, p) = (k.trim(), p.trim().trim_start_matches('/'));
    if k.is_empty() || p.is_empty() {
        tracing::warn!("TW_FILES_HOME: ignoring `{spec}` (want key:path)");
        return None;
    }
    Some((k.to_string(), p.to_string()))
}

pub fn roots_value(f: &Files) -> Value {
    // `home` is reported only while it still resolves to a file: a deleted or blocked home falls back to the
    // first root instead of breaking every open of the page.
    let home = f.home.as_ref().and_then(|(k, p)| {
        let root = f.root(k).ok()?;
        root.resolve(p).ok().filter(|t| t.is_file())?;
        Some(json!({ "r": k, "p": p }))
    });
    json!({
        "roots": f.roots.iter().map(|r| json!({
            "key": r.key,
            "label": r.canon.to_string_lossy().replace("/home/julian", "~"),
            "obsidian": obsidian_root(&r.key),
            "writable": f.is_writable(&r.key),
            "abs": r.canon.to_string_lossy(),
        })).collect::<Vec<_>>(),
        "home": home,
    })
}

/// One folder level. Hidden: blocked names, symlinks leaving the root or hitting the block list.
pub fn tree(f: &Files, key: &str, rel: &str) -> Result<Value, NotFound> {
    let root = f.root(key)?;
    let dir = root.resolve(rel)?;
    if !dir.is_dir() {
        return Err(NotFound);
    }
    let base = root.rel_of(&dir).ok_or(NotFound)?;
    // gitignore matching for the "ignored" flag (shown dimmed, not hidden: the vault ignores projects/hermes)
    let gi = gitignore_for(root, &dir);
    let mut entries = Vec::new();
    for e in std::fs::read_dir(&dir).map_err(|_| NotFound)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let child = if base.is_empty() { name.clone() } else { format!("{base}/{name}") };
        // resolve() applies the full rule set, incl. symlink targets
        let Ok(target) = root.resolve(&child) else { continue };
        let Ok(meta) = std::fs::metadata(&target) else { continue };
        let is_dir = meta.is_dir();
        let link = e.file_type().map(|t| t.is_symlink()).unwrap_or(false);
        let ignored = gi.as_ref().is_some_and(|g| g.matched_path_or_any_parents(e.path(), is_dir).is_ignore());
        entries.push(json!({
            "name": name, "path": child, "dir": is_dir, "size": if is_dir { Value::Null } else { json!(meta.len()) },
            "mtime": mtime(&meta), "created": created_secs(&target).or_else(|| mtime(&meta)),
            "link": link, "ignored": ignored,
        }));
    }
    sort_entries(&mut entries);
    let total = entries.len();
    entries.truncate(LEVEL_MAX);
    Ok(json!({ "root": key, "path": base, "entries": entries, "more": total.saturating_sub(LEVEL_MAX) }))
}

/// The gitignore of the repo `dir` is in (nearest `.git` upwards, never above the root). Only `.gitignore`:
/// the flag's tooltip says "gitignored" (the vault's ripgrep `.ignore` re-includes projects/hermes).
fn gitignore_for(root: &Root, dir: &Path) -> Option<ignore::gitignore::Gitignore> {
    let mut repo = None;
    let mut cur = Some(dir);
    while let Some(d) = cur {
        if d.join(".git").exists() {
            repo = Some(d.to_path_buf());
            break;
        }
        if d == root.canon {
            break;
        }
        cur = d.parent();
    }
    let repo = repo?;
    let mut b = ignore::gitignore::GitignoreBuilder::new(&repo);
    // every .gitignore from the repo root down to `dir` (nested ones refine)
    let mut d = dir.to_path_buf();
    let mut chain = vec![];
    loop {
        chain.push(d.clone());
        if d == repo || !d.pop() {
            break;
        }
    }
    for d in chain.iter().rev() {
        b.add(d.join(".gitignore"));
    }
    b.build().ok()
}

/// One file for the viewer.
pub fn file(f: &Files, key: &str, rel: &str) -> Result<Value, NotFound> {
    let root = f.root(key)?;
    // A note wiki-link href carries the raw target (`_daily/x`, no `.md`): when it is not a file
    // as-is, resolve it through the filename index so kernel note links land on the right file.
    let rel = match root.resolve(rel) {
        Ok(p) if p.is_file() => root.rel_of(&p).ok_or(NotFound)?,
        _ => f.index(root).resolve(root, "", rel).ok_or(NotFound)?,
    };
    let path = root.resolve(&rel)?;
    let meta = std::fs::metadata(&path).map_err(|_| NotFound)?;
    if !meta.is_file() {
        return Err(NotFound);
    }
    let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
    let e = ext(&name);
    let mut out = json!({
        "root": key, "path": rel, "name": name, "size": meta.len(), "mtime": mtime(&meta),
        "created": created_secs(&path).or_else(|| mtime(&meta)),
        "abs": path.to_string_lossy(), "raw": render::raw_href(key, &rel),
    });
    let set = |out: &mut Value, k: &str, v: Value| {
        out[k] = v;
    };
    if render::is_image_ext(&e) || e == "svg" {
        let kind = if e == "svg" { "text" } else if meta.len() > RAW_MAX { "too_large" } else { "image" };
        if kind != "text" {
            set(&mut out, "kind", json!(kind));
            return Ok(out);
        }
    }
    if e == "pdf" {
        set(&mut out, "kind", json!(if meta.len() > RAW_MAX { "too_large" } else { "pdf" }));
        return Ok(out);
    }
    if meta.len() > TEXT_MAX {
        set(&mut out, "kind", json!("too_large"));
        let head = head_bytes(&path, HEX_PREVIEW);
        if !head.is_empty() {
            add_hex_preview(&mut out, &head, meta.len());
        }
        return Ok(out);
    }
    let bytes = std::fs::read(&path).map_err(|_| NotFound)?;
    let Some(text) = as_text(&bytes) else {
        set(&mut out, "kind", json!("binary"));
        add_hex_preview(&mut out, &bytes, meta.len());
        return Ok(out);
    };
    if e == "csv" || e == "tsv" {
        let (html, rows, cols) = render::csv_table(text);
        set(&mut out, "kind", json!("csv"));
        set(&mut out, "html", json!(html));
        set(&mut out, "lang", json!(format!("CSV {rows}×{cols}")));
        return Ok(out);
    }
    if e == "md" || e == "markdown" {
        let idx = f.index(root);
        let n = render::markdown(text, root, &idx, &rel);
        set(&mut out, "kind", json!("markdown"));
        set(&mut out, "html", json!(n.html));
        set(&mut out, "frontmatter", match n.frontmatter {
            Some(fm) => Value::Array(fm.into_iter().map(|(k, v)| json!([k, v])).collect()),
            None => Value::Null,
        });
        set(&mut out, "obsidian", json!(obsidian_root(key)));
        return Ok(out);
    }
    if e == "canvas" {
        // Obsidian canvas: JSON of positioned nodes and edges. Text nodes are markdown — rendered here like
        // notes (wiki-links resolve against this root). Invalid JSON falls through to the text branch below.
        if let Ok(mut cv) = serde_json::from_str::<Value>(text) {
            if let Some(nodes) = cv.get_mut("nodes").and_then(Value::as_array_mut) {
                let idx = f.index(root);
                for n in nodes.iter_mut() {
                    if n.get("type").and_then(Value::as_str) == Some("text") {
                        if let Some(t) = n.get("text").and_then(Value::as_str) {
                            n["html"] = json!(render::markdown(t, root, &idx, &rel).html);
                        }
                    }
                }
            }
            set(&mut out, "kind", json!("canvas"));
            set(&mut out, "canvas", cv);
            return Ok(out);
        }
    }
    let first = text.lines().next().unwrap_or("");
    let kind = if render::knows(&name, first) { "code" } else { "text" };
    set(&mut out, "kind", json!(kind));
    set(&mut out, "html", json!(render::code_file(text, &name)));
    set(&mut out, "lines", json!(text.lines().count()));
    if kind == "code" {
        set(&mut out, "lang", json!(render::lang_name(&name, text)));
    }
    Ok(out)
}

/// The shared text check of the viewer (`/file`) and the editor (`/source`): valid UTF-8, no NUL in the head.
/// `None` is the viewer's `binary` and, for a write, "not a file the editor knows".
fn as_text(bytes: &[u8]) -> Option<&str> {
    let sniff = &bytes[..bytes.len().min(8000)];
    match std::str::from_utf8(bytes) {
        Ok(s) if !sniff.contains(&0) => Some(s),
        _ => None,
    }
}

/// sha256 hex of the bytes — the optimistic-concurrency base of the editor (ADR 0039 §3). Of ≤ 2 MB this is
/// microseconds, which is why it beats an mtime+size comparison against fast Syncthing and Hermes writes.
fn sha_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().fold(String::with_capacity(64), |mut s, b| {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Line endings as they are on disk: a `<textarea>` hands back LF, so the page converts a CRLF file back before
/// saving (ADR 0039 §5).
fn eol_of(bytes: &[u8]) -> &'static str {
    if bytes.windows(2).any(|w| w == b"\r\n") { "crlf" } else { "lf" }
}

/// What a read-for-edit or a write targets: an existing **text** file on a root named in `TW_FILES_WRITABLE`,
/// reached through the same resolver as every read. Every miss is the plain [`NotFound`] → 404, so a write probe
/// cannot tell "blocked" from "absent" from "read-only root", and nothing is ever created by a refused write.
fn writable_target(f: &Files, key: &str, rel: &str) -> Result<(Root, PathBuf), NotFound> {
    if !f.is_writable(key) {
        return Err(NotFound);
    }
    let root = f.root(key)?;
    let path = root.resolve(rel)?;
    if !path.is_file() {
        return Err(NotFound);
    }
    Ok((root.clone(), path))
}

/// The editor's payload for one file: its source text and the sha the `PUT` must later present as `base`.
pub fn source(f: &Files, key: &str, rel: &str) -> Result<Value, NotFound> {
    let (root, path) = writable_target(f, key, rel)?;
    let meta = std::fs::metadata(&path).map_err(|_| NotFound)?;
    if meta.len() > TEXT_MAX {
        return Err(NotFound);
    }
    let bytes = std::fs::read(&path).map_err(|_| NotFound)?;
    let text = as_text(&bytes).ok_or(NotFound)?;
    Ok(json!({
        "root": key,
        "path": root.rel_of(&path).ok_or(NotFound)?,
        "text": text,
        "sha": sha_hex(&bytes),
        "eol": eol_of(&bytes),
        "size": meta.len(),
        "mtime": mtime(&meta),
    }))
}

/// Why a write did not happen. Everything but [`WriteErr::Conflict`] and [`WriteErr::Journal`] answers like a read
/// refusal.
#[derive(Debug, PartialEq, Eq)]
pub enum WriteErr {
    NotFound,
    /// The file on disk is no longer what the editor loaded; `sha`/`mtime` are the current ones.
    Conflict { sha: String, mtime: Option<u64> },
    /// The new text is over [`TEXT_MAX`].
    TooLarge,
    /// The undo journal could not be written; the file was left as it was.
    Journal(String),
}

/// Pseudo-entity of text-file saves in the undo journal (ADR 0062). One entry per save: row_id 0,
/// field `<root key>:<root-relative path>`, old `{text, sha}`, new `{sha}`.
pub const UNDO_ENTITY: &str = "_files";

/// The current bytes of a writable text file: the same set `/source` hands out (text, ≤ TEXT_MAX), reached through
/// [`writable_target`]. Returns the root, the canonical path and the bytes.
fn current_text(f: &Files, key: &str, rel: &str) -> Result<(Root, PathBuf, Vec<u8>), NotFound> {
    let (root, path) = writable_target(f, key, rel)?;
    let cur = std::fs::read(&path).map_err(|_| NotFound)?;
    if cur.len() as u64 > TEXT_MAX || as_text(&cur).is_none() {
        return Err(NotFound);
    }
    Ok((root, path, cur))
}

/// Replace the file at the canonical `path` with `bytes`: a temp file in the *same* directory that takes the
/// original mode, renamed onto the target — atomic, and a symlink inside the root keeps pointing at the file it
/// rewrote.
fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let perms = std::fs::metadata(path)?.permissions();
    let dir = path.parent().ok_or_else(|| std::io::Error::other("no parent directory"))?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    {
        let file = tmp.as_file_mut();
        file.write_all(bytes)?;
        file.set_permissions(perms)?;
        file.flush()?;
        file.sync_all()?;
    }
    // rename onto the canonical target: atomic, and nothing ever holds a half-written file
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Rewrite one existing text file (ADR 0039 §1–§5) as an undo step of `user` (ADR 0062). Only while the bytes on
/// disk still hash to `base`; the old text is journaled first and the file replaced inside the same transaction, so
/// a failed write leaves no step and a failed journal leaves the file untouched. The answer carries `batch`.
pub fn write(f: &Files, c: &mut rusqlite::Connection, key: &str, rel: &str, text: &str, base: &str, user: &str) -> Result<Value, WriteErr> {
    let nf = || WriteErr::NotFound;
    let (root, path, cur) = current_text(f, key, rel).map_err(|_| nf())?;
    let sha = sha_hex(&cur);
    if !base.eq_ignore_ascii_case(&sha) {
        // Obsidian, Syncthing or Hermes wrote it since the editor loaded it (or `base` is junk): never silently.
        let meta = std::fs::metadata(&path).ok();
        return Err(WriteErr::Conflict { sha, mtime: meta.as_ref().and_then(mtime) });
    }
    let bytes = text.as_bytes();
    if bytes.len() as u64 > TEXT_MAX {
        return Err(WriteErr::TooLarge);
    }
    let rel = root.rel_of(&path).ok_or_else(nf)?;
    let new_sha = sha_hex(bytes);
    let jerr = |e: anyhow::Error| WriteErr::Journal(format!("{e:#}"));
    let tx = c.transaction().map_err(|e| jerr(e.into()))?;
    // the old text is valid UTF-8 by `current_text`, so the undo restores it byte for byte
    let old = json!({ "text": as_text(&cur), "sha": sha });
    let field = format!("{key}:{rel}");
    // a save that changes no byte is no undo step (Cmd+Z would undo nothing)
    let batch = if new_sha == sha {
        None
    } else {
        tower_core::undo::step(&tx, user, &format!("Save {rel}"), UNDO_ENTITY, 0, "save", Some(&field), &old, &json!({ "sha": new_sha }), false).map_err(jerr)?
    };
    replace(&path, bytes).map_err(|_| nf())?;
    tx.commit().map_err(|e| jerr(e.into()))?;
    let meta = std::fs::metadata(&path).map_err(|_| nf())?;
    tracing::info!(user, root = key, path = %rel, bytes = bytes.len(), "mod-files: saved");
    Ok(json!({ "sha": new_sha, "mtime": mtime(&meta), "size": meta.len(), "batch": batch }))
}

/// Undo of a save: puts the journaled old text back. The target is re-resolved through [`writable_target`] (roots,
/// block list, canonicalisation, writable keys as configured *now*) — the stored path is never trusted. Refuses when
/// the file is gone, no longer writable, or no longer the bytes the save wrote (changed meanwhile: never clobbered).
pub struct FilesUndo {
    pub files: Arc<Files>,
}

impl UndoHook for FilesUndo {
    fn entity(&self) -> &'static str {
        UNDO_ENTITY
    }

    fn revert(&self, tx: &rusqlite::Transaction, batch: i64, actor: &str, e: &AuditEntry) -> anyhow::Result<bool> {
        let field = e.field.as_deref().unwrap_or_default();
        let (key, rel) = field.split_once(':').ok_or_else(|| anyhow::anyhow!("file undo entry without a root: {field}"))?;
        let (old_text, old_sha, saved_sha) = match (e.old["text"].as_str(), e.old["sha"].as_str(), e.new["sha"].as_str()) {
            (Some(t), Some(o), Some(n)) => (t, o, n),
            _ => anyhow::bail!("file undo entry for {field} lacks its text or sha"),
        };
        let (_, path, cur) = current_text(&self.files, key, rel).map_err(|_| anyhow::anyhow!("{rel} is gone or not writable any more"))?;
        let sha = sha_hex(&cur);
        if sha.eq_ignore_ascii_case(old_sha) {
            return Ok(false);
        }
        if !sha.eq_ignore_ascii_case(saved_sha) {
            anyhow::bail!("{rel} changed on disk after the save; not undone");
        }
        // journal first: a failed audit aborts before the file is touched, a failed replace rolls the audit back
        tower_core::write::audit_pub(tx, batch, actor, UNDO_ENTITY, 0, "save", Some(field), &json!({ "text": as_text(&cur), "sha": sha }), &json!({ "sha": old_sha }))?;
        replace(&path, old_text.as_bytes())?;
        tracing::info!(user = actor, root = key, path = rel, "mod-files: save undone");
        Ok(true)
    }
}

/// MIME for the raw route. Never `text/html` or `image/svg+xml` (both can run script).
pub fn raw_mime(name: &str) -> &'static str {
    let e = ext(name);
    match e.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "pdf" => tower_files::mime_for(&e),
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        _ => "text/plain; charset=utf-8",
    }
}

/// The bytes of a file for `/raw` (≤ RAW_MAX for images/PDF, ≤ TEXT_MAX for anything else).
pub fn raw(f: &Files, key: &str, rel: &str) -> Result<(Vec<u8>, &'static str), NotFound> {
    let root = f.root(key)?;
    let path = root.resolve(rel)?;
    let meta = std::fs::metadata(&path).map_err(|_| NotFound)?;
    let mime = raw_mime(&path.to_string_lossy());
    let cap = if mime.starts_with("text/") { TEXT_MAX } else { RAW_MAX };
    if !meta.is_file() || meta.len() > cap {
        return Err(NotFound);
    }
    Ok((std::fs::read(&path).map_err(|_| NotFound)?, mime))
}

/// `rg` glob exclusions mirroring the block list (defence in depth: every hit is re-resolved anyway).
fn rg_globs(root: &Root) -> Vec<String> {
    let mut g: Vec<&str> = vec![
        ".git", "node_modules", "target", "target-wt", ".venv", "venv", ".venvs", "__pycache__", "cache", ".cache",
        "auth.json", "auth.lock", ".ssh", ".gnupg", ".netrc", ".npmrc", ".pypirc", ".git-credentials", ".env*", "*.env",
        "*credential*", "*Credential*", "*secret*", "*Secret*", "*-sa.json", "id_rsa*", "id_dsa*", "id_ecdsa*",
        "id_ed25519*", "*.pem", "*.key", "*.p12", "*.pfx", "*.kdbx", "*.db", "*.db-*", "*.db.*", "*.sqlite*",
        "*history", ".obsidian*/**/data.json", "**/hindsight/config*.json",
    ];
    if root.hermes {
        g.extend([
            "sessions", "checkpoints", "audio_cache", "backups", ".curator_backups", "installs", "logs", "pastes",
            "terminal-sessions", "bot_relay", "pairing", "platforms", "state", "runtime", "memories", "processes.json",
            "pending_messages", "image_cache", "sandboxes",
        ]);
    }
    g.into_iter().map(|x| format!("!{x}")).collect()
}

/// Full text through ripgrep. Hits are re-checked by the resolver before they leave the server.
pub fn search_text(root: &Root, q: &str) -> Value {
    let rg = ["/usr/bin/rg", "/usr/local/bin/rg"].into_iter().find(|p| Path::new(p).exists()).unwrap_or("rg");
    let mut cmd = std::process::Command::new(rg);
    cmd.args(["--json", "--fixed-strings", "--ignore-case", "--hidden", "--no-follow", "--sort", "path",
              "--max-filesize", "2M", "--max-columns", "300", "--max-count", "5", "--no-config"]);
    for g in rg_globs(root) {
        cmd.arg("--glob").arg(g);
    }
    cmd.arg("--").arg(q).arg(".").current_dir(&root.canon);
    cmd.stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let Ok(out) = cmd.output() else { return json!({ "hits": [], "error": "ripgrep not available" }) };
    let mut hits = Vec::new();
    let mut truncated = false;
    for line in out.stdout.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else { continue };
        if v["type"] != "match" {
            continue;
        }
        let d = &v["data"];
        let Some(p) = d["path"]["text"].as_str() else { continue };
        let rel = p.trim_start_matches("./");
        if root.resolve(rel).is_err() {
            continue;
        }
        if hits.len() >= SEARCH_MAX {
            truncated = true;
            break;
        }
        let text = d["lines"]["text"].as_str().unwrap_or("").trim_end();
        let text: String = text.chars().take(240).collect();
        hits.push(json!({ "path": rel, "line": d["line_number"], "text": text }));
    }
    json!({ "hits": hits, "truncated": truncated })
}

pub fn search(f: &Files, key: &str, q: &str, mode: &str) -> Result<Value, NotFound> {
    let root = f.root(key)?;
    let q = q.trim();
    if q.chars().count() < 2 {
        return Ok(json!({ "hits": [], "truncated": false }));
    }
    if mode == "text" {
        return Ok(search_text(root, q));
    }
    let idx = f.index(root);
    let (paths, truncated) = idx.filter(q, SEARCH_MAX);
    let hits: Vec<Value> = paths.into_iter().map(|p| json!({ "path": p })).collect();
    Ok(json!({ "hits": hits, "truncated": truncated }))
}

// ── routes ──────────────────────────────────────────────────────────────────────────────────────

#[cfg(feature = "web")]
mod web {
    use super::*;
    use axum::Router;
    use axum::extract::{DefaultBodyLimit, Query, State};
    use axum::http::{HeaderValue, StatusCode, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use axum::{Extension, Json};
    use serde::Deserialize;
    use tower_core::Db;
    use tower_core::module::web::User;

    #[derive(Deserialize)]
    pub struct Q {
        #[serde(default)]
        r: String,
        #[serde(default)]
        p: String,
        #[serde(default)]
        q: String,
        #[serde(default)]
        mode: String,
    }

    /// `PUT /file` body: the new text and the sha of the bytes the editor loaded.
    #[derive(Deserialize)]
    pub struct PutIn {
        text: String,
        base: String,
    }

    /// `POST /bookmarks` body.
    #[derive(Deserialize)]
    pub struct BmIn {
        root: String,
        path: String,
        #[serde(default)]
        title: Option<String>,
    }

    /// `DELETE /bookmarks` query.
    #[derive(Deserialize)]
    pub struct BmQ {
        #[serde(default)]
        root: String,
        #[serde(default)]
        path: String,
    }

    /// The bookmark routes' body cap: `{root, path, title}` is a few hundred bytes.
    const BM_BODY_MAX: usize = 16 * 1024;

    /// The routes' state: the roots, and the database the save journals into.
    #[derive(Clone)]
    pub struct App {
        f: Arc<Files>,
        db: Arc<Db>,
    }

    type St = State<App>;

    fn nf() -> Response {
        (StatusCode::NOT_FOUND, axum::Json(json!({ "error": "Not found" }))).into_response()
    }

    /// Run blocking file work off the async core; every refusal → the same 404.
    async fn run(f: Arc<Files>, job: impl FnOnce(&Files) -> Result<Value, NotFound> + Send + 'static) -> Response {
        match tokio::task::spawn_blocking(move || job(&f)).await {
            Ok(Ok(v)) => {
                let mut r = axum::Json(v).into_response();
                r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                r
            }
            _ => nf(),
        }
    }

    pub fn routes(f: Arc<Files>, db: Arc<Db>) -> Router {
        Router::new()
            .route("/roots", get(roots_r))
            .route("/tree", get(tree_r))
            // the module's only write route (ADR 0039); its body cap is its own, the kernel allows 40 MB app-wide
            .route("/file", get(file_r).put(file_put_r).layer(DefaultBodyLimit::max(WRITE_BODY_MAX)))
            .route("/source", get(source_r))
            .route("/raw", get(raw_r))
            .route("/search", get(search_r))
            .route("/style.css", get(css_r))
            .route("/bookmarks", get(bm_list_r).post(bm_add_r).delete(bm_remove_r).layer(DefaultBodyLimit::max(BM_BODY_MAX)))
            .route("/bookmarks/import", post(bm_import_r))
            .with_state(App { f, db })
    }

    /// Bookmark work off the async core: a refusal (or the feature off) is the plain 404, a broken store file a 500.
    async fn bm(f: Arc<Files>, job: impl FnOnce(&Files) -> Result<Value, bookmarks::BmErr> + Send + 'static) -> Response {
        let mut r = match tokio::task::spawn_blocking(move || job(&f)).await {
            Ok(Ok(v)) => Json(v).into_response(),
            Ok(Err(bookmarks::BmErr::Store(e))) => {
                tracing::warn!("files bookmarks: {e}");
                (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "The bookmarks file could not be read or written" }))).into_response()
            }
            _ => return nf(),
        };
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        r
    }
    async fn bm_list_r(State(a): St) -> Response {
        bm(a.f, bookmarks::list).await
    }
    async fn bm_add_r(State(a): St, Json(b): Json<BmIn>) -> Response {
        bm(a.f, move |f| bookmarks::add(f, &b.root, &b.path, b.title.as_deref())).await
    }
    async fn bm_remove_r(State(a): St, Query(q): Query<BmQ>) -> Response {
        bm(a.f, move |f| bookmarks::remove(f, &q.root, &q.path)).await
    }
    async fn bm_import_r(State(a): St) -> Response {
        bm(a.f, bookmarks::import).await
    }

    async fn roots_r(State(a): St) -> Response {
        run(a.f, |f| Ok(roots_value(f))).await
    }
    async fn tree_r(State(a): St, Query(q): Query<Q>) -> Response {
        run(a.f, move |f| tree(f, &q.r, &q.p)).await
    }
    async fn file_r(State(a): St, Query(q): Query<Q>) -> Response {
        run(a.f, move |f| file(f, &q.r, &q.p)).await
    }
    async fn source_r(State(a): St, Query(q): Query<Q>) -> Response {
        run(a.f, move |f| source(f, &q.r, &q.p)).await
    }
    async fn file_put_r(State(a): St, Extension(u): Extension<User>, Query(q): Query<Q>, Json(b): Json<PutIn>) -> Response {
        let user = u.name;
        let res = tokio::task::spawn_blocking(move || a.db.write(|c| Ok(write(&a.f, c, &q.r, &q.p, &b.text, &b.base, &user)))).await;
        let Ok(Ok(res)) = res else { return nf() };
        let mut r = match res {
            Ok(v) => Json(v).into_response(),
            // a refused write is indistinguishable from a refused read, and it created nothing
            Err(WriteErr::NotFound) => return nf(),
            Err(WriteErr::Journal(e)) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))).into_response(),
            Err(WriteErr::TooLarge) => {
                (StatusCode::PAYLOAD_TOO_LARGE, Json(json!({ "error": "Text is larger than 2 MB" }))).into_response()
            }
            Err(WriteErr::Conflict { sha, mtime }) => (
                StatusCode::CONFLICT,
                Json(json!({ "error": "changed", "sha": sha, "mtime": mtime })),
            )
                .into_response(),
        };
        // the editor compares content hashes: a cached 200 or 409 would be a phantom
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        r
    }
    async fn search_r(State(a): St, Query(q): Query<Q>) -> Response {
        run(a.f, move |f| search(f, &q.r, &q.q, &q.mode)).await
    }
    async fn raw_r(State(a): St, Query(q): Query<Q>) -> Response {
        match tokio::task::spawn_blocking(move || raw(&a.f, &q.r, &q.p)).await {
            Ok(Ok((bytes, mime))) => {
                let mut r = bytes.into_response();
                let h = r.headers_mut();
                h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
                h.insert(header::CONTENT_DISPOSITION, HeaderValue::from_static("inline"));
                h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
                h.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
                // a PDF opens in its own tab; keep it script-free there too
                h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; sandbox"));
                r
            }
            _ => nf(),
        }
    }
    /// The syntax-theme classes (generated from syntect), linked by files.js when a file view opens; inside
    /// `@layer modules` like the module's own `files.css` (ADR 0060), so they never out-rank the kernel layers' order.
    async fn css_r() -> Response {
        let body = format!("@layer modules {{\n{}\n}}\n", render::syntax_css());
        let mut r = body.into_response();
        r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/css; charset=utf-8"));
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, max-age=300"));
        r
    }
}

pub struct FilesModule;

impl Module for FilesModule {
    fn id(&self) -> &'static str {
        ID
    }
    fn label(&self) -> &'static str {
        "Files"
    }
    fn crate_dir(&self) -> Option<&'static str> {
        Some("../tower-modules/crates/mod-files")
    }
    fn pages(&self) -> &'static [&'static str] {
        &["files"]
    }
    // no entities, no migrations, no MCP tools (ADR 0024 §4); saves journal into the kernel's undo log (ADR 0062);
    // bookmarks live in their own JSON file (`TW_FILES_BOOKMARKS`), not in the database.
    #[cfg(feature = "web")]
    fn routes(&self, host: Arc<tower_core::module::Host>) -> Option<axum::Router> {
        Some(web::routes(Arc::new(Files::from_env()), host.db.clone()))
    }
    /// The undo of a save resolves its target against the same configuration the routes use.
    fn undo_hooks(&self) -> Vec<Arc<dyn UndoHook>> {
        vec![Arc::new(FilesUndo { files: Arc::new(Files::from_env()) })]
    }
    fn ui_js(&self) -> Option<&'static str> {
        Some(include_str!("../ui/files.js"))
    }
    fn ui_css(&self) -> Option<UiCss> {
        Some(UiCss { prefix: "fv", css: include_str!("../ui/files.css") })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    /// ADR 0060 §7: the module's UI (`ui_css()` under its prefix, `ui_js()`) passes the UI lint.
    #[test]
    fn ui_lint() {
        if let Some(r) = tower_core::css_lint::report(FilesModule.id(), &tower_core::css_lint::lint_module(&FilesModule)) {
            panic!("UI lint (ADR 0060):\n{r}");
        }
        if let Some(r) = tower_core::css_lint::report(FilesModule.id(), &tower_core::js_lint::lint_js_keys(FilesModule.ui_js().unwrap_or(""))) {
            panic!("Key-listener lint (ADR 0068):\n{r}");
        }
    }

    /// An app database with the kernel's journal (`batches`, `audit_log`).
    fn db() -> rusqlite::Connection {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        tower_core::migrate(&c).unwrap();
        c
    }

    fn fx() -> (tempfile::TempDir, Files) {
        let d = tempfile::tempdir().unwrap();
        let w = |p: &str, s: &[u8]| {
            let f = d.path().join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, s).unwrap();
        };
        w("v/index.md", b"# Index\n\n[[note]]\n\n<script>x</script>");
        w("v/sub/note.md", b"needle in note");
        w("v/main.rs", b"fn main() {}\n");
        w("v/x.py", b"def f():\n    return 1\n");
        w("v/data.csv", b"name;amount\nlamp;12,50\n");
        w("v/pic.png", b"\x89PNG\r\n\x1a\n0000");
        w("v/evil.svg", b"<svg onload=alert(1)/>");
        w("v/bin.dat", b"\0\0\0\x01");
        w("v/.env", b"NEEDLE_SECRET=needle-in-env");
        w("v/.git/config", b"needle");
        w("v/ignored.log", b"x");
        w("v/.gitignore", b"*.log\n");
        w("v/sub/credentials.md", b"needle cred");
        w("h/config.yaml", b"a: needle");
        w("h/.env", b"NEEDLE=needle");
        w("h/auth.json", b"{\"needle\":1}");
        w("h/secrets/x.json", b"needle");
        w("h/sessions/s.json", b"needle");
        w("h/profiles/p/.env", b"needle");
        w("out/secret.txt", b"needle outside");
        symlink(d.path().join("out"), d.path().join("v/outlink")).unwrap();
        // editor fixtures (ADR 0039): the default file, a symlink inside the root, a CRLF file, an executable
        w("v/_daily/todo-list.md", b"- [ ] fix the lamp\n");
        w("v/notes/a.md", b"alias target\n");
        symlink(d.path().join("v/notes/a.md"), d.path().join("v/alias.md")).unwrap();
        w("v/crlf.txt", b"one\r\ntwo\r\n");
        w("v/exec.sh", b"echo hi\n");
        w("v/map.canvas", b"{\"nodes\":[{\"id\":\"a\",\"type\":\"text\",\"text\":\"# T\\n[[note]]\",\"x\":0,\"y\":0,\"width\":100,\"height\":50},{\"id\":\"g\",\"type\":\"group\",\"label\":\"G\",\"x\":0,\"y\":0,\"width\":200,\"height\":100,\"color\":\"4\"}],\"edges\":[{\"id\":\"e\",\"fromNode\":\"a\",\"toNode\":\"g\",\"fromSide\":\"bottom\",\"toSide\":\"top\",\"label\":\"L\"}]}");
        w("v/bad.canvas", b"{oops");
        fs::set_permissions(d.path().join("v/exec.sh"), fs::Permissions::from_mode(0o754)).unwrap();
        let spec = format!("vault={},hermes={}", d.path().join("v").display(), d.path().join("h").display());
        // `TW_FILES_WRITABLE=vault` — hermes stays read-only; the home is the live default file
        (d, Files::new(access::parse_roots(&spec), "vault", "vault:_daily/todo-list.md"))
    }

    fn names(v: &Value) -> Vec<String> {
        v["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn tree_hides_blocked_and_escapes() {
        let (_d, f) = fx();
        let t = tree(&f, "vault", "").unwrap();
        let n = names(&t);
        assert_eq!(n[0], "_daily", "dirs first: {n:?}");
        assert!(n.contains(&"index.md".to_string()) && n.contains(&".gitignore".to_string()));
        for bad in [".env", ".git", "outlink"] {
            assert!(!n.contains(&bad.to_string()), "{bad} listed: {n:?}");
        }
        let ig = t["entries"].as_array().unwrap().iter().find(|e| e["name"] == "ignored.log").unwrap();
        assert_eq!(ig["ignored"], true);
        assert!(!names(&tree(&f, "vault", "sub").unwrap()).contains(&"credentials.md".to_string()));
        let h = names(&tree(&f, "hermes", "").unwrap());
        assert_eq!(h, vec!["profiles".to_string(), "config.yaml".to_string()], "{h:?}");
        assert!(names(&tree(&f, "hermes", "profiles/p").unwrap()).is_empty());
        assert_eq!(tree(&f, "vault", "..").unwrap_err(), NotFound);
        assert_eq!(tree(&f, "nope", "").unwrap_err(), NotFound);
    }

    #[test]
    fn tree_sorts_newest_first() {
        let mut e = json!([
            {"name": "a.md", "dir": false, "created": 100},
            {"name": "z.md", "dir": false, "created": 300},
            {"name": "m.md", "dir": false, "created": 200},
            {"name": "old-dir", "dir": true, "created": 50},
            {"name": "new-dir", "dir": true, "created": 400},
        ])
        .as_array()
        .unwrap()
        .clone();
        sort_entries(&mut e);
        let order: Vec<&str> = e.iter().map(|x| x["name"].as_str().unwrap()).collect();
        assert_eq!(order, ["new-dir", "old-dir", "z.md", "m.md", "a.md"], "{order:?}");
    }

    #[test]
    fn tree_reports_created() {
        let (_d, f) = fx();
        let t = tree(&f, "vault", "").unwrap();
        for e in t["entries"].as_array().unwrap() {
            assert!(e["created"].as_u64().unwrap_or(0) > 0, "{} has no created: {e}", e["name"]);
        }
    }

    #[test]
    fn file_kinds() {
        let (_d, f) = fx();
        let m = file(&f, "vault", "index.md").unwrap();
        assert_eq!(m["kind"], "markdown");
        assert!(m["html"].as_str().unwrap().contains("p=sub/note.md"));
        assert!(m["html"].as_str().unwrap().contains("&lt;script&gt;"));
        assert_eq!(file(&f, "vault", "main.rs").unwrap()["kind"], "code");
        assert!(file(&f, "vault", "x.py").unwrap()["html"].as_str().unwrap().contains("class=\"sy-"));
        let csv = file(&f, "vault", "data.csv").unwrap();
        assert_eq!(csv["kind"], "csv");
        assert_eq!(csv["lang"], "CSV 2×2");
        assert!(csv["html"].as_str().unwrap().contains("<th class=\"rn\">#</th><th>name</th><th class=\"num\">amount</th>"), "{csv}");
        assert!(csv["html"].as_str().unwrap().contains("<td class=\"rn\">1</td><td>lamp</td><td class=\"num\">12,50</td>"));
        assert_eq!(file(&f, "vault", "pic.png").unwrap()["kind"], "image");
        assert_eq!(file(&f, "vault", "bin.dat").unwrap()["kind"], "binary");
        let svg = file(&f, "vault", "evil.svg").unwrap();
        assert_ne!(svg["kind"], "image");
        assert!(!svg["html"].as_str().unwrap().contains("<svg"));
        for (r, p) in [("vault", ".env"), ("vault", "outlink/secret.txt"), ("vault", "../out/secret.txt"),
                       ("hermes", ".env"), ("hermes", "auth.json"), ("hermes", "secrets/x.json"), ("hermes", "profiles/p/.env")] {
            assert_eq!(file(&f, r, p).unwrap_err(), NotFound, "{r}:{p}");
            assert_eq!(raw(&f, r, p).unwrap_err(), NotFound, "raw {r}:{p}");
        }
    }

    #[test]
    fn file_canvas() {
        let (_d, f) = fx();
        let c = file(&f, "vault", "map.canvas").unwrap();
        assert_eq!(c["kind"], "canvas");
        let nodes = c["canvas"]["nodes"].as_array().unwrap();
        let html = nodes[0]["html"].as_str().unwrap();
        assert!(html.contains("<h1"), "{html}");                      // text node rendered as markdown
        assert!(html.contains("p=sub/note.md"), "{html}");            // wiki-link resolved through the index
        assert!(nodes[1].get("html").is_none(), "{nodes:?}");         // group nodes stay untouched
        // invalid JSON is not a canvas: it falls through to the text branch
        assert_eq!(file(&f, "vault", "bad.canvas").unwrap()["kind"], "text");
    }

    #[test]
    fn file_resolves_bare_wiki_targets() {
        let (_d, f) = fx();
        // the shape a note wiki-link href carries: no `.md`, exists as `.md`
        let v = file(&f, "vault", "_daily/todo-list").unwrap();
        assert_eq!(v["path"], "_daily/todo-list.md");
        assert_eq!(v["root"], "vault");
        // truly missing still 404s
        assert_eq!(file(&f, "vault", "no/such/thing").unwrap_err(), NotFound);
        assert_eq!(file(&f, "vault", "nowhere").unwrap_err(), NotFound);
    }

    #[test]
    fn file_reports_created_and_binary_hex_preview() {
        let (_d, f) = fx();
        let bin = file(&f, "vault", "bin.dat").unwrap();
        assert_eq!(bin["kind"], "binary");
        assert!(bin["created"].as_u64().is_some(), "{bin}");
        let rows = bin["hex"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{bin}");
        assert_eq!(rows[0]["offset"], "00000000");
        assert_eq!(rows[0]["bytes"], "00 00 00 01");
        assert_eq!(rows[0]["ascii"], "....");
        assert_eq!(bin["hex_truncated"], false);
    }

    #[test]
    fn raw_never_serves_active_content() {
        let (_d, f) = fx();
        assert_eq!(raw(&f, "vault", "pic.png").unwrap().1, "image/png");
        assert_eq!(raw(&f, "vault", "evil.svg").unwrap().1, "text/plain; charset=utf-8");
        assert_eq!(raw_mime("x.html"), "text/plain; charset=utf-8");
    }

    #[test]
    fn search_respects_block_list() {
        let (_d, f) = fx();
        let names = search(&f, "vault", "note", "name").unwrap();
        assert_eq!(names["hits"][0]["path"], "sub/note.md");
        if !Path::new("/usr/bin/rg").exists() {
            return;
        }
        let v = search(&f, "vault", "needle", "text").unwrap();
        let paths: Vec<&str> = v["hits"].as_array().unwrap().iter().map(|h| h["path"].as_str().unwrap()).collect();
        assert_eq!(paths, vec!["sub/note.md"], "{v}");
        let h = search(&f, "hermes", "needle", "text").unwrap();
        let paths: Vec<&str> = h["hits"].as_array().unwrap().iter().map(|h| h["path"].as_str().unwrap()).collect();
        assert_eq!(paths, vec!["config.yaml"], "{h}");
        assert!(search(&f, "hermes", "needle-in-env", "text").unwrap()["hits"].as_array().unwrap().is_empty());
    }

    // ---- editing (ADR 0039) ---------------------------------------------------------------

    #[test]
    fn source_and_write_round_trip() {
        let (d, f) = fx();
        let s = source(&f, "vault", "index.md").unwrap();
        assert_eq!(s["text"], "# Index\n\n[[note]]\n\n<script>x</script>");
        assert_eq!(s["eol"], "lf");
        let sha = s["sha"].as_str().unwrap().to_string();
        assert_eq!(sha.len(), 64);

        let want = "# Index — edited\n";
        let out = write(&f, &mut db(), "vault", "index.md", want, &sha, "julian").unwrap();
        assert_eq!(fs::read(d.path().join("v/index.md")).unwrap(), want.as_bytes());
        assert_eq!(out["sha"], sha_hex(want.as_bytes()));
        assert_eq!(out["size"], want.len() as u64);
        assert!(out["mtime"].is_number());
        // the answer is the base of the next save
        let twice = "# Index — edited twice\n";
        assert!(write(&f, &mut db(), "vault", "index.md", twice, out["sha"].as_str().unwrap(), "julian").is_ok());

        // a stale base (Obsidian / Syncthing / Hermes wrote meanwhile) never overwrites, and reports the new sha
        match write(&f, &mut db(), "vault", "index.md", "lost edit\n", &sha, "julian").unwrap_err() {
            WriteErr::Conflict { sha: now, mtime } => {
                assert_eq!(now, sha_hex(twice.as_bytes()));
                assert!(mtime.is_some());
            }
            other => panic!("expected conflict, got {other:?}"),
        }
        // a junk base is the same refusal
        assert!(
            matches!(
                write(&f, &mut db(), "vault", "index.md", "x\n", &"0".repeat(64), "julian").unwrap_err(),
                WriteErr::Conflict { sha: now, .. } if now == sha_hex(twice.as_bytes())
            ),
            "a base that never matched is a conflict too"
        );
        assert_eq!(fs::read_to_string(d.path().join("v/index.md")).unwrap(), twice);
        // the viewer shows the saved bytes
        assert!(file(&f, "vault", "index.md").unwrap()["html"].as_str().unwrap().contains("edited twice"));
    }

    #[test]
    fn source_and_write_refusals() {
        let (d, f) = fx();
        let base = sha_hex(b"whatever");
        for (r, p) in [
            ("vault", ".env"),
            ("vault", "sub/credentials.md"),
            ("vault", ".git/config"),
            ("vault", "../out/secret.txt"),
            ("vault", "outlink/secret.txt"),
            ("vault", "nope.md"),
            ("vault", ""),
            ("vault", "notes"),
            ("vault", "pic.png"),
            ("vault", "bin.dat"),
            ("hermes", "config.yaml"),
            ("hermes", ".env"),
            ("nope", "index.md"),
        ] {
            assert_eq!(source(&f, r, p).unwrap_err(), NotFound, "source {r}:{p}");
            assert_eq!(write(&f, &mut db(), r, p, "x\n", &base, "julian").unwrap_err(), WriteErr::NotFound, "write {r}:{p}");
        }
        // a refused write creates nothing and rewrites nothing
        assert!(!d.path().join("v/nope.md").exists());
        assert_eq!(fs::read(d.path().join("v/.env")).unwrap(), b"NEEDLE_SECRET=needle-in-env");
        assert_eq!(fs::read(d.path().join("out/secret.txt")).unwrap(), b"needle outside");
        assert_eq!(fs::read(d.path().join("v/pic.png")).unwrap(), b"\x89PNG\r\n\x1a\n0000");
        // writability is the config, never the tree
        assert!(f.is_writable("vault") && !f.is_writable("hermes") && !f.is_writable("nope"));
    }

    #[test]
    fn write_keeps_symlink_and_mode() {
        let (d, f) = fx();
        let s = source(&f, "vault", "alias.md").unwrap();
        assert_eq!(s["path"], "notes/a.md", "the canonical target");
        write(&f, &mut db(), "vault", "alias.md", "alias target, edited\n", s["sha"].as_str().unwrap(), "julian").unwrap();
        assert!(d.path().join("v/alias.md").symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(fs::read(d.path().join("v/notes/a.md")).unwrap(), b"alias target, edited\n");

        let s = source(&f, "vault", "exec.sh").unwrap();
        write(&f, &mut db(), "vault", "exec.sh", "echo edited\n", s["sha"].as_str().unwrap(), "julian").unwrap();
        let mode = fs::metadata(d.path().join("v/exec.sh")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o754, "the temp file takes the original mode before the rename");
    }

    #[test]
    fn write_caps_at_text_max() {
        let (d, f) = fx();
        let s = source(&f, "vault", "notes/a.md").unwrap();
        let big = "x".repeat(TEXT_MAX as usize + 1);
        assert_eq!(
            write(&f, &mut db(), "vault", "notes/a.md", &big, s["sha"].as_str().unwrap(), "julian").unwrap_err(),
            WriteErr::TooLarge
        );
        assert_eq!(fs::read(d.path().join("v/notes/a.md")).unwrap(), b"alias target\n");
    }

    #[test]
    fn eol_survives_the_editor() {
        let (d, f) = fx();
        let s = source(&f, "vault", "crlf.txt").unwrap();
        assert_eq!(s["eol"], "crlf");
        assert_eq!(source(&f, "vault", "notes/a.md").unwrap()["eol"], "lf");
        // the textarea hands back LF; the page converts back to what was on disk before saving
        write(&f, &mut db(), "vault", "crlf.txt", "one\r\ntwo\r\nthree\r\n", s["sha"].as_str().unwrap(), "julian").unwrap();
        assert_eq!(fs::read(d.path().join("v/crlf.txt")).unwrap(), b"one\r\ntwo\r\nthree\r\n");
        assert_eq!(source(&f, "vault", "crlf.txt").unwrap()["eol"], "crlf");
    }

    /// What `write::undo` does with the batch of one save: hand its entry to [`FilesUndo`] inside a transaction.
    /// (Module hooks register once per process, so the hook is driven directly, with the test's own roots.)
    fn undo_save(c: &mut rusqlite::Connection, f: Files, batch: i64) -> anyhow::Result<bool> {
        let hook = FilesUndo { files: Arc::new(f) };
        let tx = c.transaction()?;
        let (row_id, action, field, old, new): (i64, String, Option<String>, String, String) = tx.query_row(
            "SELECT row_id, action, field, old, new FROM audit_log WHERE batch_id = ? AND entity = ?",
            rusqlite::params![batch, UNDO_ENTITY],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
        let e = AuditEntry { entity: UNDO_ENTITY.into(), row_id, action, field, old: serde_json::from_str(&old)?, new: serde_json::from_str(&new)? };
        let ub = tower_core::write::new_batch(&tx, "julian", "undo")?;
        let done = hook.revert(&tx, ub, "julian", &e)?;
        tx.commit()?;
        Ok(done)
    }

    #[test]
    fn a_save_is_an_undo_step() {
        let (d, f) = fx();
        let mut c = db();
        let s = source(&f, "vault", "alias.md").unwrap();
        let out = write(&f, &mut c, "vault", "alias.md", "alias target, edited\n", s["sha"].as_str().unwrap(), "julian").unwrap();
        let batch = out["batch"].as_i64().expect("the answer carries the batch");
        let (field, actor): (String, String) =
            c.query_row("SELECT a.field, b.actor FROM audit_log a JOIN batches b ON b.id = a.batch_id WHERE b.id = ?", [batch], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((field.as_str(), actor.as_str()), ("vault:notes/a.md", "julian"), "the canonical target, on the user's stack");
        let f = fx_same(&d);
        assert!(undo_save(&mut c, f, batch).unwrap());
        assert_eq!(fs::read(d.path().join("v/notes/a.md")).unwrap(), b"alias target\n");
        assert!(d.path().join("v/alias.md").symlink_metadata().unwrap().file_type().is_symlink(), "the symlink stays a symlink");
        // the inverse is journaled into the undo batch
        let n: i64 = c.query_row("SELECT COUNT(*) FROM audit_log WHERE entity = ? AND batch_id != ?", rusqlite::params![UNDO_ENTITY, batch], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        // the overwrite of a conflict journals too: the server holds the bytes it replaced
        fs::write(d.path().join("v/crlf.txt"), b"written by someone else\n").unwrap();
        let f = fx_same(&d);
        let disk = match write(&f, &mut c, "vault", "crlf.txt", "mine\n", &sha_hex(b"one\r\ntwo\r\n"), "julian").unwrap_err() {
            WriteErr::Conflict { sha, .. } => sha,
            other => panic!("expected conflict, got {other:?}"),
        };
        let b2 = write(&f, &mut c, "vault", "crlf.txt", "mine\n", &disk, "julian").unwrap()["batch"].as_i64().unwrap();
        assert!(undo_save(&mut c, fx_same(&d), b2).unwrap());
        assert_eq!(fs::read(d.path().join("v/crlf.txt")).unwrap(), b"written by someone else\n");
    }

    #[test]
    fn undo_never_clobbers_a_later_change() {
        let (d, f) = fx();
        let mut c = db();
        let s = source(&f, "vault", "index.md").unwrap();
        let batch = write(&f, &mut c, "vault", "index.md", "saved\n", s["sha"].as_str().unwrap(), "julian").unwrap()["batch"].as_i64().unwrap();
        fs::write(d.path().join("v/index.md"), b"Obsidian wrote this\n").unwrap();
        let err = undo_save(&mut c, f, batch).unwrap_err().to_string();
        assert!(err.contains("changed on disk"), "{err}");
        assert_eq!(fs::read(d.path().join("v/index.md")).unwrap(), b"Obsidian wrote this\n");
        let n: i64 = c.query_row("SELECT COUNT(*) FROM audit_log", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "a refused undo journals nothing");
        // a file that is gone is refused the same way
        fs::remove_file(d.path().join("v/index.md")).unwrap();
        assert!(undo_save(&mut c, fx_same(&d), batch).is_err());
        assert!(!d.path().join("v/index.md").exists(), "nothing is created");
    }

    #[test]
    fn undo_re_resolves_the_target() {
        let (d, f) = fx();
        let mut c = db();
        let s = source(&f, "vault", "notes/a.md").unwrap();
        let batch = write(&f, &mut c, "vault", "notes/a.md", "edited\n", s["sha"].as_str().unwrap(), "julian").unwrap()["batch"].as_i64().unwrap();
        // the root went read-only since the save: refused, file untouched
        let spec = format!("vault={}", d.path().join("v").display());
        let ro = Files::new(access::parse_roots(&spec), "", "");
        assert!(undo_save(&mut c, ro, batch).unwrap_err().to_string().contains("not writable"));
        assert_eq!(fs::read(d.path().join("v/notes/a.md")).unwrap(), b"edited\n");
        // a forged entry pointing outside the root or at a blocked file is refused by the resolver
        for field in ["vault:../out/secret.txt", "vault:outlink/secret.txt", "vault:.env", "hermes:config.yaml", "vault:/etc/passwd"] {
            let sha = fs::read(d.path().join("out/secret.txt")).map(|b| sha_hex(&b)).unwrap();
            let b = tower_core::write::new_batch(&c, "julian", "forged").unwrap();
            tower_core::write::audit_pub(&c, b, "julian", UNDO_ENTITY, 0, "save", Some(field), &json!({"text": "pwned", "sha": "0"}), &json!({"sha": sha})).unwrap();
            assert!(undo_save(&mut c, fx_same(&d), b).is_err(), "{field}");
        }
        assert_eq!(fs::read(d.path().join("out/secret.txt")).unwrap(), b"needle outside");
        assert_eq!(fs::read(d.path().join("v/.env")).unwrap(), b"NEEDLE_SECRET=needle-in-env");
    }

    /// The fixture's roots again over an existing fixture dir (the hook takes its own `Files`).
    fn fx_same(d: &tempfile::TempDir) -> Files {
        let spec = format!("vault={},hermes={}", d.path().join("v").display(), d.path().join("h").display());
        Files::new(access::parse_roots(&spec), "vault", "")
    }

    #[test]
    fn roots_report_writable_and_home() {
        let (_d, mut f) = fx();
        let v = roots_value(&f);
        let root = |k: &str| v["roots"].as_array().unwrap().iter().find(|r| r["key"] == k).unwrap().clone();
        assert_eq!(root("vault")["writable"], json!(true));
        assert_eq!(root("hermes")["writable"], json!(false));
        assert_eq!(v["home"], json!({ "r": "vault", "p": "_daily/todo-list.md" }));
        // a home that is missing, blocked or not a file is dropped, never an error when the page opens
        for bad in ["nope.md", ".env", "notes"] {
            f.home = Some(("vault".to_string(), bad.to_string()));
            assert_eq!(roots_value(&f)["home"], Value::Null, "home {bad}");
        }
        // unset = read-only page and no home; a malformed value is ignored
        let bare = Files::new(vec![], "", "vault");
        assert!(bare.writable.is_empty() && bare.home.is_none());
        assert_eq!(roots_value(&bare), json!({ "roots": [], "home": null }));
    }

    fn bm_keys(v: &Value) -> Vec<String> {
        v["items"].as_array().unwrap().iter().map(|b| format!("{}:{}", b["root"].as_str().unwrap(), b["path"].as_str().unwrap())).collect()
    }

    fn bm_item<'a>(v: &'a Value, path: &str) -> &'a Value {
        v["items"].as_array().unwrap().iter().find(|b| b["path"] == path).unwrap_or_else(|| panic!("{path} not in {v}"))
    }

    #[test]
    fn bookmarks_store_round_trip() {
        use bookmarks::{BmErr, Store};
        let (d, mut f) = fx();
        // unset TW_FILES_BOOKMARKS: an empty list, and nothing can be starred or imported
        assert_eq!(bookmarks::list(&f).unwrap(), json!({ "enabled": false, "items": [] }));
        assert_eq!(bookmarks::add(&f, "vault", "index.md", None).unwrap_err(), BmErr::NotFound);
        assert_eq!(bookmarks::remove(&f, "vault", "index.md").unwrap_err(), BmErr::NotFound);
        assert_eq!(bookmarks::import(&f).unwrap()["added"], 0);

        let path = d.path().join("bm.json");
        f.bookmarks = Store::new(Some(path.clone()));
        assert_eq!(bookmarks::list(&f).unwrap(), json!({ "enabled": true, "items": [] }), "no file yet = empty");
        bookmarks::add(&f, "vault", "index.md", None).unwrap();
        bookmarks::add(&f, "vault", "/sub/", Some("Sub")).unwrap();
        bookmarks::add(&f, "hermes", "config.yaml", None).unwrap();
        let v = bookmarks::add(&f, "vault", "index.md", None).unwrap();
        assert_eq!(bm_keys(&v), ["vault:index.md", "vault:sub", "hermes:config.yaml"], "starring twice adds nothing");
        assert_eq!(bm_item(&v, "sub")["dir"], true);
        assert_eq!(bm_item(&v, "sub")["title"], "Sub");
        assert_eq!(bm_item(&v, "index.md")["missing"], false);
        // the resolver decides: blocked, outside, absent and unknown roots are the plain 404 and store nothing
        for (r, p) in [("vault", ".env"), ("vault", "sub/credentials.md"), ("vault", "../out/secret.txt"),
                       ("vault", "nope.md"), ("hermes", "auth.json"), ("nope", "index.md")] {
            assert_eq!(bookmarks::add(&f, r, p, None).unwrap_err(), BmErr::NotFound, "{r}:{p}");
        }

        let v = bookmarks::remove(&f, "vault", "index.md").unwrap();
        assert_eq!(bm_keys(&v), ["vault:sub", "hermes:config.yaml"]);
        assert_eq!(bm_keys(&bookmarks::remove(&f, "vault", "index.md").unwrap()), bm_keys(&v), "removing twice is a no-op");

        // persisted: a fresh state over the same file (a restart) lists the same bookmarks
        let mut again = Files::new(f.roots.clone(), "", "");
        again.bookmarks = Store::new(Some(path.clone()));
        assert_eq!(bookmarks::list(&again).unwrap(), v);
        let disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(disk["items"].as_array().unwrap().len(), 2);

        // a target deleted after starring stays listed, marked missing, and can still be dropped
        bookmarks::add(&f, "vault", "notes/a.md", None).unwrap();
        fs::remove_file(d.path().join("v/notes/a.md")).unwrap();
        assert_eq!(bm_item(&bookmarks::list(&f).unwrap(), "notes/a.md")["missing"], true);
        assert_eq!(bm_keys(&bookmarks::remove(&f, "vault", "notes/a.md").unwrap()), bm_keys(&v));

        // a corrupt store is an error, never an empty list that the next star would write over
        fs::write(&path, b"{oops").unwrap();
        assert!(matches!(bookmarks::list(&f), Err(BmErr::Store(_))));
        assert!(matches!(bookmarks::add(&f, "vault", "index.md", None), Err(BmErr::Store(_))));
        assert_eq!(fs::read(&path).unwrap(), b"{oops");
    }

    #[test]
    fn bookmarks_import_obsidian() {
        use bookmarks::Store;
        let (d, mut f) = fx();
        let path = d.path().join("bm.json");
        f.bookmarks = Store::new(Some(path.clone()));
        // the shape of the vault's real file: files and folders with and without title, a url, groups, a search
        let obsidian = json!({ "items": [
            { "type": "file", "ctime": 1781477650757u64, "path": "index.md", "title": "start" },
            { "type": "folder", "ctime": 1794815920165u64, "path": "sub" },
            { "type": "url", "ctime": 1788274114930u64, "url": "http://example.invalid/", "title": "TriebWerk" },
            { "type": "group", "ctime": 1781477621033u64, "title": "CAR", "items": [
                { "type": "file", "ctime": 1781477457508u64, "path": "notes/a.md" },
                { "type": "file", "ctime": 1781476000972u64, "path": "stale/gone.md" },
            ] },
            { "type": "search", "ctime": 1781476000000u64, "query": "lamp" },
            { "type": "file", "ctime": 1781477000000u64, "path": "sub/credentials.md", "title": "creds" },
            { "type": "file", "ctime": 1781000000000u64, "path": "_daily/todo-list.md", "title": "todo" },
        ] });
        let file = d.path().join("v/.obsidian/bookmarks.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let raw = serde_json::to_vec(&obsidian).unwrap();
        fs::write(&file, &raw).unwrap();
        // starred here before the import, later than Obsidian did and without a title
        fs::write(&path, br#"{"items":[{"root":"vault","path":"_daily/todo-list.md","dir":false,"added":9999999999}]}"#).unwrap();

        let v = bookmarks::import(&f).unwrap();
        assert_eq!(v["added"], 5, "{v}");
        assert_eq!(v["skipped"], 2, "url + search: {v}");
        assert_eq!(bm_keys(&v), ["vault:_daily/todo-list.md", "vault:index.md", "vault:sub", "vault:notes/a.md",
                                 "vault:stale/gone.md", "vault:sub/credentials.md"]);
        let todo = bm_item(&v, "_daily/todo-list.md");
        assert_eq!((todo["added"].as_u64(), todo["title"].as_str()), (Some(1781000000), Some("todo")), "merge keeps the earlier added: {todo}");
        assert_eq!(bm_item(&v, "index.md")["title"], "start");
        assert_eq!(bm_item(&v, "sub")["dir"], true);
        assert_eq!(bm_item(&v, "notes/a.md")["missing"], false);
        // gone, and blocked by the resolver: imported but marked missing (never opened)
        assert_eq!(bm_item(&v, "stale/gone.md")["missing"], true);
        assert_eq!(bm_item(&v, "sub/credentials.md")["missing"], true);

        // re-runnable: nothing new, nothing changed; Obsidian's own file is never written
        let again = bookmarks::import(&f).unwrap();
        assert_eq!(again["added"], 0);
        assert_eq!(again["items"], v["items"]);
        assert_eq!(fs::read(&file).unwrap(), raw);

        // a bookmark added in Obsidian later comes in on the next import, appended
        let mut more = obsidian.clone();
        more["items"].as_array_mut().unwrap().push(json!({ "type": "file", "ctime": 1795000000000u64, "path": "main.rs" }));
        fs::write(&file, serde_json::to_vec(&more).unwrap()).unwrap();
        let v = bookmarks::import(&f).unwrap();
        assert_eq!(v["added"], 1);
        assert_eq!(bm_keys(&v).last().unwrap(), "vault:main.rs");
    }
}
