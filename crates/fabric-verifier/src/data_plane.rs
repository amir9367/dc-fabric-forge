use crate::CheckResult;
use clab_runner::ClabRunner;
use fabric_model::FabricTopology;
use std::time::Duration;
use tokio::task::JoinSet;

/// Runs concurrent ICMP data-plane reachability probes from every tenant host in two phases:
/// Phase 1: Local Anycast Gateway pings (populates local Leaf ARP tables & advertises EVPN Type-2 host routes).
/// Phase 2: Full host-to-host L2 VXLAN bridging and L3 Symmetric IRB routing reachability matrix.
pub async fn verify_data_plane(topo: &FabricTopology, clab: &ClabRunner) -> Vec<CheckResult> {
    let mut checks = Vec::new();

    // Phase 1: Local Anycast Gateway warm-up & verification
    let mut gw_set: JoinSet<CheckResult> = JoinSet::new();
    for src in &topo.hosts {
        let clab = clab.clone();
        let src_name = src.name.clone();
        let src_container = topo.container_name(&src.name);
        let gw = src.gateway.clone();
        gw_set.spawn(async move {
            let res = clab
                .docker_exec(&src_container, &["ping", "-c", "2", "-W", "2", &gw])
                .await;
            let (passed, detail) = match res {
                Ok((true, _, _)) => (true, format!("reached Anycast GW {gw}")),
                Ok((false, out, err)) => (
                    false,
                    format!("ping {gw} failed: {}", first_line(&err, &out)),
                ),
                Err(e) => (false, e.to_string()),
            };
            CheckResult {
                suite: "data-plane".into(),
                target: src_name,
                check: format!("anycast-gw({gw})"),
                passed,
                detail,
            }
        });
    }
    while let Some(res) = gw_set.join_next().await {
        if let Ok(item) = res {
            checks.push(item);
        }
    }

    // Brief pause for EVPN Type-2 MAC/IP host-route reflection across Spine RRs
    tokio::time::sleep(Duration::from_secs(3)).await;

    // Phase 2: Host-to-host L2 VXLAN & L3 Symmetric IRB reachability matrix (same tenant VRF)
    let mut matrix_set: JoinSet<CheckResult> = JoinSet::new();
    for src in &topo.hosts {
        let src_container = topo.container_name(&src.name);
        for dst in &topo.hosts {
            if src.name == dst.name || src.tenant_vrf != dst.tenant_vrf {
                continue;
            }
            let clab = clab.clone();
            let src_name = src.name.clone();
            let dst_name = dst.name.clone();
            let src_container = src_container.clone();
            let dst_ip = dst.data_ip.clone();
            let mode = if src.vlan_vid == dst.vlan_vid {
                "l2-vxlan"
            } else {
                "l3-irb"
            };
            let check_name = format!("{mode}->{dst_name}({dst_ip})");

            matrix_set.spawn(async move {
                let res = clab
                    .docker_exec(&src_container, &["ping", "-c", "3", "-W", "2", &dst_ip])
                    .await;
                let (passed, detail) = match res {
                    Ok((true, _, _)) => (true, format!("{src_name} -> {dst_name} ({dst_ip}) OK")),
                    Ok((false, out, err)) => (
                        false,
                        format!(
                            "{src_name} -> {dst_name} ({dst_ip}) failed: {}",
                            first_line(&err, &out)
                        ),
                    ),
                    Err(e) => (false, e.to_string()),
                };
                CheckResult {
                    suite: "data-plane".into(),
                    target: src_name,
                    check: check_name,
                    passed,
                    detail,
                }
            });
        }
    }

    while let Some(res) = matrix_set.join_next().await {
        if let Ok(item) = res {
            checks.push(item);
        }
    }
    checks.sort_by(|a, b| (&a.target, &a.check).cmp(&(&b.target, &b.check)));
    checks
}

fn first_line(primary: &str, fallback: &str) -> String {
    let text = if !primary.trim().is_empty() {
        primary
    } else {
        fallback
    };
    text.lines().next().unwrap_or("no output").trim().to_string()
}
