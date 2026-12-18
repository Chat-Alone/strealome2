use std::time::Duration;

use bytes::Bytes;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, LOCATION};
use reqwest::{Client, RequestBuilder, StatusCode, Url};

use super::state_machine::MediaError;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Raw HTTP response returned by `liveion` before `Location` proxy rewriting.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct LiveionResponse {
    pub status: StatusCode,
    pub location: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

/// Internal HTTP and SSE client for communicating with `live777` / `liveion`.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct LiveionClient {
    base_url: String,
    secret: Option<String>,
    http: Client,
    sse_http: Client,
}

#[allow(dead_code)]
impl LiveionClient {
    /// Construct a new `LiveionClient` with a 10s SDP/control timeout and a non-timeout SSE client.
    pub fn new(base_url: impl Into<String>, secret: Option<String>) -> Self {
        let http = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .expect("failed to build reqwest HTTP client");
        let sse_http = Client::builder()
            .connect_timeout(REQUEST_TIMEOUT)
            .build()
            .expect("failed to build reqwest SSE client");

        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            secret,
            http,
            sse_http,
        }
    }

    fn apply_auth(&self, builder: RequestBuilder) -> RequestBuilder {
        match self.secret.as_deref() {
            Some(s) if !s.is_empty() => builder.bearer_auth(s),
            _ => builder,
        }
    }

    fn resolve_url(&self, upstream_location: &str) -> Result<String, MediaError> {
        if upstream_location.starts_with("http://") || upstream_location.starts_with("https://") {
            return Ok(upstream_location.to_string());
        }
        let base_with_slash = format!("{}/", self.base_url);
        let base = Url::parse(&base_with_slash)
            .map_err(|e| MediaError::Upstream(format!("invalid liveion base URL: {e}")))?;
        let joined = base
            .join(upstream_location)
            .map_err(|e| MediaError::Upstream(format!("invalid upstream location '{upstream_location}': {e}")))?;
        Ok(joined.to_string())
    }

    fn collect_forwarded_headers(headers: &HeaderMap) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for name in ["content-type", "etag", "link"] {
            for val in headers.get_all(name) {
                if let Ok(s) = val.to_str() {
                    out.push((name.to_string(), s.to_string()));
                }
            }
        }
        out
    }

    async fn read_response(resp: reqwest::Response) -> Result<LiveionResponse, MediaError> {
        let status = resp.status();
        let location = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let headers = Self::collect_forwarded_headers(resp.headers());
        let body = resp
            .bytes()
            .await
            .map_err(|e| MediaError::Upstream(e.to_string()))?;
        Ok(LiveionResponse {
            status,
            location,
            headers,
            body,
        })
    }

    /// Forward a WHIP SDP offer to `POST {base}/whip/{stream_id}`.
    pub async fn post_whip(
        &self,
        stream_id: &str,
        sdp: Bytes,
        content_type: &str,
    ) -> Result<LiveionResponse, MediaError> {
        let url = format!("{}/whip/{}", self.base_url, stream_id);
        let req = self
            .apply_auth(self.http.post(&url))
            .header(CONTENT_TYPE, content_type)
            .body(sdp);
        let resp = req
            .send()
            .await
            .map_err(|e| MediaError::Upstream(e.to_string()))?;
        let parsed = Self::read_response(resp).await?;
        if !parsed.status.is_success() {
            return Err(MediaError::UpstreamStatus(
                parsed.status,
                String::from_utf8_lossy(&parsed.body).into_owned(),
            ));
        }
        if parsed.location.is_none() {
            return Err(MediaError::Upstream(
                "liveion WHIP response missing Location header".into(),
            ));
        }
        Ok(parsed)
    }

    /// Forward a WHEP SDP offer to `POST {base}/whep/{stream_id}`.
    pub async fn post_whep(
        &self,
        stream_id: &str,
        sdp: Bytes,
        content_type: &str,
    ) -> Result<LiveionResponse, MediaError> {
        let url = format!("{}/whep/{}", self.base_url, stream_id);
        let req = self
            .apply_auth(self.http.post(&url))
            .header(CONTENT_TYPE, content_type)
            .body(sdp);
        let resp = req
            .send()
            .await
            .map_err(|e| MediaError::Upstream(e.to_string()))?;
        let parsed = Self::read_response(resp).await?;
        if !parsed.status.is_success() {
            return Err(MediaError::UpstreamStatus(
                parsed.status,
                String::from_utf8_lossy(&parsed.body).into_owned(),
            ));
        }
        if parsed.location.is_none() {
            return Err(MediaError::Upstream(
                "liveion WHEP response missing Location header".into(),
            ));
        }
        Ok(parsed)
    }

    /// Forward a Trickle ICE `PATCH` to the resolved `upstream_location`.
    pub async fn patch_session(
        &self,
        upstream_location: &str,
        body: Bytes,
        content_type: &str,
        if_match: Option<&str>,
    ) -> Result<LiveionResponse, MediaError> {
        let url = self.resolve_url(upstream_location)?;
        let mut req = self
            .apply_auth(self.http.patch(&url))
            .header(CONTENT_TYPE, content_type)
            .body(body);
        if let Some(etag) = if_match {
            req = req.header("If-Match", etag);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| MediaError::Upstream(e.to_string()))?;
        let parsed = Self::read_response(resp).await?;
        if !parsed.status.is_success() {
            return Err(MediaError::UpstreamStatus(
                parsed.status,
                String::from_utf8_lossy(&parsed.body).into_owned(),
            ));
        }
        Ok(parsed)
    }

    /// Best-effort `DELETE` on `upstream_location`, returning the raw `LiveionResponse` (including non-2xx status).
    pub async fn delete_session(
        &self,
        upstream_location: &str,
    ) -> Result<LiveionResponse, MediaError> {
        let url = self.resolve_url(upstream_location)?;
        let req = self.apply_auth(self.http.delete(&url));
        let resp = req
            .send()
            .await
            .map_err(|e| MediaError::Upstream(e.to_string()))?;
        Self::read_response(resp).await
    }

    /// Open a streaming SSE connection to `{base}/api/sse/streams`.
    pub async fn connect_sse_streams(&self) -> Result<reqwest::Response, reqwest::Error> {
        let url = format!("{}/api/sse/streams", self.base_url);
        let mut req = self
            .sse_http
            .get(&url)
            .header(reqwest::header::ACCEPT, "text/event-stream");
        if let Some(secret) = self.secret.as_deref().filter(|s| !s.is_empty()) {
            req = req.header(AUTHORIZATION, format!("Bearer {secret}"));
        }
        req.send().await
    }
}
