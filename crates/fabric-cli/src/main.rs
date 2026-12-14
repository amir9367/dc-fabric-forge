mod chaos;
mod ops;

use anyhow::{bail, Context, Result};
use clab_runner::ClabRunner;
use clap::{Parser, Subcommand};
use colored::Colorize;
use fabric_docs::{generate_all_docs, write_docs};
use fabric_model::{FabricIntent, FabricTopology};
use fabric_verifier::{run_full_verification, VerifyOptions};
use netbox_client::{compile_from_netbox, seed_netbox, NetBoxClient};
use srl_client::SrlClient;
use std::path::PathBuf;
use template_engine::{DiffStatus, FabricRenderer};
use tokio::task::JoinSet;
use tracing::info;

#[derive(Parser, Debug)]
#[command(
    name = "fabric-forge",
    version,
    about = "Rust automation engine for NetBox-driven Nokia SR Linux EVPN-VXLAN Containerlab fabrics"
)]
struct Cli {
    /// NetBox base URL
    #[arg(
        long,
        env = "NETBOX_URL",
        default_value = "http://127.0.0.1:8000",
        global = true
    )]
    netbox_url: String,

    /// NetBox API token
    #[arg(
        long,
        env = "NETBOX_TOKEN",
        default_value = "0123456789abcdef0123456789abcdef01234567",
        global = true
    )]
    netbox_token: String,

    /// NetBox site slug to compile
    #[arg(long, default_value = "dc-west-01", global = true)]
    site: String,

    /// SR Linux JSON-RPC username
    #[arg(long, env = "SRL_USERNAME", default_value = "admin", global = true)]
    srl_username: String,

    /// SR Linux JSON-RPC password
    #[arg(long, env = "SRL_PASSWORD", default_value = "NokiaSrl1!", global = true)]
    srl_password: String,

    /// Optional WSL2 distro name when invoking Containerlab/docker from Windows
    #[arg(long, env = "CLAB_WSL_DISTRO", global = true)]
    wsl_distro: Option<String>,

    /// Prefix containerlab commands with sudo (typical on native Linux/WSL2)
    #[arg(long, default_value_t = false, global = true)]
    sudo: bool,

    /// Connect to SR Linux nodes via Containerlab mgmt IP instead of localhost forwarded ports
    #[arg(long, default_value_t = false, global = true)]
    use_mgmt_ip: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Idempotently seed NetBox 4.x from a declarative intent YAML file
    Seed {
        #[arg(long, default_value = "intent/fabric.yaml")]
        intent: PathBuf,
        #[arg(long, default_value_t = 180)]
        wait_secs: u64,
    },
    /// Query NetBox SoT, validate IR, and render Containerlab + SR Linux + host artifacts
    Render {
        #[arg(long, default_value = "templates")]
        templates: PathBuf,
        #[arg(long, default_value = "generated")]
        out: PathBuf,
    },
    /// Compare freshly compiled NetBox SoT artifacts against existing generated files
    Diff {
        #[arg(long, default_value = "templates")]
        templates: PathBuf,
        #[arg(long, default_value = "generated")]
        out: PathBuf,
        #[arg(long, default_value_t = false)]
        fail_on_diff: bool,
    },
    /// Deploy the generated Containerlab topology and wait for SR Linux readiness
    Deploy {
        #[arg(long, default_value = "generated/topology.clab.yml")]
        topology: PathBuf,
        #[arg(long, default_value = "generated/inventory.json")]
        inventory: PathBuf,
        #[arg(long, default_value_t = 120)]
        wait_secs: u64,
        #[arg(long, default_value_t = false)]
        no_wait: bool,
    },
    /// Push Day-2 rendered configs concurrently to all live SR Linux switches via JSON-RPC
    Push {
        #[arg(long, default_value = "generated")]
        out: PathBuf,
    },
    /// Run automated control-plane, data-plane, and SoT drift verification suite
    Verify {
        #[arg(long, default_value = "generated/inventory.json")]
        inventory: PathBuf,
        #[arg(long, default_value_t = false)]
        from_netbox: bool,
        #[arg(long, default_value_t = false)]
        skip_data_plane: bool,
        #[arg(long, default_value_t = 90)]
        wait_converge_secs: u64,
        #[arg(long)]
        json: Option<PathBuf>,
        #[arg(long)]
        junit: Option<PathBuf>,
        #[arg(long)]
        markdown_summary: Option<PathBuf>,
    },
    /// Generate As-Built Markdown documentation, Mermaid & Graphviz DOT topology diagrams
    Docs {
        #[arg(long, default_value = "generated/inventory.json")]
        inventory: PathBuf,
        #[arg(long, default_value_t = false)]
        from_netbox: bool,
        #[arg(long, default_value = "generated/docs")]
        out: PathBuf,
    },
    /// Display live operational status dashboard across all SR Linux switches
    Status {
        #[arg(long, default_value = "generated/inventory.json")]
        inventory: PathBuf,
    },
    /// Concurrently snapshot running JSON configs from all live SR Linux switches
    Backup {
        #[arg(long, default_value = "generated/inventory.json")]
        inventory: PathBuf,
        #[arg(long, default_value = "generated/backups")]
        out: PathBuf,
    },
    /// Export live SR Linux operational telemetry in Prometheus exposition format (.prom)
    ExportMetrics {
        #[arg(long, default_value = "generated/inventory.json")]
        inventory: PathBuf,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Run an automated Spine Failover Chaos Drill (disable spine uplinks -> verify ECMP failover -> restore)
    Chaos {
        #[arg(long, default_value = "generated/inventory.json")]
        inventory: PathBuf,
        #[arg(long, default_value = "spine-02")]
        spine: String,
        #[arg(long, default_value_t = 10)]
        settle_secs: u64,
    },
    /// Destroy the Containerlab topology
    Destroy {
        #[arg(long, default_value = "generated/topology.clab.yml")]
        topology: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();

    match &cli.command {
        Commands::Seed { intent, wait_secs } => {
            let fabric_intent =
                FabricIntent::from_file(intent).context("failed to load fabric intent YAML")?;
            let nb = NetBoxClient::new(&cli.netbox_url, &cli.netbox_token)?;
            nb.wait_until_ready(*wait_secs).await?;
            let summary = seed_netbox(&nb, &fabric_intent).await?;
            println!(
                "{} NetBox seeded successfully (created: {}, updated: {}, cables created: {})",
                "OK".green().bold(),
                summary.created,
                summary.updated,
                summary.cables_created
            );
        }

        Commands::Render { templates, out } => {
            let nb = NetBoxClient::new(&cli.netbox_url, &cli.netbox_token)?;
            let topo = compile_from_netbox(&nb, &cli.site).await?;
            let renderer = FabricRenderer::from_dir(templates)?;
            let bundle = renderer.render_bundle(&topo)?;
            let written = FabricRenderer::write_bundle(&bundle, out)?;
            println!(
                "{} Compiled NetBox site '{}' -> wrote {} artifacts into '{}'",
                "OK".green().bold(),
                topo.site_slug,
                written,
                out.display()
            );
            println!(
                "   Topology: {} spines, {} leafs, {} hosts, {} links, {} tenant VRFs",
                topo.spines.len(),
                topo.leafs.len(),
                topo.hosts.len(),
                topo.links.len(),
                topo.tenants.len()
            );
        }

        Commands::Diff {
            templates,
            out,
            fail_on_diff,
        } => {
            let nb = NetBoxClient::new(&cli.netbox_url, &cli.netbox_token)?;
            let topo = compile_from_netbox(&nb, &cli.site).await?;
            let renderer = FabricRenderer::from_dir(templates)?;
            let bundle = renderer.render_bundle(&topo)?;
            let diffs = FabricRenderer::diff_against_dir(&bundle, out)?;

            let mut changed = 0usize;
            for d in &diffs {
                match d.status {
                    DiffStatus::Unchanged => {}
                    DiffStatus::Added => {
                        changed += 1;
                        println!("{} {}", "+ [NEW]".green().bold(), d.relative_path);
                    }
                    DiffStatus::Modified => {
                        changed += 1;
                        println!("{} {}", "~ [MOD]".yellow().bold(), d.relative_path);
                        for line in d.unified_diff.lines() {
                            if line.starts_with('+') {
                                println!("  {}", line.green());
                            } else if line.starts_with('-') {
                                println!("  {}", line.red());
                            } else {
                                println!("  {line}");
                            }
                        }
                    }
                }
            }

            if changed == 0 {
                println!(
                    "{} Zero drift — '{}' matches NetBox SoT.",
                    "OK".green().bold(),
                    out.display()
                );
            } else {
                println!(
                    "{} {} file(s) differ from NetBox SoT.",
                    "DIFF".yellow().bold(),
                    changed
                );
                if *fail_on_diff {
                    bail!("drift detected in {changed} file(s)");
                }
            }
        }

        Commands::Deploy {
            topology,
            inventory,
            wait_secs,
            no_wait,
        } => {
            let runner = ClabRunner::new(cli.wsl_distro.clone(), cli.sudo);
            let out = runner.deploy(topology, true).await?;
            println!("{out}");

            if !no_wait && inventory.exists() {
                let topo: FabricTopology =
                    serde_json::from_str(&std::fs::read_to_string(inventory)?)?;
                info!(
                    "Waiting up to {}s for {} SR Linux switches to become JSON-RPC ready...",
                    wait_secs,
                    topo.spines.len() + topo.leafs.len()
                );
                let mut set = JoinSet::new();
                for sw in topo.all_switches() {
                    let sw = sw.clone();
                    let url = sw.jsonrpc_url(cli.use_mgmt_ip);
                    let user = cli.srl_username.clone();
                    let pass = cli.srl_password.clone();
                    let secs = *wait_secs;
                    set.spawn(async move {
                        let client = SrlClient::new(&url, &user, &pass)?;
                        let ver = client.wait_until_ready(secs).await?;
                        Ok::<(String, String), anyhow::Error>((sw.name, ver))
                    });
                }
                while let Some(res) = set.join_next().await {
                    let (name, ver) = res??;
                    println!("  {} {} ready (SR Linux {})", "READY".green().bold(), name, ver);
                }
            }
        }

        Commands::Push { out } => {
            let inv_path = out.join("inventory.json");
            let topo: FabricTopology =
                serde_json::from_str(&std::fs::read_to_string(&inv_path).with_context(|| {
                    format!("failed to read '{}' — run `fabric-forge render` first", inv_path.display())
                })?)?;

            let mut set = JoinSet::new();
            for sw in topo.all_switches() {
                let sw = sw.clone();
                let cfg_path = out.join("configs").join(format!("{}.cfg", sw.name));
                let cfg_text = std::fs::read_to_string(&cfg_path)
                    .with_context(|| format!("missing config '{}'", cfg_path.display()))?;
                let url = sw.jsonrpc_url(cli.use_mgmt_ip);
                let user = cli.srl_username.clone();
                let pass = cli.srl_password.clone();

                set.spawn(async move {
                    let client = SrlClient::new(&url, &user, &pass)?;
                    client.apply_flat_cfg(&cfg_text).await?;
                    Ok::<String, anyhow::Error>(sw.name)
                });
            }

            let mut pushed = 0usize;
            while let Some(res) = set.join_next().await {
                let name = res??;
                pushed += 1;
                println!("  {} pushed & committed config to {}", "SYNC".green().bold(), name);
            }
            println!(
                "{} Day-2 JSON-RPC sync completed across {} switches.",
                "OK".green().bold(),
                pushed
            );
        }

        Commands::Verify {
            inventory,
            from_netbox,
            skip_data_plane,
            wait_converge_secs,
            json,
            junit,
            markdown_summary,
        } => {
            let topo = if *from_netbox {
                let nb = NetBoxClient::new(&cli.netbox_url, &cli.netbox_token)?;
                compile_from_netbox(&nb, &cli.site).await?
            } else {
                let raw = std::fs::read_to_string(inventory).with_context(|| {
                    format!(
                        "failed to read '{}' — run `fabric-forge render` or pass `--from-netbox`",
                        inventory.display()
                    )
                })?;
                serde_json::from_str(&raw)?
            };

            let runner = ClabRunner::new(cli.wsl_distro.clone(), cli.sudo);
            let opts = VerifyOptions {
                srl_username: cli.srl_username.clone(),
                srl_password: cli.srl_password.clone(),
                use_mgmt_ip: cli.use_mgmt_ip,
                skip_data_plane: *skip_data_plane,
                wait_converge_secs: *wait_converge_secs,
            };

            let report = run_full_verification(&topo, &runner, &opts).await;
            println!("{}", report.format_table());

            if let Some(json_path) = json {
                std::fs::write(json_path, serde_json::to_string_pretty(&report)?)?;
                println!("Saved JSON verification report to '{}'", json_path.display());
            }
            if let Some(junit_path) = junit {
                std::fs::write(junit_path, report.to_junit_xml())?;
                println!("Saved JUnit XML report to '{}'", junit_path.display());
            }
            if let Some(md_path) = markdown_summary {
                std::fs::write(md_path, report.to_markdown_summary())?;
                println!(
                    "Saved Markdown verification summary to '{}'",
                    md_path.display()
                );
            }

            if !report.all_passed() {
                bail!("{} verification check(s) failed", report.failed);
            }
        }

        Commands::Docs {
            inventory,
            from_netbox,
            out,
        } => {
            let topo = if *from_netbox {
                let nb = NetBoxClient::new(&cli.netbox_url, &cli.netbox_token)?;
                compile_from_netbox(&nb, &cli.site).await?
            } else {
                let raw = std::fs::read_to_string(inventory).with_context(|| {
                    format!(
                        "failed to read '{}' — run `fabric-forge render` or pass `--from-netbox`",
                        inventory.display()
                    )
                })?;
                serde_json::from_str(&raw)?
            };
            let docs = generate_all_docs(&topo);
            let files = write_docs(&docs, out)?;
            println!(
                "{} Generated {} As-Built documentation files in '{}':",
                "OK".green().bold(),
                files.len(),
                out.display()
            );
            for p in files {
                println!("   - {}", p.display());
            }
        }

        Commands::Status { inventory } => {
            let topo = load_inventory(inventory)?;
            ops::run_status(&topo, &cli.srl_username, &cli.srl_password, cli.use_mgmt_ip).await?;
        }

        Commands::Backup { inventory, out } => {
            let topo = load_inventory(inventory)?;
            let count = ops::run_backup(
                &topo,
                out,
                &cli.srl_username,
                &cli.srl_password,
                cli.use_mgmt_ip,
            )
            .await?;
            println!(
                "{} Backed up {} switch running configs into '{}'.",
                "OK".green().bold(),
                count,
                out.display()
            );
        }

        Commands::ExportMetrics { inventory, out } => {
            let topo = load_inventory(inventory)?;
            let prom = ops::collect_prometheus_metrics(
                &topo,
                &cli.srl_username,
                &cli.srl_password,
                cli.use_mgmt_ip,
            )
            .await?;
            if let Some(path) = out {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(path, &prom)?;
                println!(
                    "{} Exported Prometheus metrics ({} bytes) to '{}'.",
                    "OK".green().bold(),
                    prom.len(),
                    path.display()
                );
            } else {
                print!("{prom}");
            }
        }

        Commands::Chaos {
            inventory,
            spine,
            settle_secs,
        } => {
            let topo = load_inventory(inventory)?;
            let runner = ClabRunner::new(cli.wsl_distro.clone(), cli.sudo);
            chaos::run_spine_failover_drill(
                &topo,
                &runner,
                spine,
                *settle_secs,
                &cli.srl_username,
                &cli.srl_password,
                cli.use_mgmt_ip,
            )
            .await?;
        }

        Commands::Destroy { topology } => {
            let runner = ClabRunner::new(cli.wsl_distro.clone(), cli.sudo);
            let out = runner.destroy(topology, true).await?;
            println!("{out}");
            println!("{} Lab destroyed.", "OK".green().bold());
        }
    }

    Ok(())
}

fn load_inventory(path: &PathBuf) -> Result<FabricTopology> {
    let raw = std::fs::read_to_string(path).with_context(|| {
        format!(
            "failed to read '{}' — run `fabric-forge render` first",
            path.display()
        )
    })?;
    Ok(serde_json::from_str(&raw)?)
}
