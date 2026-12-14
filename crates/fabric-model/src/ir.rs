use serde::{Deserialize, Serialize};

/// Canonical Intermediate Representation (IR) compiled exclusively from NetBox SoT.
/// Consumed by MiniJinja templates, SR Linux push engine, and automated verifier.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FabricTopology {
    pub lab_name: String,
    pub site_name: String,
    pub site_slug: String,
    pub overlay_asn: u32,
    pub anycast_gw_mac: String,
    pub mgmt_subnet: String,
    pub loopback_supernet: String,
    pub srlinux_image: String,
    pub host_image: String,
    pub spines: Vec<SwitchNode>,
    pub leafs: Vec<SwitchNode>,
    pub hosts: Vec<HostNode>,
    pub links: Vec<TopologyLink>,
    pub tenants: Vec<TenantVrf>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SwitchRole {
    Spine,
    Leaf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SwitchNode {
    pub name: String,
    pub role: SwitchRole,
    pub clab_type: String,
    pub image: String,
    pub asn: u32,
    /// Host IP without prefix length (e.g. `10.0.0.1`)
    pub router_id: String,
    /// Full CIDR on `system0.0` (e.g. `10.0.0.1/32`)
    pub system0_ip: String,
    /// Containerlab static management IP without prefix (e.g. `172.20.20.11`)
    pub mgmt_ip: String,
    /// Full CIDR management IP (e.g. `172.20.20.11/24`)
    pub mgmt_cidr: String,
    /// Localhost port mapped to container HTTP JSON-RPC port 80
    pub jsonrpc_port: u16,
    pub underlay_peers: Vec<UnderlayPeer>,
    pub overlay_peers: Vec<OverlayPeer>,
    pub access_ports: Vec<AccessPort>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnderlayPeer {
    pub local_interface: String,
    pub local_ip_cidr: String,
    pub peer_name: String,
    pub peer_interface: String,
    /// Peer IP without prefix length (for BGP `neighbor <ip>`)
    pub peer_ip: String,
    pub peer_ip_cidr: String,
    pub peer_asn: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OverlayPeer {
    pub peer_name: String,
    /// Peer `system0` router-ID IP without prefix length
    pub peer_router_id: String,
    pub peer_asn: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccessPort {
    pub interface: String,
    pub description: String,
    pub host_name: String,
    pub vlan_vid: u16,
    pub mac_vrf: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostNode {
    pub name: String,
    pub image: String,
    pub mgmt_ip: String,
    pub mgmt_cidr: String,
    pub data_interface: String,
    pub data_ip_cidr: String,
    /// Host IP without prefix length (used by verifier ping matrix)
    pub data_ip: String,
    pub gateway: String,
    pub vlan_vid: u16,
    pub tenant_vrf: String,
    pub leaf_name: String,
    pub leaf_interface: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TopologyLink {
    pub endpoint_a_node: String,
    pub endpoint_a_clab_if: String,
    pub endpoint_b_node: String,
    pub endpoint_b_clab_if: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TenantVrf {
    pub name: String,
    pub rd: String,
    pub route_target: String,
    pub l3_vni: u32,
    pub mac_vrfs: Vec<MacVrf>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MacVrf {
    pub name: String,
    pub vlan_vid: u16,
    pub vlan_name: String,
    pub l2_vni: u32,
    pub evi: u32,
    pub route_target: String,
    pub subnet: String,
    /// Anycast gateway CIDR (e.g. `10.10.10.254/24`)
    pub anycast_gw_cidr: String,
    /// Anycast gateway IP without prefix (e.g. `10.10.10.254`)
    pub anycast_gw_ip: String,
}

impl FabricTopology {
    pub fn all_switches(&self) -> impl Iterator<Item = &SwitchNode> {
        self.spines.iter().chain(self.leafs.iter())
    }

    pub fn find_mac_vrf_by_vid(&self, vid: u16) -> Option<(&TenantVrf, &MacVrf)> {
        for tenant in &self.tenants {
            for mvrf in &tenant.mac_vrfs {
                if mvrf.vlan_vid == vid {
                    return Some((tenant, mvrf));
                }
            }
        }
        None
    }

    /// Returns the Containerlab container name prefix (`clab-<lab_name>-<node>`).
    pub fn container_name(&self, node: &str) -> String {
        format!("clab-{}-{}", self.lab_name, node)
    }
}

impl SwitchNode {
    /// Default JSON-RPC endpoint reachable via Containerlab localhost port-forwarding
    /// (works reliably on both WSL2 and Windows) or direct mgmt IP if `use_mgmt_ip` is true.
    pub fn jsonrpc_url(&self, use_mgmt_ip: bool) -> String {
        if use_mgmt_ip {
            format!("http://{}/jsonrpc", self.mgmt_ip)
        } else {
            format!("http://127.0.0.1:{}/jsonrpc", self.jsonrpc_port)
        }
    }
}

/// Converts Nokia SR Linux interface names (`ethernet-1/3`) to Containerlab veth endpoint names (`e1-3`).
/// Passes through Linux interface names (`eth1`) untouched.
pub fn srl_interface_to_clab(name: &str) -> String {
    if let Some(rest) = name.strip_prefix("ethernet-") {
        format!("e{}", rest.replace('/', "-"))
    } else {
        name.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_srl_interfaces_to_clab_format() {
        assert_eq!(srl_interface_to_clab("ethernet-1/1"), "e1-1");
        assert_eq!(srl_interface_to_clab("ethernet-1/12"), "e1-12");
        assert_eq!(srl_interface_to_clab("eth1"), "eth1");
    }
}
