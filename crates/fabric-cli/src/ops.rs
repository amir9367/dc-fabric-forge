use anyhow::{Context, Result};
use colored::Colorize;
use comfy_table::{presets::UTF8_FULL, Cell, Color, Table};
use fabric_model::FabricTopology;
use srl_client::SrlClient;
use std::fmt::Write;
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

    for sw in topo.all_switches() {
        let sw = sw.clone();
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
    for sw in topo.all_switches() {
        let sw = sw.clone();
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

/// Queries live switch telemetry and formats Prometheus text exposition metrics (`.prom`).
pub async fn collect_prometheus_metrics(
    topo: &FabricTopology,
    username: &str,
    password: &str,
    use_mgmt_ip: bool,
) -> Result<String> {
    let mut set = JoinSet::new();

    for sw in topo.all_switches() {
        let sw = sw.clone();
        let user = username.to_string();
        let pass = password.to_string();
        set.spawn(async move {
            let url = sw.jsonrpc_url(use_mgmt_ip);
            let client = SrlClient::new(&url, &user, &pass)?;
            let (ver, bgp, ifs, lldp, vnis) = tokio::join!(
                client.get_version(),
                client.get_bgp_neighbors(),
                client.get_interfaces_oper_state(),
                client.get_lldp_neighbors(),
                client.get_vxlan_vnis()
            );
            Ok::<_, anyhow::Error>((
                sw,
                ver.unwrap_or_else(|_| "unknown".into()),
                bgp.unwrap_or_default(),
                ifs.unwrap_or_default(),
                lldp.unwrap_or_default().len(),
                vnis.unwrap_or_default(),
            ))
        });
    }

    let mut samples = Vec::new();
    while let Some(res) = set.join_next().await {
        samples.push(res??);
    }
    samples.sort_by(|a, b| a.0.name.cmp(&b.0.name));

    let mut out = String::new();
    let _ = writeln!(out, "# HELP fabric_switch_info Metadata for managed Nokia SR Linux switches.");
    let _ = writeln!(out, "# TYPE fabric_switch_info gauge");
    for (sw, ver, _, _, _, _) in &samples {
        let _ = writeln!(
            out,
            r#"fabric_switch_info{{site="{}",switch="{}",role="{:?}",asn="{}",version="{}"}} 1"#,
            topo.site_slug, sw.name, sw.role, sw.asn, ver
        );
    }

    let _ = writeln!(out, "# HELP fabric_bgp_session_established 1 if BGP neighbor session is established, 0 otherwise.");
    let _ = writeln!(out, "# TYPE fabric_bgp_session_established gauge");
    for (sw, _, bgp, _, _, _) in &samples {
        for peer in bgp {
            let val = if peer.session_state == "established" { 1 } else { 0 };
            let grp = peer.peer_group.as_deref().unwrap_or("default");
            let _ = writeln!(
                out,
                r#"fabric_bgp_session_established{{site="{}",switch="{}",peer="{}",group="{}"}} {}"#,
                topo.site_slug, sw.name, peer.peer_address, grp, val
            );
        }
    }

    let _ = writeln!(out, "# HELP fabric_interface_oper_up 1 if switch interface oper-state is up, 0 otherwise.");
    let _ = writeln!(out, "# TYPE fabric_interface_oper_up gauge");
    for (sw, _, _, ifs, _, _) in &samples {
        let mut names: Vec<&String> = ifs.keys().collect();
        names.sort();
        for name in names {
            let val = if ifs[name] == "up" { 1 } else { 0 };
            let _ = writeln!(
                out,
                r#"fabric_interface_oper_up{{site="{}",switch="{}",interface="{}"}} {}"#,
                topo.site_slug, sw.name, name, val
            );
        }
    }

    let _ = writeln!(out, "# HELP fabric_lldp_neighbors_total Total discovered LLDP neighbors on a switch.");
    let _ = writeln!(out, "# TYPE fabric_lldp_neighbors_total gauge");
    for (sw, _, _, _, lldp_count, _) in &samples {
        let _ = writeln!(
            out,
            r#"fabric_lldp_neighbors_total{{site="{}",switch="{}"}} {}"#,
            topo.site_slug, sw.name, lldp_count
        );
    }

    let _ = writeln!(out, "# HELP fabric_vxlan_vni_configured Configured VXLAN VNI presence indicator.");
    let _ = writeln!(out, "# TYPE fabric_vxlan_vni_configured gauge");
    for (sw, _, _, _, _, vnis) in &samples {
        for vni in vnis {
            let _ = writeln!(
                out,
                r#"fabric_vxlan_vni_configured{{site="{}",switch="{}",vni="{}"}} 1"#,
                topo.site_slug, sw.name, vni
            );
        }
    }

    Ok(out)
}
