//! The Image Lab MCP tools, on any subject row of this app. Definitions in English (agents read them).
//! `lab_generate` only queues at the machine-wide lab engine: a tool call never waits for the GPU.

use anyhow::{Result, anyhow};
use lab_engine::wire::RunQuery;
use serde_json::{Map, Value, json};
use tower_core::module::{McpTool, ToolCtx};

use crate::apply::{self, As};
use crate::runs::{self, Sources};
use crate::{block, instance, lab_err, subjects};

/// The run parameters an agent may pass at the top level (they all land in `params`).
const PARAM_KEYS: &[&str] = &["prompt", "target", "value", "extra", "hex", "steps", "seed", "bbox", "no_wheels", "mirror_clean", "directions", "target_px", "post"];

fn ids_arg(a: &Value) -> Result<Vec<i64>> {
    if let Some(id) = a["run_id"].as_i64() {
        return Ok(vec![id]);
    }
    let v = a["run_ids"].as_array().ok_or_else(|| anyhow!("run_ids (array of integers) required"))?;
    v.iter().map(|x| x.as_i64().ok_or_else(|| anyhow!("run_ids must be integers"))).collect()
}

fn generate(c: &ToolCtx, a: &Value) -> Result<Value> {
    let inst = instance()?;
    let tool = a["tool"].as_str().ok_or_else(|| anyhow!("tool required (see lab_engines)"))?.to_string();
    let subject = match a.get("subject").filter(|v| !v.is_null()) {
        Some(s) => Some(subjects::subject_arg(inst.app, s)?),
        None => None,
    };
    let mut images: Vec<i64> = a["images"].as_array().map(|v| v.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
    if let Some(i) = a["image"].as_i64() {
        images = vec![i];
    }
    let src = Sources { subject, images, upload: a["upload_sha"].as_str().map(String::from), from_run: a["from_run"].as_i64() };
    let mut params: Map<String, Value> = a["params"].as_object().cloned().unwrap_or_default();
    for k in PARAM_KEYS {
        if let Some(v) = a.get(*k).filter(|v| !v.is_null()) {
            params.insert((*k).to_string(), v.clone());
        }
    }
    let req = runs::RunReq { src, tool, engine: a["engine"].as_str().map(String::from), params };
    let created = block(runs::create(c.db, c.data, inst, c.actor, req))?;
    Ok(json!({"run_ids": created.run_ids, "group": created.group, "position": created.position,
              "note": "asynchronous: lab_run {run_id} shows the status; a run takes 1-3 min"}))
}

pub fn tools() -> Vec<McpTool> {
    vec![
        McpTool {
            name: "lab_generate",
            writer: true,
            def: || {
                json!({"name": "lab_generate",
                    "description": "Queue an Image Lab job at the machine-wide lab engine on a picture of any row of this app (an entity with images), an uploaded file, or a finished run. Tools (see lab_engines): 'freisteller' = cut-out on pure white, 'bearbeiten' = apply the prompt to the picture, 'umfaerben' = recolour one region (target) to hex/value, 'factorize' = 3D model to sprites. Several images = one run each, one group. Asynchronous: returns run_ids at once; a run takes 1-3 min (local model unload + engine start). Never changes the row — use lab_apply / lab_action afterwards. Agents running ON the local chat model must not poll lab_run in a loop (each run unloads the local model).",
                    "inputSchema": {"type": "object",
                        "properties": {
                            "subject": {"anyOf": [{"type": "string"}, {"type": "object", "properties": {"entity": {"type": "string"}, "row": {"type": "integer"}}, "required": ["entity", "row"]}],
                                        "description": "the row: a token \"@<app>/<entity>:<id>\" of this app, or {entity, row}"},
                            "image": {"type": "integer", "description": "picture position on the row (0 = cover, default 0)"},
                            "images": {"type": "array", "items": {"type": "integer"}, "description": "several picture positions: one run each, one group"},
                            "upload_sha": {"type": "string", "description": "a file of this app's store by sha256 instead of a row picture"},
                            "tool": {"type": "string"},
                            "engine": {"type": "string", "description": "optional; default = the tool's configured engine"},
                            "prompt": {"type": "string", "description": "tool=bearbeiten: what to change; freisteller + from_run + bbox: note on what is wrong there"},
                            "target": {"type": "string", "description": "tool=umfaerben: which region to recolour, e.g. \"the desk top\""},
                            "value": {"type": "string", "description": "tool=umfaerben: the colour as a word (optional when hex is given)"},
                            "hex": {"type": "string", "description": "tool=umfaerben: swatch as #rrggbb"},
                            "extra": {"type": "string", "description": "tool=umfaerben: extra instruction appended to the recolor prompt"},
                            "seed": {"type": "integer"},
                            "steps": {"type": "integer", "description": "1-60, default 16"},
                            "bbox": {"type": "array", "items": {"type": "integer"}, "minItems": 4, "maxItems": 4, "description": "optional region [top, left, bottom, right] on a 0-1000 grid of the picture"},
                            "no_wheels": {"type": "boolean", "description": "tool=freisteller: casters under the object belong to a hidden dolly and are removed"},
                            "mirror_clean": {"type": "boolean", "description": "tool=freisteller: mirrors reflect an empty white studio instead of the shoot"},
                            "from_run": {"type": "integer", "description": "Nachbessern: a finished run of this app whose OUTPUT is the source; with bbox only the box is re-rendered"},
                            "params": {"type": "object", "description": "further tool parameters (directions, target_px, post for factorize)"}},
                        "required": ["tool"]}})
            },
            call: generate,
        },
        McpTool {
            name: "lab_run",
            writer: false,
            def: || {
                json!({"name": "lab_run",
                    "description": "One Image Lab run by run_id: status (pending/running/done/error/cancelled), phase and error as {code, args}, outputs once done. Read it once after the run should be over — do not poll in a loop (each generation competes with the local chat model for the GPU).",
                    "inputSchema": {"type": "object", "properties": {"run_id": {"type": "integer"}}, "required": ["run_id"]}})
            },
            call: |_c: &ToolCtx, a: &Value| {
                let inst = instance()?;
                let id = a["run_id"].as_i64().ok_or_else(|| anyhow!("run_id (integer) required"))?;
                let mut run = block(inst.client().get(id)).map_err(lab_err)?;
                runs::mark(inst.app, &mut run);
                Ok(serde_json::to_value(run)?)
            },
        },
        McpTool {
            name: "lab_runs",
            writer: false,
            def: || {
                json!({"name": "lab_runs",
                    "description": "Image Lab runs, newest first: this app's (default) or every app's (all_apps; other apps' runs are view-only here), optionally of one subject row or one entity.",
                    "inputSchema": {"type": "object", "properties": {
                        "subject": {"anyOf": [{"type": "string"}, {"type": "object"}], "description": "token \"@<app>/<entity>:<id>\" or {entity, row}"},
                        "entity": {"type": "string"},
                        "all_apps": {"type": "boolean"},
                        "limit": {"type": "integer", "description": "default 20, max 100"}}}})
            },
            call: |_c: &ToolCtx, a: &Value| {
                let inst = instance()?;
                let mut q = RunQuery { limit: Some(a["limit"].as_i64().unwrap_or(20).clamp(1, 100)), entity: a["entity"].as_str().map(String::from), ..Default::default() };
                if let Some(s) = a.get("subject").filter(|v| !v.is_null()) {
                    let (e, row) = subjects::subject_arg(inst.app, s)?;
                    q.entity = Some(e);
                    q.row = Some(row);
                }
                let l = block(runs::list(&inst.client(), inst.app, q, a["all_apps"].as_bool().unwrap_or(false)))?;
                Ok(serde_json::to_value(l)?)
            },
        },
        McpTool {
            name: "lab_engines",
            writer: false,
            def: || {
                json!({"name": "lab_engines",
                    "description": "The lab engine's tools (id, input kind, params, engines, default engine) and engines (adapter, recipe, enabled, missing model files).",
                    "inputSchema": {"type": "object", "properties": {}}})
            },
            call: |_c: &ToolCtx, _a: &Value| Ok(serde_json::to_value(block(instance()?.client().engines()).map_err(lab_err)?)?),
        },
        McpTool {
            name: "lab_apply",
            writer: true,
            def: || {
                json!({"name": "lab_apply",
                    "description": "Put finished Image Lab results onto their subject row (all runs must share one row; stored as JPEG, alpha flattened on white): as='replace' swaps the picture each run was made from in place (same position; the old file stays and Undo restores it; refused with source_changed when that picture is no longer on the row), as='append' adds them last. A row without an image strip gets them as documents. One undo batch; returns {entity, id, batch, files}.",
                    "inputSchema": {"type": "object",
                        "properties": {"run_ids": {"type": "array", "items": {"type": "integer"}}, "as": {"type": "string", "enum": ["replace", "append"]}},
                        "required": ["run_ids", "as"]}})
            },
            call: |c: &ToolCtx, a: &Value| {
                let inst = instance()?;
                let as_ = As::parse(a["as"].as_str().ok_or_else(|| anyhow!("as (replace | append) required"))?)?;
                let fetched = block(runs::fetch(inst, &ids_arg(a)?))?;
                apply::apply(c.db, c.data, &runs::outs(inst.app, fetched)?, as_, c.actor)
            },
        },
        McpTool {
            name: "lab_action",
            writer: true,
            def: || {
                json!({"name": "lab_action",
                    "description": "Run an action this app registers on finished Image Lab results of one entity (e.g. a new row made from the result). Returns what the action made, incl. {entity, id, batch}. Which actions exist: GET /api/m/lab/meta, or the error names them.",
                    "inputSchema": {"type": "object",
                        "properties": {"run_id": {"type": "integer"}, "action": {"type": "string"}},
                        "required": ["run_id", "action"]}})
            },
            call: |c: &ToolCtx, a: &Value| {
                let inst = instance()?;
                let id = a["run_id"].as_i64().ok_or_else(|| anyhow!("run_id (integer) required"))?;
                let name = a["action"].as_str().ok_or_else(|| anyhow!("action required"))?;
                let out = runs::outs(inst.app, block(runs::fetch(inst, &[id]))?)?.pop().expect("one run");
                let entity = out.run.subject.as_ref().map(|s| s.entity.as_str()).unwrap_or_default();
                let act = inst.action(name, entity).ok_or_else(|| {
                    let have: Vec<&str> = inst.subject_actions.iter().filter(|x| x.entity == entity).map(|x| x.id).collect();
                    anyhow!("no action '{name}' on {entity} runs (available: {})", if have.is_empty() { "none".to_string() } else { have.join(", ") })
                })?;
                (act.run)(c.db, c.data, c.actor, &out)
            },
        },
    ]
}
