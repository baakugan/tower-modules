//! Every phase and error the daemon raises, built in one place so each code carries exactly the args the
//! contract names (test `error_args`). The `message` of an HTTP error is for logs only; frontends render the code.

use lab_engine::wire::{CgroupUse, Coded};
use serde_json::json;

/// An HTTP refusal: status + code + log text.
#[derive(Debug)]
pub struct Refusal {
    pub status: u16,
    pub coded: Coded,
    pub message: String,
}

impl Refusal {
    pub fn bad(coded: Coded, message: impl Into<String>) -> Self {
        Refusal { status: 400, coded, message: message.into() }
    }
    pub fn not_found(coded: Coded, message: impl Into<String>) -> Self {
        Refusal { status: 404, coded, message: message.into() }
    }
    /// an internal failure (store, disk): code `engine_failed`
    pub fn internal(e: impl std::fmt::Display) -> Self {
        let m = format!("{e:#}");
        Refusal { status: 500, coded: engine_failed(&m), message: m }
    }
}

impl From<anyhow::Error> for Refusal {
    fn from(e: anyhow::Error) -> Self {
        Refusal::internal(e)
    }
}

impl From<rusqlite::Error> for Refusal {
    fn from(e: rusqlite::Error) -> Self {
        Refusal::internal(e)
    }
}

pub fn bare(code: &str) -> Coded {
    Coded::bare(code)
}

// ── phases ──
pub fn queued(pos: i64) -> Coded {
    Coded::new("queued", json!({ "pos": pos }))
}
pub fn waiting_gpu(device: &str, holder: &str) -> Coded {
    Coded::new("waiting_gpu", json!({ "device": device, "holder": holder }))
}
pub fn waiting_ram(need_mib: u64, free_mib: u64, top: &[CgroupUse]) -> Coded {
    Coded::new("waiting_ram", json!({ "need_mib": need_mib, "free_mib": free_mib, "top": top }))
}
pub fn settling(need_mib: u64, free_mib: u64) -> Coded {
    Coded::new("settling", json!({ "need_mib": need_mib, "free_mib": free_mib }))
}
pub fn rendering(step: Option<u64>, steps: Option<u64>) -> Coded {
    let mut a = serde_json::Map::new();
    if let Some(s) = step {
        a.insert("step".into(), json!(s));
    }
    if let Some(s) = steps {
        a.insert("steps".into(), json!(s));
    }
    Coded::new("rendering", a.into())
}
pub fn released_for(holder: &str) -> Coded {
    Coded::new("released_for", json!({ "holder": holder }))
}
pub fn cooldown(s_left: u64) -> Coded {
    Coded::new("cooldown", json!({ "s_left": s_left }))
}

// ── errors ──
pub fn wait_timeout(minutes: u64, last_blocker: &str) -> Coded {
    Coded::new("wait_timeout", json!({ "minutes": minutes, "last_blocker": last_blocker }))
}
pub fn guard_abort(free_mib: u64, floor_mib: u64, psi: f64) -> Coded {
    Coded::new("guard_abort", json!({ "free_mib": free_mib, "floor_mib": floor_mib, "psi": psi }))
}
pub fn engine_oom_capped(cap_mib: u64) -> Coded {
    Coded::new("engine_oom_capped", json!({ "cap_mib": cap_mib }))
}
pub fn engine_crashed(tail: &str) -> Coded {
    Coded::new("engine_crashed", json!({ "tail": tail }))
}
pub fn engine_start_timeout(s: u64) -> Coded {
    Coded::new("engine_start_timeout", json!({ "s": s }))
}
pub fn cuda_oom(device: &str) -> Coded {
    Coded::new("cuda_oom", json!({ "device": device }))
}
pub fn recipe_missing_model(file: &str) -> Coded {
    Coded::new("recipe_missing_model", json!({ "file": file }))
}
pub fn engine_failed(message: &str) -> Coded {
    Coded::new("engine_failed", json!({ "message": message.chars().take(400).collect::<String>() }))
}
pub fn tool_unknown(tool: &str) -> Coded {
    Coded::new("tool_unknown", json!({ "tool": tool }))
}
pub fn engine_unknown(engine: &str) -> Coded {
    Coded::new("engine_unknown", json!({ "engine": engine }))
}
pub fn engine_disabled(engine: &str) -> Coded {
    Coded::new("engine_disabled", json!({ "engine": engine }))
}
pub fn text_too_long(field: &str, max: usize) -> Coded {
    Coded::new("text_too_long", json!({ "field": field, "max": max }))
}
pub fn run_not_done(run: i64) -> Coded {
    Coded::new("run_not_done", json!({ "run": run }))
}
pub fn run_other_subject(run: i64) -> Coded {
    Coded::new("run_other_subject", json!({ "run": run }))
}
pub fn run_missing(run: i64) -> Coded {
    Coded::new("run_missing", json!({ "run": run }))
}
pub fn hex_invalid(hex: &str) -> Coded {
    Coded::new("hex_invalid", json!({ "hex": hex }))
}
pub fn directions_invalid(value: &serde_json::Value) -> Coded {
    Coded::new("directions_invalid", json!({ "value": value }))
}
pub fn target_px_invalid(value: &serde_json::Value) -> Coded {
    Coded::new("target_px_invalid", json!({ "value": value }))
}
pub fn post_invalid(value: &serde_json::Value) -> Coded {
    Coded::new("post_invalid", json!({ "value": value }))
}
pub fn op_invalid(op: &str) -> Coded {
    Coded::new("op_invalid", json!({ "op": op }))
}
pub fn file_missing(sha: &str) -> Coded {
    Coded::new("file_missing", json!({ "sha": sha }))
}
