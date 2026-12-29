//! The residency lease at tower-queued: what the engine claims, and the calls the daemon makes. Behind [`Queue`]
//! so tests run the real scheduler in-process.

use crate::config::{Daemon, EngineCfg};
use crate::host::BoxFut;
use serde_json::json;
use std::time::Duration;
use tower_queue::http_client::ClientError;
use tower_queue::{Hook, Item, NewLease, Needs};

/// Holder of the residency lease (the Jobs table shows it).
pub const HOLDER: &str = "lab-engine";
/// Holder of the proxy lease for a loaded gate engine the lab must evict.
pub const PROXY_HOLDER: &str = "model@lab-engine";
pub const ORIGIN: &str = "image-lab";
/// The exclusive lane of whoever has weights in VRAM.
pub const LANE: &str = "gpu";
pub const LEASE_TTL_S: u64 = 60;

#[derive(Debug)]
pub enum QErr {
    /// connect / read failed — the lab starts nothing (fail-closed)
    Unreachable(String),
    /// the daemon refused (bad needs, unknown device, finished lease)
    Refused(String),
}

impl std::fmt::Display for QErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QErr::Unreachable(e) => write!(f, "queue unreachable: {e}"),
            QErr::Refused(e) => write!(f, "queue refused: {e}"),
        }
    }
}

impl From<ClientError> for QErr {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::Unreachable(m) => QErr::Unreachable(m),
            ClientError::Protocol(m) => QErr::Unreachable(m),
            ClientError::Api { status, code, message } => QErr::Refused(format!("{status} {code}: {message}")),
        }
    }
}

pub type QRes<T> = Result<T, QErr>;

pub trait Queue: Send + Sync {
    fn acquire(&self, l: NewLease) -> BoxFut<QRes<Item>>;
    fn get(&self, id: u64) -> BoxFut<QRes<Item>>;
    fn renew(&self, id: u64) -> BoxFut<QRes<Item>>;
    fn release(&self, id: u64) -> BoxFut<QRes<()>>;
    /// non-terminal jobs and leases (to name what the lab waits for)
    fn active(&self) -> BoxFut<QRes<Vec<Item>>>;
}

/// The residency claim: the GPU lane, the engine's VRAM on its device and its RAM.
pub fn residency_needs(e: &EngineCfg) -> Needs {
    let mut n = Needs { lanes: vec![LANE.into()], ..Default::default() };
    if let (Some(dev), Some(v)) = (&e.device, e.vram_mib) {
        n.devices.insert(dev.clone(), v);
    }
    if let Some(r) = e.ram_mib {
        n.devices.insert("ram".into(), r);
    }
    n
}

/// The residency lease; its release hook asks the daemon to give the engine back.
pub fn residency_lease(engine: &str, e: &EngineCfg, d: &Daemon, title: &str) -> NewLease {
    NewLease {
        holder: HOLDER.into(),
        needs: residency_needs(e),
        ttl_s: Some(LEASE_TTL_S),
        // wait=100 stays under the queue's 120 s hook timeout; 200 = stopped (drops the lease), 409 = busy
        hook: Some(Hook { url: format!("http://127.0.0.1:{}/engine/release?wait=100", d.port), method: "POST".into(), body: Some(json!({})), drop_on_ok: true }),
        priority: 0,
        wait_s: None,
        meta: Some(json!({ "origin": ORIGIN, "engine": engine, "title": title })),
    }
}

/// The proxy lease for a loaded gate engine on the lab's GPU: lane `gpu`, its hook unloads that engine. Priority
/// 1 puts it ahead of the residency lease, so its hook fires for the lab at once.
pub fn proxy_lease(evicts: &str, d: &Daemon) -> NewLease {
    NewLease {
        holder: PROXY_HOLDER.into(),
        needs: Needs { lanes: vec![LANE.into()], ..Default::default() },
        ttl_s: Some(LEASE_TTL_S),
        hook: Some(Hook {
            url: format!("{}/_gate/unload?engine={evicts}&wait=100", d.gate.trim_end_matches('/')),
            method: "POST".into(),
            body: Some(json!({})),
            drop_on_ok: true,
        }),
        priority: 1,
        wait_s: None,
        meta: Some(json!({ "origin": ORIGIN, "title": format!("{evicts} loaded (Image Lab proxy lease)") })),
    }
}

pub struct LiveQueue {
    q: tower_queue::http_client::nonblocking::Client,
}

impl LiveQueue {
    pub fn new(base: &str) -> Self {
        LiveQueue { q: tower_queue::http_client::nonblocking::Client::new(base) }
    }
}

impl Queue for LiveQueue {
    fn acquire(&self, l: NewLease) -> BoxFut<QRes<Item>> {
        let q = self.q.clone();
        Box::pin(async move { Ok(q.acquire(&l).await?) })
    }

    fn get(&self, id: u64) -> BoxFut<QRes<Item>> {
        let url = format!("{}/jobs/{id}", self.q.base);
        Box::pin(async move {
            let (st, b) = tower_queue::http_client::nonblocking::call("GET", &url, None, Duration::from_secs(10)).await?;
            if !(200..300).contains(&st) {
                return Err(QErr::Refused(format!("HTTP {st}: {}", String::from_utf8_lossy(&b))));
            }
            serde_json::from_slice(&b).map_err(|e| QErr::Unreachable(e.to_string()))
        })
    }

    fn renew(&self, id: u64) -> BoxFut<QRes<Item>> {
        let q = self.q.clone();
        Box::pin(async move { Ok(q.lease_renew(id).await?) })
    }

    fn release(&self, id: u64) -> BoxFut<QRes<()>> {
        let q = self.q.clone();
        Box::pin(async move { q.release(id).await.map(|_| ()).map_err(QErr::from) })
    }

    fn active(&self) -> BoxFut<QRes<Vec<Item>>> {
        let q = self.q.clone();
        Box::pin(async move { Ok(q.active().await?.items) })
    }
}
