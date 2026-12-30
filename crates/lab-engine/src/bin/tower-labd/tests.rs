//! The daemon against fakes: a FakeHost (meminfo, PSI, cgroups, systemd), the real queue scheduler in-process
//! (FakeQueue) and a FakeAdapter. Time is tokio's paused clock, so minutes of guard logic run in milliseconds.

use crate::adapter::{Adapter, Job, OutRef, Poll, SubmitErr};
use crate::config::Config;
use crate::daemon::Daemon;
use crate::host::{BoxFut, Host};
use crate::queue::{self, QErr, QRes, Queue};
use crate::recipe::Recipes;
use crate::store::{Store, sha256_hex};
use lab_engine::codes;
use lab_engine::wire::{CgroupUse, Coded, ImportOutput, ImportReq, ImportRun, NewRun, RunStatus, SourceImage, Subject};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::{Instant, sleep};
use tower_queue::sched::{DevKind, Device, Resources, Sched, Timing};
use tower_queue::{Item, NewJob, NewLease, State};

// ── fakes ──

struct FakeHost {
    avail: Mutex<u64>,
    psi: Mutex<f64>,
    top: Vec<CgroupUse>,
    active: Mutex<BTreeSet<String>>,
    starts: Mutex<Vec<Instant>>,
    stops: AtomicUsize,
    result: Mutex<String>,
    /// the gate engine on the same GPU is loaded (shared with FakeQueue: a proxy hook that succeeds unloads it)
    gate: Arc<AtomicBool>,
}

impl FakeHost {
    fn new(avail: u64) -> Arc<Self> {
        Arc::new(FakeHost {
            avail: Mutex::new(avail),
            psi: Mutex::new(0.0),
            top: ["tern-remote", "llama-heavy", "llama-unbound", "hindsight"]
                .iter()
                .enumerate()
                .map(|(i, u)| CgroupUse { unit: u.to_string(), mib: 12_000 - i as u64 * 3_000, swap_mib: if i == 0 { 14_000 } else { 0 } })
                .collect(),
            active: Mutex::default(),
            starts: Mutex::default(),
            stops: AtomicUsize::new(0),
            result: Mutex::new("success".into()),
            gate: Arc::default(),
        })
    }
    fn set_avail(&self, v: u64) {
        *self.avail.lock().unwrap() = v;
    }
    fn starts(&self) -> usize {
        self.starts.lock().unwrap().len()
    }
}

impl Host for FakeHost {
    fn meminfo(&self) -> (u64, u64) {
        (63_632, *self.avail.lock().unwrap())
    }
    fn psi_full_avg10(&self) -> f64 {
        *self.psi.lock().unwrap()
    }
    fn top_cgroups(&self, n: usize) -> Vec<CgroupUse> {
        self.top.iter().take(n).cloned().collect()
    }
    fn unit_start(&self, unit: &str) -> BoxFut<anyhow::Result<()>> {
        self.active.lock().unwrap().insert(unit.into());
        self.starts.lock().unwrap().push(Instant::now());
        Box::pin(async { Ok(()) })
    }
    fn unit_stop(&self, unit: &str) -> BoxFut<()> {
        if self.active.lock().unwrap().remove(unit) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }
        Box::pin(async {})
    }
    fn unit_active(&self, unit: &str) -> BoxFut<bool> {
        let a = self.active.lock().unwrap().contains(unit);
        Box::pin(async move { a })
    }
    fn unit_result(&self, _unit: &str) -> BoxFut<String> {
        let r = self.result.lock().unwrap().clone();
        Box::pin(async move { r })
    }
    fn unit_memory_max(&self, _unit: &str) -> BoxFut<Option<u64>> {
        Box::pin(async { Some(40 * 1024) })
    }
    fn unit_tail(&self, _unit: &str) -> BoxFut<String> {
        Box::pin(async { "Traceback: boom".to_string() })
    }
    fn gate_loaded(&self, _engine: &str) -> BoxFut<bool> {
        let l = self.gate.load(Ordering::SeqCst);
        Box::pin(async move { l })
    }
}

/// The real scheduler. Hooks of the proxy lease answer 200 and unload the gate engine (while `gate_busy` is unset);
/// the residency lease's hook answers 409 (the test calls `Daemon::release` itself), so only the daemon gives that
/// lease back.
struct FakeQueue {
    s: Mutex<Sched>,
    t0: Instant,
    unreachable: AtomicBool,
    hooks: AtomicUsize,
    ids: Mutex<Vec<u64>>,
    gate: Arc<AtomicBool>,
    gate_busy: AtomicBool,
}

impl FakeQueue {
    fn new(gate: Arc<AtomicBool>) -> Arc<Self> {
        let dev = |n: &str, kind, total| Device { name: n.into(), kind, label: None, total, margin: 0 };
        Arc::new(FakeQueue {
            s: Mutex::new(Sched::new(Resources {
                devices: vec![dev("gpu1", DevKind::Gpu { index: 1 }, 24_576), dev("ram", DevKind::Ram, 63_632)],
                lanes: vec!["gpu".into(), "llm".into()],
                timing: Timing::default(),
            })),
            t0: Instant::now(),
            unreachable: AtomicBool::new(false),
            hooks: AtomicUsize::new(0),
            ids: Mutex::default(),
            gate,
            gate_busy: AtomicBool::new(false),
        })
    }
    fn now(&self) -> u64 {
        1_000_000 + self.t0.elapsed().as_millis() as u64
    }
    /// One daemon round: the call, then ticks until no hook is due.
    fn op<T>(&self, f: impl FnOnce(&mut Sched, u64) -> Result<T, tower_queue::sched::SchedErr>) -> QRes<T> {
        if self.unreachable.load(Ordering::SeqCst) {
            return Err(QErr::Unreachable("connection refused".into()));
        }
        let mut s = self.s.lock().unwrap();
        let now = self.now();
        let out = f(&mut s, now).map_err(|e| QErr::Refused(e.message));
        let mut hooks = s.tick(now);
        while !hooks.is_empty() {
            for h in hooks {
                self.hooks.fetch_add(1, Ordering::SeqCst);
                let proxy = s.get(h.lease).and_then(|i| i.holder.clone()).as_deref() == Some(queue::PROXY_HOLDER);
                let unloads = proxy && !self.gate_busy.load(Ordering::SeqCst);
                if unloads {
                    self.gate.store(false, Ordering::SeqCst);
                }
                s.hook_result(h.lease, if unloads { Ok(()) } else { Err("HTTP 409".into()) }, now);
            }
            hooks = s.tick(now);
        }
        out
    }
    fn items(&self) -> Vec<Item> {
        let s = self.s.lock().unwrap();
        self.ids.lock().unwrap().iter().filter_map(|i| s.get(*i).cloned()).collect()
    }
    fn holding(&self, holder: &str) -> bool {
        self.items().iter().any(|i| i.holder.as_deref() == Some(holder) && i.state == State::Running)
    }
    fn of(&self, holder: &str) -> Vec<Item> {
        self.items().into_iter().filter(|i| i.holder.as_deref() == Some(holder)).collect()
    }
}

impl Queue for FakeQueue {
    fn acquire(&self, l: NewLease) -> BoxFut<QRes<Item>> {
        let r = self.op(|s, now| s.acquire(l, now));
        if let Ok(it) = &r {
            self.ids.lock().unwrap().push(it.id);
        }
        Box::pin(async move { r })
    }
    fn get(&self, id: u64) -> BoxFut<QRes<Item>> {
        let r = self.op(|s, _| s.get(id).cloned().ok_or(tower_queue::sched::SchedErr { status: 404, code: "not_found", message: format!("no item {id}") }));
        Box::pin(async move { r })
    }
    fn renew(&self, id: u64) -> BoxFut<QRes<Item>> {
        let r = self.op(|s, now| s.renew(id, now));
        Box::pin(async move { r })
    }
    fn release(&self, id: u64) -> BoxFut<QRes<()>> {
        let r = self.op(|s, now| s.release(id, now).map(|_| ()));
        Box::pin(async move { r })
    }
    fn active(&self) -> BoxFut<QRes<Vec<Item>>> {
        let r = self.op(|_, _| Ok(())).map(|_| self.items().into_iter().filter(|i| !i.state.is_terminal()).collect());
        Box::pin(async move { r })
    }
    fn start_job(&self, j: NewJob) -> BoxFut<QRes<Item>> {
        let r = self.op(|s, now| s.enqueue(j, now)).and_then(|it| {
            self.ids.lock().unwrap().push(it.id);
            self.op(|s, now| s.take(it.id, now).map(|(i, _)| i))
        });
        Box::pin(async move { r })
    }
    fn job_renew(&self, id: u64) -> BoxFut<QRes<Item>> {
        let r = self.op(|s, now| s.renew(id, now));
        Box::pin(async move { r })
    }
    fn end_job(&self, id: u64, end: queue::RunEnd) -> BoxFut<QRes<Item>> {
        let r = self.op(|s, now| match end {
            queue::RunEnd::Done => s.step_done(id, true, None, now),
            queue::RunEnd::Failed(e) => s.step_done(id, false, Some(e), now),
            queue::RunEnd::Cancelled => s.cancel(id, now),
        });
        Box::pin(async move { r })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// a result after this many polls
    DoneAfter(usize),
    /// never finishes
    Hang,
    /// the engine stops answering
    Gone,
}

struct FakeAdapter {
    host: Arc<FakeHost>,
    mode: Mutex<Mode>,
    submitted: Mutex<Vec<String>>,
    interrupts: Mutex<Vec<String>>,
    polls: Mutex<BTreeMap<String, usize>>,
    inputs: Mutex<BTreeMap<String, PathBuf>>,
    /// ready() answers `true` only after this (the engine comes up while the guard watches)
    ready_delay: Mutex<Option<Duration>>,
    /// submit() returns its handle only after this
    submit_delay: Mutex<Option<Duration>>,
}

const UNIT: &str = "fake-engine.service";

impl FakeAdapter {
    fn new(host: Arc<FakeHost>, mode: Mode) -> Arc<Self> {
        Arc::new(FakeAdapter { host, mode: Mutex::new(mode), submitted: Mutex::default(), interrupts: Mutex::default(), polls: Mutex::default(), inputs: Mutex::default(), ready_delay: Mutex::default(), submit_delay: Mutex::default() })
    }
}

impl Adapter for FakeAdapter {
    fn unit(&self) -> Option<&str> {
        Some(UNIT)
    }
    fn preflight(&self) -> Vec<String> {
        Vec::new()
    }
    fn start(&self) -> BoxFut<anyhow::Result<()>> {
        self.host.unit_start(UNIT)
    }
    fn ready(&self) -> BoxFut<bool> {
        match *self.ready_delay.lock().unwrap() {
            Some(d) => Box::pin(async move {
                sleep(d).await;
                true
            }),
            None => self.host.unit_active(UNIT),
        }
    }
    fn submit(&self, job: Job) -> BoxFut<Result<String, SubmitErr>> {
        let mut s = self.submitted.lock().unwrap();
        let h = format!("p{}", s.len() + 1);
        s.push(h.clone());
        self.inputs.lock().unwrap().insert(h.clone(), job.input);
        let delay = *self.submit_delay.lock().unwrap();
        Box::pin(async move {
            if let Some(d) = delay {
                sleep(d).await;
            }
            Ok(h)
        })
    }
    fn poll(&self, handle: String) -> BoxFut<Poll> {
        let mut polls = self.polls.lock().unwrap();
        let n = polls.entry(handle.clone()).or_insert(0);
        *n += 1;
        let p = match *self.mode.lock().unwrap() {
            Mode::DoneAfter(k) if *n >= k => Poll::Done(vec![OutRef { name: "out.png".into(), key: json!(handle), primary: true, in_place: false }]),
            Mode::Gone => Poll::Gone("connection refused".into()),
            _ => Poll::Running(None),
        };
        Box::pin(async move { p })
    }
    fn fetch(&self, out: OutRef) -> BoxFut<anyhow::Result<Vec<u8>>> {
        let p = self.inputs.lock().unwrap().get(out.key.as_str().unwrap_or_default()).cloned();
        Box::pin(async move { Ok(std::fs::read(p.ok_or_else(|| anyhow::anyhow!("no input"))?)?) })
    }
    fn interrupt(&self, handle: String) -> BoxFut<()> {
        self.interrupts.lock().unwrap().push(handle);
        Box::pin(async {})
    }
    fn stop(&self) -> BoxFut<()> {
        self.host.unit_stop(UNIT)
    }
    fn job_timeout(&self) -> Duration {
        Duration::from_secs(3600)
    }
}

// ── rig ──

fn config(extra_daemon: &str) -> Config {
    Config::parse(&format!(
        r#"
[daemon]
port = 8790
protect_mib = 6144
psi_full_avg10_max = 20.0
settle_s = 10
max_wait_s = 600
idle_stop_s = 900
hold_max_s = 600
cooldown_s = 300
{extra_daemon}

[engines.flux3-klein]
adapter = "comfyui"
recipe = "flux3-klein"
unit = "{UNIT}"
url = "http://127.0.0.1:1"
device = "gpu1"
vram_mib = 16384
ram_mib = 32768

[engines.echo]
adapter = "echo"

[tools]
freisteller = "flux3-klein"
bearbeiten = "flux3-klein"
umfaerben = "flux3-klein"
factorize = "echo"
"#
    ))
    .unwrap()
}

struct Rig {
    d: Arc<Daemon>,
    host: Arc<FakeHost>,
    q: Arc<FakeQueue>,
    fake: Arc<FakeAdapter>,
    dir: PathBuf,
    sha: String,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn png_bytes() -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_fn(4, 2, |x, y| image::Rgb([x as u8 * 60, y as u8 * 100, 7])).write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// Store `bytes` the way an upload does; their sha.
fn put(store: &Store, bytes: &[u8]) -> String {
    let sha = sha256_hex(bytes);
    let tmp = store.upload_path();
    std::fs::write(&tmp, bytes).unwrap();
    store.adopt_file(&sha, "png", &tmp, &sha, bytes.len() as u64).unwrap();
    sha
}

fn rig_with(tag: &str, cfg: Config, avail: u64, mode: Mode) -> Rig {
    let dir = std::env::temp_dir().join(format!("labd-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let sha = put(&store, &png_bytes());
    let host = FakeHost::new(avail);
    let q = FakeQueue::new(host.gate.clone());
    let fake = FakeAdapter::new(host.clone(), mode);
    let mut adapters: BTreeMap<String, Arc<dyn Adapter>> = BTreeMap::new();
    adapters.insert("flux3-klein".into(), fake.clone());
    adapters.insert("echo".into(), Arc::new(crate::adapter::echo::Echo));
    let d = Arc::new(Daemon::new(cfg, Arc::new(Recipes::load().unwrap()), store, host.clone(), q.clone(), adapters));
    Rig { d, host, q, fake, dir, sha }
}

fn rig(tag: &str, avail: u64, mode: Mode) -> Rig {
    rig_with(tag, config(""), avail, mode)
}

impl Rig {
    fn start(&self) {
        tokio::spawn(self.d.clone().worker());
        tokio::spawn(self.d.clone().watchdog());
        tokio::spawn(self.d.clone().renewer());
    }
    fn req(&self, tool: &str, params: Value) -> NewRun {
        NewRun {
            app: "app-a".into(),
            actor: "tester".into(),
            subject: Some(Subject { entity: "things".into(), row: 7, label: "Thing 7".into() }),
            images: vec![SourceImage { pos: 0, sha: self.sha.clone(), ext: "png".into() }],
            tool: tool.into(),
            engine: None,
            from_run: None,
            params: params.as_object().cloned().unwrap_or_default(),
        }
    }
    fn run(&self) -> i64 {
        self.d.create(&self.req("freisteller", json!({}))).unwrap().run_ids[0]
    }
    fn status(&self, id: i64) -> RunStatus {
        self.d.store.get(id).unwrap().unwrap().status
    }
    fn phase(&self, id: i64) -> Option<Coded> {
        self.d.store.get(id).unwrap().unwrap().phase
    }
    fn error(&self, id: i64) -> Option<Coded> {
        self.d.store.get(id).unwrap().unwrap().error
    }
}

/// Wait (paused clock) until `f` holds; panics after `secs` virtual seconds.
async fn until(secs: u64, what: &str, mut f: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(t0.elapsed() < Duration::from_secs(secs), "timed out after {secs} s waiting for {what}");
        sleep(Duration::from_millis(100)).await;
    }
}

// ── residency + guard ──

#[test]
fn residency_needs_claim_lane_device_and_ram() {
    let cfg = config("");
    let e = &cfg.engines["flux3-klein"];
    let l = queue::residency_lease("flux3-klein", e, &cfg.daemon, "t");
    assert_eq!(serde_json::to_value(&l.needs).unwrap(), json!({"lanes": ["gpu"], "gpu1": 16384, "ram": 32768}));
    assert_eq!(l.holder, "lab-engine");
    let h = l.hook.unwrap();
    assert_eq!(h.url, "http://127.0.0.1:8790/engine/release?wait=100");
    assert!(h.drop_on_ok);
    let p = queue::proxy_lease("local", &cfg.daemon);
    assert_eq!(p.hook.unwrap().url, "http://127.0.0.1:8080/_gate/unload?engine=local&wait=100");
    assert_eq!((p.priority, p.needs.lanes), (1, vec!["gpu".to_string()]));
}

#[tokio::test(start_paused = true)]
async fn residency_needs_reach_the_queue() {
    let r = rig("needs", 50_000, Mode::Hang);
    r.start();
    let id = r.run();
    until(30, "running", || r.status(id) == RunStatus::Running).await;
    let lease = r.q.items().into_iter().find(|i| i.holder.as_deref() == Some("lab-engine")).expect("residency lease");
    assert_eq!(lease.state, State::Running);
    let n = lease.current().unwrap();
    assert_eq!((n.lanes.clone(), n.devices.get("gpu1").copied(), n.devices.get("ram").copied()), (vec!["gpu".to_string()], Some(16384), Some(32768)));
    assert_eq!(lease.meta.unwrap()["origin"], "image-lab");
}

#[tokio::test(start_paused = true)]
async fn guard_settles_when_ram_rises() {
    // need = 32768 + 6144 = 38912 MiB; 20 GiB free at first, enough after 3 s
    let r = rig("settles", 20_000, Mode::DoneAfter(1));
    r.start();
    let t0 = Instant::now();
    let id = r.run();
    let h = r.host.clone();
    tokio::spawn(async move {
        sleep(Duration::from_secs(3)).await;
        h.set_avail(50_000);
    });
    until(60, "done", || r.status(id) == RunStatus::Done).await;
    let starts = r.host.starts.lock().unwrap().clone();
    assert_eq!(starts.len(), 1);
    assert!(starts[0] - t0 >= Duration::from_secs(3), "the engine started only after the RAM was there");
    let run = r.d.store.get(id).unwrap().unwrap();
    assert_eq!(run.outputs.len(), 1);
    assert_eq!(std::fs::read(r.d.store.run_dir(id).join("out.png")).unwrap(), png_bytes());
}

#[tokio::test(start_paused = true)]
async fn guard_short_waits_with_numbers_and_never_starts() {
    let r = rig("short", 20_000, Mode::DoneAfter(1));
    r.start();
    let id = r.run();
    until(60, "waiting_ram", || r.phase(id).is_some_and(|p| p.code == "waiting_ram")).await;
    let p = r.phase(id).unwrap();
    assert_eq!((p.args["need_mib"].as_u64(), p.args["free_mib"].as_u64()), (Some(38_912), Some(20_000)));
    let top: Vec<&str> = p.args["top"].as_array().unwrap().iter().map(|t| t["unit"].as_str().unwrap()).collect();
    assert_eq!(top, ["tern-remote", "llama-heavy", "llama-unbound"]);
    assert_eq!(p.args["top"][0]["swap_mib"], 14_000);
    assert_eq!(r.status(id), RunStatus::Pending, "a short settle re-queues, it never fails the run");
    assert_eq!(r.host.starts(), 0);
    assert!(!r.q.holding("lab-engine"), "the claim was given back");
}

async fn resident_hanging_run(r: &Rig) -> i64 {
    r.start();
    let id = r.run();
    until(30, "running", || r.status(id) == RunStatus::Running && !r.fake.submitted.lock().unwrap().is_empty()).await;
    id
}

async fn assert_guard_abort(r: &Rig, id: i64, t0: Instant) -> Coded {
    until(10, "guard abort", || r.status(id) == RunStatus::Error).await;
    assert!(t0.elapsed() <= Duration::from_secs(3), "aborted within 2 samples, took {:?}", t0.elapsed());
    let e = r.error(id).unwrap();
    assert_eq!(e.code, "guard_abort");
    assert_eq!(*r.fake.interrupts.lock().unwrap(), ["p1"], "the own job was interrupted");
    until(5, "unit stopped", || r.host.stops.load(Ordering::SeqCst) == 1).await;
    assert!(!r.q.holding("lab-engine"), "the lease was released");
    let st = r.d.status();
    assert_eq!(st.engine.state, "stopped");
    assert!(st.cooldown_s_left.is_some_and(|s| s > 250));
    assert_eq!(st.last_abort.unwrap().code, "guard_abort");
    e
}

#[tokio::test(start_paused = true)]
async fn watchdog_floor_abort() {
    let r = rig("floor", 50_000, Mode::Hang);
    let id = resident_hanging_run(&r).await;
    let t0 = Instant::now();
    r.host.set_avail(1_000);
    let e = assert_guard_abort(&r, id, t0).await;
    assert_eq!(e.args, json!({"free_mib": 1000, "floor_mib": 6144, "psi": 0.0}));
    // a new run waits out the cooldown instead of starting the engine again
    let next = r.run();
    r.host.set_avail(50_000);
    until(10, "cooldown phase", || r.phase(next).is_some_and(|p| p.code == "cooldown")).await;
    assert_eq!(r.host.starts(), 1);
}

#[tokio::test(start_paused = true)]
async fn watchdog_psi_abort() {
    let r = rig("psi", 50_000, Mode::Hang);
    let id = resident_hanging_run(&r).await;
    let t0 = Instant::now();
    *r.host.psi.lock().unwrap() = 45.5;
    let e = assert_guard_abort(&r, id, t0).await;
    assert_eq!(e.args["psi"], 45.5);
    assert_eq!(e.args["free_mib"], 50_000);
}

#[tokio::test(start_paused = true)]
async fn watchdog_ignores_a_single_dip() {
    let r = rig("dip", 50_000, Mode::Hang);
    let id = resident_hanging_run(&r).await;
    r.host.set_avail(1_000);
    sleep(Duration::from_millis(1100)).await;
    r.host.set_avail(50_000);
    sleep(Duration::from_secs(5)).await;
    assert_eq!(r.status(id), RunStatus::Running);
}

#[tokio::test(start_paused = true)]
async fn queue_unreachable_starts_nothing() {
    let r = rig("unreach", 50_000, Mode::DoneAfter(1));
    r.q.unreachable.store(true, Ordering::SeqCst);
    r.start();
    let id = r.run();
    until(30, "error", || r.status(id) == RunStatus::Error).await;
    assert_eq!(r.error(id).unwrap(), Coded::bare("queue_unreachable"));
    assert_eq!(r.host.starts(), 0, "fail-closed: no unit start");
}

#[tokio::test(start_paused = true)]
async fn engine_death_is_classified() {
    // killed by its own cgroup cap: final, no retry (it would die again)
    let r = rig("oomkill", 50_000, Mode::Hang);
    let id = resident_hanging_run(&r).await;
    *r.host.result.lock().unwrap() = "oom-kill".into();
    r.host.active.lock().unwrap().clear();
    *r.fake.mode.lock().unwrap() = Mode::Gone;
    until(10, "error", || r.status(id) == RunStatus::Error).await;
    assert_eq!(r.error(id).unwrap(), crate::err::engine_oom_capped(40 * 1024));
    assert!(!r.q.holding("lab-engine"));

    // any other death: one more attempt, then engine_crashed with the journal tail
    let r = rig("crash", 50_000, Mode::Hang);
    let id = resident_hanging_run(&r).await;
    *r.host.result.lock().unwrap() = "exit-code".into();
    *r.fake.mode.lock().unwrap() = Mode::Gone;
    r.host.active.lock().unwrap().clear();
    until(30, "second submit", || r.fake.submitted.lock().unwrap().len() == 2).await;
    r.host.active.lock().unwrap().clear();
    until(30, "error", || r.status(id) == RunStatus::Error).await;
    assert_eq!(r.error(id).unwrap(), crate::err::engine_crashed("Traceback: boom"));
    assert_eq!(r.d.store.get(id).unwrap().unwrap().attempts, 1);
}

// ── release / hold ──

#[tokio::test(start_paused = true)]
async fn release_idle_engine_stops_at_once() {
    let r = rig("rel-idle", 50_000, Mode::DoneAfter(1));
    r.start();
    let id = r.run();
    until(30, "done", || r.status(id) == RunStatus::Done).await;
    assert_eq!(r.d.status().engine.state, "ready");
    assert!(r.d.release(Duration::from_secs(5), None).await.is_ok(), "nothing pending: released");
    assert_eq!(r.host.stops.load(Ordering::SeqCst), 1);
    assert!(!r.q.holding("lab-engine"));
}

#[tokio::test(start_paused = true)]
async fn release_holds_while_pending_then_drains() {
    let r = rig_with("rel-hold", config("").tap_hold(20), 50_000, Mode::DoneAfter(15));
    r.start();
    let ids: Vec<i64> = (0..3).map(|_| r.run()).collect();
    until(30, "first running", || r.status(ids[0]) == RunStatus::Running).await;
    // the chat model starts waiting for the GPU
    let waiter = r.q.acquire(NewLease { holder: "model".into(), needs: tower_queue::Needs { lanes: vec!["gpu".into()], ..Default::default() }, ..Default::default() }).await.unwrap();
    let t0 = Instant::now();
    let left = r.d.release(Duration::ZERO, Some("model".into())).await.unwrap_err();
    assert!((1..=20).contains(&left), "409 with the hold left: {left}");
    let mut answered = false;
    for _ in 0..30 {
        sleep(Duration::from_secs(5)).await;
        if r.d.release(Duration::ZERO, Some("model".into())).await.is_ok() {
            answered = true;
            break;
        }
    }
    assert!(answered, "released after the hold");
    assert!(t0.elapsed() >= Duration::from_secs(20), "held for hold_max_s");
    assert_eq!((r.status(ids[0]), r.status(ids[1])), (RunStatus::Done, RunStatus::Done), "the running run drained");
    assert_eq!(r.status(ids[2]), RunStatus::Pending);
    assert!(r.fake.interrupts.lock().unwrap().is_empty(), "a release never interrupts a run");
    assert_eq!(r.host.stops.load(Ordering::SeqCst), 1);
    // the waiter gets the GPU; the lab queues behind it
    until(10, "waiter granted", || r.q.items().iter().any(|i| i.id == waiter.id && i.state == State::Running)).await;
    until(10, "waiting_gpu", || r.phase(ids[2]).is_some_and(|p| p.code == "waiting_gpu" && p.args["holder"] == "model")).await;
}

#[tokio::test(start_paused = true)]
async fn release_while_admitted_holds_then_yields() {
    // the claim is granted and the guard is still settling (the engine is not up yet) when the chat model queues
    let mut cfg = config("").tap_hold(20);
    cfg.daemon.settle_s = 300;
    let r = rig_with("rel-settle", cfg, 20_000, Mode::DoneAfter(1));
    r.start();
    let id = r.run();
    until(30, "settling", || r.phase(id).is_some_and(|p| p.code == "settling")).await;
    let lease = r.q.of("lab-engine")[0].id;
    let waiter = r.q.acquire(NewLease { holder: "model".into(), needs: tower_queue::Needs { lanes: vec!["gpu".into()], ..Default::default() }, ..Default::default() }).await.unwrap();
    let t0 = Instant::now();
    assert!(r.d.release(Duration::ZERO, Some("model".into())).await.is_err(), "an admitted claim is held, not handed over");
    let mut answered = false;
    for _ in 0..30 {
        sleep(Duration::from_secs(5)).await;
        if t0.elapsed() < Duration::from_secs(20) {
            assert!(r.q.items().iter().any(|i| i.id == lease && i.state == State::Running), "the same lease holds through the hold");
        }
        if r.d.release(Duration::ZERO, Some("model".into())).await.is_ok() {
            answered = true;
            break;
        }
    }
    assert!(answered, "released after the hold");
    assert!(t0.elapsed() >= Duration::from_secs(20), "held for hold_max_s");
    until(10, "waiter granted", || r.q.items().iter().any(|i| i.id == waiter.id && i.state == State::Running)).await;
    until(10, "waiting_gpu", || r.phase(id).is_some_and(|p| p.code == "waiting_gpu" && p.args["holder"] == "model")).await;
    assert_eq!((r.status(id), r.host.starts()), (RunStatus::Pending, 0));
    let rows = r.q.of(queue::RUN_HOLDER);
    assert_eq!((rows.len(), rows[0].state), (1, State::Running), "a run sent back to pending keeps its one queue row");
}

#[tokio::test(start_paused = true)]
async fn every_run_is_one_queue_row_that_ends_with_it() {
    let r = rig("rows", 50_000, Mode::DoneAfter(3));
    r.start();
    let done = r.run();
    let cancelled = r.run();
    until(30, "first row running", || r.q.of(queue::RUN_HOLDER).first().is_some_and(|j| j.state == State::Running)).await;
    // the row stands for the run: the lab's harness, the app it came from, tool + subject; it claims nothing
    let row = r.q.of(queue::RUN_HOLDER)[0].clone();
    let meta = row.meta.clone().unwrap();
    assert_eq!((meta["harness"].as_str(), meta["origin"].as_str(), meta["title"].as_str()), (Some("lab"), Some("app-a"), Some("Cutout · Thing 7")));
    assert_eq!((row.name.as_str(), row.steps.len()), (format!("lab · run {done}").as_str(), 1));
    assert!(row.steps[0].lanes.is_empty() && row.steps[0].devices.is_empty(), "the residency lease holds the GPU, not the row");
    until(30, "done", || r.status(done) == RunStatus::Done).await;
    until(30, "second row running", || r.q.of(queue::RUN_HOLDER).len() == 2).await;
    r.d.cancel(cancelled).await.unwrap();
    until(30, "rows ended", || r.q.of(queue::RUN_HOLDER).iter().all(|j| j.state.is_terminal())).await;
    let states: Vec<State> = r.q.of(queue::RUN_HOLDER).iter().map(|j| j.state).collect();
    assert_eq!(states, [State::Done, State::Cancelled]);

    // an error ends its row as failed, with the run's error code as the reason
    let r = rig("rows-oom", 50_000, Mode::Hang);
    let id = resident_hanging_run(&r).await;
    *r.host.result.lock().unwrap() = "oom-kill".into();
    r.host.active.lock().unwrap().clear();
    *r.fake.mode.lock().unwrap() = Mode::Gone;
    until(10, "error", || r.status(id) == RunStatus::Error).await;
    until(10, "row failed", || r.q.of(queue::RUN_HOLDER).first().is_some_and(|j| j.state == State::Failed)).await;
    assert_eq!(r.q.of(queue::RUN_HOLDER)[0].reason.as_deref(), Some("engine_oom_capped"));
}

#[tokio::test(start_paused = true)]
async fn release_hook_before_the_grant_is_seen_holds() {
    let mut cfg = config("").tap_hold(20);
    cfg.daemon.settle_s = 300;
    let r = rig_with("rel-early", cfg, 20_000, Mode::DoneAfter(1));
    let gpu = || tower_queue::Needs { lanes: vec!["gpu".into()], ..Default::default() };
    let chat = r.q.acquire(NewLease { holder: "model".into(), needs: gpu(), ..Default::default() }).await.unwrap();
    r.start();
    let id = r.run();
    until(30, "waiting_gpu", || r.phase(id).is_some_and(|p| p.code == "waiting_gpu")).await;
    let lease = r.q.of("lab-engine")[0].id;
    // the chat lease ends, the residency is granted and the gate queues again — the hook lands before the daemon
    // has polled its lease
    r.q.release(chat.id).await.unwrap();
    let waiter = r.q.acquire(NewLease { holder: "model".into(), needs: gpu(), ..Default::default() }).await.unwrap();
    assert!(r.q.items().iter().any(|i| i.id == lease && i.state == State::Running));
    let left = r.d.release(Duration::ZERO, Some("model".into())).await.unwrap_err();
    assert!((1..=20).contains(&left), "409 with the hold left: {left}");
    let t0 = Instant::now();
    until(60, "released", || r.q.items().iter().any(|i| i.id == waiter.id && i.state == State::Running)).await;
    assert!(t0.elapsed() >= Duration::from_secs(19), "the claim was held for hold_max_s");
    assert_eq!((r.status(id), r.host.starts()), (RunStatus::Pending, 0));
}

#[tokio::test(start_paused = true)]
async fn release_sits_out_a_hold_that_ends_within_wait() {
    let mut cfg = config("").tap_hold(20);
    cfg.daemon.settle_s = 300;
    let r = rig_with("rel-sit", cfg, 20_000, Mode::DoneAfter(1));
    r.start();
    let id = r.run();
    until(30, "settling", || r.phase(id).is_some_and(|p| p.code == "settling")).await;
    let waiter = r.q.acquire(NewLease { holder: "model".into(), needs: tower_queue::Needs { lanes: vec!["gpu".into()], ..Default::default() }, ..Default::default() }).await.unwrap();
    let t0 = Instant::now();
    let left = r.d.release(Duration::from_secs(5), Some("model".into())).await.unwrap_err();
    assert!(left > 5 && t0.elapsed() < Duration::from_secs(1), "a hold longer than wait: 409 at once ({left} s left)");
    assert!(r.d.release(Duration::from_secs(100), Some("model".into())).await.is_ok(), "a hold that ends within wait is sat out");
    assert!(t0.elapsed() >= Duration::from_secs(20), "the hold was kept: {:?}", t0.elapsed());
    until(10, "waiter granted", || r.q.items().iter().any(|i| i.id == waiter.id && i.state == State::Running)).await;
}

#[tokio::test(start_paused = true)]
async fn new_runs_leave_the_admitting_runs_phase_alone() {
    let r = rig("admit-phase", 50_000, Mode::DoneAfter(1));
    r.q.acquire(NewLease { holder: "model".into(), needs: tower_queue::Needs { lanes: vec!["gpu".into()], ..Default::default() }, ..Default::default() }).await.unwrap();
    r.start();
    let a = r.run();
    until(30, "waiting_gpu", || r.phase(a).is_some_and(|p| p.code == "waiting_gpu")).await;
    let b = r.run();
    assert_eq!(r.phase(a).unwrap().code, "waiting_gpu", "the worker's phase survives a new run");
    assert_eq!(r.phase(b).unwrap(), crate::err::queued(2));
}

#[tokio::test(start_paused = true)]
async fn guard_abort_during_ready_never_marks_the_engine_ready() {
    let r = rig("start-race", 50_000, Mode::DoneAfter(1));
    *r.fake.ready_delay.lock().unwrap() = Some(Duration::from_secs(5));
    r.start();
    let id = r.run();
    until(30, "starting", || r.phase(id).is_some_and(|p| p.code == "starting")).await;
    r.host.set_avail(1_000);
    until(30, "error", || r.status(id) == RunStatus::Error).await;
    assert_eq!(r.error(id).unwrap().code, "guard_abort");
    sleep(Duration::from_secs(6)).await;
    assert_eq!(r.d.status().engine.state, "stopped");
    assert!(r.fake.submitted.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn cancel_before_the_handle_is_known_still_interrupts() {
    let r = rig("cancel-early", 50_000, Mode::Hang);
    *r.fake.submit_delay.lock().unwrap() = Some(Duration::from_secs(3));
    r.start();
    let id = r.run();
    until(30, "submitting", || r.status(id) == RunStatus::Running && !r.fake.submitted.lock().unwrap().is_empty()).await;
    assert_eq!(r.d.cancel(id).await.unwrap(), RunStatus::Cancelled);
    assert!(r.fake.interrupts.lock().unwrap().is_empty(), "no handle yet");
    until(10, "interrupted", || *r.fake.interrupts.lock().unwrap() == ["p1"]).await;
}

#[tokio::test(start_paused = true)]
async fn lost_residency_stops_the_engine_and_queues_again() {
    let r = rig("lost", 50_000, Mode::DoneAfter(40));
    r.start();
    let a = r.run();
    let b = r.run();
    until(30, "running", || r.status(a) == RunStatus::Running).await;
    let first = r.q.of("lab-engine")[0].id;
    // the queue ends the residency lease behind the daemon's back
    r.q.release(first).await.unwrap();
    until(120, "engine stopped", || r.host.stops.load(Ordering::SeqCst) == 1).await;
    assert_eq!(r.status(a), RunStatus::Done, "the running run drained");
    until(60, "b done", || r.status(b) == RunStatus::Done).await;
    let leases = r.q.of("lab-engine");
    assert_eq!(leases.len(), 2, "a new claim for the next run");
    assert_eq!(r.host.starts(), 2);
}

#[tokio::test(start_paused = true)]
async fn proxy_end_is_success_and_keeps_the_residency() {
    let r = rig_with("proxy", config("").tap_evicts("local"), 50_000, Mode::DoneAfter(1));
    r.host.gate.store(true, Ordering::SeqCst);
    r.q.gate_busy.store(true, Ordering::SeqCst);
    r.start();
    let id = r.run();
    // queued behind the own proxy lease: the blocker is the engine it evicts
    until(30, "waiting_gpu", || r.phase(id).is_some_and(|p| p.code == "waiting_gpu" && p.args["holder"] == "local")).await;
    let lease = r.q.of("lab-engine")[0].id;
    // the gate unloads; the hook drops the proxy lease — the job is done, the residency keeps its place
    r.q.gate_busy.store(false, Ordering::SeqCst);
    until(120, "done", || r.status(id) == RunStatus::Done).await;
    sleep(Duration::from_secs(40)).await;
    assert_eq!(r.q.of("lab-engine").iter().map(|i| i.id).collect::<Vec<_>>(), [lease], "one residency lease, never re-acquired");
    assert_eq!(r.q.of(queue::PROXY_HOLDER).len(), 1, "one proxy lease");
    assert_eq!(r.host.starts(), 1);
}

#[tokio::test(start_paused = true)]
async fn no_proxy_while_the_loaded_engine_holds_its_own_lease() {
    let r = rig_with("proxy-leased", config("").tap_evicts("local"), 50_000, Mode::DoneAfter(1));
    r.host.gate.store(true, Ordering::SeqCst);
    let model = r.q.acquire(NewLease { holder: "model".into(), needs: tower_queue::Needs { lanes: vec!["gpu".into()], ..Default::default() }, ..Default::default() }).await.unwrap();
    r.start();
    let id = r.run();
    until(30, "waiting_gpu", || r.phase(id).is_some_and(|p| p.code == "waiting_gpu" && p.args["holder"] == "model")).await;
    sleep(Duration::from_secs(5)).await;
    assert!(r.q.of(queue::PROXY_HOLDER).is_empty(), "the model's own lease gives the GPU back");
    r.host.gate.store(false, Ordering::SeqCst);
    r.q.release(model.id).await.unwrap();
    until(60, "done", || r.status(id) == RunStatus::Done).await;
}

trait TapHold {
    fn tap_hold(self, s: u64) -> Self;
    fn tap_evicts(self, engine: &str) -> Self;
}
impl TapHold for Config {
    fn tap_hold(mut self, s: u64) -> Self {
        self.daemon.hold_max_s = s;
        self
    }
    fn tap_evicts(mut self, engine: &str) -> Self {
        self.engines.get_mut("flux3-klein").unwrap().evicts = Some(engine.into());
        self
    }
}

// ── cancel ──

#[tokio::test(start_paused = true)]
async fn cancel_interrupts_only_its_own_job() {
    let r = rig("cancel", 50_000, Mode::Hang);
    r.start();
    let a = r.run();
    let b = r.run();
    until(30, "a running", || r.status(a) == RunStatus::Running && !r.fake.submitted.lock().unwrap().is_empty()).await;
    assert_eq!(r.d.cancel(b).await.unwrap(), RunStatus::Cancelled);
    assert!(r.fake.interrupts.lock().unwrap().is_empty(), "a pending run has no job to interrupt");
    assert_eq!(r.d.cancel(a).await.unwrap(), RunStatus::Cancelled);
    assert_eq!(*r.fake.interrupts.lock().unwrap(), ["p1"]);
    sleep(Duration::from_secs(5)).await;
    assert_eq!((r.status(a), r.status(b)), (RunStatus::Cancelled, RunStatus::Cancelled));
    let submitted = r.fake.submitted.lock().unwrap().clone();
    assert!(r.fake.interrupts.lock().unwrap().iter().all(|h| submitted.contains(h)), "only handles this daemon submitted");
    assert_eq!(r.d.cancel(9999).await.unwrap_err().coded, crate::err::run_missing(9999));
}

// ── validation codes ──

#[tokio::test(start_paused = true)]
async fn error_args_every_code_carries_its_numbers() {
    let r = rig("args", 50_000, Mode::DoneAfter(1));
    let mut seen: Vec<Coded> = Vec::new();
    let mut refuse = |req: NewRun| seen.push(r.d.create(&req).unwrap_err().coded);
    let long = "x".repeat(301);
    refuse(r.req("zzz", json!({})));
    refuse(NewRun { engine: Some("nope".into()), ..r.req("freisteller", json!({})) });
    refuse(r.req("umfaerben", json!({"target": long})));
    refuse(r.req("bearbeiten", json!({"prompt": "y".repeat(2001)})));
    refuse(r.req("umfaerben", json!({"target": "t", "hex": "red"})));
    refuse(r.req("freisteller", json!({"bbox": [5, 5, 1, 1]})));
    refuse(r.req("bearbeiten", json!({})));
    refuse(r.req("umfaerben", json!({})));
    refuse(r.req("umfaerben", json!({"target": "t"})));
    refuse(NewRun { images: vec![], ..r.req("freisteller", json!({})) });
    refuse(NewRun { images: vec![], subject: None, ..r.req("freisteller", json!({})) });
    let img = SourceImage { pos: 0, sha: r.sha.clone(), ext: "png".into() };
    refuse(NewRun { images: vec![img.clone(), img.clone()], ..r.req("freisteller", json!({})) });
    refuse(NewRun { images: vec![SourceImage { pos: 1, sha: "a".repeat(64), ext: "png".into() }], ..r.req("freisteller", json!({})) });
    refuse(NewRun { from_run: Some(424242), images: vec![], ..r.req("freisteller", json!({})) });
    refuse(NewRun { from_run: Some(1), ..r.req("freisteller", json!({})) });
    refuse(r.req("factorize", json!({})));
    let first = r.run();
    refuse(NewRun { from_run: Some(first), images: vec![], ..r.req("freisteller", json!({})) });
    let codes_seen: Vec<&str> = seen.iter().map(|c| c.code.as_str()).collect();
    for want in [
        "tool_unknown", "engine_unknown", "text_too_long", "hex_invalid", "bbox_invalid", "prompt_missing", "target_missing", "color_missing",
        "images_empty", "upload_required", "image_duplicate", "file_missing", "run_missing", "multi_not_allowed", "tool_input_mismatch", "run_not_done",
    ] {
        assert!(codes_seen.contains(&want), "{want} not raised: {codes_seen:?}");
    }
    // every code the daemon builds at run time
    let v = json!(7);
    seen.extend([
        crate::err::wait_timeout(30, "model"),
        crate::err::guard_abort(1, 2, 3.0),
        crate::err::engine_oom_capped(40_960),
        crate::err::engine_crashed("tail"),
        crate::err::engine_start_timeout(120),
        crate::err::cuda_oom("gpu1"),
        crate::err::recipe_missing_model("models/vae/x"),
        crate::err::engine_failed("m"),
        crate::err::cooldown(3),
        crate::err::engine_disabled("echo"),
        crate::err::run_other_subject(1),
        crate::err::directions_invalid(&v),
        crate::err::target_px_invalid(&v),
        crate::err::post_invalid(&v),
        crate::err::op_invalid("rot"),
        Coded::bare("queue_unreachable"),
        Coded::bare("cancelled"),
    ]);
    for c in &seen {
        assert!(codes::is_error(&c.code), "{} is not a contract error code", c.code);
        for k in codes::error_arg_keys(&c.code) {
            assert!(c.args.get(k).is_some_and(|a| !a.is_null()), "{} lacks arg {k}: {}", c.code, c.args);
        }
    }
    for p in [crate::err::queued(1), crate::err::waiting_gpu("gpu1", "x"), crate::err::waiting_ram(1, 2, &[]), crate::err::settling(1, 2), crate::err::rendering(None, None), crate::err::released_for("x")] {
        assert!(codes::is_phase(&p.code));
    }
}

// ── import ──

#[test]
fn import_is_idempotent_and_keeps_outputs() {
    let dir = std::env::temp_dir().join(format!("labd-import-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let out = png_bytes();
    let sha = put(&store, &out);
    let run = |legacy: &str, from: Option<&str>, error: Option<&str>, outputs: Vec<ImportOutput>| ImportRun {
        legacy_ref: legacy.into(),
        app: "app-a".into(),
        actor: "a".into(),
        subject: Some(Subject { entity: "things".into(), row: 3, label: "T".into() }),
        image_pos: 0,
        source_sha: "f".repeat(64),
        tool: "freisteller".into(),
        engine: "flux3-klein".into(),
        params: json!({"prompt": "p"}),
        status: if error.is_some() { RunStatus::Error } else { RunStatus::Done },
        error: error.map(str::to_string),
        outputs,
        group: None,
        from_run_ref: from.map(str::to_string),
        attempts: 0,
        created_at: "2026-11-20T10:00:00".into(),
        started_at: None,
        finished_at: Some("2026-11-20T10:01:00".into()),
        deleted_at: None,
    };
    let req = ImportReq {
        runs: vec![
            run("app-a:69", None, None, vec![ImportOutput { name: "out.png".into(), sha: sha.clone(), ext: "png".into(), primary: true }]),
            run("app-a:72", Some("app-a:69"), Some("zu wenig RAM frei"), vec![]),
        ],
    };
    let first = store.import(&req).unwrap();
    assert_eq!((first.imported, first.skipped), (2, 0));
    let again = store.import(&req).unwrap();
    assert_eq!((again.imported, again.skipped), (0, 2));
    let all = store.list(&lab_engine::wire::RunQuery { deleted: true, ..Default::default() }).unwrap();
    assert_eq!(all.len(), 2);
    let (e, d) = (&all[0], &all[1]);
    assert_eq!(e.error, Some(Coded::new("engine_failed", json!({"message": "zu wenig RAM frei"}))));
    assert_eq!(e.from_run, Some(d.id));
    assert_eq!(d.outputs[0].sha, sha);
    assert_eq!(std::fs::read(store.run_dir(d.id).join("out.png")).unwrap(), out);
    let missing = ImportReq { runs: vec![run("app-a:80", None, None, vec![ImportOutput { name: "o.png".into(), sha: "e".repeat(64), ext: "png".into(), primary: true }])] };
    assert_eq!(store.import(&missing).unwrap_err().coded.code, "file_missing");
    let _ = std::fs::remove_dir_all(&dir);
}

fn legacy_run(legacy: &str, status: RunStatus, outputs: Vec<ImportOutput>) -> ImportRun {
    ImportRun {
        legacy_ref: legacy.into(),
        app: "app-a".into(),
        actor: "a".into(),
        subject: None,
        image_pos: 0,
        source_sha: "f".repeat(64),
        tool: "freisteller".into(),
        engine: "flux3-klein".into(),
        params: json!({}),
        status,
        error: None,
        outputs,
        group: None,
        from_run_ref: None,
        attempts: 0,
        created_at: "2026-11-20T10:00:00".into(),
        started_at: None,
        finished_at: None,
        deleted_at: None,
    }
}

#[test]
fn import_refuses_unsafe_names_and_unfinished_runs() {
    let dir = std::env::temp_dir().join(format!("labd-import-bad-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let sha = put(&store, &png_bytes());
    let out = |name: &str| vec![ImportOutput { name: name.into(), sha: sha.clone(), ext: "png".into(), primary: true }];
    for name in ["../x.png", "a/b.png", "/etc/passwd", ".", "..", "", "x.png/"] {
        let req = ImportReq { runs: vec![legacy_run("ok:1", RunStatus::Done, out("fine.png")), legacy_run("bad:1", RunStatus::Done, out(name))] };
        assert!(store.import(&req).is_err(), "{name:?} refused");
    }
    for status in [RunStatus::Pending, RunStatus::Running] {
        assert!(store.import(&ImportReq { runs: vec![legacy_run("bad:2", status, vec![])] }).is_err(), "{status:?} refused");
    }
    assert!(store.list(&lab_engine::wire::RunQuery { deleted: true, ..Default::default() }).unwrap().is_empty(), "refused before any row");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_relinks_outputs_an_earlier_import_lost() {
    let dir = std::env::temp_dir().join(format!("labd-import-relink-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let bytes = png_bytes();
    let sha = put(&store, &bytes);
    let req = ImportReq { runs: vec![legacy_run("app-a:5", RunStatus::Done, vec![ImportOutput { name: "out.png".into(), sha: sha.clone(), ext: "png".into(), primary: true }])] };
    // the first row's run dir cannot be made: linking fails after the rows are committed
    std::fs::write(store.run_dir(1), b"in the way").unwrap();
    assert!(store.import(&req).is_err());
    assert!(store.get(1).unwrap().unwrap().outputs.is_empty());
    std::fs::remove_file(store.run_dir(1)).unwrap();
    let again = store.import(&req).unwrap();
    assert_eq!((again.imported, again.skipped), (1, 0), "the row is repaired, not skipped");
    let run = store.get(1).unwrap().unwrap();
    assert_eq!(run.outputs[0].sha, sha);
    assert_eq!(std::fs::read(store.run_dir(1).join("out.png")).unwrap(), bytes);
    let third = store.import(&req).unwrap();
    assert_eq!((third.imported, third.skipped), (0, 1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn uploads_stream_to_disk_and_stop_at_the_cap() {
    let dir = std::env::temp_dir().join(format!("labd-upload-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    let bytes = vec![7u8; 4096];
    let tmp = store.upload_path();
    let (sha, len) = crate::http::receive(axum::body::Body::from(bytes.clone()), &tmp, 4096).await.unwrap();
    assert_eq!((sha, len), (sha256_hex(&bytes), 4096));
    assert_eq!(std::fs::read(&tmp).unwrap(), bytes);
    let e = crate::http::receive(axum::body::Body::from(vec![7u8; 4097]), &store.upload_path(), 4096).await.unwrap_err();
    assert_eq!(e.status, 413);
    drop(store);
    Store::open(&dir).unwrap();
    assert!(!tmp.exists(), "a restart sweeps half-received uploads");
    let _ = std::fs::remove_dir_all(&dir);
}

// ── echo end to end through HTTP ──

#[tokio::test]
async fn echo_end_to_end_over_http() {
    use lab_engine::client::{ClientError, LabClient};
    let mut cfg = config("");
    cfg.tools.insert("freisteller".into(), "echo".into());
    let r = rig_with("http", cfg, 50_000, Mode::DoneAfter(1));
    r.start();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = crate::http::router(r.d.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let c = LabClient::new(&base);

    assert_eq!(c.health().await.unwrap().version, env!("CARGO_PKG_VERSION"));
    let bytes = {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_fn(3, 3, |x, y| image::Rgb([x as u8 * 80, y as u8 * 80, 200])).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    };
    let sha = sha256_hex(&bytes);
    assert!(!c.has_file(&sha).await.unwrap());
    let wrong = c.put_file(&sha, "png", b"not these bytes".to_vec()).await.unwrap_err();
    assert!(matches!(&wrong, ClientError::Api(e) if e.error.code == "file_missing"), "{wrong:?}");
    c.put_file(&sha, "png", bytes.clone()).await.unwrap();
    assert!(c.has_file(&sha).await.unwrap());

    let mut req = r.req("freisteller", json!({"no_wheels": true}));
    req.images = vec![SourceImage { pos: 2, sha: sha.clone(), ext: "png".into() }];
    let created = c.create(&req).await.unwrap();
    assert_eq!(created.position, 1);
    let id = created.run_ids[0];
    let t0 = std::time::Instant::now();
    let run = loop {
        let run = c.get(id).await.unwrap();
        if run.status == RunStatus::Done {
            break run;
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "echo run did not finish: {run:?}");
        sleep(Duration::from_millis(100)).await;
    };
    assert_eq!((run.engine.as_str(), run.recipe.as_str(), run.image_pos), ("echo", "echo", 2));
    let (mime, out) = c.out(id, None).await.unwrap();
    assert_eq!((mime.as_str(), out), ("image/png", bytes.clone()));
    assert_eq!(c.out(id, Some("out.png")).await.unwrap().1.len(), bytes.len());

    let listed = c.list(&lab_engine::wire::RunQuery { app: Some("app-a".into()), entity: Some("things".into()), row: Some(7), since: Some("2000-01-01 00:00:00".into()), ..Default::default() }).await.unwrap();
    assert_eq!(listed.runs.iter().map(|r| r.id).collect::<Vec<_>>(), [id]);

    let tr = |op: &str, b: Option<[u16; 4]>| lab_engine::wire::TransformReq { app: "app-a".into(), actor: "t".into(), subject: req.subject.clone(), op: op.into(), images: vec![], run_id: Some(id), r#box: b };
    let flipped = c.transform(&tr("flip_h", None)).await.unwrap();
    let f = c.get(flipped.run_ids[0]).await.unwrap();
    assert_eq!((f.status, f.tool.as_str(), f.from_run), (RunStatus::Done, "flip", Some(id)));
    let fo = image::load_from_memory(&c.out(f.id, None).await.unwrap().1).unwrap().to_rgb8();
    let so = image::load_from_memory(&bytes).unwrap().to_rgb8();
    assert_eq!(fo.get_pixel(0, 0), so.get_pixel(2, 0));

    let cropped = c.transform(&tr("crop_square", None)).await.unwrap();
    let cr = c.get(cropped.run_ids[0]).await.unwrap();
    assert_eq!((cr.status, cr.tool.as_str(), cr.from_run), (RunStatus::Done, "crop", Some(id)));
    let co = image::load_from_memory(&c.out(cr.id, None).await.unwrap().1).unwrap();
    let side = so.width().min(so.height());
    assert_eq!((co.width(), co.height()), (side, side), "the largest centred square");
    match c.transform(&tr("crop_square", Some([500, 0, 500, 1000]))).await.unwrap_err() {
        ClientError::Api(e) => assert_eq!(e.error.code, "bbox_invalid"),
        other => panic!("{other:?}"),
    }

    assert_eq!(c.cancel(id).await.unwrap(), RunStatus::Done, "a finished run stays finished");
    c.delete(id).await.unwrap();
    assert!(c.list(&Default::default()).await.unwrap().runs.iter().all(|r| r.id != id));
    c.restore(id).await.unwrap();
    assert!(c.list(&Default::default()).await.unwrap().runs.iter().any(|r| r.id == id));

    let e = c.engines().await.unwrap();
    let t = e.tools.iter().find(|t| t.id == "freisteller").unwrap();
    assert_eq!(t.default_engine.as_deref(), Some("echo"));
    let st = c.status().await.unwrap();
    assert_eq!((st.running, st.pending, st.engine.state.as_str()), (0, 0, "stopped"));
    let raw = reqwest::get(format!("{base}/status")).await.unwrap().text().await.unwrap();
    assert!(raw.contains("\"running\":0"), "deploy waits on a top-level running count: {raw}");

    match c.create(&r.req("zzz", json!({}))).await.unwrap_err() {
        ClientError::Api(e) => assert_eq!(e.error, Coded::new("tool_unknown", json!({"tool": "zzz"}))),
        other => panic!("{other:?}"),
    }
    match c.get(999_999).await.unwrap_err() {
        ClientError::Api(e) => assert_eq!(e.error.code, "run_missing"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(LabClient::new("http://127.0.0.1:1").health().await, Err(ClientError::Unreachable(_))));
}
