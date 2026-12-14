use crate::CheckResult;
use clab_runner::ClabRunner;
use fabric_model::FabricTopology;
use tokio::task::JoinSet;

/// Runs concurrent ICMP data-plane reachability probes from every tenant host:
/// 1. Local Anycast Gateway ping
/// 2. Intra-VLAN L2 VXLAN bridging across leafs
/// 3. Inter-VLAN L3 Symmetric IRB routing across leafs
pub async fn verify_data_plane(topo: &FabricTopology, clab: &ClabRunner) -> Vec<CheckResult> {
    let mut set: JoinSet<CheckResult> = JoinSet::new();

    for src in &topo.hosts {
        let src_container = topo.container_name(&src.name);

        // 1. Local Anycast Gateway check
        {
            let clab = clab.clone();
            let src_name = src.name.clone();
            let src_container = src_container.clone();
            let gw = src.gateway.clone();
            set.spawn(async move {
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

        // 2. Host-to-host L2 VXLAN & L3 IRB reachability matrix (same tenant VRF)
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

            set.spawn(async move {
                let res = clab
                    .docker_exec(&src_container, &["ping", "-c", "2", "-W", "2", &dst_ip])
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

    let mut checks = Vec::new();
    while let Some(res) = set.join_next().await {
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
