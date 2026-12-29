//! A local program per job (Blender factorize): `<bin> --background --factory-startup --python <script> -- --job
//! job.json`. No unit, no GPU claim. The script's `LABPROGRESS <stage>` lines become phases; its last stdout line
//! `{"ok":true,"frames":[…],"sheet":…,"preview":…}` lists the files it wrote into the run folder.

use super::{Adapter, Job, OutRef, Poll, SubmitErr};
use crate::err;
use crate::host::BoxFut;
use lab_engine::wire::Coded;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

const JOB_TIMEOUT: Duration = Duration::from_secs(900);

#[derive(Default)]
struct Slot {
    phase: Option<Coded>,
    result: Option<Result<Vec<OutRef>, Coded>>,
    kill: Arc<Notify>,
}

pub struct Process {
    pub bin: String,
    pub script: &'static str,
    jobs: Arc<Mutex<HashMap<String, Slot>>>,
}

impl Process {
    pub fn new(bin: String, script: &'static str) -> Self {
        Process { bin, script, jobs: Arc::default() }
    }
}

/// One `LABPROGRESS …` stage → the phase shown.
pub fn progress_phase(p: &str) -> Option<Coded> {
    let w: Vec<&str> = p.split_whitespace().collect();
    match w.as_slice() {
        ["import"] | ["fit"] => Some(err::bare("starting")),
        ["render", i, n] => Some(err::rendering(i.parse().ok(), n.parse().ok())),
        ["sheet"] => Some(err::bare("saving")),
        _ => None,
    }
}

/// The rig's own `{"ok":true,…}` line, searched backwards past Blender's chatter.
pub fn parse_rig_output(stdout: &str) -> Option<Value> {
    stdout.lines().rev().find_map(|l| {
        let v: Value = serde_json::from_str(l.trim()).ok()?;
        (v["ok"].as_bool() == Some(true)).then_some(v)
    })
}

/// Why a rig run failed: its own `{"ok":false,"error":…}` line, else the last lines of stderr.
pub fn rig_failure(code: i32, stdout: &str, stderr: &str) -> String {
    let own = stdout.lines().rev().find_map(|l| {
        let v: Value = serde_json::from_str(l.trim()).ok()?;
        (v["ok"].as_bool() == Some(false)).then(|| v["error"].as_str().unwrap_or("").to_string())
    });
    if let Some(msg) = own.filter(|m| !m.trim().is_empty()) {
        return format!("Blender: {}", msg.trim());
    }
    let tail: Vec<&str> = stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = tail[tail.len().saturating_sub(3)..].join(" · ");
    if tail.is_empty() { format!("Blender exited with code {code} and no message") } else { format!("Blender (exit {code}): {tail}") }
}

/// The run folder's files from the rig's answer: preview (primary), frames, sheet.
fn outputs(v: &Value) -> Vec<OutRef> {
    let mut names: Vec<(String, bool)> = vec![(v["preview"].as_str().unwrap_or("preview.png").to_string(), true)];
    names.extend(v["frames"].as_array().into_iter().flatten().filter_map(|f| f.as_str()).map(|f| (f.to_string(), false)));
    if let Some(s) = v["sheet"].as_str() {
        names.push((s.to_string(), false));
    }
    names.into_iter().map(|(name, primary)| OutRef { key: json!(name), name, primary, in_place: true }).collect()
}

async fn run_rig(bin: &str, rig: &Path, job: &Path, jobs: &Mutex<HashMap<String, Slot>>, handle: &str) -> Result<Vec<OutRef>, Coded> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    let mut child = tokio::process::Command::new(bin)
        .args(["--background", "--factory-startup", "--python"])
        .arg(rig)
        .args(["--", "--job"])
        .arg(job)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| err::engine_failed(&format!("could not start {bin}: {e}")))?;
    let stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf).await;
        String::from_utf8_lossy(&buf).into_owned()
    });
    let mut lines = BufReader::new(stdout).lines();
    let mut out = String::new();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(p) = line.strip_prefix("LABPROGRESS ").and_then(|p| progress_phase(p.trim()))
            && let Some(s) = jobs.lock().unwrap_or_else(|e| e.into_inner()).get_mut(handle) {
                s.phase = Some(p);
            }
        out.push_str(&line);
        out.push('\n');
    }
    let code = child.wait().await.map_err(|e| err::engine_failed(&e.to_string()))?.code().unwrap_or(-1);
    let stderr = err_task.await.unwrap_or_default();
    match parse_rig_output(&out) {
        Some(v) if code == 0 => Ok(outputs(&v)),
        _ => Err(err::engine_failed(&rig_failure(code, &out, &stderr))),
    }
}

impl Adapter for Process {
    fn unit(&self) -> Option<&str> {
        None
    }

    fn preflight(&self) -> Vec<String> {
        if Path::new(&self.bin).is_file() { Vec::new() } else { vec![self.bin.clone()] }
    }

    fn start(&self) -> BoxFut<anyhow::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn ready(&self) -> BoxFut<bool> {
        Box::pin(async { true })
    }

    fn submit(&self, job: Job) -> BoxFut<Result<String, SubmitErr>> {
        let (bin, script, jobs) = (self.bin.clone(), self.script, self.jobs.clone());
        Box::pin(async move {
            let handle = job.run_id.to_string();
            let p = &job.params;
            let spec = json!({
                "model": job.input.display().to_string(),
                "out": job.dir.display().to_string(),
                "directions": p["directions"].as_i64().unwrap_or(1),
                "seed": p["seed"].as_u64().unwrap_or(0),
                "target_px": p["target_px"].as_i64().unwrap_or(256),
                "post": p["post"].as_str().unwrap_or("off"),
                "sheet": true,
            });
            let (job_path, rig_path) = (job.dir.join("job.json"), job.dir.join("rig.py"));
            std::fs::write(&job_path, serde_json::to_vec_pretty(&spec).unwrap_or_default())
                .and_then(|_| std::fs::write(&rig_path, script))
                .map_err(|e| SubmitErr::Failed(err::engine_failed(&e.to_string())))?;
            let kill = Arc::new(Notify::new());
            jobs.lock().unwrap_or_else(|e| e.into_inner()).insert(handle.clone(), Slot { kill: kill.clone(), ..Default::default() });
            let h = handle.clone();
            tokio::spawn(async move {
                let res = tokio::select! {
                    r = run_rig(&bin, &rig_path, &job_path, &jobs, &h) => r,
                    _ = kill.notified() => Err(err::bare("cancelled")),
                };
                if let Some(s) = jobs.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&h) {
                    s.result = Some(res);
                }
            });
            Ok(handle)
        })
    }

    fn poll(&self, handle: String) -> BoxFut<Poll> {
        let mut jobs = self.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let p = match jobs.get(&handle) {
            None => Poll::Gone(format!("no job {handle}")),
            Some(Slot { result: None, phase, .. }) => Poll::Running(phase.clone()),
            Some(Slot { result: Some(_), .. }) => match jobs.remove(&handle).and_then(|s| s.result) {
                Some(Ok(outs)) => Poll::Done(outs),
                Some(Err(c)) => Poll::Failed(c),
                None => Poll::Gone(format!("no job {handle}")),
            },
        };
        Box::pin(async move { p })
    }

    fn fetch(&self, out: OutRef) -> BoxFut<anyhow::Result<Vec<u8>>> {
        Box::pin(async move { anyhow::bail!("{} is written in place", out.name) })
    }

    fn interrupt(&self, handle: String) -> BoxFut<()> {
        // the slot goes with the job (nobody polls a stopped job); notify_one stores a permit, so a kill before
        // the select starts still lands
        if let Some(s) = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).remove(&handle) {
            s.kill.notify_one();
        }
        Box::pin(async {})
    }

    fn stop(&self) -> BoxFut<()> {
        Box::pin(async {})
    }

    fn job_timeout(&self) -> Duration {
        JOB_TIMEOUT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rig_lines_become_phases_and_outputs() {
        assert_eq!(progress_phase("render 3 8").unwrap().args, json!({"step": 3, "steps": 8}));
        assert_eq!(progress_phase("import").unwrap().code, "starting");
        assert!(progress_phase("noise").is_none());
        let out = "Blender 4.2\n{\"ok\":true,\"frames\":[\"f0.png\",\"f1.png\"],\"sheet\":\"sheet.png\",\"preview\":\"preview.png\"}\n";
        let names: Vec<(String, bool)> = outputs(&parse_rig_output(out).unwrap()).into_iter().map(|o| (o.name, o.primary)).collect();
        assert_eq!(names, [("preview.png".into(), true), ("f0.png".into(), false), ("f1.png".into(), false), ("sheet.png".into(), false)]);
        assert_eq!(rig_failure(1, "{\"ok\":false,\"error\":\"no mesh\"}\n", ""), "Blender: no mesh");
        assert_eq!(rig_failure(2, "", "a\nb\nc\nd\n"), "Blender (exit 2): b · c · d");
    }

    /// The adapter against a stand-in program speaking the rig's protocol: progress, files in the run folder, a stop.
    #[tokio::test]
    async fn process_runs_the_program_and_stops_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("labd-process-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-blender");
        let script = "#!/bin/bash\njob=\"${@: -1}\"\nout=$(sed -n 's/.*\"out\": \"\\(.*\\)\".*/\\1/p' \"$job\")\n\
            grep -q '\"directions\": 8' \"$job\" && sleep 30\necho 'LABPROGRESS render 1 1'\nprintf png > \"$out/preview.png\"\n\
            echo '{\"ok\":true,\"frames\":[],\"sheet\":null,\"preview\":\"preview.png\"}'\n";
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let p = Process::new(bin.display().to_string(), "# rig");
        let job = |id: i64, directions: i64| Job {
            run_id: id,
            tool: "factorize".into(),
            params: json!({"directions": directions}),
            input: dir.join("model.glb"),
            upload_name: "model.glb".into(),
            dir: dir.clone(),
            graph_box: None,
        };
        let Ok(h) = p.submit(job(1, 1)).await else { panic!("submit") };
        let outs = loop {
            match p.poll(h.clone()).await {
                Poll::Done(o) => break o,
                Poll::Running(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                Poll::Failed(c) => panic!("{c:?}"),
                Poll::Gone(m) => panic!("{m}"),
            }
        };
        assert_eq!((outs[0].name.as_str(), outs[0].primary, outs[0].in_place), ("preview.png", true, true));
        assert_eq!(std::fs::read(dir.join("preview.png")).unwrap(), b"png");
        assert!(dir.join("rig.py").exists() && dir.join("job.json").exists());
        // a stopped job is gone at once
        let Ok(h) = p.submit(job(2, 8)).await else { panic!("submit") };
        p.interrupt(h.clone()).await;
        assert!(matches!(p.poll(h).await, Poll::Gone(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
