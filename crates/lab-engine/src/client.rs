//! Async HTTP client of `tower-labd` for the app frontends.

use crate::wire::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::time::Duration;

#[derive(Debug)]
pub enum ClientError {
    /// labd answered non-2xx
    Api(ApiError),
    /// connect / timeout / unreadable answer — the frontend maps it to code `engine_unreachable`
    Unreachable(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Api(e) => write!(f, "lab engine error {}: {}", e.error.code, e.message),
            ClientError::Unreachable(e) => write!(f, "lab engine unreachable: {e}"),
        }
    }
}

impl std::error::Error for ClientError {}

#[derive(Clone, Debug)]
pub struct LabClient {
    base: String,
    http: reqwest::Client,
}

impl LabClient {
    pub fn new(base_url: &str) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(120))
            .build()
            .expect("reqwest client");
        LabClient { base: base_url.trim_end_matches('/').to_string(), http }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<reqwest::Response, ClientError> {
        let res = req.send().await.map_err(|e| ClientError::Unreachable(e.to_string()))?;
        if res.status().is_success() {
            return Ok(res);
        }
        let status = res.status();
        let body = res.bytes().await.map_err(|e| ClientError::Unreachable(e.to_string()))?;
        match serde_json::from_slice::<ApiError>(&body) {
            Ok(e) => Err(ClientError::Api(e)),
            Err(_) => Err(ClientError::Unreachable(format!("HTTP {status}: {}", String::from_utf8_lossy(&body)))),
        }
    }

    async fn json<T: DeserializeOwned>(&self, req: reqwest::RequestBuilder) -> Result<T, ClientError> {
        self.send(req).await?.json::<T>().await.map_err(|e| ClientError::Unreachable(e.to_string()))
    }

    async fn post<B: Serialize, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T, ClientError> {
        self.json(self.http.post(self.url(path)).json(body)).await
    }

    pub async fn health(&self) -> Result<Health, ClientError> {
        self.json(self.http.get(self.url("/health"))).await
    }

    pub async fn status(&self) -> Result<Status, ClientError> {
        self.json(self.http.get(self.url("/status"))).await
    }

    pub async fn engines(&self) -> Result<Engines, ClientError> {
        self.json(self.http.get(self.url("/engines"))).await
    }

    pub async fn has_file(&self, sha: &str) -> Result<bool, ClientError> {
        let res = self
            .http
            .head(self.url(&format!("/files/{sha}")))
            .send()
            .await
            .map_err(|e| ClientError::Unreachable(e.to_string()))?;
        match res.status().as_u16() {
            200 => Ok(true),
            404 => Ok(false),
            s => Err(ClientError::Unreachable(format!("HEAD /files: HTTP {s}"))),
        }
    }

    pub async fn put_file(&self, sha: &str, ext: &str, bytes: Vec<u8>) -> Result<(), ClientError> {
        self.send(self.http.put(self.url(&format!("/files/{sha}"))).query(&[("ext", ext)]).body(bytes)).await?;
        Ok(())
    }

    pub async fn create(&self, run: &NewRun) -> Result<Created, ClientError> {
        self.post("/runs", run).await
    }

    pub async fn list(&self, q: &RunQuery) -> Result<RunList, ClientError> {
        let qs = q.to_query();
        let path = if qs.is_empty() { "/runs".to_string() } else { format!("/runs?{qs}") };
        self.json(self.http.get(self.url(&path))).await
    }

    pub async fn get(&self, id: i64) -> Result<Run, ClientError> {
        self.json(self.http.get(self.url(&format!("/runs/{id}")))).await
    }

    /// The primary output (`name` None) or a named output: (mime, bytes).
    pub async fn out(&self, id: i64, name: Option<&str>) -> Result<(String, Vec<u8>), ClientError> {
        let path = match name {
            Some(n) => format!("/runs/{id}/out/{n}"),
            None => format!("/runs/{id}/out"),
        };
        let res = self.send(self.http.get(self.url(&path))).await?;
        let mime = res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = res.bytes().await.map_err(|e| ClientError::Unreachable(e.to_string()))?;
        Ok((mime, bytes.to_vec()))
    }

    /// The run's status after the cancel.
    pub async fn cancel(&self, id: i64) -> Result<RunStatus, ClientError> {
        #[derive(serde::Deserialize)]
        struct S {
            status: RunStatus,
        }
        let s: S = self.json(self.http.post(self.url(&format!("/runs/{id}/cancel")))).await?;
        Ok(s.status)
    }

    pub async fn delete(&self, id: i64) -> Result<(), ClientError> {
        self.send(self.http.delete(self.url(&format!("/runs/{id}")))).await?;
        Ok(())
    }

    pub async fn restore(&self, id: i64) -> Result<(), ClientError> {
        self.send(self.http.post(self.url(&format!("/runs/{id}/restore")))).await?;
        Ok(())
    }

    pub async fn transform(&self, t: &TransformReq) -> Result<Created, ClientError> {
        self.post("/transform", t).await
    }

    pub async fn import(&self, req: &ImportReq) -> Result<ImportResp, ClientError> {
        self.post("/import", req).await
    }
}
