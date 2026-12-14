use std::path::Path;
use tokio::process::Command;
use tracing::info;

#[derive(Debug, thiserror::Error)]
pub enum ClabError {
    #[error("failed to spawn '{program}': {source}")]
    Spawn {
        program: String,
        source: std::io::Error,
    },
    #[error("command '{cmd}' exited with status {code}:\n{stderr}")]
    NonZero {
        cmd: String,
        code: i32,
        stderr: String,
    },
}

/// Orchestrates Containerlab lifecycle and container `docker exec` probes.
/// When `wsl_distro` is `Some(name)` on Windows, Containerlab commands are transparently
/// dispatched inside that WSL2 distribution with automatic `/mnt/<drive>/...` path translation.
#[derive(Debug, Clone, Default)]
pub struct ClabRunner {
    pub wsl_distro: Option<String>,
    pub use_sudo: bool,
}

impl ClabRunner {
    pub fn new(wsl_distro: Option<String>, use_sudo: bool) -> Self {
        Self {
            wsl_distro,
            use_sudo,
        }
    }

    pub async fn deploy(&self, topology_path: &Path, reconfigure: bool) -> Result<String, ClabError> {
        let topo_arg = self.format_path(topology_path);
        let mut args = vec!["deploy", "-t", &topo_arg];
        if reconfigure {
            args.push("--reconfigure");
        }
        info!("Deploying Containerlab topology: {}", topo_arg);
        self.run_clab(&args).await
    }

    pub async fn destroy(&self, topology_path: &Path, cleanup: bool) -> Result<String, ClabError> {
        let topo_arg = self.format_path(topology_path);
        let mut args = vec!["destroy", "-t", &topo_arg];
        if cleanup {
            args.push("--cleanup");
        }
        info!("Destroying Containerlab topology: {}", topo_arg);
        self.run_clab(&args).await
    }

    pub async fn inspect_json(&self, topology_path: &Path) -> Result<serde_json::Value, ClabError> {
        let topo_arg = self.format_path(topology_path);
        let out = self
            .run_clab(&["inspect", "-t", &topo_arg, "--format", "json"])
            .await?;
        let val = serde_json::from_str(&out).unwrap_or(serde_json::Value::Null);
        Ok(val)
    }

    /// Executes a command inside a running lab container (e.g. ping from `clab-dc-fabric-host-01`).
    pub async fn docker_exec(
        &self,
        container: &str,
        command: &[&str],
    ) -> Result<(bool, String, String), ClabError> {
        let mut args: Vec<String> = vec!["exec".into(), container.into()];
        args.extend(command.iter().map(|s| s.to_string()));
        let output = self.run_raw("docker", &args).await?;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        Ok((output.status.success(), stdout, stderr))
    }

    async fn run_clab(&self, clab_args: &[&str]) -> Result<String, ClabError> {
        let args: Vec<String> = clab_args.iter().map(|s| s.to_string()).collect();
        let output = if self.use_sudo {
            let mut sudo_args = vec!["containerlab".to_string()];
            sudo_args.extend(args);
            self.run_raw("sudo", &sudo_args).await?
        } else {
            self.run_raw("containerlab", &args).await?
        };

        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        if !output.status.success() {
            return Err(ClabError::NonZero {
                cmd: format!("containerlab {}", clab_args.join(" ")),
                code: output.status.code().unwrap_or(-1),
                stderr: if stderr.is_empty() { stdout } else { stderr },
            });
        }
        Ok(stdout)
    }

    async fn run_raw(
        &self,
        program: &str,
        args: &[String],
    ) -> Result<std::process::Output, ClabError> {
        if let Some(distro) = &self.wsl_distro {
            let mut cmd = Command::new("wsl");
            cmd.arg("-d").arg(distro).arg("--").arg(program);
            for a in args {
                cmd.arg(a);
            }
            cmd.output().await.map_err(|source| ClabError::Spawn {
                program: format!("wsl -d {distro} -- {program}"),
                source,
            })
        } else {
            let mut cmd = Command::new(program);
            for a in args {
                cmd.arg(a);
            }
            cmd.output().await.map_err(|source| ClabError::Spawn {
                program: program.to_string(),
                source,
            })
        }
    }

    fn format_path(&self, path: &Path) -> String {
        let raw = path.to_string_lossy().to_string();
        if self.wsl_distro.is_some() {
            windows_to_wsl_path(&raw)
        } else {
            raw
        }
    }
}

/// Converts a Windows drive path like `D:\A.GH\dc-fabric-forge\generated\topology.clab.yml`
/// into its WSL2 mount path `/mnt/d/A.GH/dc-fabric-forge/generated/topology.clab.yml`.
pub fn windows_to_wsl_path(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = path[2..].replace('\\', "/");
        format!("/mnt/{drive}{rest}")
    } else {
        path.replace('\\', "/")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_windows_paths_to_wsl() {
        assert_eq!(
            windows_to_wsl_path(r"D:\A.GH\dc-fabric-forge\generated\topology.clab.yml"),
            "/mnt/d/A.GH/dc-fabric-forge/generated/topology.clab.yml"
        );
        assert_eq!(
            windows_to_wsl_path("/home/user/lab/topology.clab.yml"),
            "/home/user/lab/topology.clab.yml"
        );
    }
}
