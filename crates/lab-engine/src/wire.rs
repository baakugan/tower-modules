//! JSON shapes of the `tower-labd` HTTP API. Shared by the daemon, its client and the app frontends.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A phase or error: a code from [`crate::codes`] plus its args.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Coded {
    pub code: String,
    #[serde(default)]
    pub args: Value,
}

impl Coded {
    pub fn new(code: &str, args: Value) -> Self {
        Coded { code: code.to_string(), args }
    }
    /// A code without args (`{}`).
    pub fn bare(code: &str) -> Self {
        Coded::new(code, Value::Object(Map::new()))
    }
}

/// An app row a run works on; `None` on a run = an upload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subject {
    pub entity: String,
    pub row: i64,
    pub label: String,
}

/// One source picture. `pos` = image position on the row (0 = cover); uploads use 0.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceImage {
    pub pos: i64,
    pub sha: String,
    pub ext: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    Pending,
    Running,
    Done,
    Error,
    Cancelled,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Pending => "pending",
            RunStatus::Running => "running",
            RunStatus::Done => "done",
            RunStatus::Error => "error",
            RunStatus::Cancelled => "cancelled",
        }
    }
    pub fn parse(s: &str) -> Option<RunStatus> {
        Some(match s {
            "pending" => RunStatus::Pending,
            "running" => RunStatus::Running,
            "done" => RunStatus::Done,
            "error" => RunStatus::Error,
            "cancelled" => RunStatus::Cancelled,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewRun {
    pub app: String,
    pub actor: String,
    #[serde(default)]
    pub subject: Option<Subject>,
    /// 1 = a single run; >1 = one run per image, one group (no `from_run` then).
    #[serde(default)]
    pub images: Vec<SourceImage>,
    /// freisteller | bearbeiten | umfaerben | factorize (legacy aliases nobg/edit/color accepted)
    pub tool: String,
    /// None = the engines.toml `[tools]` default
    #[serde(default)]
    pub engine: Option<String>,
    /// Nachbessern: that run's primary output is the source; `images` must be empty.
    #[serde(default)]
    pub from_run: Option<i64>,
    /// prompt, target, value, extra, hex, steps, seed, bbox, no_wheels, mirror_clean, directions, target_px, post
    #[serde(default)]
    pub params: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Created {
    pub run_ids: Vec<i64>,
    #[serde(default)]
    pub group: Option<String>,
    /// Number of runs ahead of the first new one.
    pub position: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Output {
    pub name: String,
    pub mime: String,
    pub sha: String,
    pub bytes: u64,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    pub primary: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: i64,
    pub app: String,
    pub actor: String,
    #[serde(default)]
    pub subject: Option<Subject>,
    pub image_pos: i64,
    pub source_sha: String,
    pub tool: String,
    pub engine: String,
    pub recipe: String,
    pub recipe_version: String,
    /// The stored params incl. the resolved prompt, seed, steps, bbox, crop, group.
    pub params: Value,
    pub status: RunStatus,
    #[serde(default)]
    pub phase: Option<Coded>,
    #[serde(default)]
    pub error: Option<Coded>,
    #[serde(default)]
    pub outputs: Vec<Output>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub from_run: Option<i64>,
    pub attempts: i64,
    #[serde(default)]
    pub legacy_ref: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub deleted_at: Option<String>,
    /// Set by the app frontend only (run.app != own app).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub readonly: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunList {
    pub runs: Vec<Run>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunQuery {
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub entity: Option<String>,
    #[serde(default)]
    pub row: Option<i64>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    /// RFC3339 or `YYYY-MM-DD HH:MM:SS`, compared with max(created_at, finished_at).
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
    /// Include soft-deleted runs.
    #[serde(default)]
    pub deleted: bool,
}

impl RunQuery {
    /// The URL query string (`app=…&deleted=1`), without the leading `?`.
    pub fn to_query(&self) -> String {
        let mut q: Vec<String> = Vec::new();
        let mut put = |k: &str, v: &str| q.push(format!("{k}={}", enc(v)));
        if let Some(v) = &self.app {
            put("app", v);
        }
        if let Some(v) = &self.entity {
            put("entity", v);
        }
        if let Some(v) = self.row {
            put("row", &v.to_string());
        }
        if let Some(v) = &self.status {
            put("status", v);
        }
        if let Some(v) = &self.group {
            put("group", v);
        }
        if let Some(v) = &self.since {
            put("since", v);
        }
        if let Some(v) = self.limit {
            put("limit", &v.to_string());
        }
        if self.deleted {
            put("deleted", "1");
        }
        q.join("&")
    }
}

/// Percent-encoding of one query value (unreserved characters pass).
fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputKind {
    Image,
    Model3d,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolInfo {
    pub id: String,
    pub label_key: String,
    pub input: InputKind,
    pub params: Vec<String>,
    pub engines: Vec<String>,
    #[serde(default)]
    pub default_engine: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EngineInfo {
    pub id: String,
    pub adapter: String,
    pub recipe: String,
    pub recipe_version: String,
    pub enabled: bool,
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub vram_mib: Option<u64>,
    #[serde(default)]
    pub ram_mib: Option<u64>,
    pub tools: Vec<String>,
    /// Model files / custom nodes the recipe needs that are not on disk.
    #[serde(default)]
    pub missing: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Engines {
    pub engines: Vec<EngineInfo>,
    pub tools: Vec<ToolInfo>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CgroupUse {
    pub unit: String,
    pub mib: u64,
    pub swap_mib: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MemSnapshot {
    pub total_mib: u64,
    pub available_mib: u64,
    pub psi_full_avg10: f64,
    pub top: Vec<CgroupUse>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EngineState {
    /// stopped | starting | ready | stopping
    pub state: String,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub lease_id: Option<u64>,
    #[serde(default)]
    pub since: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub ok: bool,
    pub version: String,
    pub engine: EngineState,
    pub running: i64,
    pub pending: i64,
    #[serde(default)]
    pub phase: Option<Coded>,
    #[serde(default)]
    pub cooldown_s_left: Option<u64>,
    #[serde(default)]
    pub last_abort: Option<Coded>,
    pub mem: MemSnapshot,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Health {
    pub ok: bool,
    pub version: String,
}

/// A local transform without the engine (flip_h | flip_v | crop_square). `run_id` = transform that run's output;
/// several images = one group. `box` (crop_square only): `[top, left, bottom, right]` on the picture's 0–1000
/// grid — the largest square inside it, centred; it may reach past the picture (below 0, above 1000), which pads
/// the canvas. None = the largest centred square.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TransformReq {
    pub app: String,
    pub actor: String,
    #[serde(default)]
    pub subject: Option<Subject>,
    pub op: String,
    #[serde(default)]
    pub images: Vec<SourceImage>,
    #[serde(default)]
    pub run_id: Option<i64>,
    #[serde(default)]
    pub r#box: Option<[i32; 4]>,
}

/// One legacy run of an app's old lab table. Output bytes are PUT to `/files/{sha}` first.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImportRun {
    pub legacy_ref: String,
    pub app: String,
    pub actor: String,
    #[serde(default)]
    pub subject: Option<Subject>,
    pub image_pos: i64,
    pub source_sha: String,
    pub tool: String,
    pub engine: String,
    pub params: Value,
    pub status: RunStatus,
    /// Imported as `Coded {code: "engine_failed", args: {message}}`.
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub outputs: Vec<ImportOutput>,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub from_run_ref: Option<String>,
    pub attempts: i64,
    pub created_at: String,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub deleted_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportOutput {
    pub name: String,
    pub sha: String,
    pub ext: String,
    pub primary: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImportReq {
    pub runs: Vec<ImportRun>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportResp {
    pub imported: i64,
    /// legacy_ref already present (idempotent)
    pub skipped: i64,
}

/// Every non-2xx body of the daemon.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApiError {
    pub error: Coded,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_query_encodes_only_set_fields() {
        let q = RunQuery { app: Some("a b".into()), row: Some(3), deleted: true, ..Default::default() };
        assert_eq!(q.to_query(), "app=a%20b&row=3&deleted=1");
        assert_eq!(RunQuery::default().to_query(), "");
    }

    #[test]
    fn status_is_lowercase_json() {
        assert_eq!(serde_json::to_value(RunStatus::Cancelled).unwrap(), "cancelled");
        assert_eq!(RunStatus::parse("done"), Some(RunStatus::Done));
    }
}
