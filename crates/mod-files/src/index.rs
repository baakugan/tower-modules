//! Per-root filename index: every readable file (block list applied while walking, symlinks not followed),
//! keyed by lowercased file name. Feeds wiki-link resolution and the filename filter (ADR 0024 §5–6).

use crate::access::{Root, blocked};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Hard cap so a runaway tree cannot eat the server's memory.
const MAX_FILES: usize = 400_000;

#[derive(Default)]
pub struct Index {
    /// lowercased file name → root-relative paths (`/`-separated)
    pub by_name: HashMap<String, Vec<String>>,
    /// every indexed root-relative path, sorted
    pub all: Vec<String>,
}

impl Index {
    pub fn build(root: &Root) -> Index {
        let mut all = Vec::new();
        let mut stack: Vec<PathBuf> = vec![PathBuf::new()];
        while let Some(rel) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(root.canon.join(&rel)) else { continue };
            for e in rd.flatten() {
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_symlink() {
                    continue;
                }
                let name = e.file_name();
                let child = rel.join(&name);
                if blocked(root, &child) {
                    continue;
                }
                if ft.is_dir() {
                    stack.push(child);
                } else if ft.is_file()
                    && let Some(s) = child.to_str()
                {
                    all.push(s.replace('\\', "/"));
                    if all.len() >= MAX_FILES {
                        stack.clear();
                        break;
                    }
                }
            }
        }
        all.sort();
        let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
        for p in &all {
            let n = p.rsplit('/').next().unwrap_or(p).to_lowercase();
            by_name.entry(n).or_default().push(p.clone());
        }
        Index { by_name, all }
    }

    /// Resolve an Obsidian link target (`note`, `folder/note`, `img.png`, `note.md`) seen in `cur`
    /// (root-relative path of the linking file). Order: exact root-relative path, path relative to the
    /// linking file's folder, then basename lookup (with a folder suffix filter); ties → shortest path.
    pub fn resolve(&self, root: &Root, cur: &str, target: &str) -> Option<String> {
        let t = target.trim().trim_start_matches("./").trim_start_matches('/');
        if t.is_empty() || t.split('/').any(|s| s == "..") {
            return None;
        }
        let with_md = format!("{t}.md");
        let cands: Vec<&str> = if has_ext(t) { vec![t, &with_md] } else { vec![&with_md, t] };
        let dir = Path::new(cur).parent().and_then(|p| p.to_str()).unwrap_or("");
        for c in &cands {
            for full in [c.to_string(), if dir.is_empty() { c.to_string() } else { format!("{dir}/{c}") }] {
                if self.contains(&full) && root.resolve(&full).is_ok() {
                    return Some(full);
                }
            }
        }
        for c in &cands {
            let lc = c.to_lowercase();
            let name = lc.rsplit('/').next().unwrap_or(&lc);
            let Some(hits) = self.by_name.get(name) else { continue };
            let suffix = format!("/{lc}");
            let mut best: Vec<&String> = hits
                .iter()
                .filter(|h| !lc.contains('/') || h.to_lowercase() == lc || h.to_lowercase().ends_with(&suffix))
                .collect();
            best.sort_by(|a, b| a.len().cmp(&b.len()).then(a.cmp(b)));
            if let Some(b) = best.first() {
                return Some((*b).clone());
            }
        }
        None
    }

    fn contains(&self, rel: &str) -> bool {
        self.all.binary_search_by(|p| p.as_str().cmp(rel)).is_ok()
    }

    /// Filename filter: every word must occur in the path (case-insensitive); file-name hits first.
    pub fn filter(&self, q: &str, cap: usize) -> (Vec<String>, bool) {
        let words: Vec<String> = q.split_whitespace().map(str::to_lowercase).collect();
        if words.is_empty() {
            return (vec![], false);
        }
        let mut name_hits = Vec::new();
        let mut path_hits = Vec::new();
        for p in &self.all {
            let lp = p.to_lowercase();
            if !words.iter().all(|w| lp.contains(w.as_str())) {
                continue;
            }
            let n = lp.rsplit('/').next().unwrap_or(&lp);
            if words.iter().all(|w| n.contains(w.as_str())) { name_hits.push(p) } else { path_hits.push(p) }
        }
        name_hits.sort_by_key(|p| p.len());
        let total = name_hits.len() + path_hits.len();
        let out: Vec<String> = name_hits.into_iter().chain(path_hits).take(cap).cloned().collect();
        (out, total > cap)
    }
}

fn has_ext(t: &str) -> bool {
    let name = t.rsplit('/').next().unwrap_or(t);
    match name.rsplit_once('.') {
        Some((stem, ext)) => !stem.is_empty() && !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric()),
        None => false,
    }
}
