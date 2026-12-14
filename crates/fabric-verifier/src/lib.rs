pub mod control_plane;
pub mod data_plane;
pub mod drift;
pub mod report;

use clab_runner::ClabRunner;
use colored::Colorize;
use comfy_table::{presets::UTF8_FULL, Cell, Color, Table};
use fabric_model::FabricTopology;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub suite: String,
    pub target: String,
    pub check: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationReport {
    pub lab_name: String,
    pub site_slug: String,
    pub passed: usize,
    pub failed: usize,
    pub checks: Vec<CheckResult>,
}

#[derive(Debug, Clone)]
pub struct VerifyOptions {
    pub srl_username: String,
    pub srl_password: String,
    pub use_mgmt_ip: bool,
    pub skip_data_plane: bool,
    pub wait_converge_secs: u64,
}

impl VerificationReport {
    pub fn from_checks(lab_name: String, site_slug: String, checks: Vec<CheckResult>) -> Self {
        let passed = checks.iter().filter(|c| c.passed).count();
        let failed = checks.len() - passed;
        Self {
            lab_name,
            site_slug,
            passed,
            failed,
            checks,
        }
    }

    pub fn all_passed(&self) -> bool {
        self.failed == 0
    }

    pub fn format_table(&self) -> String {
        let mut table = Table::new();
        table.load_preset(UTF8_FULL);
        table.set_header(vec!["Suite", "Target", "Check", "Status", "Detail"]);

        for c in &self.checks {
            let status_cell = if c.passed {
                Cell::new("PASS").fg(Color::Green)
            } else {
                Cell::new("FAIL").fg(Color::Red)
            };
            table.add_row(vec![
                Cell::new(&c.suite),
                Cell::new(&c.target),
                Cell::new(&c.check),
                status_cell,
                Cell::new(&c.detail),
            ]);
        }

        let summary = if self.all_passed() {
            format!(
                "\n{} {}/{} checks passed for '{}' ({})",
                "FABRIC VERIFIED:".green().bold(),
                self.passed,
                self.checks.len(),
                self.lab_name,
                self.site_slug
            )
        } else {
            format!(
                "\n{} {}/{} checks passed, {} failed for '{}' ({})",
                "FABRIC VERIFICATION FAILED:".red().bold(),
                self.passed,
                self.checks.len(),
                self.failed,
                self.lab_name,
                self.site_slug
            )
        };

        format!("{table}{summary}")
    }
}

/// Executes all control-plane, data-plane, and SoT drift checks.
/// If `opts.wait_converge_secs > 0`, polls control-plane checks until all BGP underlay/EVPN
/// sessions and interfaces converge (or the deadline expires) before running data-plane probes.
pub async fn run_full_verification(
    topo: &FabricTopology,
    clab: &ClabRunner,
    opts: &VerifyOptions,
) -> VerificationReport {
    let deadline =
        tokio::time::Instant::now() + std::time::Duration::from_secs(opts.wait_converge_secs);

    let cp_checks = loop {
        let checks = control_plane::verify_control_plane(topo, opts).await;
        if checks.iter().all(|c| c.passed) || tokio::time::Instant::now() >= deadline {
            break checks;
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    };

    let mut checks = cp_checks;
    let drift_checks = drift::verify_sot_drift(topo, opts).await;
    checks.extend(drift_checks);

    if !opts.skip_data_plane {
        let dp_checks = data_plane::verify_data_plane(topo, clab).await;
        checks.extend(dp_checks);
    }

    VerificationReport::from_checks(topo.lab_name.clone(), topo.site_slug.clone(), checks)
}
