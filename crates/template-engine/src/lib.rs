use fabric_model::FabricTopology;
use minijinja::{context, Environment, UndefinedBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use similar::{ChangeTag, TextDiff};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("template error: {0}")]
    Template(#[from] minijinja::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Complete in-memory map of relative output path -> rendered UTF-8 file contents.
#[derive(Debug, Clone)]
pub struct RenderedBundle {
    pub files: BTreeMap<String, String>,
    pub checksums: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChecksumManifest {
    pub lab_name: String,
    pub site_slug: String,
    pub files: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct FileDiff {
    pub relative_path: String,
    pub status: DiffStatus,
    pub unified_diff: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffStatus {
    Added,
    Modified,
    Unchanged,
}

pub struct FabricRenderer {
    env: Environment<'static>,
}

impl FabricRenderer {
    /// Loads all `.j2` templates from `templates_dir` with strict undefined variable checking.
    pub fn from_dir(templates_dir: impl AsRef<Path>) -> Result<Self, RenderError> {
        let dir = templates_dir.as_ref();
        let mut env = Environment::new();
        env.set_undefined_behavior(UndefinedBehavior::Strict);
        env.set_trim_blocks(true);
        env.set_lstrip_blocks(true);

        for rel in [
            "topology.clab.yml.j2",
            "srlinux/spine.cfg.j2",
            "srlinux/leaf.cfg.j2",
            "host/setup.sh.j2",
        ] {
            let full = dir.join(rel);
            let content = fs::read_to_string(&full).map_err(|source| RenderError::Io {
                path: full.clone(),
                source,
            })?;
            env.add_template_owned(rel.to_string(), content)?;
        }

        Ok(Self { env })
    }

    /// Renders all artifacts from a validated `FabricTopology` into memory.
    pub fn render_bundle(&self, topo: &FabricTopology) -> Result<RenderedBundle, RenderError> {
        let mut files = BTreeMap::new();

        // 1. Containerlab topology manifest
        let clab_tpl = self.env.get_template("topology.clab.yml.j2")?;
        files.insert(
            "topology.clab.yml".to_string(),
            normalize_lf(clab_tpl.render(context!(topo => topo))?),
        );

        // 2. Spine SR Linux configs
        let spine_tpl = self.env.get_template("srlinux/spine.cfg.j2")?;
        for node in &topo.spines {
            let rendered = spine_tpl.render(context!(topo => topo, node => node))?;
            files.insert(format!("configs/{}.cfg", node.name), normalize_lf(rendered));
        }

        // 3. Leaf SR Linux configs
        let leaf_tpl = self.env.get_template("srlinux/leaf.cfg.j2")?;
        for node in &topo.leafs {
            let rendered = leaf_tpl.render(context!(topo => topo, node => node))?;
            files.insert(format!("configs/{}.cfg", node.name), normalize_lf(rendered));
        }

        // 4. Linux host setup scripts (LF line endings are critical for Containerlab Linux shells!)
        let host_tpl = self.env.get_template("host/setup.sh.j2")?;
        for host in &topo.hosts {
            let rendered = host_tpl.render(context!(topo => topo, host => host))?;
            files.insert(format!("hosts/{}.sh", host.name), normalize_lf(rendered));
        }

        // 5. Compiled Fabric IR snapshot (used by verifier & drift checker)
        let inventory_json = serde_json::to_string_pretty(topo)?;
        files.insert("inventory.json".to_string(), format!("{inventory_json}\n"));

        // 6. Compute deterministic SHA-256 checksums
        let mut checksums = BTreeMap::new();
        for (rel, content) in &files {
            checksums.insert(rel.clone(), sha256_hex(content.as_bytes()));
        }

        let manifest = ChecksumManifest {
            lab_name: topo.lab_name.clone(),
            site_slug: topo.site_slug.clone(),
            files: checksums.clone(),
        };
        files.insert(
            "checksums.json".to_string(),
            format!("{}\n", serde_json::to_string_pretty(&manifest)?),
        );

        Ok(RenderedBundle { files, checksums })
    }

    /// Writes a rendered bundle to `out_dir`, creating parent directories automatically.
    pub fn write_bundle(
        bundle: &RenderedBundle,
        out_dir: impl AsRef<Path>,
    ) -> Result<usize, RenderError> {
        let root = out_dir.as_ref();
        for (rel, content) in &bundle.files {
            let target = root.join(rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|source| RenderError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            fs::write(&target, content).map_err(|source| RenderError::Io {
                path: target,
                source,
            })?;
        }
        Ok(bundle.files.len())
    }

    /// Computes unified diffs comparing `bundle` against existing files on disk in `out_dir`.
    pub fn diff_against_dir(
        bundle: &RenderedBundle,
        out_dir: impl AsRef<Path>,
    ) -> Result<Vec<FileDiff>, RenderError> {
        let root = out_dir.as_ref();
        let mut diffs = Vec::new();

        for (rel, new_content) in &bundle.files {
            let target = root.join(rel);
            if !target.exists() {
                diffs.push(FileDiff {
                    relative_path: rel.clone(),
                    status: DiffStatus::Added,
                    unified_diff: format!("+++ {rel} (new file, {} bytes)\n", new_content.len()),
                });
                continue;
            }
            let old_content = normalize_lf(fs::read_to_string(&target).map_err(|source| {
                RenderError::Io {
                    path: target,
                    source,
                }
            })?);

            if old_content == *new_content {
                diffs.push(FileDiff {
                    relative_path: rel.clone(),
                    status: DiffStatus::Unchanged,
                    unified_diff: String::new(),
                });
            } else {
                let diff = TextDiff::from_lines(&old_content, new_content);
                let mut out = String::new();
                for change in diff.iter_all_changes() {
                    let sign = match change.tag() {
                        ChangeTag::Delete => "-",
                        ChangeTag::Insert => "+",
                        ChangeTag::Equal => " ",
                    };
                    if change.tag() != ChangeTag::Equal {
                        out.push_str(sign);
                        out.push_str(change.as_str().unwrap_or_default());
                    }
                }
                diffs.push(FileDiff {
                    relative_path: rel.clone(),
                    status: DiffStatus::Modified,
                    unified_diff: out,
                });
            }
        }
        Ok(diffs)
    }
}

fn normalize_lf(input: String) -> String {
    input.replace("\r\n", "\n")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fabric_model::*;
    use std::path::PathBuf;

    fn workspace_templates_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("templates")
    }

    fn fixture_topology() -> FabricTopology {
        FabricTopology {
            lab_name: "dc-fabric".into(),
            site_name: "DC-West-01".into(),
            site_slug: "dc-west-01".into(),
            overlay_asn: 65000,
            anycast_gw_mac: "00:00:5e:00:01:01".into(),
            mgmt_subnet: "172.20.20.0/24".into(),
            loopback_supernet: "10.0.0.0/24".into(),
            srlinux_image: "ghcr.io/nokia/srlinux:24.10.1".into(),
            host_image: "ghcr.io/srl-labs/network-multitool:latest".into(),
            spines: vec![SwitchNode {
                name: "spine-01".into(),
                role: SwitchRole::Spine,
                clab_type: "ixrd3l".into(),
                image: "ghcr.io/nokia/srlinux:24.10.1".into(),
                asn: 65100,
                router_id: "10.0.0.1".into(),
                system0_ip: "10.0.0.1/32".into(),
                mgmt_ip: "172.20.20.11".into(),
                mgmt_cidr: "172.20.20.11/24".into(),
                jsonrpc_port: 18001,
                underlay_peers: vec![UnderlayPeer {
                    local_interface: "ethernet-1/1".into(),
                    local_ip_cidr: "172.16.1.0/31".into(),
                    peer_name: "leaf-01".into(),
                    peer_interface: "ethernet-1/1".into(),
                    peer_ip: "172.16.1.1".into(),
                    peer_ip_cidr: "172.16.1.1/31".into(),
                    peer_asn: 65201,
                }],
                overlay_peers: vec![OverlayPeer {
                    peer_name: "leaf-01".into(),
                    peer_router_id: "10.0.0.11".into(),
                    peer_asn: 65000,
                }],
                access_ports: vec![],
            }],
            leafs: vec![SwitchNode {
                name: "leaf-01".into(),
                role: SwitchRole::Leaf,
                clab_type: "ixrd2l".into(),
                image: "ghcr.io/nokia/srlinux:24.10.1".into(),
                asn: 65201,
                router_id: "10.0.0.11".into(),
                system0_ip: "10.0.0.11/32".into(),
                mgmt_ip: "172.20.20.21".into(),
                mgmt_cidr: "172.20.20.21/24".into(),
                jsonrpc_port: 18011,
                underlay_peers: vec![UnderlayPeer {
                    local_interface: "ethernet-1/1".into(),
                    local_ip_cidr: "172.16.1.1/31".into(),
                    peer_name: "spine-01".into(),
                    peer_interface: "ethernet-1/1".into(),
                    peer_ip: "172.16.1.0".into(),
                    peer_ip_cidr: "172.16.1.0/31".into(),
                    peer_asn: 65100,
                }],
                overlay_peers: vec![OverlayPeer {
                    peer_name: "spine-01".into(),
                    peer_router_id: "10.0.0.1".into(),
                    peer_asn: 65000,
                }],
                access_ports: vec![AccessPort {
                    interface: "ethernet-1/3".into(),
                    description: "to host-01:eth1".into(),
                    host_name: "host-01".into(),
                    vlan_vid: 10,
                    mac_vrf: "bd-vlan10".into(),
                }],
            }],
            hosts: vec![HostNode {
                name: "host-01".into(),
                image: "ghcr.io/srl-labs/network-multitool:latest".into(),
                mgmt_ip: "172.20.20.31".into(),
                mgmt_cidr: "172.20.20.31/24".into(),
                data_interface: "eth1".into(),
                data_ip_cidr: "10.10.10.11/24".into(),
                data_ip: "10.10.10.11".into(),
                gateway: "10.10.10.254".into(),
                vlan_vid: 10,
                tenant_vrf: "tenant-prod".into(),
                leaf_name: "leaf-01".into(),
                leaf_interface: "ethernet-1/3".into(),
            }],
            links: vec![
                TopologyLink {
                    endpoint_a_node: "spine-01".into(),
                    endpoint_a_clab_if: "e1-1".into(),
                    endpoint_b_node: "leaf-01".into(),
                    endpoint_b_clab_if: "e1-1".into(),
                },
                TopologyLink {
                    endpoint_a_node: "leaf-01".into(),
                    endpoint_a_clab_if: "e1-3".into(),
                    endpoint_b_node: "host-01".into(),
                    endpoint_b_clab_if: "eth1".into(),
                },
            ],
            tenants: vec![TenantVrf {
                name: "tenant-prod".into(),
                rd: "65000:50001".into(),
                route_target: "65000:50001".into(),
                l3_vni: 50001,
                mac_vrfs: vec![MacVrf {
                    name: "bd-vlan10".into(),
                    vlan_vid: 10,
                    vlan_name: "vlan-10".into(),
                    l2_vni: 10010,
                    evi: 10,
                    route_target: "65000:10".into(),
                    subnet: "10.10.10.0/24".into(),
                    anycast_gw_cidr: "10.10.10.254/24".into(),
                    anycast_gw_ip: "10.10.10.254".into(),
                }],
            }],
        }
    }

    #[test]
    fn renders_all_artifacts_with_expected_srl_evpn_directives() {
        let renderer = FabricRenderer::from_dir(workspace_templates_dir()).unwrap();
        let topo = fixture_topology();
        let bundle = renderer.render_bundle(&topo).unwrap();

        let clab = &bundle.files["topology.clab.yml"];
        assert!(clab.contains("name: dc-fabric"));
        assert!(clab.contains("127.0.0.1:18001:80"));
        assert!(clab.contains("[\"spine-01:e1-1\", \"leaf-01:e1-1\"]"));

        let spine = &bundle.files["configs/spine-01.cfg"];
        assert!(spine.contains("set / system lldp admin-state enable"));
        assert!(spine.contains("set / system lldp interface ethernet-1/1 admin-state enable"));
        assert!(spine.contains("route-reflector client true"));
        assert!(spine.contains("export-policy [ export-underlay ]"));
        assert!(spine.contains("neighbor 172.16.1.1 peer-as 65201"));

        let leaf = &bundle.files["configs/leaf-01.cfg"];
        assert!(leaf.contains("vxlan-interface 10 ingress vni 10010"));
        assert!(leaf.contains("vxlan-interface 50001 ingress vni 50001"));
        assert!(leaf.contains("network-instance tenant-prod type ip-vrf"));
        assert!(leaf.contains("network-instance bd-vlan10 type mac-vrf"));
        assert!(leaf.contains("network-instance bd-vlan10 interface ethernet-1/3.0"));
        assert!(leaf.contains("anycast-gw-mac 00:00:5e:00:01:01"));

        let host = &bundle.files["hosts/host-01.sh"];
        assert!(host.contains("ip addr add 10.10.10.11/24 dev eth1"));
        assert!(!host.contains('\r'));
    }

    #[test]
    fn diff_detects_unchanged_and_modified_files() {
        let renderer = FabricRenderer::from_dir(workspace_templates_dir()).unwrap();
        let topo = fixture_topology();
        let bundle = renderer.render_bundle(&topo).unwrap();

        let tmp = tempfile::tempdir().unwrap();
        FabricRenderer::write_bundle(&bundle, tmp.path()).unwrap();

        let diffs = FabricRenderer::diff_against_dir(&bundle, tmp.path()).unwrap();
        assert!(diffs.iter().all(|d| d.status == DiffStatus::Unchanged));

        // Mutate a file on disk to simulate drift
        fs::write(tmp.path().join("configs/leaf-01.cfg"), "# drifted\n").unwrap();
        let diffs2 = FabricRenderer::diff_against_dir(&bundle, tmp.path()).unwrap();
        let leaf_diff = diffs2
            .iter()
            .find(|d| d.relative_path == "configs/leaf-01.cfg")
            .unwrap();
        assert_eq!(leaf_diff.status, DiffStatus::Modified);
        assert!(leaf_diff.unified_diff.contains("-# drifted"));
    }
}
