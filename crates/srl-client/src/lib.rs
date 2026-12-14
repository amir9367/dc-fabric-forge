use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use tracing::{debug, info};

#[derive(Debug, thiserror::Error)]
pub enum SrlError {
    #[error("HTTP error contacting SR Linux at {url}: {source}")]
    Http { url: String, source: reqwest::Error },
    #[error("SR Linux JSON-RPC returned error from {url}: {message}")]
    Rpc { url: String, message: String },
    #[error("invalid JSON-RPC response: {0}")]
    Decode(String),
    #[error("SR Linux at {url} did not become ready within {secs}s")]
    Timeout { url: String, secs: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BgpNeighborState {
    pub peer_address: String,
    pub peer_as: Option<u32>,
    pub peer_group: Option<String>,
    pub session_state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LldpNeighbor {
    pub local_interface: String,
    pub remote_system_name: String,
    pub remote_port_id: String,
}

#[derive(Clone)]
pub struct SrlClient {
    url: String,
    username: String,
    password: String,
    http: Client,
}

impl SrlClient {
    pub fn new(
        url: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Result<Self, SrlError> {
        let url = url.into();
        let http = Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|source| SrlError::Http {
                url: url.clone(),
                source,
            })?;
        Ok(Self {
            url,
            username: username.into(),
            password: password.into(),
            http,
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    async fn rpc_call(&self, method: &str, params: Value) -> Result<Vec<Value>, SrlError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params
        });
        debug!("SR Linux JSON-RPC {} -> {}", method, self.url);
        let resp = self
            .http
            .post(&self.url)
            .basic_auth(&self.username, Some(&self.password))
            .json(&payload)
            .send()
            .await
            .map_err(|source| SrlError::Http {
                url: self.url.clone(),
                source,
            })?;

        let status = resp.status();
        let body: Value = resp.json().await.map_err(|source| SrlError::Http {
            url: self.url.clone(),
            source,
        })?;

        if !status.is_success() {
            return Err(SrlError::Rpc {
                url: self.url.clone(),
                message: format!("HTTP {status}: {body}"),
            });
        }
        if let Some(err) = body.get("error") {
            return Err(SrlError::Rpc {
                url: self.url.clone(),
                message: err.to_string(),
            });
        }
        let result = body
            .get("result")
            .and_then(|r| r.as_array())
            .cloned()
            .ok_or_else(|| {
                SrlError::Decode(format!("missing 'result' array in response: {body}"))
            })?;
        Ok(result)
    }

    pub async fn get_state(&self, paths: &[&str]) -> Result<Vec<Value>, SrlError> {
        let commands: Vec<Value> = paths
            .iter()
            .map(|p| json!({ "path": p, "datastore": "state" }))
            .collect();
        self.rpc_call("get", json!({ "commands": commands })).await
    }

    pub async fn get_running(&self, paths: &[&str]) -> Result<Vec<Value>, SrlError> {
        let commands: Vec<Value> = paths
            .iter()
            .map(|p| json!({ "path": p, "datastore": "running" }))
            .collect();
        self.rpc_call("get", json!({ "commands": commands })).await
    }

    pub async fn run_cli(&self, commands: &[String]) -> Result<Vec<Value>, SrlError> {
        self.rpc_call("cli", json!({ "commands": commands })).await
    }

    /// Applies rendered SR Linux flat `set / ...` configuration inside a candidate transaction
    /// and commits atomically via JSON-RPC `cli`.
    pub async fn apply_flat_cfg(&self, cfg_text: &str) -> Result<(), SrlError> {
        let mut cmds = Vec::new();
        cmds.push("enter candidate".to_string());
        for line in cfg_text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            cmds.push(trimmed.to_string());
        }
        cmds.push("commit stay".to_string());
        self.run_cli(&cmds).await?;
        Ok(())
    }

    /// Polls `/system/information/version` until the SR Linux JSON-RPC server is ready.
    pub async fn wait_until_ready(&self, max_wait_secs: u64) -> Result<String, SrlError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(max_wait_secs);
        loop {
            if let Ok(res) = self.get_state(&["/system/information/version"]).await {
                if let Some(ver) = res
                    .first()
                    .and_then(|v| v.as_str().or_else(|| v.pointer("/system/information/version").and_then(|s| s.as_str())))
                {
                    info!("SR Linux {} ready (version {})", self.url, ver);
                    return Ok(ver.to_string());
                }
                if let Some(first) = res.first() {
                    if !first.is_null() {
                        return Ok(first.to_string());
                    }
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(SrlError::Timeout {
                    url: self.url.clone(),
                    secs: max_wait_secs,
                });
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    /// Queries BGP neighbor operational state from the `default` network-instance.
    pub async fn get_bgp_neighbors(&self) -> Result<Vec<BgpNeighborState>, SrlError> {
        let res = self
            .get_state(&["/network-instance[name=default]/protocols/bgp/neighbor"])
            .await?;
        let mut neighbors = Vec::new();
        let Some(root) = res.first() else {
            return Ok(neighbors);
        };

        // Handle both SR Linux YANG JSON shapes (array of objects or wrapped under "neighbor")
        let list = root
            .get("neighbor")
            .and_then(|v| v.as_array())
            .or_else(|| root.as_array())
            .cloned()
            .unwrap_or_default();

        for item in list {
            let peer_address = item
                .get("peer-address")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            if peer_address.is_empty() {
                continue;
            }
            let peer_as = item
                .get("peer-as")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32);
            let peer_group = item
                .get("peer-group")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let session_state = item
                .get("session-state")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            neighbors.push(BgpNeighborState {
                peer_address,
                peer_as,
                peer_group,
                session_state,
            });
        }
        Ok(neighbors)
    }

    /// Queries operational state of all interfaces (`interface-name -> oper-state`).
    pub async fn get_interfaces_oper_state(&self) -> Result<HashMap<String, String>, SrlError> {
        let res = self.get_state(&["/interface[name=*]"]).await?;
        let mut map = HashMap::new();
        let Some(root) = res.first() else {
            return Ok(map);
        };
        let list = root
            .get("srl_nokia-interfaces:interface")
            .or_else(|| root.get("interface"))
            .and_then(|v| v.as_array())
            .or_else(|| {
                root.as_object().and_then(|obj| {
                    obj.values().find_map(|v| v.as_array())
                })
            })
            .or_else(|| root.as_array())
            .cloned()
            .unwrap_or_default();

        for item in list {
            if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                let state = item
                    .get("oper-state")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown");
                map.insert(name.to_string(), state.to_string());
            }
        }
        Ok(map)
    }

    /// Queries the switch's configured global BGP ASN from the `running` datastore.
    pub async fn get_configured_asn(&self) -> Result<Option<u32>, SrlError> {
        let res = self
            .get_running(&["/network-instance[name=default]/protocols/bgp/autonomous-system"])
            .await?;
        Ok(res.first().and_then(|v| {
            v.as_u64()
                .or_else(|| v.get("autonomous-system").and_then(|a| a.as_u64()))
                .map(|n| n as u32)
        }))
    }

    /// Queries configured VXLAN ingress VNIs from `tunnel-interface[name=vxlan0]`.
    pub async fn get_vxlan_vnis(&self) -> Result<Vec<u32>, SrlError> {
        let res = self
            .get_running(&["/tunnel-interface[name=vxlan0]/vxlan-interface"])
            .await;
        let Ok(values) = res else {
            return Ok(Vec::new());
        };
        let mut vnis = Vec::new();
        let Some(root) = values.first() else {
            return Ok(vnis);
        };
        let list = root
            .get("vxlan-interface")
            .and_then(|v| v.as_array())
            .or_else(|| root.as_array())
            .cloned()
            .unwrap_or_default();
        for item in list {
            if let Some(vni) = item
                .pointer("/ingress/vni")
                .and_then(|v| v.as_u64())
                .map(|n| n as u32)
            {
                vnis.push(vni);
            }
        }
        vnis.sort_unstable();
        Ok(vnis)
    }

    /// Queries discovered LLDP neighbors from `/system/lldp/interface[name=*]`.
    pub async fn get_lldp_neighbors(&self) -> Result<Vec<LldpNeighbor>, SrlError> {
        let res = self.get_state(&["/system/lldp/interface[name=*]"]).await?;
        let mut out = Vec::new();
        let Some(root) = res.first() else {
            return Ok(out);
        };
        let list = root
            .get("srl_nokia-lldp:interface")
            .or_else(|| root.get("interface"))
            .and_then(|v| v.as_array())
            .or_else(|| {
                root.as_object()
                    .and_then(|obj| obj.values().find_map(|v| v.as_array()))
            })
            .or_else(|| root.as_array())
            .cloned()
            .unwrap_or_default();

        for intf in list {
            let Some(local_if) = intf.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let neighbors = intf
                .get("neighbor")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            for nb in neighbors {
                let sys = nb
                    .get("system-name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let port = nb
                    .get("port-id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                if !sys.is_empty() {
                    out.push(LldpNeighbor {
                        local_interface: local_if.to_string(),
                        remote_system_name: sys,
                        remote_port_id: port,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Retrieves the SR Linux OS version string from `/system/information/version`.
    pub async fn get_version(&self) -> Result<String, SrlError> {
        let res = self.get_state(&["/system/information/version"]).await?;
        let ver = res
            .first()
            .and_then(|v| {
                v.as_str().or_else(|| {
                    v.get("version")
                        .and_then(|s| s.as_str())
                        .or_else(|| v.pointer("/system/information/version").and_then(|s| s.as_str()))
                })
            })
            .unwrap_or("unknown");
        Ok(ver.to_string())
    }

    /// Exports the full running configuration JSON tree from the `running` datastore.
    pub async fn get_full_running_config(&self) -> Result<Value, SrlError> {
        let res = self.get_running(&["/"]).await?;
        Ok(res.into_iter().next().unwrap_or(Value::Null))
    }

    /// Atomically enables or disables a list of interfaces inside a single candidate commit.
    /// Used for automated link/spine failover chaos drills and remediation.
    pub async fn set_interfaces_admin_state(
        &self,
        interfaces: &[String],
        enable: bool,
    ) -> Result<(), SrlError> {
        let state = if enable { "enable" } else { "disable" };
        let mut cmds = Vec::with_capacity(interfaces.len() + 2);
        cmds.push("enter candidate".to_string());
        for intf in interfaces {
            cmds.push(format!("set / interface {intf} admin-state {state}"));
        }
        cmds.push("commit stay".to_string());
        self.run_cli(&cmds).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn parses_bgp_neighbors_and_vnis_from_jsonrpc() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/jsonrpc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": [{
                    "neighbor": [
                        {
                            "peer-address": "172.16.1.0",
                            "peer-as": 65100,
                            "peer-group": "underlay",
                            "session-state": "established"
                        },
                        {
                            "peer-address": "10.0.0.1",
                            "peer-as": 65000,
                            "peer-group": "overlay-evpn",
                            "session-state": "established"
                        }
                    ]
                }]
            })))
            .mount(&server)
            .await;

        let client = SrlClient::new(format!("{}/jsonrpc", server.uri()), "admin", "NokiaSrl1!")
            .unwrap();
        let peers = client.get_bgp_neighbors().await.unwrap();
        assert_eq!(peers.len(), 2);
        assert_eq!(peers[0].peer_address, "172.16.1.0");
        assert_eq!(peers[0].session_state, "established");
        assert_eq!(peers[1].peer_group.as_deref(), Some("overlay-evpn"));
    }

    #[tokio::test]
    async fn parses_module_prefixed_srl_interfaces_state() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/jsonrpc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": [{
                    "srl_nokia-interfaces:interface": [
                        { "name": "system0", "oper-state": "up" },
                        { "name": "ethernet-1/1", "oper-state": "up" }
                    ]
                }]
            })))
            .mount(&server)
            .await;

        let client = SrlClient::new(format!("{}/jsonrpc", server.uri()), "admin", "NokiaSrl1!")
            .unwrap();
        let ifs = client.get_interfaces_oper_state().await.unwrap();
        assert_eq!(ifs.get("system0").map(String::as_str), Some("up"));
        assert_eq!(ifs.get("ethernet-1/1").map(String::as_str), Some("up"));
    }

    #[tokio::test]
    async fn parses_lldp_neighbors_from_jsonrpc() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/jsonrpc"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": [{
                    "interface": [
                        {
                            "name": "ethernet-1/1",
                            "neighbor": [
                                { "system-name": "leaf-01", "port-id": "ethernet-1/1" }
                            ]
                        }
                    ]
                }]
            })))
            .mount(&server)
            .await;

        let client = SrlClient::new(format!("{}/jsonrpc", server.uri()), "admin", "NokiaSrl1!")
            .unwrap();
        let neighbors = client.get_lldp_neighbors().await.unwrap();
        assert_eq!(neighbors.len(), 1);
        assert_eq!(neighbors[0].local_interface, "ethernet-1/1");
        assert_eq!(neighbors[0].remote_system_name, "leaf-01");
        assert_eq!(neighbors[0].remote_port_id, "ethernet-1/1");
    }
}
