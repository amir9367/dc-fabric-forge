use crate::client::{NetBoxClient, NetBoxError};
use crate::dto::*;
use fabric_model::{
    srl_interface_to_clab, validate_topology, AccessPort, FabricTopology, HostNode, MacVrf,
    OverlayPeer, SwitchNode, SwitchRole, TenantVrf, TopologyLink, UnderlayPeer,
};
use std::collections::{BTreeMap, HashMap};
use tracing::info;

/// Compiles the entire `FabricTopology` Intermediate Representation EXCLUSIVELY from NetBox 4.x REST APIs.
/// Never reads local intent YAML files — enforcing strict Source-of-Truth separation.
pub async fn compile_from_netbox(
    client: &NetBoxClient,
    site_slug: &str,
) -> Result<FabricTopology, NetBoxError> {
    info!("Compiling Fabric IR from NetBox site '{}'...", site_slug);

    // 1. Fetch site & fabric-wide parameters
    let sites: Vec<SiteDto> = client
        .get_all("/api/dcim/sites/", &[("slug", site_slug.to_string())])
        .await?;
    let site = sites
        .into_iter()
        .next()
        .ok_or_else(|| NetBoxError::Data(format!("site '{site_slug}' not found in NetBox")))?;

    let lab_name = cf_str(&site.custom_fields, "lab_name").unwrap_or_else(|| "dc-fabric".into());
    let overlay_asn = cf_u64(&site.custom_fields, "overlay_asn").unwrap_or(65000) as u32;
    let anycast_gw_mac =
        cf_str(&site.custom_fields, "anycast_gw_mac").unwrap_or_else(|| "00:00:5e:00:01:01".into());
    let mgmt_subnet =
        cf_str(&site.custom_fields, "mgmt_subnet").unwrap_or_else(|| "172.20.20.0/24".into());
    let loopback_supernet =
        cf_str(&site.custom_fields, "loopback_supernet").unwrap_or_else(|| "10.0.0.0/24".into());
    let srlinux_image = cf_str(&site.custom_fields, "srlinux_image")
        .unwrap_or_else(|| "ghcr.io/nokia/srlinux:24.10.1".into());
    let host_image = cf_str(&site.custom_fields, "host_image")
        .unwrap_or_else(|| "ghcr.io/srl-labs/network-multitool:latest".into());

    // 2. Fetch DCIM, IPAM, and VPN resources concurrently
    let site_filter = vec![("site", site_slug.to_string())];
    let (devices, interfaces, ips, cables, vrfs, vlans, prefixes, l2vpns, l2vpn_terms) = tokio::try_join!(
        client.get_all::<DeviceDto>("/api/dcim/devices/", &site_filter),
        client.get_all::<InterfaceDto>("/api/dcim/interfaces/", &[]),
        client.get_all::<IpAddressDto>("/api/ipam/ip-addresses/", &[]),
        client.get_all::<CableDto>("/api/dcim/cables/", &[]),
        client.get_all::<VrfDto>("/api/ipam/vrfs/", &[]),
        client.get_all::<VlanDto>("/api/ipam/vlans/", &site_filter),
        client.get_all::<PrefixDto>("/api/ipam/prefixes/", &[]),
        client.get_all::<L2VpnDto>("/api/vpn/l2vpns/", &[]),
        client.get_all::<L2VpnTerminationDto>("/api/vpn/l2vpn-terminations/", &[]),
    )?;

    // Index devices, interfaces, and interface IPs
    let device_by_id: HashMap<u64, &DeviceDto> = devices.iter().map(|d| (d.id, d)).collect();
    let intf_by_id: HashMap<u64, &InterfaceDto> = interfaces
        .iter()
        .filter(|i| device_by_id.contains_key(&i.device.id))
        .map(|i| (i.id, i))
        .collect();

    let mut ip_by_intf_id: HashMap<u64, String> = HashMap::new();
    for ip in &ips {
        if ip.assigned_object_type.as_deref() == Some("dcim.interface") {
            if let Some(oid) = ip.assigned_object_id {
                ip_by_intf_id.insert(oid, ip.address.clone());
            }
        }
    }

    // 3. Compile Tenants (VRFs + VLANs + Prefixes + L2VPN VNIs)
    let l2vpn_by_id: HashMap<u64, &L2VpnDto> = l2vpns.iter().map(|v| (v.id, v)).collect();
    let mut l2vpn_by_vlan_id: HashMap<u64, &L2VpnDto> = HashMap::new();
    for term in &l2vpn_terms {
        if term.assigned_object_type == "ipam.vlan" {
            if let Some(vpn) = l2vpn_by_id.get(&term.l2vpn.id) {
                l2vpn_by_vlan_id.insert(term.assigned_object_id, *vpn);
            }
        }
    }

    let mut prefix_by_vlan_id: HashMap<u64, &PrefixDto> = HashMap::new();
    for p in &prefixes {
        if let Some(v) = &p.vlan {
            prefix_by_vlan_id.insert(v.id, p);
        }
    }

    let mut tenants_by_name: BTreeMap<String, TenantVrf> = BTreeMap::new();
    for vrf in &vrfs {
        let Some(l3_vni) = cf_u64(&vrf.custom_fields, "l3_vni") else {
            continue;
        };
        let rd = vrf.rd.clone().unwrap_or_else(|| format!("{overlay_asn}:{l3_vni}"));
        let rt = vrf
            .export_targets
            .first()
            .map(|t| t.name.clone())
            .unwrap_or_else(|| rd.clone());
        tenants_by_name.insert(
            vrf.name.clone(),
            TenantVrf {
                name: vrf.name.clone(),
                rd,
                route_target: rt,
                l3_vni: l3_vni as u32,
                mac_vrfs: Vec::new(),
            },
        );
    }

    let mut vlan_to_mac_vrf: HashMap<u16, (String, String)> = HashMap::new();
    let mut sorted_vlans = vlans.clone();
    sorted_vlans.sort_by_key(|v| v.vid);

    for vlan in &sorted_vlans {
        let Some(tenant_name) = cf_str(&vlan.custom_fields, "tenant_vrf") else {
            continue;
        };
        let l2vpn = l2vpn_by_vlan_id.get(&vlan.id).ok_or_else(|| {
            NetBoxError::Data(format!(
                "VLAN {} ({}) has no L2VPN VXLAN termination in NetBox",
                vlan.vid, vlan.name
            ))
        })?;
        let l2_vni = l2vpn.identifier.ok_or_else(|| {
            NetBoxError::Data(format!("L2VPN '{}' is missing VNI identifier", l2vpn.name))
        })? as u32;
        let mac_vrf_name = cf_str(&vlan.custom_fields, "mac_vrf")
            .unwrap_or_else(|| format!("bd-vlan{}", vlan.vid));
        let evi = cf_u64(&vlan.custom_fields, "evi").unwrap_or(vlan.vid as u64) as u32;
        let rt = cf_str(&vlan.custom_fields, "evpn_rt")
            .or_else(|| l2vpn.export_targets.first().map(|t| t.name.clone()))
            .unwrap_or_else(|| format!("{overlay_asn}:{evi}"));
        let anycast_gw_cidr = cf_str(&vlan.custom_fields, "anycast_gw").ok_or_else(|| {
            NetBoxError::Data(format!(
                "VLAN {} is missing 'anycast_gw' custom field",
                vlan.vid
            ))
        })?;
        let anycast_gw_ip = strip_prefix(&anycast_gw_cidr);
        let subnet = prefix_by_vlan_id
            .get(&vlan.id)
            .map(|p| p.prefix.clone())
            .unwrap_or_else(|| anycast_gw_cidr.clone());

        let tenant = tenants_by_name.get_mut(&tenant_name).ok_or_else(|| {
            NetBoxError::Data(format!(
                "VLAN {} references unknown VRF '{}'",
                vlan.vid, tenant_name
            ))
        })?;
        tenant.mac_vrfs.push(MacVrf {
            name: mac_vrf_name.clone(),
            vlan_vid: vlan.vid,
            vlan_name: vlan.name.clone(),
            l2_vni,
            evi,
            route_target: rt,
            subnet,
            anycast_gw_cidr,
            anycast_gw_ip,
        });
        vlan_to_mac_vrf.insert(vlan.vid, (tenant_name, mac_vrf_name));
    }

    // 4. Build initial SwitchNode & HostNode maps
    let mut spines_map: BTreeMap<String, SwitchNode> = BTreeMap::new();
    let mut leafs_map: BTreeMap<String, SwitchNode> = BTreeMap::new();
    let mut host_devices: BTreeMap<String, &DeviceDto> = BTreeMap::new();

    for dev in &devices {
        match dev.role.slug.as_str() {
            "spine" | "leaf" => {
                let role = if dev.role.slug == "spine" {
                    SwitchRole::Spine
                } else {
                    SwitchRole::Leaf
                };
                let asn = cf_u64(&dev.custom_fields, "bgp_asn").ok_or_else(|| {
                    NetBoxError::Data(format!("switch '{}' missing custom field 'bgp_asn'", dev.name))
                })? as u32;
                let clab_type = cf_str(&dev.custom_fields, "clab_type").unwrap_or_else(|| {
                    if role == SwitchRole::Spine {
                        "ixrd3l".into()
                    } else {
                        "ixrd2l".into()
                    }
                });
                let image = cf_str(&dev.custom_fields, "clab_image")
                    .unwrap_or_else(|| srlinux_image.clone());
                let jsonrpc_port = cf_u64(&dev.custom_fields, "jsonrpc_port").ok_or_else(|| {
                    NetBoxError::Data(format!(
                        "switch '{}' missing custom field 'jsonrpc_port'",
                        dev.name
                    ))
                })? as u16;
                let mgmt_cidr = dev
                    .primary_ip4
                    .as_ref()
                    .map(|ip| ip.address.clone())
                    .ok_or_else(|| {
                        NetBoxError::Data(format!("switch '{}' has no primary_ip4", dev.name))
                    })?;

                let sys_intf = interfaces
                    .iter()
                    .find(|i| i.device.id == dev.id && i.name == "system0")
                    .ok_or_else(|| {
                        NetBoxError::Data(format!("switch '{}' missing 'system0' interface", dev.name))
                    })?;
                let system0_ip = ip_by_intf_id.get(&sys_intf.id).cloned().ok_or_else(|| {
                    NetBoxError::Data(format!("switch '{}' missing IP on system0", dev.name))
                })?;

                let node = SwitchNode {
                    name: dev.name.clone(),
                    role,
                    clab_type,
                    image,
                    asn,
                    router_id: strip_prefix(&system0_ip),
                    system0_ip,
                    mgmt_ip: strip_prefix(&mgmt_cidr),
                    mgmt_cidr,
                    jsonrpc_port,
                    underlay_peers: Vec::new(),
                    overlay_peers: Vec::new(),
                    access_ports: Vec::new(),
                };
                if role == SwitchRole::Spine {
                    spines_map.insert(dev.name.clone(), node);
                } else {
                    leafs_map.insert(dev.name.clone(), node);
                }
            }
            "host" => {
                host_devices.insert(dev.name.clone(), dev);
            }
            _ => {}
        }
    }

    // 5. Walk NetBox Cables to derive BGP Underlay Peers, Host Access Ports, and Containerlab Links
    let mut links: Vec<TopologyLink> = Vec::new();
    let mut hosts_map: BTreeMap<String, HostNode> = BTreeMap::new();

    for cable in &cables {
        let Some(term_a) = cable
            .a_terminations
            .iter()
            .find(|t| t.object_type == "dcim.interface")
        else {
            continue;
        };
        let Some(term_b) = cable
            .b_terminations
            .iter()
            .find(|t| t.object_type == "dcim.interface")
        else {
            continue;
        };
        let (Some(if_a), Some(if_b)) = (
            intf_by_id.get(&term_a.object_id),
            intf_by_id.get(&term_b.object_id),
        ) else {
            continue;
        };
        let (Some(dev_a), Some(dev_b)) = (
            device_by_id.get(&if_a.device.id),
            device_by_id.get(&if_b.device.id),
        ) else {
            continue;
        };

        // Add deterministic Containerlab link
        links.push(TopologyLink {
            endpoint_a_node: dev_a.name.clone(),
            endpoint_a_clab_if: srl_interface_to_clab(&if_a.name),
            endpoint_b_node: dev_b.name.clone(),
            endpoint_b_clab_if: srl_interface_to_clab(&if_b.name),
        });

        let roles = (dev_a.role.slug.as_str(), dev_b.role.slug.as_str());
        match roles {
            ("spine", "leaf") | ("leaf", "spine") => {
                let (spine_dev, spine_if, leaf_dev, leaf_if) = if roles.0 == "spine" {
                    (*dev_a, *if_a, *dev_b, *if_b)
                } else {
                    (*dev_b, *if_b, *dev_a, *if_a)
                };
                let spine_ip_cidr = ip_by_intf_id.get(&spine_if.id).cloned().ok_or_else(|| {
                    NetBoxError::Data(format!(
                        "missing IP on underlay interface {}:{}",
                        spine_dev.name, spine_if.name
                    ))
                })?;
                let leaf_ip_cidr = ip_by_intf_id.get(&leaf_if.id).cloned().ok_or_else(|| {
                    NetBoxError::Data(format!(
                        "missing IP on underlay interface {}:{}",
                        leaf_dev.name, leaf_if.name
                    ))
                })?;

                let spine_asn = spines_map[&spine_dev.name].asn;
                let leaf_asn = leafs_map[&leaf_dev.name].asn;

                spines_map
                    .get_mut(&spine_dev.name)
                    .unwrap()
                    .underlay_peers
                    .push(UnderlayPeer {
                        local_interface: spine_if.name.clone(),
                        local_ip_cidr: spine_ip_cidr.clone(),
                        peer_name: leaf_dev.name.clone(),
                        peer_interface: leaf_if.name.clone(),
                        peer_ip: strip_prefix(&leaf_ip_cidr),
                        peer_ip_cidr: leaf_ip_cidr.clone(),
                        peer_asn: leaf_asn,
                    });

                leafs_map
                    .get_mut(&leaf_dev.name)
                    .unwrap()
                    .underlay_peers
                    .push(UnderlayPeer {
                        local_interface: leaf_if.name.clone(),
                        local_ip_cidr: leaf_ip_cidr,
                        peer_name: spine_dev.name.clone(),
                        peer_interface: spine_if.name.clone(),
                        peer_ip: strip_prefix(&spine_ip_cidr),
                        peer_ip_cidr: spine_ip_cidr,
                        peer_asn: spine_asn,
                    });
            }
            ("leaf", "host") | ("host", "leaf") => {
                let (leaf_dev, leaf_if, host_dev, host_if) = if roles.0 == "leaf" {
                    (*dev_a, *if_a, *dev_b, *if_b)
                } else {
                    (*dev_b, *if_b, *dev_a, *if_a)
                };
                let vlan_ref = leaf_if.untagged_vlan.as_ref().ok_or_else(|| {
                    NetBoxError::Data(format!(
                        "leaf access interface {}:{} has no untagged_vlan assigned in NetBox",
                        leaf_dev.name, leaf_if.name
                    ))
                })?;
                let (tenant_vrf, mac_vrf) =
                    vlan_to_mac_vrf.get(&vlan_ref.vid).cloned().ok_or_else(|| {
                        NetBoxError::Data(format!(
                            "VLAN {} on {}:{} is not mapped to any Tenant/MAC-VRF",
                            vlan_ref.vid, leaf_dev.name, leaf_if.name
                        ))
                    })?;

                leafs_map
                    .get_mut(&leaf_dev.name)
                    .unwrap()
                    .access_ports
                    .push(AccessPort {
                        interface: leaf_if.name.clone(),
                        description: format!("to {}:{}", host_dev.name, host_if.name),
                        host_name: host_dev.name.clone(),
                        vlan_vid: vlan_ref.vid,
                        mac_vrf,
                    });

                let mgmt_cidr = host_dev
                    .primary_ip4
                    .as_ref()
                    .map(|ip| ip.address.clone())
                    .ok_or_else(|| {
                        NetBoxError::Data(format!("host '{}' missing primary_ip4", host_dev.name))
                    })?;
                let data_ip_cidr = ip_by_intf_id.get(&host_if.id).cloned().ok_or_else(|| {
                    NetBoxError::Data(format!(
                        "host interface {}:{} missing IP address",
                        host_dev.name, host_if.name
                    ))
                })?;
                let gateway = cf_str(&host_dev.custom_fields, "host_gateway").ok_or_else(|| {
                    NetBoxError::Data(format!(
                        "host '{}' missing 'host_gateway' custom field",
                        host_dev.name
                    ))
                })?;
                let image = cf_str(&host_dev.custom_fields, "clab_image")
                    .unwrap_or_else(|| host_image.clone());

                hosts_map.insert(
                    host_dev.name.clone(),
                    HostNode {
                        name: host_dev.name.clone(),
                        image,
                        mgmt_ip: strip_prefix(&mgmt_cidr),
                        mgmt_cidr,
                        data_interface: host_if.name.clone(),
                        data_ip: strip_prefix(&data_ip_cidr),
                        data_ip_cidr,
                        gateway,
                        vlan_vid: vlan_ref.vid,
                        tenant_vrf,
                        leaf_name: leaf_dev.name.clone(),
                        leaf_interface: leaf_if.name.clone(),
                    },
                );
            }
            _ => {}
        }
    }

    // 6. Derive Overlay iBGP-EVPN peers (Spines as Route Reflectors <-> All Leafs)
    let spine_ids: Vec<(String, String)> = spines_map
        .values()
        .map(|s| (s.name.clone(), s.router_id.clone()))
        .collect();
    let leaf_ids: Vec<(String, String)> = leafs_map
        .values()
        .map(|l| (l.name.clone(), l.router_id.clone()))
        .collect();

    for spine in spines_map.values_mut() {
        spine
            .underlay_peers
            .sort_by(|a, b| a.local_interface.cmp(&b.local_interface));
        for (leaf_name, leaf_rid) in &leaf_ids {
            spine.overlay_peers.push(OverlayPeer {
                peer_name: leaf_name.clone(),
                peer_router_id: leaf_rid.clone(),
                peer_asn: overlay_asn,
            });
        }
    }
    for leaf in leafs_map.values_mut() {
        leaf.underlay_peers
            .sort_by(|a, b| a.local_interface.cmp(&b.local_interface));
        leaf.access_ports
            .sort_by(|a, b| a.interface.cmp(&b.interface));
        for (spine_name, spine_rid) in &spine_ids {
            leaf.overlay_peers.push(OverlayPeer {
                peer_name: spine_name.clone(),
                peer_router_id: spine_rid.clone(),
                peer_asn: overlay_asn,
            });
        }
    }

    links.sort_by(|a, b| {
        (&a.endpoint_a_node, &a.endpoint_a_clab_if).cmp(&(&b.endpoint_a_node, &b.endpoint_a_clab_if))
    });

    // Verify all NetBox hosts were cabled
    for host_name in host_devices.keys() {
        if !hosts_map.contains_key(host_name) {
            return Err(NetBoxError::Data(format!(
                "host '{}' exists in NetBox but is not cabled to any leaf",
                host_name
            )));
        }
    }

    let topo = FabricTopology {
        lab_name,
        site_name: site.name,
        site_slug: site.slug,
        overlay_asn,
        anycast_gw_mac,
        mgmt_subnet,
        loopback_supernet,
        srlinux_image,
        host_image,
        spines: spines_map.into_values().collect(),
        leafs: leafs_map.into_values().collect(),
        hosts: hosts_map.into_values().collect(),
        links,
        tenants: tenants_by_name.into_values().collect(),
    };

    let report = validate_topology(&topo);
    if !report.is_ok() {
        let joined = report
            .errors
            .iter()
            .map(|e| format!("  - {e}"))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(NetBoxError::Data(format!(
            "compiled NetBox topology failed validation:\n{joined}"
        )));
    }

    Ok(topo)
}

fn strip_prefix(cidr: &str) -> String {
    cidr.split('/').next().unwrap_or(cidr).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn compiles_topology_exclusively_from_mocked_netbox_api() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/dcim/sites/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "count": 1,
                "next": null,
                "results": [{
                    "id": 1,
                    "name": "DC-West-01",
                    "slug": "dc-west-01",
                    "custom_fields": {
                        "lab_name": "dc-fabric",
                        "overlay_asn": 65000,
                        "anycast_gw_mac": "00:00:5e:00:01:01",
                        "mgmt_subnet": "172.20.20.0/24",
                        "loopback_supernet": "10.0.0.0/24",
                        "srlinux_image": "ghcr.io/nokia/srlinux:24.10.1",
                        "host_image": "ghcr.io/srl-labs/network-multitool:latest"
                    }
                }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/dcim/devices/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "count": 3,
                "next": null,
                "results": [
                    {
                        "id": 10, "name": "spine-01",
                        "role": {"id": 1, "name": "Spine", "slug": "spine"},
                        "device_type": {"id": 1, "model": "7220 IXR-D3L", "slug": "nokia-7220-ixr-d3l"},
                        "site": {"id": 1, "name": "DC-West-01", "slug": "dc-west-01"},
                        "primary_ip4": {"id": 100, "address": "172.20.20.11/24"},
                        "custom_fields": {"bgp_asn": 65100, "clab_type": "ixrd3l", "jsonrpc_port": 18001}
                    },
                    {
                        "id": 20, "name": "leaf-01",
                        "role": {"id": 2, "name": "Leaf", "slug": "leaf"},
                        "device_type": {"id": 2, "model": "7220 IXR-D2L", "slug": "nokia-7220-ixr-d2l"},
                        "site": {"id": 1, "name": "DC-West-01", "slug": "dc-west-01"},
                        "primary_ip4": {"id": 101, "address": "172.20.20.21/24"},
                        "custom_fields": {"bgp_asn": 65201, "clab_type": "ixrd2l", "jsonrpc_port": 18011}
                    },
                    {
                        "id": 30, "name": "host-01",
                        "role": {"id": 3, "name": "Host", "slug": "host"},
                        "device_type": {"id": 3, "model": "Linux", "slug": "linux-container-host"},
                        "site": {"id": 1, "name": "DC-West-01", "slug": "dc-west-01"},
                        "primary_ip4": {"id": 102, "address": "172.20.20.31/24"},
                        "custom_fields": {"host_gateway": "10.10.10.254"}
                    }
                ]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/dcim/interfaces/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "count": 6,
                "next": null,
                "results": [
                    {"id": 101, "device": {"id": 10, "name": "spine-01", "slug": ""}, "name": "system0", "description": "", "untagged_vlan": null},
                    {"id": 102, "device": {"id": 10, "name": "spine-01", "slug": ""}, "name": "ethernet-1/1", "description": "", "untagged_vlan": null},
                    {"id": 201, "device": {"id": 20, "name": "leaf-01", "slug": ""}, "name": "system0", "description": "", "untagged_vlan": null},
                    {"id": 202, "device": {"id": 20, "name": "leaf-01", "slug": ""}, "name": "ethernet-1/1", "description": "", "untagged_vlan": null},
                    {"id": 203, "device": {"id": 20, "name": "leaf-01", "slug": ""}, "name": "ethernet-1/3", "description": "", "untagged_vlan": {"id": 500, "vid": 10, "name": "vlan-10"}},
                    {"id": 301, "device": {"id": 30, "name": "host-01", "slug": ""}, "name": "eth1", "description": "", "untagged_vlan": null}
                ]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/ipam/ip-addresses/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "count": 5,
                "next": null,
                "results": [
                    {"id": 1, "address": "10.0.0.1/32", "assigned_object_type": "dcim.interface", "assigned_object_id": 101},
                    {"id": 2, "address": "172.16.1.0/31", "assigned_object_type": "dcim.interface", "assigned_object_id": 102},
                    {"id": 3, "address": "10.0.0.11/32", "assigned_object_type": "dcim.interface", "assigned_object_id": 201},
                    {"id": 4, "address": "172.16.1.1/31", "assigned_object_type": "dcim.interface", "assigned_object_id": 202},
                    {"id": 5, "address": "10.10.10.11/24", "assigned_object_type": "dcim.interface", "assigned_object_id": 301}
                ]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/dcim/cables/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "count": 2,
                "next": null,
                "results": [
                    {
                        "id": 1,
                        "a_terminations": [{"object_type": "dcim.interface", "object_id": 102}],
                        "b_terminations": [{"object_type": "dcim.interface", "object_id": 202}]
                    },
                    {
                        "id": 2,
                        "a_terminations": [{"object_type": "dcim.interface", "object_id": 203}],
                        "b_terminations": [{"object_type": "dcim.interface", "object_id": 301}]
                    }
                ]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/ipam/vrfs/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "count": 1,
                "next": null,
                "results": [{
                    "id": 400, "name": "tenant-prod", "rd": "65000:50001",
                    "import_targets": [{"id": 1, "name": "65000:50001"}],
                    "export_targets": [{"id": 1, "name": "65000:50001"}],
                    "custom_fields": {"l3_vni": 50001}
                }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/ipam/vlans/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "count": 1,
                "next": null,
                "results": [{
                    "id": 500, "vid": 10, "name": "vlan-10",
                    "custom_fields": {
                        "mac_vrf": "bd-vlan10",
                        "evi": 10,
                        "evpn_rt": "65000:10",
                        "anycast_gw": "10.10.10.254/24",
                        "tenant_vrf": "tenant-prod"
                    }
                }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/ipam/prefixes/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "count": 1,
                "next": null,
                "results": [{
                    "id": 600, "prefix": "10.10.10.0/24",
                    "vrf": {"id": 400, "name": "tenant-prod", "slug": ""},
                    "vlan": {"id": 500, "vid": 10, "name": "vlan-10"}
                }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/vpn/l2vpns/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "count": 1,
                "next": null,
                "results": [{
                    "id": 700, "name": "bd-vlan10", "slug": "vxlan-10010", "identifier": 10010,
                    "import_targets": [{"id": 2, "name": "65000:10"}],
                    "export_targets": [{"id": 2, "name": "65000:10"}]
                }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/vpn/l2vpn-terminations/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "count": 1,
                "next": null,
                "results": [{
                    "id": 800,
                    "l2vpn": {"id": 700, "name": "bd-vlan10", "slug": "vxlan-10010"},
                    "assigned_object_type": "ipam.vlan",
                    "assigned_object_id": 500
                }]
            })))
            .mount(&server)
            .await;

        let client = NetBoxClient::new(server.uri(), "test-token").unwrap();
        let topo = compile_from_netbox(&client, "dc-west-01").await.unwrap();

        assert_eq!(topo.spines.len(), 1);
        assert_eq!(topo.leafs.len(), 1);
        assert_eq!(topo.hosts.len(), 1);
        assert_eq!(topo.links.len(), 2);
        assert_eq!(topo.leafs[0].underlay_peers[0].peer_ip, "172.16.1.0");
        assert_eq!(topo.leafs[0].overlay_peers[0].peer_router_id, "10.0.0.1");
        assert_eq!(topo.tenants[0].mac_vrfs[0].l2_vni, 10010);
        assert_eq!(topo.leafs[0].access_ports[0].mac_vrf, "bd-vlan10");
    }
}
