use anyhow::{bail, Result};
use clab_runner::ClabRunner;
use colored::Colorize;
use fabric_model::FabricTopology;
use fabric_verifier::data_plane::verify_data_plane;
use fabric_verifier::VerificationReport;
use srl_client::SrlClient;
use std::time::Duration;

/// Runs an automated Spine Failover Chaos Drill:
/// 1. Administratively disables all fabric uplinks on `target_spine` via SR Linux JSON-RPC.
/// 2. Waits `settle_secs` for eBGP/EVPN ECMP convergence onto surviving spine(s).
/// 3. Runs the full data-plane verification suite (Anycast GW, L2 VXLAN, L3 IRB & VRF isolation).
/// 4. Always restores the disabled spine uplinks before returning.
pub async fn run_spine_failover_drill(
    topo: &FabricTopology,
    clab: &ClabRunner,
    target_spine: &str,
    settle_secs: u64,
    username: &str,
    password: &str,
    use_mgmt_ip: bool,
) -> Result<()> {
    let spine = topo
        .spines
        .iter()
        .find(|s| s.name == target_spine)
        .ok_or_else(|| anyhow::anyhow!("spine '{target_spine}' not found in topology inventory"))?;

    if topo.spines.len() < 2 {
        bail!("spine failover chaos drill requires at least 2 spines in the fabric");
    }

    let uplinks: Vec<String> = spine
        .underlay_peers
        .iter()
        .map(|p| p.local_interface.clone())
        .collect();

    let client = SrlClient::new(spine.jsonrpc_url(use_mgmt_ip), username, password)?;

    println!(
        "{} Injecting fault: disabling {} fabric uplinks ({}) on '{}'...",
        "CHAOS".yellow().bold(),
        uplinks.len(),
        uplinks.join(", "),
        spine.name
    );
    client.set_interfaces_admin_state(&uplinks, false).await?;

    println!(
        "  Waiting {}s for ECMP failover onto surviving spine(s)...",
        settle_secs
    );
    tokio::time::sleep(Duration::from_secs(settle_secs)).await;

    let checks = verify_data_plane(topo, clab).await;
    let report = VerificationReport::from_checks(
        format!("{}-chaos-failover", topo.lab_name),
        topo.site_slug.clone(),
        checks,
    );

    // Always restore spine uplinks regardless of failover outcome
    println!(
        "{} Restoring {} fabric uplinks on '{}'...",
        "RECOVER".cyan().bold(),
        uplinks.len(),
        spine.name
    );
    let restore_res = client.set_interfaces_admin_state(&uplinks, true).await;

    println!("{}", report.format_table());
    restore_res?;

    if !report.all_passed() {
        bail!(
            "spine failover chaos drill failed: {}/{} data-plane checks failed while '{}' was isolated",
            report.failed,
            report.checks.len(),
            spine.name
        );
    }

    println!(
        "{} Spine failover resiliency verified — 100% tenant traffic & VRF isolation survived loss of '{}'.",
        "OK".green().bold(),
        spine.name
    );
    Ok(())
}
