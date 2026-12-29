//! `POST /runs`: validate a request and turn it into stored run rows — tool, engine, sources, the user params and
//! the final prompt. Every refusal is a code with args; nothing is written before the whole request is valid.

use crate::config::Config;
use crate::err::{self, Refusal};
use crate::prep::{box_in, fix_crop};
use crate::recipe::{Box4, PromptKit, Recipes};
use crate::store::{NewRow, Store};
use crate::tools;
use lab_engine::wire::{Coded, InputKind, NewRun, Run, RunStatus};
use serde_json::{Map, Value, json};

const MAX_TEXT: usize = 300; // target / value / extra
const MAX_PROMPT: usize = 2000;

/// The user params of a run, parsed and checked.
#[derive(Debug, Default)]
pub struct UserParams {
    pub prompt: Option<String>,
    pub target: Option<String>,
    pub value: Option<String>,
    pub extra: Option<String>,
    /// `#rrggbb`; an empty field is "no hex"
    pub hex: Option<String>,
    pub steps: Option<u64>,
    pub seed: Option<u64>,
    bbox: Option<Value>,
    pub no_wheels: bool,
    pub mirror_clean: bool,
    pub directions: Option<Value>,
    pub target_px: Option<Value>,
    pub post: Option<Value>,
}

fn valid_hex(h: &str) -> bool {
    let b = h.as_bytes();
    b.len() == 7 && b[0] == b'#' && b[1..].iter().all(|c| c.is_ascii_hexdigit())
}

impl UserParams {
    pub fn parse(m: &Map<String, Value>) -> Result<UserParams, Coded> {
        let text = |k: &str| m.get(k).and_then(Value::as_str).map(str::to_string);
        let present = |k: &str| m.get(k).filter(|v| !v.is_null()).cloned();
        let u = UserParams {
            prompt: text("prompt"),
            target: text("target"),
            value: text("value"),
            extra: text("extra"),
            hex: text("hex").map(|h| h.trim().to_string()).filter(|h| !h.is_empty()),
            steps: m.get("steps").and_then(Value::as_u64),
            seed: m.get("seed").and_then(Value::as_u64),
            bbox: present("bbox"),
            no_wheels: m.get("no_wheels").and_then(Value::as_bool).unwrap_or(false),
            mirror_clean: m.get("mirror_clean").and_then(Value::as_bool).unwrap_or(false),
            directions: present("directions"),
            target_px: present("target_px"),
            post: present("post"),
        };
        for (k, v) in [("target", &u.target), ("value", &u.value), ("extra", &u.extra)] {
            if v.as_ref().is_some_and(|s| s.chars().count() > MAX_TEXT) {
                return Err(err::text_too_long(k, MAX_TEXT));
            }
        }
        if u.prompt.as_ref().is_some_and(|s| s.chars().count() > MAX_PROMPT) {
            return Err(err::text_too_long("prompt", MAX_PROMPT));
        }
        if let Some(h) = &u.hex
            && !valid_hex(h) {
                return Err(err::hex_invalid(h));
            }
        Ok(u)
    }

    /// `[top, left, bottom, right]` on 0–1000, top < bottom, left < right; an empty list is no box.
    pub fn bbox(&self) -> Result<Option<Box4>, Coded> {
        let Some(v) = &self.bbox else { return Ok(None) };
        let a = v.as_array().ok_or_else(|| err::bare("bbox_invalid"))?;
        if a.is_empty() {
            return Ok(None);
        }
        let n: Vec<i64> = a.iter().filter_map(Value::as_i64).collect();
        if n.len() != 4 || a.len() != 4 || n.iter().any(|x| !(0..=1000).contains(x)) || n[2] <= n[0] || n[3] <= n[1] {
            return Err(err::bare("bbox_invalid"));
        }
        Ok(Some([n[0] as u16, n[1] as u16, n[2] as u16, n[3] as u16]))
    }
}

/// The final prompt of one image-tool run and its Nachbessern crop.
pub struct Resolved {
    pub prompt: String,
    /// Nachbessern with a box: the crop the engine gets (0–1000 of the base)
    pub crop: Option<Box4>,
}

/// Validate an image tool's params and build its prompt with the engine recipe's texts. A recipe without prompt
/// texts (echo) gets the user's own words.
pub fn resolve_prompt(kit: Option<&PromptKit>, tool: &str, u: &UserParams, from_run: bool, bbox: Option<Box4>) -> Result<Resolved, Coded> {
    let crop = match (from_run, bbox) {
        (true, Some(b)) => Some(fix_crop(&b)),
        _ => None,
    };
    let graph_box = match (crop, bbox) {
        (Some(c), Some(b)) => Some(box_in(&b, &c)),
        _ => bbox,
    };
    let gb = graph_box.as_ref();
    let own = || u.prompt.as_deref().unwrap_or("").trim().to_string();
    let prompt = match tool {
        "freisteller" => match kit {
            Some(k) if from_run && gb.is_some() => k.freisteller_fix(u.prompt.as_deref().unwrap_or(""), gb),
            Some(k) => k.freisteller(u.no_wheels, u.mirror_clean),
            None => own(),
        },
        "bearbeiten" => {
            let p = own();
            if p.is_empty() {
                return Err(err::bare("prompt_missing"));
            }
            kit.map_or(p.clone(), |k| k.edit(&p, gb))
        }
        _ => {
            let target = u.target.as_deref().unwrap_or("").trim().to_string();
            if target.is_empty() {
                return Err(err::bare("target_missing"));
            }
            let y = u.value.clone().filter(|v| !v.trim().is_empty()).or_else(|| u.hex.clone()).unwrap_or_default();
            if y.is_empty() {
                return Err(err::bare("color_missing"));
            }
            let extra = u.extra.as_deref().unwrap_or("");
            match kit {
                Some(k) if u.hex.is_some() => k.color_marked(&target, extra, gb),
                Some(k) => k.color_direct(&target, &y, extra, gb),
                None => own(),
            }
        }
    };
    if prompt.chars().count() > MAX_PROMPT {
        return Err(err::text_too_long("prompt", MAX_PROMPT));
    }
    Ok(Resolved { prompt, crop })
}

/// The factorize params with their defaults.
fn process_params(u: &UserParams) -> Result<(i64, i64, String), Coded> {
    let directions = match &u.directions {
        None => 1,
        Some(v) => v.as_i64().filter(|d| *d == 1 || *d == 8).ok_or_else(|| err::directions_invalid(v))?,
    };
    let target_px = match &u.target_px {
        None => 256,
        Some(v) => v.as_i64().filter(|p| (16..=1024).contains(p)).ok_or_else(|| err::target_px_invalid(v))?,
    };
    let post = match &u.post {
        None => "off".to_string(),
        Some(v) => v.as_str().filter(|p| matches!(*p, "off" | "palette")).ok_or_else(|| err::post_invalid(v))?.to_string(),
    };
    Ok((directions, target_px, post))
}

pub fn new_group() -> String {
    format!("g{:016x}", rand::random::<u64>())
}

fn same_subject(r: &Run, req: &NewRun) -> bool {
    r.app == req.app && r.subject.as_ref().map(|s| (&s.entity, s.row)) == req.subject.as_ref().map(|s| (&s.entity, s.row))
}

/// The ext of a done run's primary output.
pub fn primary_ext(r: &Run) -> String {
    r.outputs.iter().find(|o| o.primary).and_then(|o| o.name.rsplit_once('.')).map_or(String::new(), |(_, e)| e.to_string())
}

/// A request → its rows (one per source image, one group when several). All-or-nothing.
pub fn plan(cfg: &Config, recipes: &Recipes, store: &Store, req: &NewRun) -> Result<Vec<NewRow>, Refusal> {
    let bad = |c: Coded| Refusal::bad(c, "invalid run request");
    let tool = tools::resolve(&req.tool).ok_or_else(|| bad(err::tool_unknown(&req.tool)))?;
    let engine = match &req.engine {
        Some(e) => e.clone(),
        None => cfg.tools.get(tool.id).cloned().ok_or_else(|| bad(err::tool_unknown(tool.id)))?,
    };
    let ecfg = cfg.engines.get(&engine).ok_or_else(|| bad(err::engine_unknown(&engine)))?;
    if !ecfg.enabled {
        return Err(bad(err::engine_disabled(&engine)));
    }
    let recipe = recipes.get(ecfg.recipe_id()).filter(|r| r.implements(tool.id)).ok_or_else(|| bad(err::engine_unknown(&engine)))?;
    let u = UserParams::parse(&req.params).map_err(bad)?;
    let bbox = u.bbox().map_err(bad)?;

    // sources: (image position, source sha, ext of what the engine gets)
    let mut sources: Vec<(i64, String, String)> = Vec::new();
    let base = match req.from_run {
        Some(id) => {
            if !req.images.is_empty() {
                return Err(bad(err::bare("multi_not_allowed")));
            }
            let r = store.get(id)?.ok_or_else(|| Refusal::not_found(err::run_missing(id), format!("no run {id}")))?;
            if r.status != RunStatus::Done {
                return Err(bad(err::run_not_done(id)));
            }
            if !same_subject(&r, req) {
                return Err(bad(err::run_other_subject(id)));
            }
            sources.push((r.image_pos, r.source_sha.clone(), primary_ext(&r)));
            Some(r)
        }
        None => {
            if req.images.is_empty() {
                return Err(bad(err::bare(if req.subject.is_none() { "upload_required" } else { "images_empty" })));
            }
            for img in &req.images {
                if sources.iter().any(|(p, s, _)| *p == img.pos && *s == img.sha) {
                    return Err(bad(err::bare("image_duplicate")));
                }
                let ext = store.file_ext(&img.sha)?.ok_or_else(|| bad(err::file_missing(&img.sha)))?;
                sources.push((img.pos, img.sha.clone(), ext));
            }
            None
        }
    };
    if sources.iter().any(|(_, _, ext)| !tools::accepts(tool.input, ext)) || (tool.input == InputKind::Model3d && base.is_some()) {
        return Err(bad(err::bare("tool_input_mismatch")));
    }

    let seed = u.seed.filter(|s| *s > 0).unwrap_or_else(|| rand::random::<u32>() as u64);
    let steps = u.steps.unwrap_or(recipe.default_steps as u64).clamp(1, recipe.max_steps as u64);
    let opt = |v: &Option<String>| v.as_ref().map_or(Value::Null, |s| json!(s));
    let mut params = json!({
        "steps": steps,
        "seed": seed,
        "bbox": bbox,
        "from_run": req.from_run,
        "no_wheels": u.no_wheels,
        "mirror_clean": u.mirror_clean,
        "target": opt(&u.target),
        "value": opt(&u.value),
        "extra": opt(&u.extra),
        "hex": opt(&u.hex),
        // the human's own words (edit request / Nachbessern note); `prompt` is the full text
        "user_prompt": u.prompt.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    });
    match tool.input {
        InputKind::Image => {
            let r = resolve_prompt(recipe.prompts.as_ref(), tool.id, &u, base.is_some(), bbox).map_err(bad)?;
            params["prompt"] = json!(r.prompt);
            params["crop"] = json!(r.crop);
        }
        InputKind::Model3d => {
            let (directions, target_px, post) = process_params(&u).map_err(bad)?;
            params["directions"] = json!(directions);
            params["target_px"] = json!(target_px);
            params["post"] = json!(post);
        }
    }
    let group = (sources.len() > 1).then(new_group);
    params["group"] = json!(group);
    Ok(sources
        .into_iter()
        .map(|(pos, sha, _)| {
            let mut p = params.clone();
            p["image"] = json!(pos);
            NewRow {
                app: req.app.clone(),
                actor: req.actor.clone(),
                subject: req.subject.clone(),
                image_pos: pos,
                source_sha: sha,
                tool: tool.id.to_string(),
                engine: engine.clone(),
                recipe: recipe.id.clone(),
                recipe_version: recipe.version.clone(),
                params: p,
                status: RunStatus::Pending,
                phase: None,
                group: group.clone(),
                from_run: req.from_run,
            }
        })
        .collect())
}
