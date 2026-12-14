use crate::{CheckResult, VerifyOptions};
use fabric_model::{FabricTopology, SwitchNode};
use srl_client::SrlClient;
use std::collections::HashMap;
use tokio::task::JoinSet;

pub async fn verify_control_plane(
    topo: &FabricTopology,
    opts: &VerifyOptions,
) -> Vec<CheckResult> {
    let mut set: JoinSet<Vec<CheckResult>> = JoinSet::new();

    for sw in topo.all_switches() {
        let sw = sw.clone();
        let opts = opts.clone();
        set.spawn(async move { verify_switch(&sw, &opts).await });
    }

    let mut all = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(checks) = res {
            all.extend(checks);
        }
    }
    all.sort_by(|a, b| (&a.target, &a.check).cmp(&(&b.target, &b.check)));
    all
}

async fn verify_switch(sw: &SwitchNode, opts: &VerifyOptions) -> Vec<CheckResult> {
    let mut checks = Vec::new();
    let url = sw.jsonrpc_url(opts.use_mgmt_ip);
    let client = match SrlClient::new(&url, &opts.srl_username, &opts.srl_password) {
        Ok(c) => c,
        Err(e) => {
            checks.push(CheckResult {
                suite: "control-plane".into(),
                target: sw.name.clone(),
                check: "jsonrpc-client".into(),
                passed: false,
                detail: e.to_string(),
            });
            return checks;
        }
    };

    // 1. Verify expected interfaces are oper-state == up
    match client.get_interfaces_oper_state().await {
        Ok(if_states) => {
            let mut required: Vec<String> = vec!["system0".into()];
            for p in &sw.underlay_peers {
                required.push(p.local_interface.clone());
            }
            for ap in &sw.access_ports {
                required.push(ap.interface.clone());
            }

            let mut down = Vec::new();
            for req in &required {
                let state = if_states.get(req).map(|s| s.as_str()).unwrap_or("missing");
                if state != "up" {
                    down.push(format!("{req}={state}"));
                }
            }

            checks.push(CheckResult {
                suite: "control-plane".into(),
                target: sw.name.clone(),
                check: "interfaces-up".into(),
                passed: down.is_empty(),
                detail: if down.is_empty() {
                    format!("{}/{} required interfaces up", required.len(), required.len())
                } else {
                    format!("non-up interfaces: {}", down.join(", "))
                },
            });
        }
        Err(e) => {
            checks.push(CheckResult {
                suite: "control-plane".into(),
                target: sw.name.clone(),
                check: "interfaces-up".into(),
                passed: false,
                detail: e.to_string(),
            });
        }
    }

    // 2. Verify all Underlay eBGP & Overlay iBGP-EVPN sessions are Established
    match client.get_bgp_neighbors().await {
        Ok(neighbors) => {
            let state_by_ip: HashMap<&str, &str> = neighbors
                .iter()
                .map(|n| (n.peer_address.as_str(), n.session_state.as_str()))
                .collect();

            // Underlay eBGP
            let mut bad_underlay = Vec::new();
            for peer in &sw.underlay_peers {
                let st = state_by_ip
                    .get(peer.peer_ip.as_str())
                    .copied()
                    .unwrap_or("missing");
                if st != "established" {
                    bad_underlay.push(format!("{}({})={}", peer.peer_name, peer.peer_ip, st));
                }
            }
            checks.push(CheckResult {
                suite: "control-plane".into(),
                target: sw.name.clone(),
                check: "bgp-underlay".into(),
                passed: bad_underlay.is_empty(),
                detail: if bad_underlay.is_empty() {
                    format!(
                        "{}/{} eBGP underlay sessions established",
                        sw.underlay_peers.len(),
                        sw.underlay_peers.len()
                    )
                } else {
                    format!("not established: {}", bad_underlay.join(", "))
                },
            });

            // Overlay iBGP-EVPN
            let mut bad_overlay = Vec::new();
            for peer in &sw.overlay_peers {
                let st = state_by_ip
                    .get(peer.peer_router_id.as_str())
                    .copied()
                    .unwrap_or("missing");
                if st != "established" {
                    bad_overlay.push(format!("{}({})={}", peer.peer_name, peer.peer_router_id, st));
                }
            }
            checks.push(CheckResult {
                suite: "control-plane".into(),
                target: sw.name.clone(),
                check: "bgp-evpn-overlay".into(),
                passed: bad_overlay.is_empty(),
                detail: if bad_overlay.is_empty() {
                    format!(
                        "{}/{} EVPN overlay sessions established",
                        sw.overlay_peers.len(),
                        sw.overlay_peers.len()
                    )
                } else {
                    format!("not established: {}", bad_overlay.join(", "))
                },
            });
        }
        Err(e) => {
            checks.push(CheckResult {
                suite: "control-plane".into(),
                target: sw.name.clone(),
                check: "bgp-sessions".into(),
                passed: false,
                detail: e.to_string(),
            });
        }
    }

    // 3. Verify physical LLDP neighbor adjacency matches NetBox cables
    match client.get_lldp_neighbors().await {
        Ok(lldp) => {
            let mut mismatches = Vec::new();
            for peer in &sw.underlay_peers {
                let matched = lldp.iter().any(|n| {
                    n.local_interface == peer.local_interface
                        && (n.remote_system_name == peer.peer_name
                            || n.remote_system_name.ends_with(&peer.peer_name))
                });
                if !matched {
                    mismatches.push(format!("{}(expected {})", peer.local_interface, peer.peer_name));
                }
            }
            checks.push(CheckResult {
                suite: "control-plane".into(),
                target: sw.name.clone(),
                check: "lldp-cabling".into(),
                passed: mismatches.is_empty(),
                detail: if mismatches.is_empty() {
                    format!(
                        "{}/{} LLDP fabric adjacencies match NetBox cables",
                        sw.underlay_peers.len(),
                        sw.underlay_peers.len()
                    )
                } else {
                    format!("LLDP mismatches: {}", mismatches.join(", "))
                },
            });
        }
        Err(e) => {
            checks.push(CheckResult {
                suite: "control-plane".into(),
                target: sw.name.clone(),
                check: "lldp-cabling".into(),
                passed: false,
                detail: e.to_string(),
            });
        }
    }

    checks
}
