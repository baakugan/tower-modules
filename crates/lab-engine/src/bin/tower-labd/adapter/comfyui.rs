//! ComfyUI in its own systemd user unit (loopback only): `/system_stats`, `/upload/image`, `/prompt`, `/history`,
//! `/view` and the per-job cancel. The graph comes from the engine's recipe.

use super::{Adapter, Job, OutRef, Poll, SubmitErr};
use crate::err;
use crate::host::{BoxFut, Host};
use crate::recipe::{GraphInputs, Recipes};
use crate::store::mime_of;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// `client_id` of every prompt this daemon submits.
pub const CLIENT_ID: &str = "tower-labd";
/// After POST /prompt: a result within this long, else the job is interrupted.
const JOB_TIMEOUT: Duration = Duration::from_secs(300);

pub struct ComfyUi {
    pub unit: String,
    pub url: String,
    pub comfy_dir: PathBuf,
    /// the queue device (named in `cuda_oom`)
    pub device: String,
    pub recipe: String,
    pub recipes: Arc<Recipes>,
    pub host: Arc<dyn Host>,
    pub http: reqwest::Client,
}

/// One settled `/history` answer for a prompt id.
#[derive(Debug, PartialEq)]
pub struct History {
    pub success: bool,
    pub errors: Vec<String>,
    /// first output image: (filename, subfolder, type)
    pub image: Option<(String, String, String)>,
}

pub fn parse_history(body: &Value, prompt_id: &str) -> Option<History> {
    let entry = body.get(prompt_id)?;
    let status = &entry["status"];
    let success = status["status_str"].as_str() == Some("success");
    let errors = status["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let o = m.get(1)?;
            let t = format!("{} {}", o["exception_message"].as_str().unwrap_or(""), o["exception_type"].as_str().unwrap_or("")).trim().to_string();
            (!t.is_empty()).then_some(t)
        })
        .collect();
    let image = entry["outputs"].as_object().and_then(|outs| {
        outs.values().find_map(|o| {
            let img = o["images"].as_array()?.first()?;
            Some((img["filename"].as_str().unwrap_or("").to_string(), img["subfolder"].as_str().unwrap_or("").to_string(), img["type"].as_str().unwrap_or("output").to_string()))
        })
    });
    Some(History { success, errors, image })
}

/// A model folder the recipe names, with ComfyUI's legacy alias.
fn folder_names(dir: &str) -> Vec<&str> {
    match dir {
        "diffusion_models" => vec!["diffusion_models", "unet"],
        "text_encoders" => vec!["text_encoders", "clip"],
        d => vec![d],
    }
}

/// Every directory ComfyUI searches for model folder `dir`: `<comfy>/models/<alias>` plus each
/// `extra_model_paths.yaml` entry (`base_path` + one or more relative or absolute paths per folder key).
pub fn model_dirs(comfy_dir: &Path, dir: &str) -> Vec<PathBuf> {
    let names = folder_names(dir);
    let mut out: Vec<PathBuf> = names.iter().map(|n| comfy_dir.join("models").join(n)).collect();
    let Ok(text) = std::fs::read_to_string(comfy_dir.join("extra_model_paths.yaml")) else { return out };
    let Ok(doc) = serde_yaml::from_str::<serde_yaml::Value>(&text) else { return out };
    let home = std::env::var("HOME").unwrap_or_default();
    let expand = |s: &str| PathBuf::from(s.strip_prefix("~/").map_or(s.to_string(), |r| format!("{home}/{r}")));
    for (_, entry) in doc.as_mapping().into_iter().flatten() {
        let base = entry.get("base_path").and_then(|v| v.as_str()).map(expand).unwrap_or_default();
        for n in &names {
            let Some(v) = entry.get(*n).and_then(|v| v.as_str()) else { continue };
            for line in v.lines().map(str::trim).filter(|l| !l.is_empty()) {
                let p = expand(line);
                out.push(if p.is_absolute() { p } else { base.join(p) });
            }
        }
    }
    out
}

impl ComfyUi {
    fn get(&self, path: &str, secs: u64) -> reqwest::RequestBuilder {
        self.http.get(format!("{}{path}", self.url)).timeout(Duration::from_secs(secs))
    }
    fn post(&self, path: &str, secs: u64) -> reqwest::RequestBuilder {
        self.http.post(format!("{}{path}", self.url)).timeout(Duration::from_secs(secs))
    }
}

fn clip(s: &str) -> String {
    s.chars().take(400).collect()
}

impl Adapter for ComfyUi {
    fn unit(&self) -> Option<&str> {
        Some(&self.unit)
    }

    fn preflight(&self) -> Vec<String> {
        let Some(r) = self.recipes.get(&self.recipe) else { return vec![format!("recipe {}", self.recipe)] };
        let mut missing = Vec::new();
        for m in &r.models {
            if !model_dirs(&self.comfy_dir, &m.dir).iter().any(|d| d.join(&m.file).is_file()) {
                missing.push(format!("models/{}/{}", m.dir, m.file));
            }
        }
        for n in &r.custom_nodes {
            if !self.comfy_dir.join("custom_nodes").join(n).is_dir() {
                missing.push(format!("custom_nodes/{n}"));
            }
        }
        missing
    }

    fn start(&self) -> BoxFut<anyhow::Result<()>> {
        self.host.unit_start(&self.unit)
    }

    fn ready(&self) -> BoxFut<bool> {
        let req = self.get("/system_stats", 2);
        Box::pin(async move { req.send().await.is_ok_and(|r| r.status().is_success()) })
    }

    fn submit(&self, job: Job) -> BoxFut<Result<String, SubmitErr>> {
        let (recipes, recipe) = (self.recipes.clone(), self.recipe.clone());
        let upload = self.post("/upload/image", 60);
        let prompt = self.post("/prompt", 30);
        Box::pin(async move {
            let bytes = std::fs::read(&job.input).map_err(|e| SubmitErr::Failed(err::engine_failed(&format!("{}: {e}", job.input.display()))))?;
            let ext = job.upload_name.rsplit_once('.').map_or("png", |(_, e)| e);
            let part = reqwest::multipart::Part::bytes(bytes).file_name(job.upload_name.clone()).mime_str(mime_of(ext)).map_err(|e| SubmitErr::Failed(err::engine_failed(&e.to_string())))?;
            let form = reqwest::multipart::Form::new().part("image", part).text("overwrite", "true");
            let r = upload.multipart(form).send().await.map_err(|e| SubmitErr::Gone(e.to_string()))?;
            let st = r.status();
            let body: Value = r.json().await.map_err(|e| SubmitErr::Gone(format!("upload/image ({st}): {e}")))?;
            if !st.is_success() {
                return Err(SubmitErr::Failed(err::engine_failed(&format!("upload/image ({st}): {}", clip(&body.to_string())))));
            }
            let name = body["name"].as_str().unwrap_or_default();
            let sub = body["subfolder"].as_str().unwrap_or("");
            let name = if !sub.is_empty() && !name.starts_with(&format!("{sub}/")) { format!("{sub}/{name}") } else { name.to_string() };
            let r = recipes.get(&recipe).ok_or_else(|| SubmitErr::Failed(err::engine_failed(&format!("recipe {recipe} missing"))))?;
            let p = &job.params;
            let graph = r
                .build_graph(&GraphInputs {
                    tool: &job.tool,
                    prompt: p["prompt"].as_str().unwrap_or(""),
                    seed: p["seed"].as_u64().unwrap_or(0),
                    steps: p["steps"].as_u64().map_or(r.default_steps, |s| s as u32),
                    upload: &name,
                    hex: p["hex"].as_str().filter(|h| !h.is_empty()),
                    bbox: job.graph_box,
                })
                .map_err(|e| SubmitErr::Failed(err::engine_failed(&format!("{e:#}"))))?;
            let r = prompt.json(&json!({ "prompt": graph, "client_id": CLIENT_ID })).send().await.map_err(|e| SubmitErr::Gone(e.to_string()))?;
            let st = r.status();
            let body: Value = r.json().await.map_err(|e| SubmitErr::Gone(format!("prompt ({st}): {e}")))?;
            if !st.is_success() {
                return Err(SubmitErr::Failed(err::engine_failed(&clip(&body.to_string()))));
            }
            body["prompt_id"].as_str().map(str::to_string).ok_or_else(|| SubmitErr::Failed(err::engine_failed(&format!("no prompt_id in {}", clip(&body.to_string())))))
        })
    }

    fn poll(&self, handle: String) -> BoxFut<Poll> {
        let req = self.get(&format!("/history/{handle}"), 10);
        let device = self.device.clone();
        Box::pin(async move {
            let body: Value = match req.send().await {
                Ok(r) => match r.json().await {
                    Ok(v) => v,
                    Err(e) => return Poll::Gone(e.to_string()),
                },
                Err(e) => return Poll::Gone(e.to_string()),
            };
            let Some(h) = parse_history(&body, &handle) else { return Poll::Running(None) };
            if !h.success {
                let text = if h.errors.is_empty() { "failed (details in ComfyUI)".to_string() } else { h.errors.join("; ") };
                if text.to_lowercase().contains("out of memory") || text.contains("OutOfMemory") {
                    return Poll::Failed(err::cuda_oom(&device));
                }
                return Poll::Failed(err::engine_failed(&text));
            }
            match h.image {
                Some((f, s, t)) => Poll::Done(vec![OutRef { name: "out.png".into(), key: json!([f, s, t]), primary: true, in_place: false }]),
                None => Poll::Failed(err::engine_failed("no output image in the ComfyUI history")),
            }
        })
    }

    fn fetch(&self, out: OutRef) -> BoxFut<anyhow::Result<Vec<u8>>> {
        let k = |i: usize| out.key[i].as_str().unwrap_or("").to_string();
        let req = self.get("/view", 30).query(&[("filename", k(0)), ("subfolder", k(1)), ("type", k(2))]);
        Box::pin(async move {
            let r = req.send().await?;
            anyhow::ensure!(r.status().is_success(), "view: HTTP {}", r.status());
            Ok(r.bytes().await?.to_vec())
        })
    }

    fn interrupt(&self, handle: String) -> BoxFut<()> {
        // ComfyUI's per-job cancel interrupts the job only while it is the one running (atomic) and dequeues it
        // while pending — a prompt id this daemon did not submit is never named here.
        let req = self.post(&format!("/api/jobs/{handle}/cancel"), 5);
        Box::pin(async move {
            if let Err(e) = req.json(&json!({})).send().await {
                eprintln!("tower-labd: cancel prompt {handle}: {e}");
            }
        })
    }

    fn stop(&self) -> BoxFut<()> {
        self.host.unit_stop(&self.unit)
    }

    fn job_timeout(&self) -> Duration {
        JOB_TIMEOUT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_parses_success_errors_and_the_image() {
        let ok = json!({"p1": {"status": {"status_str": "success"}, "outputs": {"10": {"images": [{"filename": "a.png", "subfolder": "", "type": "output"}]}}}});
        assert_eq!(parse_history(&ok, "p1"), Some(History { success: true, errors: vec![], image: Some(("a.png".into(), "".into(), "output".into())) }));
        assert_eq!(parse_history(&ok, "other"), None, "another prompt's entry is never ours");
        let bad = json!({"p1": {"status": {"status_str": "error", "messages": [["execution_error", {"exception_message": "CUDA out of memory", "exception_type": "OutOfMemoryError"}]]}}});
        assert_eq!(parse_history(&bad, "p1").unwrap().errors, vec!["CUDA out of memory OutOfMemoryError"]);
    }

    #[test]
    fn model_dirs_follow_extra_model_paths() {
        let dir = std::env::temp_dir().join(format!("labd-comfy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extra_model_paths.yaml"), "klein:\n  base_path: /m/klein\n  diffusion_models: diffusion_models\n  vae: |\n    vae\n    /abs/vae\n").unwrap();
        let d = model_dirs(&dir, "diffusion_models");
        assert!(d.contains(&dir.join("models/unet")) && d.contains(&PathBuf::from("/m/klein/diffusion_models")), "{d:?}");
        let v = model_dirs(&dir, "vae");
        assert!(v.contains(&PathBuf::from("/m/klein/vae")) && v.contains(&PathBuf::from("/abs/vae")), "{v:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
