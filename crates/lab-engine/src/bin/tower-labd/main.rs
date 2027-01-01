//! tower-labd — the machine-wide image lab engine (ADR 0066). One daemon owns the engine units, the run history
//! and the memory guard; the apps' lab frontends talk to it over loopback HTTP.
//!
//! `tower-labd serve [--port N]` · `tower-labd check-config [--config PATH]`
//! Env: `TOWER_LAB_DATA` (default `~/.local/share/tower-lab`), `TOWER_LAB_CONFIG` (default
//! `~/.config/tower-lab/engines.toml`).

mod adapter;
mod config;
mod daemon;
mod err;
mod host;
mod http;
mod intake;
mod prep;
mod queue;
mod recipe;
mod store;
mod tools;
#[cfg(test)]
mod tests;

use adapter::Adapter;
use config::Config;
use daemon::Daemon;
use host::{Host, LiveHost};
use recipe::Recipes;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

/// The release (`TOWER_RELEASE`, set by deploy.py from the kernel's git tag); a plain build reports the frozen Cargo version.
const VERSION: &str = match option_env!("TOWER_RELEASE") { Some(v) => v, None => env!("CARGO_PKG_VERSION") };

const USAGE: &str = "usage: tower-labd serve [--port N] | tower-labd check-config [--config PATH]";

/// One adapter per configured engine.
pub fn build_adapters(cfg: &Config, recipes: &Arc<Recipes>, host: &Arc<dyn Host>) -> BTreeMap<String, Arc<dyn Adapter>> {
    let http = reqwest::Client::builder().build().expect("reqwest client");
    cfg.engines
        .iter()
        .filter_map(|(id, e)| {
            let a: Arc<dyn Adapter> = match e.adapter.as_str() {
                "comfyui" => Arc::new(adapter::comfyui::ComfyUi {
                    unit: e.unit.clone()?,
                    url: e.url.clone()?.trim_end_matches('/').to_string(),
                    comfy_dir: e.comfy_dir(),
                    device: e.device.clone().unwrap_or_default(),
                    recipe: e.recipe_id().to_string(),
                    recipes: recipes.clone(),
                    host: host.clone(),
                    http: http.clone(),
                }),
                "process" => Arc::new(adapter::process::Process::new(e.bin(), recipes.get(e.recipe_id())?.script?)),
                "echo" => Arc::new(adapter::echo::Echo),
                _ => return None,
            };
            Some((id.clone(), a))
        })
        .collect()
}

/// Disk and picture work off the async runtime (decode, encode, hashing, copies).
pub async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str);
    let cfg_path = flag(&args, "--config").map(PathBuf::from).unwrap_or_else(config::default_path);
    match cmd {
        Some("check-config") => check_config(&cfg_path),
        Some("serve") => {
            let port = match flag(&args, "--port").map(|p| p.parse::<u16>()) {
                Some(Ok(p)) => Some(p),
                Some(Err(_)) => {
                    eprintln!("{USAGE}");
                    return ExitCode::from(2);
                }
                None => None,
            };
            let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
            match rt.block_on(serve(&cfg_path, port)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("tower-labd: {e:#}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn check_config(path: &std::path::Path) -> ExitCode {
    println!("config  {}", path.display());
    println!("data    {}", config::data_dir().display());
    let cfg = match Config::load(path) {
        Ok(c) => c,
        Err(e) => {
            println!("✗ {e:#}");
            return ExitCode::FAILURE;
        }
    };
    let recipes = match Recipes::load() {
        Ok(r) => Arc::new(r),
        Err(e) => {
            println!("✗ embedded recipes: {e:#}");
            return ExitCode::FAILURE;
        }
    };
    let d = &cfg.daemon;
    println!(
        "daemon  port {} · queue {} · gate {} · protect {} MiB · PSI full avg10 ≤ {} · settle {} s · max wait {} s · idle stop {} s · hold {} s · cooldown {} s",
        d.port, d.queue, d.gate, d.protect_mib, d.psi_full_avg10_max, d.settle_s, d.max_wait_s, d.idle_stop_s, d.hold_max_s, d.cooldown_s
    );
    let host: Arc<dyn Host> = Arc::new(LiveHost::new(&d.gate));
    let adapters = build_adapters(&cfg, &recipes, &host);
    println!("engines");
    let mut missing_total = 0;
    for (id, e) in &cfg.engines {
        let version = recipes.get(e.recipe_id()).map_or("?".to_string(), |r| r.version.clone());
        let res = match (&e.device, e.vram_mib, e.ram_mib) {
            (Some(dev), Some(v), Some(r)) => format!(" · {dev} {v} MiB VRAM · {r} MiB RAM"),
            _ => String::new(),
        };
        let unit = e.unit.as_deref().map_or(String::new(), |u| format!(" · unit {u}"));
        let evicts = e.evicts.as_deref().map_or(String::new(), |v| format!(" · evicts {v}"));
        println!("  {id:<20} {} · recipe {}@{version}{res}{unit}{evicts} · {}", e.adapter, e.recipe_id(), if e.enabled { "enabled" } else { "disabled" });
        for m in adapters.get(id).map(|a| a.preflight()).unwrap_or_default() {
            missing_total += 1;
            println!("      missing: {m}");
        }
    }
    println!("tools");
    for t in tools::TOOLS {
        println!("  {:<20} → {}", t.id, cfg.tools.get(t.id).map_or("(not offered)", String::as_str));
    }
    let problems = cfg.check(&recipes);
    let fatal = problems.iter().filter(|p| p.fatal).count();
    for p in &problems {
        println!("{} {}", if p.fatal { "✗" } else { "!" }, p.text);
    }
    match (fatal, missing_total) {
        (0, 0) => println!("OK"),
        (0, n) => println!("OK with {n} missing file(s): runs on those engines fail with recipe_missing_model until they exist"),
        (n, _) => println!("{n} fatal problem(s): serve refuses to start"),
    }
    if fatal > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

async fn serve(path: &std::path::Path, port: Option<u16>) -> anyhow::Result<()> {
    let mut cfg = Config::load(path)?;
    if let Some(p) = port {
        cfg.daemon.port = p;
    }
    let recipes = Arc::new(Recipes::load()?);
    let problems = cfg.check(&recipes);
    for p in &problems {
        eprintln!("tower-labd: config: {}{}", if p.fatal { "✗ " } else { "" }, p.text);
    }
    anyhow::ensure!(!problems.iter().any(|p| p.fatal), "{}: fatal problems (run check-config)", path.display());
    let data = config::data_dir();
    let store = store::Store::open(&data)?;
    let host: Arc<dyn Host> = Arc::new(LiveHost::new(&cfg.daemon.gate));
    let queue: Arc<dyn queue::Queue> = Arc::new(queue::LiveQueue::new(&cfg.daemon.queue));
    let adapters = build_adapters(&cfg, &recipes, &host);
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], cfg.daemon.port));
    let d = Arc::new(Daemon::new(cfg, recipes, store, host, queue, adapters));
    d.startup().await;
    tokio::spawn(d.clone().worker());
    tokio::spawn(d.clone().watchdog());
    tokio::spawn(d.clone().renewer());
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!("tower-labd {} on http://{addr} · data {}", VERSION, data.display());
    axum::serve(listener, http::router(d.clone())).with_graceful_shutdown(shutdown()).await?;
    d.stop_engine("shutdown", None).await;
    Ok(())
}

async fn shutdown() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
    tokio::select! {
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}
