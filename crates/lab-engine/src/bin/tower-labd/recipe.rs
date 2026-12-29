//! Recipes as data (`recipes/<id>/`): `recipe.toml` (tools, model files, custom nodes, graph templates with their
//! bindings) plus the files it names. Embedded at build time, so the binary carries what its goldens prove.
//!
//! A graph template is the engine's API-format JSON with `null` where a binding writes a run value. Binding
//! `"<node>/inputs/<key>" = "<value name>"`; a value the run lacks (null) removes the key.

use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// A box on the 0–1000 grid of a picture: `[top, left, bottom, right]`.
pub type Box4 = [u16; 4];

macro_rules! recipe_file {
    ($id:literal, $f:literal) => {
        ($f, include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/recipes/", $id, "/", $f)))
    };
}

struct Embedded {
    id: &'static str,
    files: &'static [(&'static str, &'static str)],
}

const EMBEDDED: &[Embedded] = &[
    Embedded {
        id: "flux3-klein",
        files: &[
            recipe_file!("flux3-klein", "recipe.toml"),
            recipe_file!("flux3-klein", "prompts.toml"),
            recipe_file!("flux3-klein", "system_prompts.json"),
            recipe_file!("flux3-klein", "graph-upsampled.json"),
            recipe_file!("flux3-klein", "graph-marked.json"),
        ],
    },
    Embedded { id: "factorize", files: &[recipe_file!("factorize", "recipe.toml"), recipe_file!("factorize", "rig.py")] },
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeToml {
    id: String,
    version: String,
    adapter: String,
    tools: Vec<String>,
    #[serde(default)]
    default_steps: Option<u32>,
    #[serde(default)]
    max_steps: Option<u32>,
    #[serde(default)]
    prompts: Option<String>,
    #[serde(default)]
    custom_nodes: Vec<String>,
    #[serde(default)]
    models: Vec<ModelFile>,
    #[serde(default)]
    vars: BTreeMap<String, VarFile>,
    #[serde(default)]
    graphs: Vec<GraphToml>,
    #[serde(default)]
    script: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelFile {
    /// ComfyUI model folder (`diffusion_models`, `text_encoders`, `vae`, …)
    pub dir: String,
    pub file: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VarFile {
    file: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphToml {
    id: String,
    file: String,
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    requires: Vec<String>,
    bind: BTreeMap<String, String>,
}

pub struct Graph {
    pub id: String,
    template: Value,
    tools: Vec<String>,
    requires: Vec<String>,
    bind: BTreeMap<String, String>,
}

pub struct Recipe {
    pub id: String,
    pub version: String,
    pub adapter: String,
    pub tools: Vec<String>,
    pub default_steps: u32,
    pub max_steps: u32,
    pub prompts: Option<PromptKit>,
    pub custom_nodes: Vec<String>,
    pub models: Vec<ModelFile>,
    vars: BTreeMap<String, Value>,
    pub graphs: Vec<Graph>,
    /// the program a process recipe runs
    pub script: Option<&'static str>,
}

pub struct Recipes(Vec<Recipe>);

/// The run values a graph binding may name (besides the recipe's own vars).
pub struct GraphInputs<'a> {
    pub tool: &'a str,
    pub prompt: &'a str,
    pub seed: u64,
    pub steps: u32,
    /// the engine's name of the uploaded source picture
    pub upload: &'a str,
    pub hex: Option<&'a str>,
    /// the box on the picture the engine gets
    pub bbox: Option<Box4>,
}

const RUN_VALUES: &[&str] = &["upload", "prompt", "seed", "steps", "hex", "box_csv"];

impl Recipes {
    pub fn load() -> anyhow::Result<Recipes> {
        let mut out: Vec<Recipe> = EMBEDDED.iter().map(load_one).collect::<anyhow::Result<_>>()?;
        out.push(Recipe {
            id: "echo".into(),
            version: "1".into(),
            adapter: "echo".into(),
            tools: crate::tools::TOOLS.iter().map(|t| t.id.to_string()).collect(),
            default_steps: 1,
            max_steps: 60,
            prompts: None,
            custom_nodes: Vec::new(),
            models: Vec::new(),
            vars: BTreeMap::new(),
            graphs: Vec::new(),
            script: None,
        });
        Ok(Recipes(out))
    }

    pub fn get(&self, id: &str) -> Option<&Recipe> {
        self.0.iter().find(|r| r.id == id)
    }

    pub fn ids(&self) -> Vec<&str> {
        self.0.iter().map(|r| r.id.as_str()).collect()
    }
}

fn load_one(e: &Embedded) -> anyhow::Result<Recipe> {
    let file = |name: &str| -> anyhow::Result<&'static str> {
        e.files.iter().find(|(n, _)| *n == name).map(|(_, t)| *t).ok_or_else(|| anyhow::anyhow!("recipe {}: file {name} is not embedded", e.id))
    };
    let t: RecipeToml = toml::from_str(file("recipe.toml")?).map_err(|err| anyhow::anyhow!("recipe {}: {err}", e.id))?;
    anyhow::ensure!(t.id == e.id, "recipe dir {} declares id {}", e.id, t.id);
    for tool in &t.tools {
        anyhow::ensure!(crate::tools::get(tool).is_some(), "recipe {}: unknown tool {tool}", e.id);
    }
    let prompts = match &t.prompts {
        Some(f) => Some(toml::from_str::<PromptKit>(file(f)?).map_err(|err| anyhow::anyhow!("recipe {}: {f}: {err}", e.id))?),
        None => None,
    };
    let mut vars = BTreeMap::new();
    for (name, v) in &t.vars {
        let doc: Value = serde_json::from_str(file(&v.file)?)?;
        let val = doc.get(&v.key).cloned().ok_or_else(|| anyhow::anyhow!("recipe {}: {} has no key {}", e.id, v.file, v.key))?;
        vars.insert(name.clone(), val);
    }
    let mut graphs = Vec::new();
    for g in t.graphs {
        let template: Value = serde_json::from_str(file(&g.file)?)?;
        for (path, name) in &g.bind {
            let (node, key) = split_path(path)?;
            anyhow::ensure!(template.get(node).and_then(|n| n.get("inputs")).is_some_and(|i| i.get(key).is_some()), "recipe {}: {} binds {path}, which the template lacks", e.id, g.file);
            anyhow::ensure!(RUN_VALUES.contains(&name.as_str()) || vars.contains_key(name), "recipe {}: {path} binds unknown value {name}", e.id);
        }
        graphs.push(Graph { id: g.id, template, tools: g.tools, requires: g.requires, bind: g.bind });
    }
    let script = match &t.script {
        Some(s) => Some(file(s)?),
        None => None,
    };
    Ok(Recipe {
        id: t.id,
        version: t.version,
        adapter: t.adapter,
        tools: t.tools,
        default_steps: t.default_steps.unwrap_or(16),
        max_steps: t.max_steps.unwrap_or(60),
        prompts,
        custom_nodes: t.custom_nodes,
        models: t.models,
        vars,
        graphs,
        script,
    })
}

/// `"9/inputs/image"` → (`"9"`, `"image"`).
fn split_path(path: &str) -> anyhow::Result<(&str, &str)> {
    let mut it = path.splitn(3, '/');
    match (it.next(), it.next(), it.next()) {
        (Some(node), Some("inputs"), Some(key)) if !node.is_empty() && !key.is_empty() => Ok((node, key)),
        _ => anyhow::bail!("binding path {path} is not <node>/inputs/<key>"),
    }
}

impl Recipe {
    pub fn implements(&self, tool: &str) -> bool {
        self.tools.iter().any(|t| t == tool)
    }

    /// The engine graph for one run: the first template whose tools and requirements match, values bound.
    pub fn build_graph(&self, i: &GraphInputs) -> anyhow::Result<Value> {
        let mut values: BTreeMap<&str, Value> = BTreeMap::new();
        values.insert("upload", json!(i.upload));
        values.insert("prompt", json!(i.prompt));
        values.insert("seed", json!(i.seed));
        values.insert("steps", json!(i.steps));
        values.insert("hex", i.hex.map_or(Value::Null, |h| json!(h)));
        values.insert("box_csv", i.bbox.map_or(Value::Null, |b| json!(format!("{},{},{},{}", b[0], b[1], b[2], b[3]))));
        for (k, v) in &self.vars {
            values.insert(k, v.clone());
        }
        let present = |name: &str| values.get(name).is_some_and(|v| !v.is_null());
        let g = self
            .graphs
            .iter()
            .find(|g| (g.tools.is_empty() || g.tools.iter().any(|t| t == i.tool)) && g.requires.iter().all(|r| present(r)))
            .ok_or_else(|| anyhow::anyhow!("recipe {} has no graph for tool {}", self.id, i.tool))?;
        let mut wf = g.template.clone();
        for (path, name) in &g.bind {
            let (node, key) = split_path(path)?;
            let inputs = wf[node]["inputs"].as_object_mut().ok_or_else(|| anyhow::anyhow!("{path}: no inputs"))?;
            match values.get(name.as_str()) {
                Some(v) if !v.is_null() => {
                    inputs.insert(key.to_string(), v.clone());
                }
                _ => {
                    inputs.remove(key);
                }
            }
        }
        Ok(wf)
    }
}

// ── prompts ─────────────────────────────────────────────────────────────────────────────────────────

/// The prompt texts of a recipe (`prompts.toml`). Placeholders: `{target}`, `{color}`, `{note}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptKit {
    r#box: BoxTexts,
    freisteller: FreistellerTexts,
    bearbeiten: BearbeitenTexts,
    umfaerben: UmfaerbenTexts,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BoxTexts {
    /// the token a caption cites the box row with
    cite: String,
    /// the layout row's description
    desc: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FreistellerTexts {
    base: String,
    no_wheels: String,
    mirror_clause: String,
    /// Nachbessern without a note
    fix: String,
    fix_desc: String,
    /// Nachbessern with the user's note (`{note}`)
    fix_note: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BearbeitenTexts {
    /// named once when the request does not cite the box itself
    box_hint: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UmfaerbenTexts {
    /// hex path: the verbatim caption marking `{target}` magenta
    mark: String,
    /// colour by name: the short request for the upsampler
    direct: String,
}

/// Single-pass placeholder fill: a value containing `{…}` is never expanded again.
fn fill(tmpl: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(tmpl.len());
    let mut rest = tmpl;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        match vars.iter().find(|(k, _)| tail[1..].starts_with(k) && tail[1 + k.len()..].starts_with('}')) {
            Some((k, v)) => {
                out.push_str(v);
                rest = &tail[k.len() + 2..];
            }
            None => {
                out.push('{');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

impl PromptKit {
    /// The layout table the caption cites: `[{"bbox":[…],"desc":…,"id":"target_1"}]`.
    fn table(&self, b: &Box4, desc: &str) -> String {
        format!(r#"[{{"bbox":[{},{},{},{}],"desc":{},"id":"target_1"}}]"#, b[0], b[1], b[2], b[3], json!(desc))
    }

    fn with_box(&self, text: String, b: Option<&Box4>) -> String {
        match b {
            Some(b) => format!("{} {}", text.trim_end(), self.table(b, &self.r#box.desc)),
            None => text,
        }
    }

    fn cite(&self, x: &str, b: Option<&Box4>) -> String {
        if b.is_some() { format!("{x} {}", self.r#box.cite) } else { x.to_string() }
    }

    pub fn freisteller(&self, no_wheels: bool, mirror_clean: bool) -> String {
        let f = &self.freisteller;
        let base = if no_wheels { &f.no_wheels } else { &f.base };
        if mirror_clean { format!("{base} {}", f.mirror_clause) } else { base.clone() }
    }

    /// Nachbessern a Freisteller: the spot (box) and the user's note on what is wrong there.
    pub fn freisteller_fix(&self, note: &str, b: Option<&Box4>) -> String {
        let f = &self.freisteller;
        let note = note.trim().trim_end_matches('.');
        let (p, desc) = if note.is_empty() { (f.fix.clone(), f.fix_desc.clone()) } else { (fill(&f.fix_note, &[("note", note)]), note.chars().take(120).collect()) };
        match b {
            Some(b) => format!("{p} {}", self.table(b, &desc)),
            None => p,
        }
    }

    pub fn edit(&self, prompt: &str, b: Option<&Box4>) -> String {
        let p = prompt.trim().to_string();
        match b {
            Some(_) if !p.contains(&self.r#box.cite) => self.with_box(format!("{p} {}", self.bearbeiten.box_hint), b),
            _ => self.with_box(p, b),
        }
    }

    /// Hex colour: the verbatim marking caption.
    pub fn color_marked(&self, target: &str, extra: &str, b: Option<&Box4>) -> String {
        let x = self.cite(target.trim(), b);
        self.with_box(append_extra(fill(&self.umfaerben.mark, &[("target", &x)]), extra), b)
    }

    /// Colour by name only: the upsampler's short request.
    pub fn color_direct(&self, target: &str, value: &str, extra: &str, b: Option<&Box4>) -> String {
        let x = self.cite(target.trim(), b);
        self.with_box(append_extra(fill(&self.umfaerben.direct, &[("target", &x), ("color", value.trim())]), extra), b)
    }
}

fn append_extra(mut p: String, extra: &str) -> String {
    let e = extra.trim();
    if !e.is_empty() {
        p.push('\n');
        p.push_str(e);
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn klein() -> Recipes {
        Recipes::load().unwrap()
    }

    fn golden(name: &str) -> Value {
        let path = format!("{}/recipes/flux3-klein/golden/{name}.json", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// The recipe must keep producing the Klein graphs proved on the real engine (2026-11-13).
    #[test]
    fn recipe_golden_graphs() {
        let rs = klein();
        let r = rs.get("flux3-klein").unwrap();
        let kit = r.prompts.as_ref().unwrap();
        let b: Box4 = [382, 66, 488, 958];
        let job = |tool, prompt: &str, hex, bbox| r.build_graph(&GraphInputs { tool, prompt, seed: 42, steps: 16, upload: "UPLOAD.png", hex, bbox }).unwrap();
        let nobg = job("freisteller", &kit.freisteller(false, false), None, None);
        assert_eq!(nobg, golden("klein_nobg"));
        let cp = kit.color_marked("the desk top", "", Some(&b));
        let color = job("umfaerben", &cp, Some("#8a9a5b"), Some(b));
        assert_eq!(color, golden("klein_color"));
        // a hex on another tool does not switch to the marking graph; colour by name stays upsampled
        let named = job("umfaerben", &kit.color_direct("the desk top", "sage green", "", None), None, None);
        let edit_hex = job("bearbeiten", "x", Some("#8a9a5b"), None);
        for g in [&nobg, &named, &edit_hex] {
            assert_eq!(g["4"]["inputs"]["text"], json!(["21", 0]));
            assert_eq!(g["21"]["inputs"]["images.image1"], json!(["9", 0]));
            assert!(g.get("12").is_none());
        }
        // no box: the recolor node gets no `box` key
        let unboxed = job("umfaerben", "x", Some("#8a9a5b"), None);
        assert!(unboxed["12"]["inputs"].get("box").is_none());
    }

    /// Prompt texts: every case recorded from the old builders (`prompt-cases.json`, generated from mod-lab's
    /// graph.rs + runs.rs enqueue on master) comes out identical from the recipe's prompt kit.
    #[test]
    fn recipe_golden_prompts() {
        let rs = klein();
        let kit = rs.get("flux3-klein").unwrap().prompts.as_ref().unwrap();
        let path = format!("{}/recipes/flux3-klein/prompt-cases.json", env!("CARGO_MANIFEST_DIR"));
        let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(cases.len() > 90);
        for c in &cases {
            let mut p = serde_json::Map::new();
            for k in ["prompt", "target", "value", "extra", "hex", "no_wheels", "mirror_clean", "bbox"] {
                if !c[k].is_null() {
                    p.insert(k.into(), c[k].clone());
                }
            }
            let u = crate::intake::UserParams::parse(&p).unwrap();
            let bbox = u.bbox().unwrap();
            let got = crate::intake::resolve_prompt(Some(kit), c["tool"].as_str().unwrap(), &u, c["from_run"].as_bool().unwrap(), bbox);
            let got = match got {
                Ok(r) => {
                    let graph_box = match (r.crop, bbox) {
                        (Some(c), Some(b)) => Some(crate::prep::box_in(&b, &c)),
                        _ => bbox,
                    };
                    json!({"prompt": r.prompt, "crop": r.crop, "graph_box": graph_box})
                }
                Err(e) => json!({"error": e.code}),
            };
            assert_eq!(got, c["want"], "case {c}");
        }
    }

    #[test]
    fn fill_never_expands_a_value_twice() {
        assert_eq!(fill("a {target} b {color} {x}", &[("target", "{color}"), ("color", "red")]), "a {color} b red {x}");
    }

    #[test]
    fn every_recipe_loads_and_names_known_tools() {
        let rs = klein();
        assert_eq!(rs.ids(), vec!["flux3-klein", "factorize", "echo"]);
        assert!(rs.get("factorize").unwrap().script.is_some_and(|s| s.contains("LABPROGRESS")));
        assert_eq!(rs.get("flux3-klein").unwrap().models.len(), 4);
    }
}
