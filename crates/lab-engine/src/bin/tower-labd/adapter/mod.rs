//! Engine adapters: how one kind of engine runs a prepared job. The worker drives every adapter through the same
//! steps — preflight, start, ready, submit, poll, fetch, interrupt, stop — and knows nothing engine-specific.

pub mod comfyui;
pub mod echo;
pub mod process;

use crate::host::BoxFut;
use crate::recipe::Box4;
use lab_engine::wire::Coded;
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

/// One run, prepared by the worker.
pub struct Job {
    pub run_id: i64,
    pub tool: String,
    /// the stored run params (resolved prompt, seed, steps, hex, …)
    pub params: Value,
    /// the source file the engine gets (a stored original, a base output or the Nachbessern crop)
    pub input: PathBuf,
    /// the name the engine stores the input under
    pub upload_name: String,
    /// the run's output folder
    pub dir: PathBuf,
    /// the box on the picture the engine gets (crop-relative for Nachbessern)
    pub graph_box: Option<Box4>,
}

/// One result file the engine produced.
#[derive(Clone, Debug)]
pub struct OutRef {
    /// the file name in the run folder
    pub name: String,
    /// what [`Adapter::fetch`] needs to get it
    pub key: Value,
    pub primary: bool,
    /// the adapter already wrote it into the run folder
    pub in_place: bool,
}

pub enum Poll {
    /// still working; an optional progress phase
    Running(Option<Coded>),
    Done(Vec<OutRef>),
    Failed(Coded),
    /// the engine is not answering (it may have died)
    Gone(String),
}

pub enum SubmitErr {
    Failed(Coded),
    Gone(String),
}

pub trait Adapter: Send + Sync {
    /// the systemd unit hosting a resident engine (None = nothing to admit, start or guard)
    fn unit(&self) -> Option<&str>;
    /// model files / custom nodes the engine needs that are not on disk
    fn preflight(&self) -> Vec<String>;
    fn start(&self) -> BoxFut<anyhow::Result<()>>;
    fn ready(&self) -> BoxFut<bool>;
    fn submit(&self, job: Job) -> BoxFut<Result<String, SubmitErr>>;
    fn poll(&self, handle: String) -> BoxFut<Poll>;
    fn fetch(&self, out: OutRef) -> BoxFut<anyhow::Result<Vec<u8>>>;
    /// stop ONE job this daemon submitted (never anything else the engine runs)
    fn interrupt(&self, handle: String) -> BoxFut<()>;
    fn stop(&self) -> BoxFut<()>;
    /// wall-clock limit from submit to a result
    fn job_timeout(&self) -> Duration;
}
