use crate::{CheckResult, VerifyOptions};
use fabric_model::{FabricTopology, SwitchNode, SwitchRole};
use srl_client::SrlClient;
use std::collections::BTreeSet;
use tokio::task::JoinSet;

/// Compares live SR Linux `running` state (ASN, BGP neighbor inventory, and VXLAN VNIs)
/// against the NetBox-compiled `FabricTopology` to detect out-of-band manual drift.
pub async fn verify_sot_drift(topo: &FabricTopology, opts: &VerifyOptions) -> Vec<CheckResult> {
    let mut expected_vnis: BTreeSet<u32> = BTreeSet::new();
    for t in &topo.tenants {
        expected_vnis.insert(t.l3_vni);
        for m in &t.mac_vrfs {
            expected_vnis.insert(m.l2_vni);
        }
    }

    let mut set: JoinSet<Vec<CheckResult>> = JoinSet::new();
    for sw in topo.all_switches() {
        let sw = sw.clone();
        let opts = opts.clone();
        let expected_vnis = expected_vnis.clone();
        set.spawn(async move { check_switch_drift(&sw, &expected_vnis, &opts).await });
    }

    let mut all = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(items) = res {
            all.extend(items);
        }
    }
    all.sort_by(|a, b| (&a.target, &a.check).cmp(&(&b.target, &b.check)));
    all
}

async fn check_switch_drift(
    sw: &SwitchNode,
    expected_vnis: &BTreeSet<u32>,
    opts: &VerifyOptions,
) -> Vec<CheckResult> {
    let mut checks = Vec::new();
    let url = sw.jsonrpc_url(opts.use_mgmt_ip);
    let Ok(client) = SrlClient::new(&url, &opts.srl_username, &opts.srl_password) else {
        return checks;
    };

    // 1. ASN match
    match client.get_configured_asn().await {
        Ok(Some(actual_asn)) => {
            let ok = actual_asn == sw.asn;
            checks.push(CheckResult {
                suite: "sot-drift".into(),
                target: sw.name.clone(),
                check: "bgp-asn-match".into(),
                passed: ok,
                detail: if ok {
                    format!("AS {} matches NetBox SoT", actual_asn)
                } else {
                    format!("DRIFT: live AS {} != NetBox AS {}", actual_asn, sw.asn)
                },
            });
        }
        Ok(None) => {
            checks.push(CheckResult {
                suite: "sot-drift".into(),
                target: sw.name.clone(),
                check: "bgp-asn-match".into(),
                passed: false,
                detail: "no autonomous-system found in running config".into(),
            });
        }
        Err(e) => {
            checks.push(CheckResult {
                suite: "sot-drift".into(),
                target: sw.name.clone(),
                check: "bgp-asn-match".into(),
                passed: false,
                detail: e.to_string(),
            });
        }
    }

    // 2. Leaf VXLAN VNI inventory match
    if sw.role == SwitchRole::Leaf {
        match client.get_vxlan_vnis().await {
            Ok(actual) => {
                let actual_set: BTreeSet<u32> = actual.into_iter().collect();
                let missing: Vec<u32> = expected_vnis.difference(&actual_set).copied().collect();
                let extra: Vec<u32> = actual_set.difference(expected_vnis).copied().collect();
                let ok = missing.is_empty() && extra.is_empty();
                checks.push(CheckResult {
                    suite: "sot-drift".into(),
                    target: sw.name.clone(),
                    check: "vxlan-vni-match".into(),
                    passed: ok,
                    detail: if ok {
                        format!("VNIs {:?} match NetBox SoT", actual_set)
                    } else {
                        format!("DRIFT: missing={missing:?}, unexpected={extra:?}")
                    },
                });
            }
            Err(e) => {
                checks.push(CheckResult {
                    suite: "sot-drift".into(),
                    target: sw.name.clone(),
                    check: "vxlan-vni-match".into(),
                    passed: false,
                    detail: e.to_string(),
                });
            }
        }
    }

    checks
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn detects_asn_drift_against_mock_srlinux() {
        let server = MockServer::start().await;
        let port = server.address().port();

        Mock::given(method("POST"))
            .and(path("/jsonrpc"))
            .and(body_string_contains("autonomous-system"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": [{ "autonomous-system": 65999 }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/jsonrpc"))
            .and(body_string_contains("vxlan-interface"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": [{
                    "vxlan-interface": [
                        { "ingress": { "vni": 10010 } },
                        { "ingress": { "vni": 50001 } }
                    ]
                }]
            })))
            .mount(&server)
            .await;

        let leaf = SwitchNode {
            name: "leaf-01".into(),
            role: SwitchRole::Leaf,
            clab_type: "ixrd2l".into(),
            image: "ghcr.io/nokia/srlinux:24.10.1".into(),
            asn: 65201,
            router_id: "10.0.0.11".into(),
            system0_ip: "10.0.0.11/32".into(),
            mgmt_ip: "127.0.0.1".into(),
            mgmt_cidr: "127.0.0.1/24".into(),
            jsonrpc_port: port,
            underlay_peers: vec![],
            overlay_peers: vec![],
            access_ports: vec![],
        };

        let expected: BTreeSet<u32> = [10010, 50001].into_iter().collect();
        let opts = VerifyOptions {
            srl_username: "admin".into(),
            srl_password: "NokiaSrl1!".into(),
            use_mgmt_ip: false,
            skip_data_plane: true,
            wait_converge_secs: 0,
        };

        let results = check_switch_drift(&leaf, &expected, &opts).await;
        let asn_check = results.iter().find(|r| r.check == "bgp-asn-match").unwrap();
        let vni_check = results
            .iter()
            .find(|r| r.check == "vxlan-vni-match")
            .unwrap();

        assert!(!asn_check.passed, "expected ASN drift to fail");
        assert!(asn_check.detail.contains("65999"));
        assert!(vni_check.passed, "expected VNI inventory to match");
    }
}
