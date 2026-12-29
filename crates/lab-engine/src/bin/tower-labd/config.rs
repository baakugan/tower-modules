//! `engines.toml` (env `TOWER_LAB_CONFIG`, default `~/.config/tower-lab/engines.toml`): the daemon's limits,
//! the engines (adapter + recipe + resources) and which engine runs each tool. Machine data, never code.

use crate::recipe::Recipes;
use crate::tools;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub daemon: Daemon,
    #[serde(default)]
    pub engines: BTreeMap<String, EngineCfg>,
    /// tool id → engine id (the default engine of the tool)
    #[serde(default)]
    pub tools: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Daemon {
    pub port: u16,
    /// tower-queued base URL
    pub queue: String,
    /// tw-gate base URL (proxy lease for `evicts`)
    pub gate: String,
    /// MemAvailable floor the watchdog defends while an engine is resident
    pub protect_mib: u64,
    /// memory PSI `full avg10` above which the watchdog aborts
    pub psi_full_avg10_max: f64,
    /// how long the post-grant settle may wait for MemAvailable ≥ ram_mib + protect_mib
    pub settle_s: u64,
    /// give up waiting for the queue grant (+ settles) after this long
    pub max_wait_s: u64,
    /// stop a resident engine after this much idleness
    pub idle_stop_s: u64,
    /// keep the engine at most this long for pending runs after another holder started waiting
    pub hold_max_s: u64,
    /// no engine start for this long after a guard abort
    pub cooldown_s: u64,
}

impl Default for Daemon {
    fn default() -> Self {
        Daemon {
            port: 8790,
            queue: tower_queue::DEFAULT_URL.into(),
            gate: "http://127.0.0.1:8080".into(),
            protect_mib: 6144,
            psi_full_avg10_max: 20.0,
            settle_s: 60,
            max_wait_s: 1800,
            idle_stop_s: 900,
            hold_max_s: 120,
            cooldown_s: 300,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineCfg {
    /// comfyui | process | echo
    pub adapter: String,
    /// recipe id (`recipes/<id>`); the echo adapter defaults to its built-in `echo` recipe
    #[serde(default)]
    pub recipe: Option<String>,
    /// systemd user unit hosting the engine (comfyui)
    #[serde(default)]
    pub unit: Option<String>,
    /// engine base URL (comfyui)
    #[serde(default)]
    pub url: Option<String>,
    /// ComfyUI checkout (model folders, `extra_model_paths.yaml`, `custom_nodes`); default `~/projects/ComfyUI`
    #[serde(default)]
    pub comfy_dir: Option<String>,
    /// queue device the engine's VRAM is claimed on (e.g. `gpu1`)
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub vram_mib: Option<u64>,
    #[serde(default)]
    pub ram_mib: Option<u64>,
    /// gate engine whose weights share the device: a loaded one gets a proxy lease whose hook unloads it
    #[serde(default)]
    pub evicts: Option<String>,
    /// the program a process engine runs (Blender); default `~/.local/bin/blender`
    #[serde(default)]
    pub bin: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

pub const ADAPTERS: &[&str] = &["comfyui", "process", "echo"];

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

pub fn default_path() -> PathBuf {
    std::env::var_os("TOWER_LAB_CONFIG").map(PathBuf::from).unwrap_or_else(|| home().join(".config/tower-lab/engines.toml"))
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("TOWER_LAB_DATA").map(PathBuf::from).unwrap_or_else(|| home().join(".local/share/tower-lab"))
}

impl EngineCfg {
    pub fn recipe_id(&self) -> &str {
        self.recipe.as_deref().unwrap_or(if self.adapter == "echo" { "echo" } else { "" })
    }
    pub fn comfy_dir(&self) -> PathBuf {
        self.comfy_dir.as_deref().map(PathBuf::from).unwrap_or_else(|| home().join("projects/ComfyUI"))
    }
    pub fn bin(&self) -> String {
        self.bin.clone().unwrap_or_else(|| home().join(".local/bin/blender").display().to_string())
    }
}

/// One finding of [`Config::check`]. `fatal` ones keep `serve` from starting.
#[derive(Debug, PartialEq)]
pub struct Problem {
    pub fatal: bool,
    pub text: String,
}

impl Config {
    pub fn parse(text: &str) -> anyhow::Result<Config> {
        Ok(toml::from_str(text)?)
    }

    pub fn load(path: &Path) -> anyhow::Result<Config> {
        let text = std::fs::read_to_string(path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        Config::parse(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
    }

    /// Engines ↔ recipes ↔ tools. Missing model files are found by the adapters' preflight, not here.
    pub fn check(&self, recipes: &Recipes) -> Vec<Problem> {
        let mut out = Vec::new();
        let mut bad = |fatal: bool, text: String| out.push(Problem { fatal, text });
        for (id, e) in &self.engines {
            if !ADAPTERS.contains(&e.adapter.as_str()) {
                bad(true, format!("engine {id}: unknown adapter '{}' (known: {})", e.adapter, ADAPTERS.join(", ")));
                continue;
            }
            match recipes.get(e.recipe_id()) {
                None => bad(true, format!("engine {id}: unknown recipe '{}' (known: {})", e.recipe_id(), recipes.ids().join(", "))),
                Some(r) if r.adapter != e.adapter => {
                    bad(true, format!("engine {id}: recipe '{}' is for adapter '{}', not '{}'", r.id, r.adapter, e.adapter))
                }
                Some(_) => {}
            }
            if e.adapter == "comfyui" {
                for (k, v) in [("unit", &e.unit), ("url", &e.url)] {
                    if v.is_none() {
                        bad(true, format!("engine {id}: adapter comfyui needs `{k}`"));
                    }
                }
                if e.device.is_none() || e.vram_mib.is_none() || e.ram_mib.is_none() {
                    bad(false, format!("engine {id}: no device / vram_mib / ram_mib — the queue admits it without a memory claim"));
                }
            } else if e.evicts.is_some() || e.unit.is_some() {
                bad(true, format!("engine {id}: `evicts` / `unit` only apply to adapter comfyui"));
            }
        }
        for (tool, engine) in &self.tools {
            if tools::get(tool).is_none() {
                bad(true, format!("[tools] {tool}: unknown tool (known: {})", tools::ids().join(", ")));
                continue;
            }
            match self.engines.get(engine) {
                None => bad(true, format!("[tools] {tool}: unknown engine '{engine}'")),
                Some(e) => {
                    if recipes.get(e.recipe_id()).is_some_and(|r| !r.tools.iter().any(|t| t == tool)) {
                        bad(true, format!("[tools] {tool}: engine '{engine}' (recipe '{}') does not implement it", e.recipe_id()));
                    }
                    if !e.enabled {
                        bad(false, format!("[tools] {tool}: engine '{engine}' is disabled — the tool cannot run"));
                    }
                }
            }
        }
        for t in tools::TOOLS {
            if !self.tools.contains_key(t.id) {
                bad(false, format!("[tools] {}: no engine — the tool is not offered", t.id));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The live config of plan step 11(a), verbatim.
    pub const LIVE: &str = r#"
[daemon]
port = 8790
queue = "http://127.0.0.1:8799"
protect_mib = 6144
psi_full_avg10_max = 20.0
settle_s = 60
max_wait_s = 1800
idle_stop_s = 900
hold_max_s = 120
cooldown_s = 300

[engines.flux3-klein]
adapter = "comfyui"
recipe = "flux3-klein"
unit = "tower-lab-comfyui.service"
url = "http://127.0.0.1:8188"
device = "gpu1"
vram_mib = 23562
ram_mib = 34214
evicts = "local"

[engines.factorize-blender]
adapter = "process"
recipe = "factorize"
bin = "/home/julian/.local/bin/blender"

[engines.echo]
adapter = "echo"
enabled = false

[tools]
freisteller = "flux3-klein"
bearbeiten = "flux3-klein"
umfaerben = "flux3-klein"
factorize = "factorize-blender"
"#;

    #[test]
    fn the_live_config_parses_and_checks_clean() {
        let c = Config::parse(LIVE).unwrap();
        assert_eq!((c.daemon.protect_mib, c.daemon.hold_max_s), (6144, 120));
        assert_eq!((c.engines["flux3-klein"].vram_mib, c.engines["flux3-klein"].ram_mib), (Some(23562), Some(34214)));
        assert_eq!(c.engines["flux3-klein"].evicts.as_deref(), Some("local"));
        assert!(!c.engines["echo"].enabled);
        assert_eq!(c.engines["echo"].recipe_id(), "echo");
        let problems = c.check(&Recipes::load().unwrap());
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn check_names_every_broken_link() {
        let c = Config::parse(
            r#"
[engines.a]
adapter = "comfyui"
recipe = "nope"
[engines.b]
adapter = "process"
recipe = "flux3-klein"
[tools]
freisteller = "b"
bearbeiten = "zzz"
"#,
        )
        .unwrap();
        let p = c.check(&Recipes::load().unwrap());
        let fatal: Vec<&str> = p.iter().filter(|p| p.fatal).map(|p| p.text.as_str()).collect();
        assert!(fatal.iter().any(|t| t.contains("unknown recipe 'nope'")), "{fatal:?}");
        assert!(fatal.iter().any(|t| t.contains("needs `unit`")), "{fatal:?}");
        assert!(fatal.iter().any(|t| t.contains("is for adapter 'comfyui', not 'process'")), "{fatal:?}");
        assert!(fatal.iter().any(|t| t.contains("unknown engine 'zzz'")), "{fatal:?}");
        assert!(Config::parse("[daemon]\nprot_mib = 1\n").is_err(), "a typo in a key is an error, not a silent default");
    }
}
