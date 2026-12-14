use crate::dto::PaginatedResponse;
use reqwest::{header, Client, StatusCode};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;
use tracing::{debug, info};

#[derive(Debug, thiserror::Error)]
pub enum NetBoxError {
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("NetBox API error ({status}) on {method} {url}: {body}")]
    Api {
        method: String,
        url: String,
        status: StatusCode,
        body: String,
    },
    #[error("failed to decode NetBox response from {url}: {source}")]
    Decode {
        url: String,
        source: serde_json::Error,
    },
    #[error("NetBox did not become ready within {0}s")]
    Timeout(u64),
    #[error("NetBox data integrity error: {0}")]
    Data(String),
}

#[derive(Clone)]
pub struct NetBoxClient {
    base_url: String,
    http: Client,
}

impl NetBoxClient {
    pub fn new(base_url: impl Into<String>, token: impl AsRef<str>) -> Result<Self, NetBoxError> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let token_str = token.as_ref().trim();
        let auth_value = if token_str.starts_with("nbt_") {
            format!("Bearer {token_str}")
        } else {
            format!("Token {token_str}")
        };

        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            header::HeaderValue::from_str(&auth_value)
                .map_err(|e| NetBoxError::Data(format!("invalid API token header: {e}")))?,
        );
        headers.insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/json"),
        );

        let http = Client::builder()
            .default_headers(headers)
            .timeout(Duration::from_secs(30))
            .build()?;

        Ok(Self { base_url, http })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Waits for NetBox `/api/status/` to return HTTP 200.
    pub async fn wait_until_ready(&self, max_wait_secs: u64) -> Result<(), NetBoxError> {
        let url = format!("{}/api/status/", self.base_url);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(max_wait_secs);

        loop {
            match self.http.get(&url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    info!("NetBox API ready at {}", self.base_url);
                    return Ok(());
                }
                Ok(resp) => {
                    debug!("NetBox status check returned {}", resp.status());
                }
                Err(err) => {
                    debug!("NetBox not reachable yet: {}", err);
                }
            }

            if tokio::time::Instant::now() >= deadline {
                return Err(NetBoxError::Timeout(max_wait_secs));
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    /// Fetches all pages from a NetBox list endpoint (e.g. `/api/dcim/devices/`).
    pub async fn get_all<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Vec<T>, NetBoxError> {
        let mut results = Vec::new();
        let mut next_url = Some(self.build_url(path, query));

        while let Some(url) = next_url {
            debug!("GET {}", url);
            let resp = self.http.get(&url).send().await?;
            let status = resp.status();
            let text = resp.text().await?;
            if !status.is_success() {
                return Err(NetBoxError::Api {
                    method: "GET".into(),
                    url,
                    status,
                    body: text,
                });
            }
            let page: PaginatedResponse<T> =
                serde_json::from_str(&text).map_err(|source| NetBoxError::Decode {
                    url: url.clone(),
                    source,
                })?;
            results.extend(page.results);
            next_url = page.next;
        }
        Ok(results)
    }

    pub async fn post_json<B: Serialize + ?Sized>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<Value, NetBoxError> {
        let url = format!("{}{}", self.base_url, path);
        debug!("POST {}", url);
        let resp = self.http.post(&url).json(body).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(NetBoxError::Api {
                method: "POST".into(),
                url,
                status,
                body: text,
            });
        }
        serde_json::from_str(&text).map_err(|source| NetBoxError::Decode { url, source })
    }

    pub async fn patch_json<B: Serialize + ?Sized>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<Value, NetBoxError> {
        let url = format!("{}{}", self.base_url, path);
        debug!("PATCH {}", url);
        let resp = self.http.patch(&url).json(body).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(NetBoxError::Api {
                method: "PATCH".into(),
                url,
                status,
                body: text,
            });
        }
        serde_json::from_str(&text).map_err(|source| NetBoxError::Decode { url, source })
    }

    /// Idempotently retrieves an object matching `lookup_query`, updating it if present or creating it otherwise.
    /// Returns `(id, created)`.
    pub async fn ensure_object(
        &self,
        path: &str,
        lookup_query: &[(&str, String)],
        payload: &Value,
    ) -> Result<(u64, bool), NetBoxError> {
        let existing: Vec<Value> = self.get_all(path, lookup_query).await?;
        if let Some(first) = existing.first() {
            let id = first["id"].as_u64().ok_or_else(|| {
                NetBoxError::Data(format!("missing integer 'id' on existing {path}"))
            })?;
            let patch_path = format!("{}{id}/", ensure_trailing_slash(path));
            self.patch_json(&patch_path, payload).await?;
            Ok((id, false))
        } else {
            let created = self.post_json(path, payload).await?;
            let id = created["id"].as_u64().ok_or_else(|| {
                NetBoxError::Data(format!("missing integer 'id' on created {path}"))
            })?;
            Ok((id, true))
        }
    }

    fn build_url(&self, path: &str, query: &[(&str, String)]) -> String {
        let mut url = format!("{}{}", self.base_url, path);
        let mut has_limit = false;
        let mut params: Vec<String> = Vec::new();
        for (k, v) in query {
            if *k == "limit" {
                has_limit = true;
            }
            params.push(format!("{}={}", k, encode_query_val(v)));
        }
        if !has_limit {
            params.push("limit=200".to_string());
        }
        if !params.is_empty() {
            let sep = if url.contains('?') { '&' } else { '?' };
            url.push(sep);
            url.push_str(&params.join("&"));
        }
        url
    }
}

fn ensure_trailing_slash(path: &str) -> String {
    if path.ends_with('/') {
        path.to_string()
    } else {
        format!("{path}/")
    }
}

fn encode_query_val(val: &str) -> String {
    val.replace('%', "%25")
        .replace(' ', "%20")
        .replace(':', "%3A")
        .replace('/', "%2F")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn follows_netbox_pagination_next_links() {
        let server = MockServer::start().await;
        let page2_url = format!("{}/api/dcim/devices/?offset=2&limit=2", server.uri());

        Mock::given(method("GET"))
            .and(path("/api/dcim/devices/"))
            .and(query_param("offset", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "count": 3,
                "next": null,
                "results": [{ "id": 3, "name": "leaf-01" }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/dcim/devices/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "count": 3,
                "next": page2_url,
                "results": [
                    { "id": 1, "name": "spine-01" },
                    { "id": 2, "name": "spine-02" }
                ]
            })))
            .mount(&server)
            .await;

        let client = NetBoxClient::new(server.uri(), "test-token").unwrap();
        let all: Vec<Value> = client.get_all("/api/dcim/devices/", &[]).await.unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[2]["name"], "leaf-01");
    }
}
