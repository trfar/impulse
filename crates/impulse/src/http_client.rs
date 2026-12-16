//! HTTP client implementation for GPUI image loading.
//!
//! GPUI uses an `HttpClient` trait to fetch remote images. The default is
//! `NullHttpClient` which fails all requests. This module provides a real
//! implementation using reqwest.

use anyhow::Result;
use futures::future::BoxFuture;
use gpui::http_client::{HttpClient, HttpResponse};
use std::sync::Arc;
use tokio::runtime::Runtime;

/// HTTP client backed by reqwest with a dedicated tokio runtime.
pub struct ReqwestHttpClient {
    client: reqwest::Client,
    runtime: Arc<Runtime>,
}

impl ReqwestHttpClient {
    /// Create a new HTTP client with its own tokio runtime.
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .pool_max_idle_per_host(1)
            .pool_idle_timeout(Some(std::time::Duration::from_secs(30)))
            .build()
            .expect("failed to build HTTP client");
        Self {
            client,
            runtime: Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("failed to create HTTP client runtime"),
            ),
        }
    }
}

impl HttpClient for ReqwestHttpClient {
    fn get(&self, url: &str, _follow_redirects: bool) -> BoxFuture<'static, Result<HttpResponse>> {
        let client = self.client.clone();
        let runtime = self.runtime.clone();
        let url = url.to_string();

        Box::pin(async move {
            let (tx, rx) = tokio::sync::oneshot::channel();

            runtime.spawn(async move {
                let result = async {
                    let resp = client
                        .get(&url)
                        .send()
                        .await
                        .map_err(|e| anyhow::anyhow!(e))?;

                    let status = http::StatusCode::from_u16(resp.status().as_u16())
                        .unwrap_or(http::StatusCode::INTERNAL_SERVER_ERROR);
                    let body = resp.bytes().await.map_err(|e| anyhow::anyhow!(e))?.to_vec();

                    Ok(HttpResponse { status, body })
                }
                .await;

                let _ = tx.send(result);
            });

            rx.await.map_err(|e| anyhow::anyhow!(e))?
        })
    }
}
