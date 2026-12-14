use anyhow::{Context, Result};
use colored::Colorize;
use comfy_table::{presets::UTF8_FULL, Cell, Color, Table};
use fabric_model::FabricTopology;
use srl_client::SrlClient;
use std::path::Path;
use tokio::task::JoinSet;

pub struct SwitchStatusRow {
    pub name: String,
    pub role: String,
    pub version: String,
    pub asn: u32,
    pub bgp_established: usize,
    pub bgp_total: usize,
    pub lldp_count: usize,
    pub vni_count: usize,
    pub reachable: bool,
}

/// Concurrently gathers live operational telemetry from every SR Linux switch and prints a table.
pub async fn run_status(
    topo: &FabricTopology,
    username: &str,
    password: &str,
    use_mgmt_ip: bool,
) -> Result<()> {
    let mut set = JoinSet::new();

    for sw in topo.all_switches().cloned() {
        let user = username.to_string();
        let pass = password.to_string();
        set.spawn(async move {
            let url = sw.jsonrpc_url(use_mgmt_ip);
            let expected_bgp = sw.underlay_peers.len() + sw.overlay_peers.len();
            let role = format!("{:?}", sw.role);
            let Ok(client) = SrlClient::new(&url, &user, &pass) else {
                return SwitchStatusRow {
                    name: sw.name,
                    role,
                    version: "error".into(),
                    asn: sw.asn,
                    bgp_established: 0,
                    bgp_total: expected_bgp,
                    lldp_count: 0,
                    vni_count: 0,
                    reachable: false,
                };
            };

            let (ver, bgp, lldp, vnis) = tokio::join!(
                client.get_version(),
                client.get_bgp_neighbors(),
                client.get_lldp_neighbors(),
                client.get_vxlan_vnis()
            );

            let reachable = ver.is_ok();
            let version = ver.unwrap_or_else(|_| "unreachable".into());
            let bgp_established = bgp
                .unwrap_or_default()
                .iter()
                .filter(|n| n.session_state == "established")
                .count();
            let lldp_count = lldp.unwrap_or_default().len();
            let vni_count = vnis.unwrap_or_default().len();

            SwitchStatusRow {
                name: sw.name,
                role,
                version,
                asn: sw.asn,
                bgp_established,
                bgp_total: expected_bgp,
                lldp_count,
                vni_count,
                reachable,
            }
        });
    }

    let mut rows = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(r) = res {
            rows.push(r);
        }
    }
    rows.sort_by(|a, b| a.name.cmp(&b.name));

    let mut table = Table::new();
    table.load_preset(UTF8_FULL);
    table.set_header(vec![
        "Switch",
        "Role",
        "SR Linux",
        "ASN",
        "BGP Sessions",
        "LLDP Adj",
        "VXLAN VNIs",
        "Health",
    ]);

    for r in &rows {
        let healthy = r.reachable && r.bgp_established == r.bgp_total;
        let health_cell = if healthy {
            Cell::new("HEALTHY").fg(Color::Green)
        } else {
            Cell::new("DEGRADED").fg(Color::Yellow)
        };
        table.add_row(vec![
            Cell::new(&r.name),
            Cell::new(&r.role),
            Cell::new(&r.version),
            Cell::new(r.asn),
            Cell::new(format!("{}/{}", r.bgp_established, r.bgp_total)),
            Cell::new(r.lldp_count),
            Cell::new(r.vni_count),
            health_cell,
        ]);
    }

    println!("{table}");
    Ok(())
}

/// Concurrently pulls the full JSON running configuration from all SR Linux switches
/// and saves deterministic snapshots into `out_dir/<switch>.json`.
pub async fn run_backup(
    topo: &FabricTopology,
    out_dir: &Path,
    username: &str,
    password: &str,
    use_mgmt_ip: bool,
) -> Result<usize> {
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("failed to create backup directory '{}'", out_dir.display()))?;

    let mut set = JoinSet::new();
    for sw in topo.all_switches().cloned() {
        let user = username.to_string();
        let pass = password.to_string();
        let out_path = out_dir.join(format!("{}.json", sw.name));
        set.spawn(async move {
            let url = sw.jsonrpc_url(use_mgmt_ip);
            let client = SrlClient::new(&url, &user, &pass)?;
            let running = client.get_full_running_config().await?;
            let pretty = serde_json::to_string_pretty(&running)?;
            std::fs::write(&out_path, format!("{pretty}\n"))?;
            Ok::<(String, usize), anyhow::Error>((sw.name, pretty.len()))
        });
    }

    let mut count = 0usize;
    while let Some(res) = set.join_next().await {
        let (name, bytes) = res??;
        count += 1;
        println!(
            "  {} backed up {} running config ({} bytes)",
            "BACKUP".green().bold(),
            name,
            bytes
        );
    }
    Ok(count)
}
