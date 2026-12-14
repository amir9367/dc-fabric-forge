use serde::{Deserialize, Serialize};
use std::path::Path;

/// Declarative bootstrap intent read ONLY by `fabric-forge seed` to populate NetBox.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricIntent {
    pub lab_name: String,
    pub site: SiteIntent,
    pub fabric: FabricGlobalIntent,
    pub spines: Vec<SwitchIntent>,
    pub leafs: Vec<SwitchIntent>,
    pub tenants: Vec<TenantIntent>,
    pub hosts: Vec<HostIntent>,
    pub fabric_links: Vec<FabricLinkIntent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteIntent {
    pub name: String,
    pub slug: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricGlobalIntent {
    pub overlay_asn: u32,
    pub anycast_gw_mac: String,
    pub mgmt_subnet: String,
    pub loopback_supernet: String,
    pub underlay_supernet: String,
    pub srlinux_image: String,
    pub host_image: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwitchIntent {
    pub name: String,
    pub model: String,
    pub asn: u32,
    pub system0_ip: String,
    pub mgmt_ip: String,
    pub jsonrpc_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TenantIntent {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub rd: String,
    pub route_target: String,
    pub l3_vni: u32,
    pub vlans: Vec<VlanIntent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VlanIntent {
    pub vid: u16,
    pub name: String,
    pub mac_vrf: String,
    pub l2_vni: u32,
    pub evi: u32,
    pub route_target: String,
    pub subnet: String,
    pub anycast_gw: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostIntent {
    pub name: String,
    pub mgmt_ip: String,
    pub data_interface: String,
    pub data_ip: String,
    pub gateway: String,
    pub vlan_vid: u16,
    pub leaf: String,
    pub leaf_interface: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FabricLinkIntent {
    pub spine: String,
    pub spine_interface: String,
    pub spine_ip: String,
    pub leaf: String,
    pub leaf_interface: String,
    pub leaf_ip: String,
}

impl FabricIntent {
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, IntentLoadError> {
        let raw = std::fs::read_to_string(path.as_ref()).map_err(IntentLoadError::Io)?;
        serde_yaml::from_str(&raw).map_err(IntentLoadError::Yaml)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum IntentLoadError {
    #[error("failed to read intent file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse intent YAML: {0}")]
    Yaml(#[from] serde_yaml::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn parses_workspace_fabric_intent_yaml() {
        let intent_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("intent")
            .join("fabric.yaml");
        let intent = FabricIntent::from_file(&intent_path).expect("intent/fabric.yaml must parse");
        assert_eq!(intent.spines.len(), 2);
        assert_eq!(intent.leafs.len(), 4);
        assert_eq!(intent.hosts.len(), 6);
        assert_eq!(intent.fabric_links.len(), 8);
        assert_eq!(intent.tenants.len(), 2);
        assert_eq!(intent.tenants[0].vlans.len(), 2);
        assert_eq!(intent.tenants[1].vlans.len(), 1);
    }
}
