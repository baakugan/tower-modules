//! Who may read what (ADR 0024 §4): the configured roots, the path resolver and the block list.
//!
//! Every route goes through [`Root::resolve`]; nothing else in the module touches a client-supplied path.
//! The rule: the path is checked lexically (no `..`, no absolute path, no blocked component), then
//! canonicalised (symlinks followed) and checked again — it must lie under the canonical root and its
//! canonical form must not hit the block list either. Every refusal is the same [`NotFound`], so a
//! response never confirms that a blocked or out-of-root file exists.

use std::path::{Component, Path, PathBuf};

/// The one refusal: unknown root, outside the root, blocked, or simply missing — indistinguishable.
#[derive(Debug, PartialEq, Eq)]
pub struct NotFound;

/// One configured root (`TW_FILES_ROOTS=key=/path,…`).
#[derive(Debug, Clone)]
pub struct Root {
    pub key: String,
    /// Canonical absolute path (symlinks resolved at boot).
    pub canon: PathBuf,
    /// The Hermes home (`~/.hermes`): the stricter list in [`HERMES_BLOCKED`] applies.
    pub hermes: bool,
}

/// Names blocked in every root, compared lowercased against each path component.
const BLOCKED: &[&str] = &[
    // VCS, build output, environments, caches — noise and sometimes secrets (git config remotes with tokens)
    ".git", "node_modules", "target", "target-wt", ".venv", "venv", ".venvs", "__pycache__", "cache", ".cache",
    // credentials and keys
    "auth.json", "auth.lock", ".ssh", ".gnupg", ".netrc", ".pgpass", ".npmrc", ".pypirc", ".git-credentials",
    ".hermes_history", ".bash_history", ".zsh_history", ".python_history",
];

/// Extra names blocked under the Hermes home (sessions, logs and history carry pasted secrets and tokens).
const HERMES_BLOCKED: &[&str] = &[
    "sessions", "checkpoints", "audio_cache", "backups", ".curator_backups", "installs", "logs", "pastes",
    "terminal-sessions", "bot_relay", "pairing", "platforms", "state", "runtime", "memories", "processes.json",
    "pending_messages", "image_cache", "sandboxes",
];

/// Is this one path component (a file or directory name) blocked everywhere?
pub fn blocked_name(name: &str) -> bool {
    let n = name.to_lowercase();
    BLOCKED.contains(&n.as_str())
        // .env, .env.local, .env.bak-…, .env.lock, .envrc, production.env
        || n.starts_with(".env")
        || n.ends_with(".env")
        || n.contains("credential")
        || n.contains("secret")
        || n.contains("service-account")
        || n.contains("service_account")
        || n.ends_with("-sa.json")
        || ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"].iter().any(|k| n.starts_with(k))
        || [".pem", ".key", ".p12", ".pfx", ".kdbx", ".keystore", ".jks"].iter().any(|e| n.ends_with(e))
        // databases and their WAL/SHM/journal/lock side files (state.db, kanban.db-wal, x.db.dispatch.lock)
        || n.ends_with(".db")
        || n.contains(".db-")
        || n.contains(".db.")
        || n.contains(".sqlite")
}

/// Is this root-relative path blocked? Checks every component plus the few rules that need context.
pub fn blocked(root: &Root, rel: &Path) -> bool {
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    if parts.iter().any(|p| blocked_name(p)) {
        return true;
    }
    if root.hermes && parts.iter().any(|p| HERMES_BLOCKED.contains(&p.as_str())) {
        return true;
    }
    let last = parts.last().map(String::as_str).unwrap_or("");
    // Obsidian plugin settings (`.obsidian/plugins/<p>/data.json`) hold API keys (Copilot, 2026-11-22 scan)
    if last == "data.json" && parts.iter().any(|p| p.starts_with(".obsidian")) {
        return true;
    }
    // memory-daemon configs carry an LLM key field
    if last.ends_with(".json") && parts.iter().any(|p| p == "hindsight") && last.starts_with("config") {
        return true;
    }
    false
}

impl Root {
    /// Root-relative path of a client request → the canonical absolute path, or [`NotFound`].
    /// `rel` uses `/`; empty = the root itself.
    pub fn resolve(&self, rel: &str) -> Result<PathBuf, NotFound> {
        if rel.contains('\0') || rel.starts_with('/') {
            return Err(NotFound);
        }
        let mut lexical = PathBuf::new();
        for seg in rel.split('/') {
            match seg {
                "" | "." => continue,
                ".." => return Err(NotFound),
                s => lexical.push(s),
            }
        }
        if blocked(self, &lexical) {
            return Err(NotFound);
        }
        let canon = std::fs::canonicalize(self.canon.join(&lexical)).map_err(|_| NotFound)?;
        let inside = canon.strip_prefix(&self.canon).map_err(|_| NotFound)?;
        // a symlink inside the root may point at a blocked target (notes.txt → .env)
        if blocked(self, inside) {
            return Err(NotFound);
        }
        Ok(canon)
    }

    /// The canonical path back to the root-relative form (`/`-separated), for links and listings.
    pub fn rel_of(&self, canon: &Path) -> Option<String> {
        let r = canon.strip_prefix(&self.canon).ok()?;
        let s = r.to_str()?;
        Some(s.replace('\\', "/"))
    }
}

/// Parse `key=/path,key=/path`. Keys are `[a-z0-9_-]+`; a root whose path does not exist is skipped (logged).
pub fn parse_roots(spec: &str) -> Vec<Root> {
    let mut out: Vec<Root> = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let Some((k, p)) = part.split_once('=') else {
            tracing::warn!("TW_FILES_ROOTS: ignoring `{part}` (want key=/path)");
            continue;
        };
        let k = k.trim().to_string();
        if k.is_empty() || !k.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-') {
            tracing::warn!("TW_FILES_ROOTS: ignoring bad key `{k}`");
            continue;
        }
        if out.iter().any(|r| r.key == k) {
            continue;
        }
        match std::fs::canonicalize(p.trim()) {
            Ok(canon) if canon.is_dir() => {
                let hermes = k == "hermes" || canon.file_name().is_some_and(|n| n == ".hermes");
                out.push(Root { key: k, canon, hermes });
            }
            _ => tracing::warn!("TW_FILES_ROOTS: root `{k}` = `{p}` is not a directory; skipped"),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    /// A scratch layout: two roots side by side plus a secret outside both.
    struct Fx {
        _dir: tempfile::TempDir,
        vault: Root,
        hermes: Root,
    }

    fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let b = dir.path();
        let w = |p: &str, s: &str| {
            let f = b.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, s).unwrap();
        };
        w("outside/secret.txt", "TOPSECRET");
        w("vault/index.md", "# Index");
        w("vault/notes/a.md", "a");
        w("vault/.env", "KEY=1");
        w("vault/.git/config", "x");
        w("vault/deep/er/node_modules/x/readme.md", "x");
        w("vault/_context/credentials.md", "pw");
        w("vault/.obsidian/plugins/copilot/data.json", "{\"apiKey\":\"x\"}");
        w("vault/.obsidian/snippets/a.css", "a{}");
        w("vault/app.db", "x");
        w("hermes/config.yaml", "a: 1");
        w("hermes/.env.bak-20261107", "K=1");
        w("hermes/profiles/golem/auth.json", "{}");
        w("hermes/profiles/golem/SOUL.md", "soul");
        w("hermes/sessions/s.json", "{}");
        w("hermes/profiles/golem/logs/x.log", "log");
        w("hermes/secrets/gcal-sa.json", "{}");
        w("hermes/data/pamono-sheets-sa.json", "{}");
        symlink(b.join("outside/secret.txt"), b.join("vault/escape.txt")).unwrap();
        symlink(b.join("outside"), b.join("vault/escapedir")).unwrap();
        symlink(b.join("vault/notes/a.md"), b.join("vault/alias.md")).unwrap();
        symlink(b.join("vault/.env"), b.join("vault/innocent.txt")).unwrap();
        symlink(b.join("hermes/config.yaml"), b.join("vault/other-root.yaml")).unwrap();
        let roots = parse_roots(&format!("vault={},hermes={}", b.join("vault").display(), b.join("hermes").display()));
        assert_eq!(roots.len(), 2);
        let (vault, hermes) = (roots[0].clone(), roots[1].clone());
        assert!(!vault.hermes && hermes.hermes);
        Fx { _dir: dir, vault, hermes }
    }

    #[test]
    fn allows_plain_files_and_dirs() {
        let f = fx();
        assert!(f.vault.resolve("").is_ok());
        assert!(f.vault.resolve("index.md").is_ok());
        assert!(f.vault.resolve("notes/a.md").is_ok());
        assert!(f.vault.resolve("./notes//a.md").is_ok());
        assert!(f.vault.resolve(".obsidian/snippets/a.css").is_ok(), ".obsidian is shown");
        assert!(f.hermes.resolve("config.yaml").is_ok());
        assert!(f.hermes.resolve("profiles/golem/SOUL.md").is_ok());
    }

    #[test]
    fn refuses_traversal_and_absolute() {
        let f = fx();
        assert_eq!(f.vault.resolve("../outside/secret.txt"), Err(NotFound));
        assert_eq!(f.vault.resolve("notes/../../outside/secret.txt"), Err(NotFound));
        assert_eq!(f.vault.resolve("notes/../index.md"), Err(NotFound), "any `..` is refused");
        assert_eq!(f.vault.resolve("/etc/passwd"), Err(NotFound));
        assert_eq!(f.vault.resolve(f.vault.canon.join("index.md").to_str().unwrap()), Err(NotFound));
        assert_eq!(f.vault.resolve("index.md\0"), Err(NotFound));
        // URL-encoded traversal arrives decoded as `..` (refused above) or still encoded (a literal name)
        assert_eq!(f.vault.resolve("%2e%2e/outside/secret.txt"), Err(NotFound));
        assert_eq!(f.vault.resolve("..%2foutside%2fsecret.txt"), Err(NotFound));
    }

    #[test]
    fn refuses_symlinks_out_of_root_and_into_blocked() {
        let f = fx();
        assert_eq!(f.vault.resolve("escape.txt"), Err(NotFound));
        assert_eq!(f.vault.resolve("escapedir/secret.txt"), Err(NotFound));
        assert_eq!(f.vault.resolve("innocent.txt"), Err(NotFound), "symlink to .env");
        assert_eq!(f.vault.resolve("other-root.yaml"), Err(NotFound), "symlink into another root");
        let a = f.vault.resolve("alias.md").expect("symlink inside the root");
        assert_eq!(f.vault.rel_of(&a).as_deref(), Some("notes/a.md"));
    }

    #[test]
    fn refuses_blocked_files_dirs_and_deep_components() {
        let f = fx();
        for p in [".env", ".git/config", ".git", "deep/er/node_modules/x/readme.md", "_context/credentials.md",
                  ".obsidian/plugins/copilot/data.json", "app.db"] {
            assert_eq!(f.vault.resolve(p), Err(NotFound), "{p}");
        }
        for p in [".env.bak-20261107", "profiles/golem/auth.json", "sessions/s.json", "sessions",
                  "profiles/golem/logs/x.log", "secrets/gcal-sa.json", "secrets", "data/pamono-sheets-sa.json"] {
            assert_eq!(f.hermes.resolve(p), Err(NotFound), "{p}");
        }
    }

    #[test]
    fn missing_file_and_unknown_root_look_the_same() {
        let f = fx();
        assert_eq!(f.vault.resolve("nope.md"), Err(NotFound));
        assert!(parse_roots("bad key=/tmp,x=/definitely/not/here").is_empty());
    }

    #[test]
    fn block_list_names() {
        for n in [".env", ".env.local", ".envrc", "prod.env", "auth.json", "credentials.md", "my-secrets.md",
                  "client_secret.json", "id_ed25519", "id_rsa.pub", "server.pem", "tls.key", "state.db",
                  "state.db-wal", "kanban.db.dispatch.lock", "x.sqlite3", "gcal-sa.json", ".webui_secret_key",
                  "node_modules", "target", "target-wt", ".venv", "__pycache__", ".git", ".ssh"] {
            assert!(blocked_name(n), "{n} must be blocked");
        }
        for n in ["index.md", "Cargo.toml", "dbus.md", "keyboard.md", "environment.md", "README.md", "config.yaml"] {
            assert!(!blocked_name(n), "{n} must stay visible");
        }
    }
}
