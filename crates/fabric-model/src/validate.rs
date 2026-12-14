use crate::ir::FabricTopology;
use ipnet::Ipv4Net;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    #[error("fabric must contain at least one spine switch")]
    NoSpines,
    #[error("fabric must contain at least one leaf switch")]
    NoLeafs,
    #[error("duplicate router-id '{router_id}' shared by '{first}' and '{second}'")]
    DuplicateRouterId {
        router_id: String,
        first: String,
        second: String,
    },
    #[error("duplicate management IP '{mgmt_ip}' shared by '{first}' and '{second}'")]
    DuplicateMgmtIp {
        mgmt_ip: String,
        first: String,
        second: String,
    },
    #[error("duplicate JSON-RPC port {port} shared by '{first}' and '{second}'")]
    DuplicateJsonRpcPort {
        port: u16,
        first: String,
        second: String,
    },
    #[error("invalid IPv4 CIDR '{cidr}' on {context}: {reason}")]
    InvalidCidr {
        context: String,
        cidr: String,
        reason: String,
    },
    #[error("underlay link {node}:{intf} ({local_cidr}) <-> {peer}:{peer_intf} ({peer_cidr}) is not a valid /31 pair")]
    InvalidUnderlayPair {
        node: String,
        intf: String,
        local_cidr: String,
        peer: String,
        peer_intf: String,
        peer_cidr: String,
    },
    #[error("leaf '{leaf}' is missing underlay uplink to spine '{spine}'")]
    MissingSpineUplink { leaf: String, spine: String },
    #[error("duplicate VNI {vni} found in '{first}' and '{second}'")]
    DuplicateVni {
        vni: u32,
        first: String,
        second: String,
    },
    #[error("duplicate VLAN ID {vid} found in '{first}' and '{second}'")]
    DuplicateVlan {
        vid: u16,
        first: String,
        second: String,
    },
    #[error("access port {leaf}:{intf} references unknown VLAN {vid}")]
    OrphanedAccessVlan { leaf: String, intf: String, vid: u16 },
    #[error("host '{host}' references unknown VLAN {vid}")]
    OrphanedHostVlan { host: String, vid: u16 },
    #[error("ASN {asn} on '{context}' is outside RFC 6996 private ASN ranges (64512..=65534 or 4200000000..=4294967294)")]
    NonPrivateAsn { context: String, asn: u32 },
    #[error("VNI {vni} on '{context}' is outside valid 24-bit VXLAN range (1..=16777215)")]
    InvalidVniRange { context: String, vni: u32 },
    #[error("invalid anycast gateway MAC address '{mac}': expected colon-separated 6-octet unicast MAC")]
    InvalidAnycastMac { mac: String },
    #[error("overlapping tenant subnets within VRF '{vrf}': '{first}' ({first_cidr}) overlaps '{second}' ({second_cidr})")]
    OverlappingTenantSubnet {
        vrf: String,
        first: String,
        first_cidr: String,
        second: String,
        second_cidr: String,
    },
}

#[derive(Debug, Default)]
pub struct ValidationReport {
    pub errors: Vec<ValidationError>,
}

impl ValidationReport {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Validates structural, addressing, underlay BGP, and EVPN-VXLAN invariants on a compiled topology.
pub fn validate_topology(topo: &FabricTopology) -> ValidationReport {
    let mut errors = Vec::new();

    if topo.spines.is_empty() {
        errors.push(ValidationError::NoSpines);
    }
    if topo.leafs.is_empty() {
        errors.push(ValidationError::NoLeafs);
    }

    // 0. Global fabric policy checks (private overlay ASN & unicast Anycast GW MAC)
    if !is_private_asn(topo.overlay_asn) {
        errors.push(ValidationError::NonPrivateAsn {
            context: "fabric.overlay_asn".into(),
            asn: topo.overlay_asn,
        });
    }
    if !is_valid_unicast_mac(&topo.anycast_gw_mac) {
        errors.push(ValidationError::InvalidAnycastMac {
            mac: topo.anycast_gw_mac.clone(),
        });
    }

    // 1. Check unique router IDs, management IPs, and JSON-RPC ports
    let mut router_ids: HashMap<&str, &str> = HashMap::new();
    let mut mgmt_ips: HashMap<&str, &str> = HashMap::new();
    let mut jsonrpc_ports: HashMap<u16, &str> = HashMap::new();

    for sw in topo.all_switches() {
        if !is_private_asn(sw.asn) {
            errors.push(ValidationError::NonPrivateAsn {
                context: sw.name.clone(),
                asn: sw.asn,
            });
        }
        if let Err(e) = sw.system0_ip.parse::<Ipv4Net>() {
            errors.push(ValidationError::InvalidCidr {
                context: format!("{}:system0", sw.name),
                cidr: sw.system0_ip.clone(),
                reason: e.to_string(),
            });
        }
        if let Some(prev) = router_ids.insert(&sw.router_id, &sw.name) {
            errors.push(ValidationError::DuplicateRouterId {
                router_id: sw.router_id.clone(),
                first: prev.to_string(),
                second: sw.name.clone(),
            });
        }
        if let Some(prev) = mgmt_ips.insert(&sw.mgmt_ip, &sw.name) {
            errors.push(ValidationError::DuplicateMgmtIp {
                mgmt_ip: sw.mgmt_ip.clone(),
                first: prev.to_string(),
                second: sw.name.clone(),
            });
        }
        if let Some(prev) = jsonrpc_ports.insert(sw.jsonrpc_port, &sw.name) {
            errors.push(ValidationError::DuplicateJsonRpcPort {
                port: sw.jsonrpc_port,
                first: prev.to_string(),
                second: sw.name.clone(),
            });
        }

        // Validate /31 underlay peers
        for peer in &sw.underlay_peers {
            let local_net = peer.local_ip_cidr.parse::<Ipv4Net>();
            let peer_net = peer.peer_ip_cidr.parse::<Ipv4Net>();
            match (local_net, peer_net) {
                (Ok(l), Ok(p)) => {
                    if l.prefix_len() != 31
                        || p.prefix_len() != 31
                        || l.network() != p.network()
                        || l.addr() == p.addr()
                    {
                        errors.push(ValidationError::InvalidUnderlayPair {
                            node: sw.name.clone(),
                            intf: peer.local_interface.clone(),
                            local_cidr: peer.local_ip_cidr.clone(),
                            peer: peer.peer_name.clone(),
                            peer_intf: peer.peer_interface.clone(),
                            peer_cidr: peer.peer_ip_cidr.clone(),
                        });
                    }
                }
                _ => {
                    errors.push(ValidationError::InvalidUnderlayPair {
                        node: sw.name.clone(),
                        intf: peer.local_interface.clone(),
                        local_cidr: peer.local_ip_cidr.clone(),
                        peer: peer.peer_name.clone(),
                        peer_intf: peer.peer_interface.clone(),
                        peer_cidr: peer.peer_ip_cidr.clone(),
                    });
                }
            }
        }
    }

    for host in &topo.hosts {
        if let Some(prev) = mgmt_ips.insert(&host.mgmt_ip, &host.name) {
            errors.push(ValidationError::DuplicateMgmtIp {
                mgmt_ip: host.mgmt_ip.clone(),
                first: prev.to_string(),
                second: host.name.clone(),
            });
        }
    }

    // 2. Check full bipartite Spine-Leaf connectivity
    let spine_names: Vec<&str> = topo.spines.iter().map(|s| s.name.as_str()).collect();
    for leaf in &topo.leafs {
        let connected: HashSet<&str> = leaf
            .underlay_peers
            .iter()
            .map(|p| p.peer_name.as_str())
            .collect();
        for spine in &spine_names {
            if !connected.contains(spine) {
                errors.push(ValidationError::MissingSpineUplink {
                    leaf: leaf.name.clone(),
                    spine: (*spine).to_string(),
                });
            }
        }
    }

    // 3. Check unique VNIs & VLAN IDs
    let mut vnis: HashMap<u32, String> = HashMap::new();
    let mut vlans: HashMap<u16, String> = HashMap::new();
    for tenant in &topo.tenants {
        if tenant.l3_vni == 0 || tenant.l3_vni > 16_777_215 {
            errors.push(ValidationError::InvalidVniRange {
                context: format!("ip-vrf:{}", tenant.name),
                vni: tenant.l3_vni,
            });
        }
        if let Some(prev) = vnis.insert(tenant.l3_vni, format!("ip-vrf:{}", tenant.name)) {
            errors.push(ValidationError::DuplicateVni {
                vni: tenant.l3_vni,
                first: prev,
                second: format!("ip-vrf:{}", tenant.name),
            });
        }
        let mut parsed_subnets: Vec<(&str, Ipv4Net)> = Vec::new();
        for mvrf in &tenant.mac_vrfs {
            if mvrf.l2_vni == 0 || mvrf.l2_vni > 16_777_215 {
                errors.push(ValidationError::InvalidVniRange {
                    context: format!("mac-vrf:{}", mvrf.name),
                    vni: mvrf.l2_vni,
                });
            }
            if let Some(prev) = vnis.insert(mvrf.l2_vni, format!("mac-vrf:{}", mvrf.name)) {
                errors.push(ValidationError::DuplicateVni {
                    vni: mvrf.l2_vni,
                    first: prev,
                    second: format!("mac-vrf:{}", mvrf.name),
                });
            }
            if let Some(prev) = vlans.insert(mvrf.vlan_vid, mvrf.name.clone()) {
                errors.push(ValidationError::DuplicateVlan {
                    vid: mvrf.vlan_vid,
                    first: prev,
                    second: mvrf.name.clone(),
                });
            }
            if let Ok(net) = mvrf.subnet.parse::<Ipv4Net>() {
                for (prev_name, prev_net) in &parsed_subnets {
                    if prev_net.contains(&net) || net.contains(prev_net) {
                        errors.push(ValidationError::OverlappingTenantSubnet {
                            vrf: tenant.name.clone(),
                            first: (*prev_name).to_string(),
                            first_cidr: prev_net.to_string(),
                            second: mvrf.name.clone(),
                            second_cidr: net.to_string(),
                        });
                    }
                }
                parsed_subnets.push((&mvrf.name, net));
            }
            if let Err(e) = mvrf.anycast_gw_cidr.parse::<Ipv4Net>() {
                errors.push(ValidationError::InvalidCidr {
                    context: format!("mac-vrf:{} anycast_gw", mvrf.name),
                    cidr: mvrf.anycast_gw_cidr.clone(),
                    reason: e.to_string(),
                });
            }
        }
    }

    // 4. Verify all access ports & hosts map to defined VLANs
    for leaf in &topo.leafs {
        for ap in &leaf.access_ports {
            if !vlans.contains_key(&ap.vlan_vid) {
                errors.push(ValidationError::OrphanedAccessVlan {
                    leaf: leaf.name.clone(),
                    intf: ap.interface.clone(),
                    vid: ap.vlan_vid,
                });
            }
        }
    }
    for host in &topo.hosts {
        if !vlans.contains_key(&host.vlan_vid) {
            errors.push(ValidationError::OrphanedHostVlan {
                host: host.name.clone(),
                vid: host.vlan_vid,
            });
        }
    }

    ValidationReport { errors }
}

fn is_private_asn(asn: u32) -> bool {
    (64512..=65534).contains(&asn) || (4_200_000_000..=4_294_967_294).contains(&asn)
}

fn is_valid_unicast_mac(mac: &str) -> bool {
    let parts: Vec<&str> = mac.split(':').collect();
    if parts.len() != 6 {
        return false;
    }
    let mut octets = [0u8; 6];
    for (i, part) in parts.iter().enumerate() {
        if part.len() != 2 {
            return false;
        }
        let Ok(byte) = u8::from_str_radix(part, 16) else {
            return false;
        };
        octets[i] = byte;
    }
    // Reject multicast (LSB of first octet == 1) and all-zero MACs
    (octets[0] & 0x01) == 0 && octets.iter().any(|&b| b != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::*;

    fn sample_valid_topology() -> FabricTopology {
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
                    description: "host-01:eth1".into(),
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
            links: vec![],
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
    fn valid_topology_passes() {
        let topo = sample_valid_topology();
        let report = validate_topology(&topo);
        assert!(report.is_ok(), "unexpected errors: {:?}", report.errors);
    }

    #[test]
    fn detects_duplicate_router_id_and_bad_underlay_pair() {
        let mut topo = sample_valid_topology();
        topo.leafs[0].router_id = "10.0.0.1".into();
        topo.leafs[0].underlay_peers[0].peer_ip_cidr = "172.16.9.0/31".into();
        let report = validate_topology(&topo);
        assert!(!report.is_ok());
        assert!(report
            .errors
            .iter()
            .any(|e| matches!(e, ValidationError::DuplicateRouterId { .. })));
        assert!(report
            .errors
            .iter()
            .any(|e| matches!(e, ValidationError::InvalidUnderlayPair { .. })));
    }

    #[test]
    fn detects_orphaned_vlan_and_duplicate_vni() {
        let mut topo = sample_valid_topology();
        topo.hosts[0].vlan_vid = 99;
        topo.tenants[0].mac_vrfs[0].l2_vni = 50001; // collides with l3_vni
        let report = validate_topology(&topo);
        assert!(report
            .errors
            .iter()
            .any(|e| matches!(e, ValidationError::OrphanedHostVlan { vid: 99, .. })));
        assert!(report
            .errors
            .iter()
            .any(|e| matches!(e, ValidationError::DuplicateVni { vni: 50001, .. })));
    }

    #[test]
    fn detects_non_private_asn_invalid_mac_and_vni_overflow() {
        let mut topo = sample_valid_topology();
        topo.spines[0].asn = 15169; // public ASN
        topo.anycast_gw_mac = "01:00:5e:00:01:01".into(); // multicast MAC
        topo.tenants[0].l3_vni = 20_000_000; // > 24-bit VXLAN limit
        let report = validate_topology(&topo);
        assert!(report
            .errors
            .iter()
            .any(|e| matches!(e, ValidationError::NonPrivateAsn { asn: 15169, .. })));
        assert!(report
            .errors
            .iter()
            .any(|e| matches!(e, ValidationError::InvalidAnycastMac { .. })));
        assert!(report
            .errors
            .iter()
            .any(|e| matches!(e, ValidationError::InvalidVniRange { vni: 20_000_000, .. })));
    }

    #[test]
    fn detects_overlapping_tenant_subnets() {
        let mut topo = sample_valid_topology();
        topo.tenants[0].mac_vrfs.push(MacVrf {
            name: "bd-vlan11".into(),
            vlan_vid: 11,
            vlan_name: "vlan-11".into(),
            l2_vni: 10011,
            evi: 11,
            route_target: "65000:11".into(),
            subnet: "10.10.10.128/25".into(), // overlaps 10.10.10.0/24
            anycast_gw_cidr: "10.10.10.254/25".into(),
            anycast_gw_ip: "10.10.10.254".into(),
        });
        let report = validate_topology(&topo);
        assert!(report
            .errors
            .iter()
            .any(|e| matches!(e, ValidationError::OverlappingTenantSubnet { .. })));
    }
}
