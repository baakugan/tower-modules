//! Everything the daemon reads from or does to the machine outside its own store: memory readings, the user
//! cgroups, systemd user units and the model gate. Behind [`Host`] so tests drive the guard with fakes.

use lab_engine::wire::CgroupUse;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

pub type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

pub trait Host: Send + Sync {
    /// (MemTotal, MemAvailable) in MiB
    fn meminfo(&self) -> (u64, u64);
    /// `full avg10` of `/proc/pressure/memory`
    fn psi_full_avg10(&self) -> f64;
    /// the `n` largest user units by RAM + swap
    fn top_cgroups(&self, n: usize) -> Vec<CgroupUse>;
    fn unit_start(&self, unit: &str) -> BoxFut<anyhow::Result<()>>;
    /// stop (≤ 20 s), then SIGKILL
    fn unit_stop(&self, unit: &str) -> BoxFut<()>;
    fn unit_active(&self, unit: &str) -> BoxFut<bool>;
    /// `systemctl --user show -p Result` (`success`, `oom-kill`, `exit-code`, …)
    fn unit_result(&self, unit: &str) -> BoxFut<String>;
    /// the unit's MemoryMax in MiB (None = infinity)
    fn unit_memory_max(&self, unit: &str) -> BoxFut<Option<u64>>;
    /// the last journal lines of the unit
    fn unit_tail(&self, unit: &str) -> BoxFut<String>;
    /// is the gate engine loaded (`GET <gate>/_gate/health?engine=`)?
    fn gate_loaded(&self, engine: &str) -> BoxFut<bool>;
}

pub struct LiveHost {
    http: reqwest::Client,
    gate: String,
    cgroup_root: PathBuf,
}

impl LiveHost {
    pub fn new(gate: &str) -> Self {
        // SAFETY: getuid has no preconditions and cannot fail
        let uid = unsafe { libc::getuid() };
        LiveHost {
            http: reqwest::Client::builder().timeout(Duration::from_secs(5)).build().expect("reqwest client"),
            gate: gate.trim_end_matches('/').to_string(),
            cgroup_root: PathBuf::from(format!("/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service")),
        }
    }
}

/// `MemTotal` / `MemAvailable` from a `/proc/meminfo` text, MiB.
pub fn parse_meminfo(s: &str) -> (u64, u64) {
    let kb = |key: &str| s.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) / 1024;
    (kb("MemTotal:"), kb("MemAvailable:"))
}

/// `full avg10` from a `/proc/pressure/memory` text.
pub fn parse_psi_full(s: &str) -> f64 {
    s.lines()
        .find(|l| l.starts_with("full "))
        .and_then(|l| l.split_whitespace().find_map(|kv| kv.strip_prefix("avg10=")))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0)
}

fn read_mib(p: &Path) -> u64 {
    std::fs::read_to_string(p).ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0) / (1024 * 1024)
}

/// Every unit (`*.service` / `*.scope`) below `root` with its RAM and swap, largest first.
pub fn scan_cgroups(root: &Path, n: usize) -> Vec<CgroupUse> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(".service") || name.ends_with(".scope") {
                let unit = name.trim_end_matches(".service").to_string();
                out.push(CgroupUse { unit, mib: read_mib(&p.join("memory.current")), swap_mib: read_mib(&p.join("memory.swap.current")) });
            } else {
                stack.push(p);
            }
        }
    }
    out.sort_by(|a, b| (b.mib + b.swap_mib).cmp(&(a.mib + a.swap_mib)).then_with(|| a.unit.cmp(&b.unit)));
    out.truncate(n);
    out
}

async fn systemctl(args: &[&str]) -> anyhow::Result<String> {
    let o = tokio::process::Command::new("systemctl").arg("--user").args(args).output().await?;
    if !o.status.success() {
        anyhow::bail!("systemctl --user {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

async fn show(unit: &str, prop: &str) -> String {
    systemctl(&["show", "-p", prop, "--value", unit]).await.unwrap_or_default()
}

impl Host for LiveHost {
    fn meminfo(&self) -> (u64, u64) {
        parse_meminfo(&std::fs::read_to_string("/proc/meminfo").unwrap_or_default())
    }

    fn psi_full_avg10(&self) -> f64 {
        parse_psi_full(&std::fs::read_to_string("/proc/pressure/memory").unwrap_or_default())
    }

    fn top_cgroups(&self, n: usize) -> Vec<CgroupUse> {
        scan_cgroups(&self.cgroup_root, n)
    }

    fn unit_start(&self, unit: &str) -> BoxFut<anyhow::Result<()>> {
        let unit = unit.to_string();
        Box::pin(async move { systemctl(&["start", &unit]).await.map(|_| ()) })
    }

    fn unit_stop(&self, unit: &str) -> BoxFut<()> {
        let unit = unit.to_string();
        Box::pin(async move {
            match tokio::time::timeout(Duration::from_secs(20), systemctl(&["stop", &unit])).await {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => eprintln!("tower-labd: {e}"),
                Err(_) => {
                    eprintln!("tower-labd: {unit} did not stop within 20 s — SIGKILL");
                    if let Err(e) = systemctl(&["kill", "--signal=SIGKILL", &unit]).await {
                        eprintln!("tower-labd: {e}");
                    }
                }
            }
        })
    }

    fn unit_active(&self, unit: &str) -> BoxFut<bool> {
        let unit = unit.to_string();
        Box::pin(async move { systemctl(&["is-active", "--quiet", &unit]).await.is_ok() })
    }

    fn unit_result(&self, unit: &str) -> BoxFut<String> {
        let unit = unit.to_string();
        Box::pin(async move { show(&unit, "Result").await })
    }

    fn unit_memory_max(&self, unit: &str) -> BoxFut<Option<u64>> {
        let unit = unit.to_string();
        Box::pin(async move { show(&unit, "MemoryMax").await.parse::<u64>().ok().map(|b| b / (1024 * 1024)) })
    }

    fn unit_tail(&self, unit: &str) -> BoxFut<String> {
        let unit = unit.to_string();
        Box::pin(async move {
            let o = tokio::process::Command::new("journalctl").args(["--user", "-u", &unit, "-n", "5", "-o", "cat", "--no-pager"]).output().await;
            let s = o.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
            s.chars().skip(s.chars().count().saturating_sub(400)).collect()
        })
    }

    fn gate_loaded(&self, engine: &str) -> BoxFut<bool> {
        let (http, url) = (self.http.clone(), format!("{}/_gate/health?engine={engine}", self.gate));
        Box::pin(async move {
            let Ok(r) = http.get(url).send().await else { return false };
            r.json::<serde_json::Value>().await.is_ok_and(|v| v["loaded"].as_bool() == Some(true))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_parse_proc_files() {
        let m = "MemTotal:       65159584 kB\nMemFree:         1000 kB\nMemAvailable:   30000000 kB\n";
        assert_eq!(parse_meminfo(m), (63632, 29296));
        let p = "some avg10=1.50 avg60=0.20 avg300=0.00 total=1\nfull avg10=23.40 avg60=0.10 avg300=0.00 total=2\n";
        assert_eq!(parse_psi_full(p), 23.4);
    }

    #[test]
    fn cgroup_scan_ranks_units_by_ram_plus_swap() {
        let root = std::env::temp_dir().join(format!("labd-cg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let unit = |rel: &str, mib: u64, swap: u64| {
            let d = root.join(rel);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("memory.current"), format!("{}\n", mib << 20)).unwrap();
            std::fs::write(d.join("memory.swap.current"), format!("{}\n", swap << 20)).unwrap();
        };
        unit("app.slice/tern-remote.service", 12_000, 14_000);
        unit("app.slice/llama-unbound.service", 5_800, 0);
        unit("app.slice/small.service", 10, 0);
        unit("session.slice/x.scope", 2_200, 100);
        let top = scan_cgroups(&root, 3);
        let names: Vec<&str> = top.iter().map(|c| c.unit.as_str()).collect();
        assert_eq!(names, ["tern-remote", "llama-unbound", "x.scope"]);
        assert_eq!((top[0].mib, top[0].swap_mib), (12_000, 14_000));
        let _ = std::fs::remove_dir_all(&root);
    }
}
