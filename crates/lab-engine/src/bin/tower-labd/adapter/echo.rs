//! The echo engine: the result is the source, unchanged. For sandboxes and CI — every path of the daemon runs
//! without a GPU, a model or a queue.

use super::{Adapter, Job, OutRef, Poll, SubmitErr};
use crate::host::BoxFut;
use serde_json::json;
use std::time::Duration;

pub struct Echo;

impl Adapter for Echo {
    fn unit(&self) -> Option<&str> {
        None
    }

    fn preflight(&self) -> Vec<String> {
        Vec::new()
    }

    fn start(&self) -> BoxFut<anyhow::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn ready(&self) -> BoxFut<bool> {
        Box::pin(async { true })
    }

    /// The handle is the input path; the job is done at once.
    fn submit(&self, job: Job) -> BoxFut<Result<String, SubmitErr>> {
        Box::pin(async move { Ok(job.input.display().to_string()) })
    }

    fn poll(&self, handle: String) -> BoxFut<Poll> {
        let ext = handle.rsplit_once('.').map_or("bin", |(_, e)| e).to_string();
        Box::pin(async move { Poll::Done(vec![OutRef { name: format!("out.{ext}"), key: json!(handle), primary: true, in_place: false }]) })
    }

    fn fetch(&self, out: OutRef) -> BoxFut<anyhow::Result<Vec<u8>>> {
        Box::pin(async move { Ok(std::fs::read(out.key.as_str().unwrap_or_default())?) })
    }

    fn interrupt(&self, _handle: String) -> BoxFut<()> {
        Box::pin(async {})
    }

    fn stop(&self) -> BoxFut<()> {
        Box::pin(async {})
    }

    fn job_timeout(&self) -> Duration {
        Duration::from_secs(60)
    }
}
