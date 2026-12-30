//! The daemon core: one worker running one run at a time, the residency of a resident engine (queue lease,
//! post-grant settle, start), the 1 s memory watchdog, the release/hold policy, idle stop and cancel.
//!
//! Layers, the lab always yielding first:
//! 1. queue admission with the engine's real VRAM + RAM claim (fail-closed when the queue is unreachable);
//! 2. settle: start only once MemAvailable ≥ ram_mib + protect_mib for 3 consecutive 1 s samples;
//! 3. watchdog: while resident, MemAvailable < protect_mib or memory PSI full avg10 above the limit on 2
//!    consecutive samples → interrupt, unit stop, `guard_abort` with the numbers, lease released, cooldown;
//! 4. the unit's own cgroup caps (systemd), classified as `engine_oom_capped` when they kill it.

use crate::adapter::{Adapter, Job, OutRef, Poll, SubmitErr};
use crate::blocking;
use crate::config::{Config, EngineCfg};
use crate::err::{self, Refusal};
use crate::host::Host;
use crate::intake;
use crate::prep;
use crate::queue::{self, QErr, Queue};
use crate::recipe::{Box4, Recipes};
use crate::store::{self, Store, describe};
use lab_engine::wire::{Coded, Created, EngineInfo, EngineState, Engines, MemSnapshot, NewRun, Output, Run, RunStatus, Status, ToolInfo, TransformReq};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep};

/// The worker's and the watchdog's sample interval.
pub const TICK: Duration = Duration::from_secs(1);
/// Unit start → engine answering.
pub const START_TIMEOUT: Duration = Duration::from_secs(120);
/// How often held leases are renewed (their TTL is 60 s).
const RENEW_EVERY: Duration = Duration::from_secs(15);
/// A release request the queue no longer repeats (it retries a 409 every 30 s) is dropped after this long.
const RELEASE_STALE: Duration = Duration::from_secs(90);
/// MemAvailable samples in a row the settle wants above the need.
const SETTLE_SAMPLES: u32 = 3;
/// Watchdog samples in a row below the floor / above the PSI limit before it aborts.
const ABORT_SAMPLES: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EState {
    Stopped,
    Starting,
    Ready,
    Stopping,
}

impl EState {
    fn as_str(self) -> &'static str {
        match self {
            EState::Stopped => "stopped",
            EState::Starting => "starting",
            EState::Ready => "ready",
            EState::Stopping => "stopping",
        }
    }
}

#[derive(Clone, Debug)]
struct Current {
    run: i64,
    engine: String,
    /// the adapter's handle of the job THIS daemon submitted
    handle: Option<String>,
}

#[derive(Clone, Debug)]
struct ReleaseReq {
    holder: String,
    first: Instant,
    last: Instant,
}

struct State {
    estate: EState,
    engine: Option<String>,
    lease: Option<u64>,
    /// the residency lease is admitted (it holds the claim; its release hook may fire)
    granted: bool,
    proxy: Option<u64>,
    since: Option<String>,
    /// the run the worker is getting the engine ready for (its phase is the worker's to set)
    admitting: Option<i64>,
    current: Option<Current>,
    phase: Option<Coded>,
    cooldown_until: Option<Instant>,
    last_abort: Option<Coded>,
    release: Option<ReleaseReq>,
    last_activity: Instant,
    /// run id → its record job at the queue (open until the run ends; a run sent back to pending keeps it)
    records: BTreeMap<i64, u64>,
}

pub struct Daemon {
    pub cfg: Config,
    pub recipes: Arc<Recipes>,
    pub store: Store,
    pub host: Arc<dyn Host>,
    pub queue: Arc<dyn Queue>,
    pub adapters: BTreeMap<String, Arc<dyn Adapter>>,
    st: Mutex<State>,
    wake: Notify,
}

enum Settle {
    Ok,
    /// MemAvailable stayed short for settle_s
    Short,
    /// the run left `pending`
    Gone,
    /// the hold for a waiting holder ran out: give the claim to it
    Yield(String),
}

enum Residency {
    Ready,
    /// the run left `pending` (cancelled) while the engine was being made resident
    Gone,
    Failed(Coded),
}

/// What happens to a Nachbessern render: pasted into the base inside the box.
struct Paste {
    base: PathBuf,
    bbox: Box4,
    crop: Option<Box4>,
}

/// The item holds the GPU lane or memory on `dev` right now.
fn holds_gpu(i: &tower_queue::Item, dev: &str) -> bool {
    matches!(i.state, tower_queue::State::Granted | tower_queue::State::Running)
        && i.current().is_some_and(|n| n.lanes.iter().any(|l| l == queue::LANE) || n.devices.get(dev).copied().unwrap_or(0) > 0)
}

fn grid(v: &Value) -> Option<Box4> {
    let a = v.as_array()?;
    let n: Vec<u16> = a.iter().filter_map(|x| x.as_u64().map(|x| x.min(1000) as u16)).collect();
    (n.len() == 4).then(|| [n[0], n[1], n[2], n[3]])
}

impl Daemon {
    pub fn new(cfg: Config, recipes: Arc<Recipes>, store: Store, host: Arc<dyn Host>, queue: Arc<dyn Queue>, adapters: BTreeMap<String, Arc<dyn Adapter>>) -> Self {
        Daemon {
            cfg,
            recipes,
            store,
            host,
            queue,
            adapters,
            st: Mutex::new(State {
                estate: EState::Stopped,
                engine: None,
                lease: None,
                granted: false,
                proxy: None,
                since: None,
                admitting: None,
                current: None,
                phase: None,
                cooldown_until: None,
                last_abort: None,
                release: None,
                last_activity: Instant::now(),
                records: BTreeMap::new(),
            }),
            wake: Notify::new(),
        }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn log(&self, msg: impl std::fmt::Display) {
        eprintln!("tower-labd: {msg}");
    }

    pub fn mem(&self) -> MemSnapshot {
        let (total_mib, available_mib) = self.host.meminfo();
        MemSnapshot { total_mib, available_mib, psi_full_avg10: self.host.psi_full_avg10(), top: self.host.top_cgroups(3) }
    }

    fn phase(&self, run: i64, p: Coded) {
        if let Err(e) = self.store.set_phase(run, Some(&p)) {
            self.log(format!("run {run}: phase: {e}"));
        }
        self.st().phase = Some(p);
    }

    fn fail(&self, run: i64, e: &Coded) {
        self.log(format!("run {run}: error {} {}", e.code, e.args));
        if let Err(x) = self.store.fail(run, e) {
            self.log(format!("run {run}: fail: {x}"));
        }
    }

    fn retry_or_fail(&self, run: i64, e: &Coded) {
        match self.store.retry_or_fail(run, e) {
            Ok(true) => self.log(format!("run {run}: {} — one more attempt", e.code)),
            Ok(false) => self.log(format!("run {run}: error {} {}", e.code, e.args)),
            Err(x) => self.log(format!("run {run}: retry: {x}")),
        }
    }

    fn still_pending(&self, run: i64) -> bool {
        self.store.status_of(run) == Some(RunStatus::Pending)
    }

    fn cooldown_left(&self) -> Option<u64> {
        let until = self.st().cooldown_until?;
        let left = until.saturating_duration_since(Instant::now());
        (!left.is_zero()).then(|| left.as_secs().max(1))
    }

    pub fn wake(&self) {
        self.wake.notify_one();
    }

    // ── engine stop / leases ──

    async fn drop_leases(&self) {
        let (lease, proxy) = {
            let mut st = self.st();
            st.granted = false;
            (st.lease.take(), st.proxy.take())
        };
        for id in [lease, proxy].into_iter().flatten() {
            if let Err(e) = self.queue.release(id).await {
                // a hook that answered 200 already dropped it
                self.log(format!("release lease {id}: {e}"));
            }
        }
    }

    /// Stop the resident engine (if any) and give every lease back.
    pub async fn stop_engine(&self, reason: &str, coded: Option<&Coded>) {
        let engine = {
            let mut st = self.st();
            if st.estate == EState::Stopped && st.lease.is_none() && st.proxy.is_none() {
                return;
            }
            st.estate = EState::Stopping;
            st.engine.clone()
        };
        if let Some(a) = engine.as_ref().and_then(|e| self.adapters.get(e)) {
            a.stop().await;
        }
        self.drop_leases().await;
        {
            let mut st = self.st();
            st.estate = EState::Stopped;
            st.engine = None;
            st.since = Some(store::now());
            st.release = None;
        }
        self.store.event(&format!("stop:{reason}"), engine.as_deref(), None, coded, Some(&self.mem()));
        self.log(format!("engine {} stopped ({reason})", engine.unwrap_or_default()));
    }

    async fn classify_death(&self, unit: &str) -> Coded {
        if self.host.unit_result(unit).await == "oom-kill" {
            err::engine_oom_capped(self.host.unit_memory_max(unit).await.unwrap_or(0))
        } else {
            err::engine_crashed(&self.host.unit_tail(unit).await)
        }
    }

    // ── the worker ──

    pub async fn worker(self: Arc<Self>) {
        loop {
            tokio::select! {
                _ = self.wake.notified() => {}
                _ = sleep(TICK) => {}
            }
            self.housekeeping().await;
            self.close_records().await;
            match self.store.next_pending() {
                Ok(Some(run)) => {
                    self.open_record(&run).await;
                    self.process(run).await;
                    self.close_records().await;
                    self.st().last_activity = Instant::now();
                }
                Ok(None) => {}
                Err(e) => self.log(format!("next run: {e}")),
            }
        }
    }

    // ── the runs' record jobs (the queue's job list) ──

    /// Open the run's record job unless it has one. Best effort: a queue that refuses it costs the row, not the run.
    async fn open_record(&self, run: &Run) {
        if self.st().records.contains_key(&run.id) {
            return;
        }
        let tool = crate::tools::get(&run.tool).map_or(run.tool.as_str(), |t| t.title);
        match self.queue.start_job(queue::run_job(run, tool)).await {
            Ok(it) => {
                self.st().records.insert(run.id, it.id);
            }
            Err(e) => self.log(format!("run {}: record job: {e}", run.id)),
        }
    }

    /// End the record jobs of runs that ended — after a run, and between runs for one cancelled while pending.
    async fn close_records(&self) {
        let open: Vec<(i64, u64)> = self.st().records.iter().map(|(r, j)| (*r, *j)).collect();
        for (id, job) in open {
            let end = match self.store.get(id) {
                Ok(Some(r)) => match r.status {
                    RunStatus::Pending | RunStatus::Running => continue,
                    RunStatus::Done => queue::RunEnd::Done,
                    RunStatus::Error => queue::RunEnd::Failed(r.error.map_or_else(|| "error".into(), |c| c.code)),
                    RunStatus::Cancelled => queue::RunEnd::Cancelled,
                },
                Ok(None) => queue::RunEnd::Cancelled,
                Err(e) => {
                    self.log(format!("run {id}: {e}"));
                    continue;
                }
            };
            self.st().records.remove(&id);
            if let Err(e) = self.queue.end_job(job, end).await {
                self.log(format!("run {id}: record job {job}: {e}"));
            }
        }
    }

    /// A live release request (the queue repeats a 409'd hook every 30 s; one it stopped repeating is dropped).
    fn release_req(&self) -> Option<ReleaseReq> {
        let mut st = self.st();
        if st.release.as_ref().is_some_and(|r| r.last.elapsed() > RELEASE_STALE) {
            st.release = None;
        }
        st.release.clone()
    }

    /// The holder the claim must go to now: a release request whose hold ran out.
    fn release_due(&self) -> Option<String> {
        self.release_req().filter(|r| r.first.elapsed() >= Duration::from_secs(self.cfg.daemon.hold_max_s)).map(|r| r.holder)
    }

    /// Between runs: a release request (hold policy), a lost lease, idle stop.
    async fn housekeeping(&self) {
        let pending = self.store.count(RunStatus::Pending).unwrap_or(0);
        let release = self.release_req();
        let (resident, lease, idle) = {
            let st = self.st();
            (st.estate != EState::Stopped, st.lease, st.last_activity.elapsed())
        };
        if !resident {
            self.st().release = None;
            return;
        }
        if lease.is_none() {
            // the residency lease itself is gone (expired, or dropped by its hook): the engine must go too
            let c = err::released_for(release.as_ref().map_or("queue", |r| r.holder.as_str()));
            self.stop_engine("lease_lost", Some(&c)).await;
            if pending > 0 {
                let _ = self.store.set_pending_phases(Some(&c), None);
            }
        } else if let Some(r) = release {
            let hold = Duration::from_secs(self.cfg.daemon.hold_max_s);
            if pending == 0 {
                self.stop_engine("released", None).await;
            } else if r.first.elapsed() >= hold {
                let c = err::released_for(&r.holder);
                self.stop_engine("released", Some(&c)).await;
                if let Err(e) = self.store.set_pending_phases(Some(&c), None) {
                    self.log(format!("phases: {e}"));
                }
            }
        } else if pending == 0 && idle >= Duration::from_secs(self.cfg.daemon.idle_stop_s) {
            self.stop_engine("idle", None).await;
        }
    }

    async fn process(&self, run: Run) {
        let id = run.id;
        let (Some(ecfg), Some(adapter)) = (self.cfg.engines.get(&run.engine), self.adapters.get(&run.engine).cloned()) else {
            self.fail(id, &err::engine_unknown(&run.engine));
            return;
        };
        if adapter.unit().is_some() {
            let other = self.st().engine.clone().filter(|e| *e != run.engine);
            if other.is_some() {
                self.stop_engine("switch", None).await;
            }
            self.st().admitting = Some(id);
            let residency = self.ensure_resident(&run, ecfg, &adapter).await;
            self.st().admitting = None;
            match residency {
                Residency::Ready => {}
                Residency::Gone => return,
                Residency::Failed(c) => {
                    self.fail(id, &c);
                    let _ = self.store.set_pending_phases(None, None);
                    return;
                }
            }
        }
        match self.store.mark_running(id, &err::bare("uploading")) {
            Ok(true) => {}
            Ok(false) => return,
            Err(e) => {
                self.log(format!("run {id}: {e}"));
                return;
            }
        }
        self.st().current = Some(Current { run: id, engine: run.engine.clone(), handle: None });
        let _ = self.store.set_pending_phases(None, None);
        self.execute(&run, &adapter).await;
        let mut st = self.st();
        st.current = None;
        st.phase = None;
        drop(st);
        let _ = self.store.set_pending_phases(None, None);
    }

    /// Who holds what the residency waits for: a holder of the GPU lane / device (the lab's own proxy lease stands
    /// for the gate engine it evicts), else RAM.
    async fn blocker(&self, e: &EngineCfg, lease: u64) -> (Coded, String) {
        let items = self.queue.active().await.unwrap_or_default();
        let dev = e.device.as_deref().unwrap_or("");
        let proxy = self.st().proxy;
        let holder = items.iter().find(|i| i.id != lease && holds_gpu(i, dev));
        match holder {
            Some(h) => {
                let name = match (&e.evicts, Some(h.id) == proxy) {
                    (Some(ev), true) => ev.clone(),
                    _ => h.holder.clone().unwrap_or_else(|| h.name.clone()),
                };
                (err::waiting_gpu(dev, &name), name)
            }
            None => {
                let (_, free) = self.host.meminfo();
                (err::waiting_ram(e.ram_mib.unwrap_or(0), free, &self.host.top_cgroups(3)), "ram".into())
            }
        }
    }

    /// Queue grant → settle → unit start → ready. Re-queues on a short settle; never an instant RAM failure.
    async fn ensure_resident(&self, run: &Run, e: &EngineCfg, adapter: &Arc<dyn Adapter>) -> Residency {
        {
            let st = self.st();
            if st.estate == EState::Ready && st.engine.as_deref() == Some(&run.engine) {
                return Residency::Ready;
            }
        }
        if let Some(f) = adapter.preflight().first() {
            return Residency::Failed(err::recipe_missing_model(f));
        }
        let d = &self.cfg.daemon;
        let started = Instant::now();
        let mut last_blocker = String::new();
        let need = e.ram_mib.unwrap_or(0) + d.protect_mib;
        loop {
            if !self.still_pending(run.id) {
                self.drop_leases().await;
                return Residency::Gone;
            }
            if let Some(left) = self.cooldown_left() {
                self.phase(run.id, err::cooldown(left));
                sleep(TICK).await;
                continue;
            }
            if started.elapsed() >= Duration::from_secs(d.max_wait_s) {
                self.drop_leases().await;
                return Residency::Failed(err::wait_timeout(d.max_wait_s / 60, &last_blocker));
            }
            // a gate engine loaded on the same GPU without a lease of its own: a proxy lease whose hook unloads it.
            // Once that hook ran the proxy is done — success, not a loss: the residency lease keeps its place.
            if let Some(ev) = &e.evicts {
                let (no_proxy, held) = {
                    let st = self.st();
                    (st.proxy.is_none(), st.lease)
                };
                if no_proxy && self.host.gate_loaded(ev).await {
                    let dev = e.device.as_deref().unwrap_or("");
                    let leased = match self.queue.active().await {
                        Ok(items) => items.iter().any(|i| Some(i.id) != held && holds_gpu(i, dev)),
                        Err(QErr::Unreachable(_)) => return self.fail_closed().await,
                        Err(QErr::Refused(_)) => true,
                    };
                    if !leased {
                        match self.queue.acquire(queue::proxy_lease(ev, d)).await {
                            Ok(it) => self.st().proxy = Some(it.id),
                            Err(QErr::Unreachable(_)) => return self.fail_closed().await,
                            Err(QErr::Refused(m)) => self.log(format!("proxy lease refused: {m}")),
                        }
                    }
                }
            }
            let held = self.st().lease;
            let lease = match held {
                Some(l) => l,
                None => match self.queue.acquire(queue::residency_lease(&run.engine, e, d, &format!("Image Lab run {}", run.id))).await {
                    Ok(it) => {
                        let mut st = self.st();
                        st.lease = Some(it.id);
                        st.engine = Some(run.engine.clone());
                        it.id
                    }
                    Err(QErr::Unreachable(_)) => return self.fail_closed().await,
                    Err(QErr::Refused(m)) => {
                        self.drop_leases().await;
                        return Residency::Failed(err::engine_failed(&m));
                    }
                },
            };
            match self.queue.get(lease).await {
                Err(QErr::Unreachable(_)) => return self.fail_closed().await,
                Ok(it) if it.state == tower_queue::State::Running => self.st().granted = true,
                Ok(it) if it.state == tower_queue::State::Queued => {
                    if let Some(h) = self.release_due() {
                        self.yield_claim(run, &h).await;
                        continue;
                    }
                    let (p, b) = self.blocker(e, lease).await;
                    last_blocker = b;
                    self.phase(run.id, p);
                    sleep(TICK).await;
                    continue;
                }
                // the residency lease itself finished (expired) or was forgotten: only this restarts admission
                _ => {
                    self.forget_lease();
                    sleep(TICK).await;
                    continue;
                }
            }
            // granted: the proxy lease has done its job (its hook usually dropped it already)
            let proxy = self.st().proxy.take();
            if let Some(p) = proxy {
                let _ = self.queue.release(p).await;
            }
            match self.settle(run.id, need).await {
                Settle::Ok => {}
                Settle::Yield(holder) => {
                    self.yield_claim(run, &holder).await;
                    continue;
                }
                Settle::Short => {
                    // short: give the claim back and queue again — never an instant fail
                    self.drop_leases().await;
                    let (_, free) = self.host.meminfo();
                    let p = err::waiting_ram(need, free, &self.host.top_cgroups(3));
                    self.store.event("settle_short", Some(&run.engine), Some(run.id), Some(&p), Some(&self.mem()));
                    last_blocker = "ram".into();
                    self.phase(run.id, p);
                    sleep(TICK).await;
                    continue;
                }
                Settle::Gone => {
                    self.drop_leases().await;
                    return Residency::Gone;
                }
            }
            // the lease expired while settling: queue again
            if !matches!(self.queue.get(lease).await, Ok(it) if it.state == tower_queue::State::Running) {
                self.forget_lease();
                continue;
            }
            return self.start_engine(run, adapter).await;
        }
    }

    /// The residency lease ended on the queue's side: nothing to give back.
    fn forget_lease(&self) {
        let mut st = self.st();
        st.lease = None;
        st.granted = false;
    }

    /// The hold for a waiting holder ran out before the engine started: give the claim back and queue behind it.
    async fn yield_claim(&self, run: &Run, holder: &str) {
        self.drop_leases().await;
        self.st().release = None;
        let c = err::released_for(holder);
        self.store.event("yield", Some(&run.engine), Some(run.id), Some(&c), Some(&self.mem()));
        self.phase(run.id, c);
        sleep(TICK).await;
    }

    async fn fail_closed(&self) -> Residency {
        self.drop_leases().await;
        Residency::Failed(err::bare("queue_unreachable"))
    }

    /// MemAvailable ≥ need for 3 samples in a row, within settle_s.
    async fn settle(&self, run: i64, need: u64) -> Settle {
        let mut good = 0;
        let samples = self.cfg.daemon.settle_s.max(SETTLE_SAMPLES as u64);
        for i in 0..samples {
            if i > 0 {
                sleep(TICK).await;
            }
            if !self.still_pending(run) {
                return Settle::Gone;
            }
            if let Some(h) = self.release_due() {
                return Settle::Yield(h);
            }
            let (_, free) = self.host.meminfo();
            self.phase(run, err::settling(need, free));
            if free >= need {
                good += 1;
                if good >= SETTLE_SAMPLES {
                    return Settle::Ok;
                }
            } else {
                good = 0;
            }
        }
        Settle::Short
    }

    async fn start_engine(&self, run: &Run, adapter: &Arc<dyn Adapter>) -> Residency {
        let unit = adapter.unit().unwrap_or_default().to_string();
        {
            let mut st = self.st();
            st.estate = EState::Starting;
            st.since = Some(store::now());
        }
        self.phase(run.id, err::bare("starting"));
        self.store.event("start", Some(&run.engine), Some(run.id), None, Some(&self.mem()));
        if let Err(e) = adapter.start().await {
            self.stop_engine("start_failed", None).await;
            return Residency::Failed(err::engine_failed(&format!("{e:#}")));
        }
        let t0 = Instant::now();
        loop {
            if self.st().estate != EState::Starting {
                // the watchdog aborted the start
                return Residency::Failed(self.st().last_abort.clone().unwrap_or_else(|| err::bare("guard_abort")));
            }
            if adapter.ready().await {
                let mut st = self.st();
                if st.estate != EState::Starting {
                    // the watchdog aborted the start while it was answering
                    return Residency::Failed(st.last_abort.clone().unwrap_or_else(|| err::bare("guard_abort")));
                }
                st.estate = EState::Ready;
                st.last_activity = Instant::now();
                return Residency::Ready;
            }
            if !self.host.unit_active(&unit).await {
                let c = self.classify_death(&unit).await;
                self.stop_engine("died", Some(&c)).await;
                return Residency::Failed(c);
            }
            if t0.elapsed() >= START_TIMEOUT {
                self.stop_engine("start_timeout", None).await;
                return Residency::Failed(err::engine_start_timeout(START_TIMEOUT.as_secs()));
            }
            sleep(TICK).await;
        }
    }

    /// The input the engine gets and what happens to its result.
    async fn prepare(&self, run: &Run, dir: &std::path::Path) -> Result<(PathBuf, String, Option<Box4>, Option<Paste>), Coded> {
        let p = &run.params;
        let (bbox, crop) = (grid(&p["bbox"]), grid(&p["crop"]));
        let graph_box = match (bbox, crop) {
            (Some(b), Some(c)) => Some(prep::box_in(&b, &c)),
            _ => bbox,
        };
        let id = run.id;
        match run.from_run {
            Some(base_id) => {
                let base_run = self.store.get(base_id).ok().flatten().ok_or_else(|| err::run_missing(base_id))?;
                let name = base_run.outputs.iter().find(|o| o.primary).map(|o| o.name.clone()).ok_or_else(|| err::run_not_done(base_id))?;
                let base = self.store.run_dir(base_id).join(name);
                match crop {
                    Some(c) => {
                        let input = dir.join("input-crop.png");
                        let (b, i) = (base.clone(), input.clone());
                        blocking(move || prep::fix_input(&b, &c).and_then(|bytes| Ok(std::fs::write(&i, bytes)?)))
                            .await
                            .map_err(|e| err::engine_failed(&format!("{e:#}")))?;
                        Ok((input, format!("lab-run-{id}-crop.png"), graph_box, bbox.map(|b| Paste { base, bbox: b, crop: Some(c) })))
                    }
                    None => {
                        let ext = base.extension().and_then(|e| e.to_str()).unwrap_or("png").to_string();
                        Ok((base, format!("lab-run-{id}-base.{ext}"), graph_box, None))
                    }
                }
            }
            None => {
                let ext = self.store.file_ext(&run.source_sha).ok().flatten().ok_or_else(|| err::file_missing(&run.source_sha))?;
                Ok((self.store.file_path(&run.source_sha, &ext), format!("lab-{}.{ext}", run.source_sha), graph_box, None))
            }
        }
    }

    async fn execute(&self, run: &Run, adapter: &Arc<dyn Adapter>) {
        let id = run.id;
        let dir = self.store.run_dir(id);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.fail(id, &err::engine_failed(&e.to_string()));
            return;
        }
        let (input, upload_name, graph_box, paste) = match self.prepare(run, &dir).await {
            Ok(v) => v,
            Err(c) => {
                self.fail(id, &c);
                return;
            }
        };
        let job = Job { run_id: id, tool: run.tool.clone(), params: run.params.clone(), input, upload_name, dir: dir.clone(), graph_box };
        let handle = match adapter.submit(job).await {
            Ok(h) => h,
            Err(SubmitErr::Failed(c)) => {
                self.fail(id, &c);
                return;
            }
            Err(SubmitErr::Gone(m)) => {
                self.engine_died(id, adapter, &m).await;
                return;
            }
        };
        if let Some(c) = self.st().current.as_mut() {
            c.handle = Some(handle.clone());
        }
        if self.store.status_of(id) != Some(RunStatus::Running) {
            // cancelled before the handle was known: nobody could interrupt the job yet
            adapter.interrupt(handle).await;
            return;
        }
        self.phase(id, err::rendering(None, None));
        let t0 = Instant::now();
        loop {
            if self.store.status_of(id) != Some(RunStatus::Running) {
                return; // cancelled or aborted; whoever did it interrupted the job
            }
            if t0.elapsed() >= adapter.job_timeout() {
                adapter.interrupt(handle).await;
                self.fail(id, &err::engine_failed(&format!("no result after {} s", adapter.job_timeout().as_secs())));
                return;
            }
            match adapter.poll(handle.clone()).await {
                Poll::Running(p) => {
                    if let Some(p) = p {
                        self.phase(id, p);
                    }
                }
                Poll::Failed(c) if c.code == "cuda_oom" => {
                    self.retry_or_fail(id, &c);
                    return;
                }
                Poll::Failed(c) => {
                    self.fail(id, &c);
                    return;
                }
                Poll::Gone(m) => {
                    let alive = match adapter.unit() {
                        Some(u) => self.host.unit_active(u).await,
                        None => false,
                    };
                    if !alive {
                        self.engine_died(id, adapter, &m).await;
                        return;
                    }
                }
                Poll::Done(outs) => {
                    if self.store.status_of(id) != Some(RunStatus::Running) {
                        return;
                    }
                    self.phase(id, err::bare("saving"));
                    match self.save(&dir, adapter, outs, paste).await {
                        Ok(outputs) => match self.store.finish_done(id, &outputs) {
                            Ok(_) => self.log(format!("run {id}: done")),
                            Err(e) => self.log(format!("run {id}: done: {e}")),
                        },
                        Err(e) => self.fail(id, &err::engine_failed(&format!("{e:#}"))),
                    }
                    return;
                }
            }
            sleep(TICK).await;
        }
    }

    async fn save(&self, dir: &std::path::Path, adapter: &Arc<dyn Adapter>, outs: Vec<OutRef>, mut paste: Option<Paste>) -> anyhow::Result<Vec<Output>> {
        let mut outputs = Vec::with_capacity(outs.len());
        for o in outs {
            let path = dir.join(&o.name);
            let fetched = if o.in_place { None } else { Some(adapter.fetch(o.clone()).await?) };
            let paste = if o.primary { paste.take() } else { None };
            let out = blocking(move || {
                if let Some(bytes) = fetched {
                    let bytes = match paste {
                        Some(p) => prep::paste_back(&p.base, &bytes, &p.bbox, p.crop.as_ref())?,
                        None => bytes,
                    };
                    std::fs::write(&path, bytes)?;
                }
                describe(&path, &o.name, o.primary)
            });
            outputs.push(out.await?);
        }
        Ok(outputs)
    }

    /// The engine stopped answering mid-run: classify, stop, and give the run one more attempt unless the cap
    /// killed it (it would again).
    async fn engine_died(&self, id: i64, adapter: &Arc<dyn Adapter>, msg: &str) {
        let Some(unit) = adapter.unit() else {
            self.fail(id, &err::engine_failed(msg));
            return;
        };
        let c = self.classify_death(unit).await;
        self.stop_engine("died", Some(&c)).await;
        if c.code == "engine_oom_capped" { self.fail(id, &c) } else { self.retry_or_fail(id, &c) }
    }

    // ── the watchdog ──

    pub async fn watchdog(self: Arc<Self>) {
        let mut breaches = 0;
        loop {
            sleep(TICK).await;
            if !matches!(self.st().estate, EState::Starting | EState::Ready) {
                breaches = 0;
                continue;
            }
            let (_, free) = self.host.meminfo();
            let psi = self.host.psi_full_avg10();
            let d = &self.cfg.daemon;
            if free < d.protect_mib || psi > d.psi_full_avg10_max {
                breaches += 1;
            } else {
                breaches = 0;
            }
            if breaches >= ABORT_SAMPLES {
                breaches = 0;
                self.guard_abort(free, psi).await;
            }
        }
    }

    async fn guard_abort(&self, free: u64, psi: f64) {
        let d = &self.cfg.daemon;
        let c = err::guard_abort(free, d.protect_mib, psi);
        self.log(format!("guard abort: {free} MiB free (floor {} MiB), PSI full {psi}", d.protect_mib));
        let current = {
            let mut st = self.st();
            st.estate = EState::Stopping;
            st.last_abort = Some(c.clone());
            st.cooldown_until = Some(Instant::now() + Duration::from_secs(d.cooldown_s));
            st.current.clone()
        };
        if let Some(cur) = current {
            if let (Some(h), Some(a)) = (cur.handle, self.adapters.get(&cur.engine)) {
                a.interrupt(h).await;
            }
            self.fail(cur.run, &c);
        }
        self.stop_engine("guard_abort", Some(&c)).await;
    }

    /// Keeps held leases alive; a lease the queue refuses is gone (housekeeping then stops the engine).
    pub async fn renewer(self: Arc<Self>) {
        loop {
            sleep(RENEW_EVERY).await;
            let (lease, proxy, records) = {
                let st = self.st();
                (st.lease, st.proxy, st.records.clone())
            };
            for (run, job) in records {
                if let Err(QErr::Refused(m)) = self.queue.job_renew(job).await {
                    // expired at the queue (the daemon was away): the row is gone, the run goes on
                    self.log(format!("run {run}: record job {job} is gone: {m}"));
                    let mut st = self.st();
                    if st.records.get(&run) == Some(&job) {
                        st.records.remove(&run);
                    }
                }
            }
            if let Some(id) = proxy
                && let Err(QErr::Refused(_)) = self.queue.renew(id).await
            {
                // its hook unloaded the gate engine and dropped it: done, not lost
                let mut st = self.st();
                if st.proxy == Some(id) {
                    st.proxy = None;
                }
            }
            if let Some(id) = lease
                && let Err(QErr::Refused(m)) = self.queue.renew(id).await
            {
                self.log(format!("residency lease {id} is gone: {m}"));
                let mut st = self.st();
                if st.lease == Some(id) {
                    st.lease = None;
                    st.granted = false;
                }
            }
        }
    }

    // ── HTTP-facing operations ──

    pub fn create(&self, req: &NewRun) -> Result<Created, Refusal> {
        let rows = intake::plan(&self.cfg, &self.recipes, &self.store, req)?;
        let group = rows.first().and_then(|r| r.group.clone());
        let ids = self.store.insert(&rows)?;
        let admitting = self.st().admitting;
        self.store.set_pending_phases(None, admitting)?;
        let position = self.store.position(ids[0])?;
        self.wake();
        Ok(Created { run_ids: ids, group, position })
    }

    pub async fn cancel(&self, id: i64) -> Result<RunStatus, Refusal> {
        let before = self.store.cancel(id)?.ok_or_else(|| Refusal::not_found(err::run_missing(id), format!("no run {id}")))?;
        if before == RunStatus::Running {
            let cur = self.st().current.clone().filter(|c| c.run == id);
            if let Some(Current { engine, handle: Some(h), .. }) = cur
                && let Some(a) = self.adapters.get(&engine) {
                    a.interrupt(h).await;
                }
        }
        self.wake();
        Ok(self.store.status_of(id).unwrap_or(before))
    }

    pub async fn delete(&self, id: i64) -> Result<(), Refusal> {
        self.cancel(id).await?;
        self.store.soft_delete(id)?;
        Ok(())
    }

    pub fn restore(&self, id: i64) -> Result<(), Refusal> {
        if !self.store.restore(id)? {
            return Err(Refusal::not_found(err::run_missing(id), format!("no run {id}")));
        }
        Ok(())
    }

    /// `/engine/release`: 200 once the engine is stopped, 409 while runs are pending and the hold outlasts `wait`
    /// (a hold that ends within `wait` is sat out).
    pub async fn release(&self, wait: Duration, holder: Option<String>) -> Result<(), u64> {
        let deadline = Instant::now() + wait;
        let hold = Duration::from_secs(self.cfg.daemon.hold_max_s);
        // the hook of a fresh grant lands before the wait loop has seen it: the queue knows, the daemon may not yet
        let held = self.st().lease;
        let admitted = match held {
            None => false,
            Some(id) => match self.queue.get(id).await {
                Ok(it) => matches!(it.state, tower_queue::State::Granted | tower_queue::State::Running),
                Err(_) => true,
            },
        };
        let hold_left = {
            let mut st = self.st();
            if admitted && st.lease == held {
                st.granted = true;
            }
            if st.estate == EState::Stopped && !st.granted {
                return Ok(());
            }
            let now = Instant::now();
            let r = st.release.get_or_insert_with(|| ReleaseReq { holder: holder.clone().unwrap_or_else(|| "unknown".into()), first: now, last: now });
            r.last = now;
            if let Some(h) = holder {
                r.holder = h;
            }
            hold.saturating_sub(r.first.elapsed())
        };
        let runs = self.store.count(RunStatus::Pending).unwrap_or(0) + self.store.count(RunStatus::Running).unwrap_or(0);
        if runs > 0 && !hold_left.is_zero() {
            if hold_left > wait {
                return Err(hold_left.as_secs().max(1));
            }
            let end = Instant::now() + hold_left;
            while Instant::now() < end {
                sleep(TICK.min(end - Instant::now())).await;
                // this call is the request: keep it from going stale while it waits
                if let Some(r) = self.st().release.as_mut() {
                    r.last = Instant::now();
                }
            }
        }
        self.wake();
        loop {
            {
                let st = self.st();
                if st.estate == EState::Stopped && !st.granted {
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                return Err(0);
            }
            sleep(Duration::from_millis(250)).await;
        }
    }

    pub fn status(&self) -> Status {
        let st = self.st();
        let running = self.store.count(RunStatus::Running).unwrap_or(0);
        let pending = self.store.count(RunStatus::Pending).unwrap_or(0);
        let engine = EngineState { state: st.estate.as_str().into(), engine: st.engine.clone(), lease_id: st.lease, since: st.since.clone() };
        let phase = (running + pending > 0).then(|| st.phase.clone()).flatten();
        let last_abort = st.last_abort.clone();
        drop(st);
        Status { ok: true, version: env!("CARGO_PKG_VERSION").into(), engine, running, pending, phase, cooldown_s_left: self.cooldown_left(), last_abort, mem: self.mem() }
    }

    pub fn engines(&self) -> Engines {
        let engines: Vec<EngineInfo> = self
            .cfg
            .engines
            .iter()
            .map(|(id, e)| {
                let r = self.recipes.get(e.recipe_id());
                EngineInfo {
                    id: id.clone(),
                    adapter: e.adapter.clone(),
                    recipe: e.recipe_id().to_string(),
                    recipe_version: r.map(|r| r.version.clone()).unwrap_or_default(),
                    enabled: e.enabled,
                    device: e.device.clone(),
                    vram_mib: e.vram_mib,
                    ram_mib: e.ram_mib,
                    tools: r.map(|r| r.tools.clone()).unwrap_or_default(),
                    missing: self.adapters.get(id).map(|a| a.preflight()).unwrap_or_default(),
                }
            })
            .collect();
        let tools = crate::tools::TOOLS
            .iter()
            .filter_map(|t| {
                let ids: Vec<String> = engines.iter().filter(|e| e.enabled && e.tools.iter().any(|x| x == t.id)).map(|e| e.id.clone()).collect();
                (!ids.is_empty()).then(|| ToolInfo {
                    id: t.id.into(),
                    label_key: t.label_key.into(),
                    input: t.input,
                    params: t.params.iter().map(|p| p.to_string()).collect(),
                    default_engine: self.cfg.tools.get(t.id).filter(|e| ids.contains(e)).cloned(),
                    engines: ids,
                })
            })
            .collect();
        Engines { engines, tools }
    }

    /// Local transforms, stored as done runs at once (tool `flip`, or `crop` for `crop_square`); work with the
    /// engine stopped.
    pub fn transform(&self, req: &TransformReq) -> Result<Created, Refusal> {
        if !prep::OPS.contains(&req.op.as_str()) {
            return Err(Refusal::bad(err::op_invalid(&req.op), "unknown op"));
        }
        if let Some(b) = &req.r#box
            && (b.iter().any(|&v| v > 1000) || b[2] <= b[0] || b[3] <= b[1])
        {
            return Err(Refusal::bad(err::bare("bbox_invalid"), "bad box"));
        }
        // (input path, image position, source sha)
        let mut sources: Vec<(PathBuf, i64, String, Option<i64>)> = Vec::new();
        match req.run_id {
            Some(id) => {
                let r = self.store.get(id)?.ok_or_else(|| Refusal::not_found(err::run_missing(id), format!("no run {id}")))?;
                if r.status != RunStatus::Done {
                    return Err(Refusal::bad(err::run_not_done(id), "run not done"));
                }
                if r.app != req.app {
                    return Err(Refusal::bad(err::run_other_subject(id), "another app's run"));
                }
                let name = r.outputs.iter().find(|o| o.primary).map(|o| o.name.clone()).ok_or_else(|| Refusal::bad(err::run_not_done(id), "no output"))?;
                sources.push((self.store.run_dir(id).join(name), r.image_pos, r.source_sha, Some(id)));
            }
            None => {
                if req.images.is_empty() {
                    return Err(Refusal::bad(err::bare(if req.subject.is_none() { "upload_required" } else { "images_empty" }), "no images"));
                }
                for img in &req.images {
                    let ext = self.store.file_ext(&img.sha)?.ok_or_else(|| Refusal::bad(err::file_missing(&img.sha), "file not stored"))?;
                    sources.push((self.store.file_path(&img.sha, &ext), img.pos, img.sha.clone(), None));
                }
            }
        }
        // render every picture before the first row exists
        let made: Vec<Vec<u8>> = sources
            .iter()
            .map(|(p, ..)| std::fs::read(p).map_err(anyhow::Error::from).and_then(|b| prep::transform(&b, &req.op, req.r#box.as_ref())))
            .collect::<anyhow::Result<_>>()
            .map_err(|e| Refusal::bad(err::engine_failed(&format!("{e:#}")), "unreadable picture"))?;
        let group = (sources.len() > 1).then(intake::new_group);
        let rows: Vec<store::NewRow> = sources
            .iter()
            .map(|(_, pos, sha, from)| store::NewRow {
                app: req.app.clone(),
                actor: req.actor.clone(),
                subject: req.subject.clone(),
                image_pos: *pos,
                source_sha: sha.clone(),
                tool: if req.op == "crop_square" { "crop" } else { "flip" }.into(),
                engine: "local".into(),
                recipe: "local".into(),
                recipe_version: "1".into(),
                params: json!({ "op": req.op, "image": pos, "from_run": from, "group": group, "box": req.r#box }),
                status: RunStatus::Done,
                phase: None,
                group: group.clone(),
                from_run: *from,
            })
            .collect();
        let ids = self.store.insert(&rows)?;
        for (id, png) in ids.iter().zip(made) {
            let dir = self.store.run_dir(*id);
            std::fs::create_dir_all(&dir).map_err(Refusal::internal)?;
            let path = dir.join("out.png");
            std::fs::write(&path, png).map_err(Refusal::internal)?;
            self.store.set_outputs(*id, &[describe(&path, "out.png", true)?])?;
        }
        Ok(Created { run_ids: ids, group, position: 0 })
    }

    /// At startup: runs a dead daemon left running get another attempt; an engine unit nobody holds is stopped.
    pub async fn startup(&self) {
        match self.store.startup_reset() {
            Ok(0) => {}
            Ok(n) => self.log(format!("{n} run(s) left running by a previous daemon re-queued")),
            Err(e) => self.log(format!("startup reset: {e}")),
        }
        for (id, a) in &self.adapters {
            if let Some(u) = a.unit()
                && self.host.unit_active(u).await {
                    self.log(format!("engine {id}: {u} was running without a lease — stopping it"));
                    a.stop().await;
                }
        }
    }
}
