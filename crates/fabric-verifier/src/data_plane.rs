use crate::CheckResult;
use clab_runner::ClabRunner;
use fabric_model::FabricTopology;
use std::collections::HashSet;
use std::time::Duration;
use tokio::task::JoinSet;

/// Runs concurrent ICMP data-plane reachability probes from every tenant host in two phases:
/// Phase 1: Local Anycast Gateway pings (populates local Leaf ARP tables & advertises EVPN Type-2 host routes).
/// Phase 2: Full intra-tenant L2 VXLAN bridging & L3 Symmetric IRB matrix + cross-tenant VRF isolation checks.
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

    // Phase 2: Intra-tenant L2 VXLAN & L3 Symmetric IRB + Cross-tenant VRF isolation checks
    let mut matrix_set: JoinSet<CheckResult> = JoinSet::new();
    for src in &topo.hosts {
        let src_container = topo.container_name(&src.name);
        let mut probed_foreign_vrfs: HashSet<&str> = HashSet::new();

        for dst in &topo.hosts {
            if src.name == dst.name {
                continue;
            }
            if src.tenant_vrf == dst.tenant_vrf {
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
                        Ok((true, _, _)) => {
                            (true, format!("{src_name} -> {dst_name} ({dst_ip}) OK"))
                        }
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
            } else if probed_foreign_vrfs.insert(dst.tenant_vrf.as_str()) {
                // Cross-tenant isolation check: ping MUST fail between separate tenant IP-VRFs
                let clab = clab.clone();
                let src_name = src.name.clone();
                let src_vrf = src.tenant_vrf.clone();
                let dst_name = dst.name.clone();
                let dst_vrf = dst.tenant_vrf.clone();
                let src_container = src_container.clone();
                let dst_ip = dst.data_ip.clone();
                let check_name = format!("vrf-isolation->{dst_name}({dst_vrf})");

                matrix_set.spawn(async move {
                    let res = clab
                        .docker_exec(&src_container, &["ping", "-c", "1", "-W", "2", &dst_ip])
                        .await;
                    let (passed, detail) = match res {
                        Ok((false, _, _)) => (
                            true,
                            format!("isolated: {src_vrf} cannot reach {dst_vrf} ({dst_ip})"),
                        ),
                        Ok((true, _, _)) => (
                            false,
                            format!(
                                "ISOLATION BREACH: {src_name} ({src_vrf}) reached {dst_name} ({dst_vrf})!"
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
