use crate::client::{NetBoxClient, NetBoxError};
use fabric_model::FabricIntent;
use serde_json::json;
use std::collections::{BTreeSet, HashMap};
use tracing::info;

#[derive(Debug, Default)]
pub struct SeedSummary {
    pub created: usize,
    pub updated: usize,
    pub cables_created: usize,
}

impl SeedSummary {
    fn record(&mut self, created: bool) {
        if created {
            self.created += 1;
        } else {
            self.updated += 1;
        }
    }
}

/// Idempotently populates NetBox 4.x from a declarative `FabricIntent`.
/// Safe to re-run repeatedly; existing objects are patched in-place and duplicate cables are skipped.
pub async fn seed_netbox(
    client: &NetBoxClient,
    intent: &FabricIntent,
) -> Result<SeedSummary, NetBoxError> {
    let mut summary = SeedSummary::default();

    info!("Seeding NetBox custom fields...");
    ensure_custom_fields(client, &mut summary).await?;

    // 1. Site (carries fabric-wide global parameters as custom fields)
    info!("Seeding site '{}'...", intent.site.slug);
    let (site_id, created) = client
        .ensure_object(
            "/api/dcim/sites/",
            &[("slug", intent.site.slug.clone())],
            &json!({
                "name": intent.site.name,
                "slug": intent.site.slug,
                "status": "active",
                "description": intent.site.description,
                "custom_fields": {
                    "lab_name": intent.lab_name,
                    "overlay_asn": intent.fabric.overlay_asn,
                    "anycast_gw_mac": intent.fabric.anycast_gw_mac,
                    "mgmt_subnet": intent.fabric.mgmt_subnet,
                    "loopback_supernet": intent.fabric.loopback_supernet,
                    "srlinux_image": intent.fabric.srlinux_image,
                    "host_image": intent.fabric.host_image
                }
            }),
        )
        .await?;
    summary.record(created);

    // 2. Manufacturers, Platforms, Device Roles, Device Types
    let (nokia_mfr_id, c) = client
        .ensure_object(
            "/api/dcim/manufacturers/",
            &[("slug", "nokia".into())],
            &json!({ "name": "Nokia", "slug": "nokia" }),
        )
        .await?;
    summary.record(c);

    let (linux_mfr_id, c) = client
        .ensure_object(
            "/api/dcim/manufacturers/",
            &[("slug", "linux".into())],
            &json!({ "name": "Linux", "slug": "linux" }),
        )
        .await?;
    summary.record(c);

    let (srl_platform_id, c) = client
        .ensure_object(
            "/api/dcim/platforms/",
            &[("slug", "srlinux".into())],
            &json!({ "name": "Nokia SR Linux", "slug": "srlinux", "manufacturer": nokia_mfr_id }),
        )
        .await?;
    summary.record(c);

    let (linux_platform_id, c) = client
        .ensure_object(
            "/api/dcim/platforms/",
            &[("slug", "linux".into())],
            &json!({ "name": "Linux", "slug": "linux", "manufacturer": linux_mfr_id }),
        )
        .await?;
    summary.record(c);

    let (spine_role_id, c) = client
        .ensure_object(
            "/api/dcim/device-roles/",
            &[("slug", "spine".into())],
            &json!({ "name": "Spine", "slug": "spine", "color": "aa1409" }),
        )
        .await?;
    summary.record(c);

    let (leaf_role_id, c) = client
        .ensure_object(
            "/api/dcim/device-roles/",
            &[("slug", "leaf".into())],
            &json!({ "name": "Leaf", "slug": "leaf", "color": "2196f3" }),
        )
        .await?;
    summary.record(c);

    let (host_role_id, c) = client
        .ensure_object(
            "/api/dcim/device-roles/",
            &[("slug", "host".into())],
            &json!({ "name": "Host", "slug": "host", "color": "4caf50" }),
        )
        .await?;
    summary.record(c);

    let (ixrd3l_dt_id, c) = client
        .ensure_object(
            "/api/dcim/device-types/",
            &[("slug", "nokia-7220-ixr-d3l".into())],
            &json!({
                "manufacturer": nokia_mfr_id,
                "model": "7220 IXR-D3L",
                "slug": "nokia-7220-ixr-d3l",
                "u_height": 1
            }),
        )
        .await?;
    summary.record(c);

    let (ixrd2l_dt_id, c) = client
        .ensure_object(
            "/api/dcim/device-types/",
            &[("slug", "nokia-7220-ixr-d2l".into())],
            &json!({
                "manufacturer": nokia_mfr_id,
                "model": "7220 IXR-D2L",
                "slug": "nokia-7220-ixr-d2l",
                "u_height": 1
            }),
        )
        .await?;
    summary.record(c);

    let (host_dt_id, c) = client
        .ensure_object(
            "/api/dcim/device-types/",
            &[("slug", "linux-container-host".into())],
            &json!({
                "manufacturer": linux_mfr_id,
                "model": "Linux Container Host",
                "slug": "linux-container-host",
                "u_height": 1
            }),
        )
        .await?;
    summary.record(c);

    // 3. RIR & ASNs
    let (rir_id, c) = client
        .ensure_object(
            "/api/ipam/rirs/",
            &[("slug", "rfc-6996-private".into())],
            &json!({
                "name": "RFC 6996 Private",
                "slug": "rfc-6996-private",
                "is_private": true
            }),
        )
        .await?;
    summary.record(c);

    let mut all_asns = BTreeSet::new();
    all_asns.insert(intent.fabric.overlay_asn);
    for s in intent.spines.iter().chain(intent.leafs.iter()) {
        all_asns.insert(s.asn);
    }
    for asn in all_asns {
        let (_, c) = client
            .ensure_object(
                "/api/ipam/asns/",
                &[("asn", asn.to_string())],
                &json!({
                    "asn": asn,
                    "rir": rir_id
                }),
            )
            .await?;
        summary.record(c);
    }

    // 4. Supernet Prefixes (mgmt, loopbacks, underlay)
    for (prefix, desc) in [
        (&intent.fabric.mgmt_subnet, "Containerlab Management"),
        (&intent.fabric.loopback_supernet, "VTEP System0 Loopbacks"),
        (&intent.fabric.underlay_supernet, "Spine-Leaf Underlay P2P"),
    ] {
        let (_, c) = client
            .ensure_object(
                "/api/ipam/prefixes/",
                &[("prefix", prefix.clone())],
                &json!({
                    "prefix": prefix,
                    "status": "container",
                    "description": desc
                }),
            )
            .await?;
        summary.record(c);
    }

    // 5. Tenants -> Route Targets, VRFs, VLANs, Prefixes, L2VPNs + Terminations
    info!("Seeding EVPN-VXLAN tenants, VRFs, VLANs, and L2VPNs...");
    let mut vlan_ids_by_vid: HashMap<u16, u64> = HashMap::new();

    for tenant in &intent.tenants {
        let (l3_rt_id, c) = client
            .ensure_object(
                "/api/ipam/route-targets/",
                &[("name", tenant.route_target.clone())],
                &json!({ "name": tenant.route_target }),
            )
            .await?;
        summary.record(c);

        let (vrf_id, c) = client
            .ensure_object(
                "/api/ipam/vrfs/",
                &[("name", tenant.name.clone())],
                &json!({
                    "name": tenant.name,
                    "rd": tenant.rd,
                    "description": tenant.description,
                    "import_targets": [l3_rt_id],
                    "export_targets": [l3_rt_id],
                    "custom_fields": {
                        "l3_vni": tenant.l3_vni
                    }
                }),
            )
            .await?;
        summary.record(c);

        for vlan in &tenant.vlans {
            let (l2_rt_id, c) = client
                .ensure_object(
                    "/api/ipam/route-targets/",
                    &[("name", vlan.route_target.clone())],
                    &json!({ "name": vlan.route_target }),
                )
                .await?;
            summary.record(c);

            let (vlan_id, c) = client
                .ensure_object(
                    "/api/ipam/vlans/",
                    &[
                        ("vid", vlan.vid.to_string()),
                        ("site_id", site_id.to_string()),
                    ],
                    &json!({
                        "vid": vlan.vid,
                        "name": vlan.name,
                        "site": site_id,
                        "status": "active",
                        "custom_fields": {
                            "mac_vrf": vlan.mac_vrf,
                            "evi": vlan.evi,
                            "evpn_rt": vlan.route_target,
                            "anycast_gw": vlan.anycast_gw,
                            "tenant_vrf": tenant.name
                        }
                    }),
                )
                .await?;
            summary.record(c);
            vlan_ids_by_vid.insert(vlan.vid, vlan_id);

            let (_, c) = client
                .ensure_object(
                    "/api/ipam/prefixes/",
                    &[("prefix", vlan.subnet.clone()), ("vrf_id", vrf_id.to_string())],
                    &json!({
                        "prefix": vlan.subnet,
                        "vrf": vrf_id,
                        "vlan": vlan_id,
                        "status": "active",
                        "description": format!("{} ({})", vlan.mac_vrf, tenant.name)
                    }),
                )
                .await?;
            summary.record(c);

            let l2vpn_slug = format!("vxlan-{}", vlan.l2_vni);
            let (l2vpn_id, c) = client
                .ensure_object(
                    "/api/vpn/l2vpns/",
                    &[("slug", l2vpn_slug.clone())],
                    &json!({
                        "name": vlan.mac_vrf,
                        "slug": l2vpn_slug,
                        "type": "vxlan",
                        "identifier": vlan.l2_vni,
                        "import_targets": [l2_rt_id],
                        "export_targets": [l2_rt_id]
                    }),
                )
                .await?;
            summary.record(c);

            // Idempotently ensure L2VPN termination on the VLAN
            let existing_terms = client
                .get_all::<serde_json::Value>(
                    "/api/vpn/l2vpn-terminations/",
                    &[("l2vpn_id", l2vpn_id.to_string())],
                )
                .await?;
            let already_bound = existing_terms.iter().any(|t| {
                t["assigned_object_type"].as_str() == Some("ipam.vlan")
                    && t["assigned_object_id"].as_u64() == Some(vlan_id)
            });
            if !already_bound {
                client
                    .post_json(
                        "/api/vpn/l2vpn-terminations/",
                        &json!({
                            "l2vpn": l2vpn_id,
                            "assigned_object_type": "ipam.vlan",
                            "assigned_object_id": vlan_id
                        }),
                    )
                    .await?;
                summary.created += 1;
            }
        }
    }

    // 6. Switches (Spines & Leafs) + mgmt0 + system0
    info!("Seeding spine and leaf devices...");
    let mut device_ids: HashMap<String, u64> = HashMap::new();
    let mut interface_ids: HashMap<(String, String), u64> = HashMap::new();

    for (sw, role_id, dt_id) in intent
        .spines
        .iter()
        .map(|s| (s, spine_role_id, ixrd3l_dt_id))
        .chain(intent.leafs.iter().map(|l| (l, leaf_role_id, ixrd2l_dt_id)))
    {
        let (dev_id, c) = client
            .ensure_object(
                "/api/dcim/devices/",
                &[("name", sw.name.clone())],
                &json!({
                    "name": sw.name,
                    "role": role_id,
                    "device_type": dt_id,
                    "platform": srl_platform_id,
                    "site": site_id,
                    "status": "active",
                    "custom_fields": {
                        "bgp_asn": sw.asn,
                        "clab_type": sw.model,
                        "clab_image": intent.fabric.srlinux_image,
                        "jsonrpc_port": sw.jsonrpc_port
                    }
                }),
            )
            .await?;
        summary.record(c);
        device_ids.insert(sw.name.clone(), dev_id);

        // mgmt0
        let (mgmt_if_id, c) = ensure_interface(
            client,
            dev_id,
            "mgmt0",
            "virtual",
            "Out-of-band management",
            None,
        )
        .await?;
        summary.record(c);
        let (mgmt_ip_id, c) = ensure_ip(client, &sw.mgmt_ip, mgmt_if_id).await?;
        summary.record(c);
        client
            .patch_json(
                &format!("/api/dcim/devices/{dev_id}/"),
                &json!({ "primary_ip4": mgmt_ip_id }),
            )
            .await?;

        // system0
        let (sys_if_id, c) = ensure_interface(
            client,
            dev_id,
            "system0",
            "virtual",
            "VTEP & EVPN Router-ID loopback",
            None,
        )
        .await?;
        summary.record(c);
        let (_, c) = ensure_ip(client, &sw.system0_ip, sys_if_id).await?;
        summary.record(c);
        interface_ids.insert((sw.name.clone(), "system0".into()), sys_if_id);
    }

    // 7. Hosts + mgmt0 + data_interface
    info!("Seeding Linux endpoint hosts...");
    for host in &intent.hosts {
        let (dev_id, c) = client
            .ensure_object(
                "/api/dcim/devices/",
                &[("name", host.name.clone())],
                &json!({
                    "name": host.name,
                    "role": host_role_id,
                    "device_type": host_dt_id,
                    "platform": linux_platform_id,
                    "site": site_id,
                    "status": "active",
                    "custom_fields": {
                        "clab_image": intent.fabric.host_image,
                        "host_gateway": host.gateway
                    }
                }),
            )
            .await?;
        summary.record(c);
        device_ids.insert(host.name.clone(), dev_id);

        let (mgmt_if_id, c) =
            ensure_interface(client, dev_id, "eth0", "virtual", "Management", None).await?;
        summary.record(c);
        let (mgmt_ip_id, c) = ensure_ip(client, &host.mgmt_ip, mgmt_if_id).await?;
        summary.record(c);
        client
            .patch_json(
                &format!("/api/dcim/devices/{dev_id}/"),
                &json!({ "primary_ip4": mgmt_ip_id }),
            )
            .await?;

        let (data_if_id, c) = ensure_interface(
            client,
            dev_id,
            &host.data_interface,
            "1000base-t",
            &format!("Uplink to {}:{}", host.leaf, host.leaf_interface),
            None,
        )
        .await?;
        summary.record(c);
        let (_, c) = ensure_ip(client, &host.data_ip, data_if_id).await?;
        summary.record(c);
        interface_ids.insert((host.name.clone(), host.data_interface.clone()), data_if_id);
    }

    // 8. Fabric Underlay Links (Interfaces + /31 IPs + Cables)
    info!("Seeding spine-leaf fabric links & cables...");
    let existing_cables = client
        .get_all::<crate::dto::CableDto>("/api/dcim/cables/", &[])
        .await?;

    for link in &intent.fabric_links {
        let spine_dev_id = *device_ids
            .get(&link.spine)
            .ok_or_else(|| NetBoxError::Data(format!("unknown spine '{}'", link.spine)))?;
        let leaf_dev_id = *device_ids
            .get(&link.leaf)
            .ok_or_else(|| NetBoxError::Data(format!("unknown leaf '{}'", link.leaf)))?;

        let (s_if_id, c) = ensure_interface(
            client,
            spine_dev_id,
            &link.spine_interface,
            "25gbase-x-sfp28",
            &format!("to {}:{}", link.leaf, link.leaf_interface),
            None,
        )
        .await?;
        summary.record(c);
        let (_, c) = ensure_ip(client, &link.spine_ip, s_if_id).await?;
        summary.record(c);

        let (l_if_id, c) = ensure_interface(
            client,
            leaf_dev_id,
            &link.leaf_interface,
            "25gbase-x-sfp28",
            &format!("to {}:{}", link.spine, link.spine_interface),
            None,
        )
        .await?;
        summary.record(c);
        let (_, c) = ensure_ip(client, &link.leaf_ip, l_if_id).await?;
        summary.record(c);

        if ensure_cable(client, &existing_cables, s_if_id, l_if_id).await? {
            summary.cables_created += 1;
        }
    }

    // 9. Host Access Links (Leaf access interfaces + VLAN tagging + Cables)
    info!("Seeding leaf-host access links & cables...");
    for host in &intent.hosts {
        let leaf_dev_id = *device_ids
            .get(&host.leaf)
            .ok_or_else(|| NetBoxError::Data(format!("unknown leaf '{}'", host.leaf)))?;
        let vlan_id = *vlan_ids_by_vid
            .get(&host.vlan_vid)
            .ok_or_else(|| NetBoxError::Data(format!("unknown VLAN {}", host.vlan_vid)))?;
        let host_if_id = *interface_ids
            .get(&(host.name.clone(), host.data_interface.clone()))
            .ok_or_else(|| {
                NetBoxError::Data(format!("missing host interface {}:{}", host.name, host.data_interface))
            })?;

        let (leaf_if_id, c) = ensure_interface(
            client,
            leaf_dev_id,
            &host.leaf_interface,
            "25gbase-x-sfp28",
            &format!("to {}:{}", host.name, host.data_interface),
            Some(vlan_id),
        )
        .await?;
        summary.record(c);

        if ensure_cable(client, &existing_cables, leaf_if_id, host_if_id).await? {
            summary.cables_created += 1;
        }
    }

    Ok(summary)
}

async fn ensure_custom_fields(
    client: &NetBoxClient,
    summary: &mut SeedSummary,
) -> Result<(), NetBoxError> {
    let fields = [
        ("lab_name", "text", vec!["dcim.site"]),
        ("overlay_asn", "integer", vec!["dcim.site"]),
        ("anycast_gw_mac", "text", vec!["dcim.site"]),
        ("mgmt_subnet", "text", vec!["dcim.site"]),
        ("loopback_supernet", "text", vec!["dcim.site"]),
        ("srlinux_image", "text", vec!["dcim.site"]),
        ("host_image", "text", vec!["dcim.site"]),
        ("bgp_asn", "integer", vec!["dcim.device"]),
        ("clab_type", "text", vec!["dcim.device"]),
        ("clab_image", "text", vec!["dcim.device"]),
        ("jsonrpc_port", "integer", vec!["dcim.device"]),
        ("host_gateway", "text", vec!["dcim.device"]),
        ("l3_vni", "integer", vec!["ipam.vrf"]),
        ("mac_vrf", "text", vec!["ipam.vlan"]),
        ("evi", "integer", vec!["ipam.vlan"]),
        ("evpn_rt", "text", vec!["ipam.vlan"]),
        ("anycast_gw", "text", vec!["ipam.vlan"]),
        ("tenant_vrf", "text", vec!["ipam.vlan"]),
    ];

    for (name, field_type, object_types) in fields {
        let (_, created) = client
            .ensure_object(
                "/api/extras/custom-fields/",
                &[("name", name.into())],
                &json!({
                    "name": name,
                    "type": field_type,
                    "object_types": object_types
                }),
            )
            .await?;
        summary.record(created);
    }
    Ok(())
}

async fn ensure_interface(
    client: &NetBoxClient,
    device_id: u64,
    name: &str,
    intf_type: &str,
    description: &str,
    untagged_vlan: Option<u64>,
) -> Result<(u64, bool), NetBoxError> {
    let mut payload = json!({
        "device": device_id,
        "name": name,
        "type": intf_type,
        "enabled": true,
        "description": description
    });
    if let Some(vid) = untagged_vlan {
        payload["mode"] = json!("access");
        payload["untagged_vlan"] = json!(vid);
    }
    client
        .ensure_object(
            "/api/dcim/interfaces/",
            &[
                ("device_id", device_id.to_string()),
                ("name", name.to_string()),
            ],
            &payload,
        )
        .await
}

async fn ensure_ip(
    client: &NetBoxClient,
    address: &str,
    interface_id: u64,
) -> Result<(u64, bool), NetBoxError> {
    client
        .ensure_object(
            "/api/ipam/ip-addresses/",
            &[("address", address.to_string())],
            &json!({
                "address": address,
                "status": "active",
                "assigned_object_type": "dcim.interface",
                "assigned_object_id": interface_id
            }),
        )
        .await
}

async fn ensure_cable(
    client: &NetBoxClient,
    existing_cables: &[crate::dto::CableDto],
    intf_a: u64,
    intf_b: u64,
) -> Result<bool, NetBoxError> {
    let exists = existing_cables.iter().any(|cable| {
        let a_ids: Vec<u64> = cable
            .a_terminations
            .iter()
            .filter(|t| t.object_type == "dcim.interface")
            .map(|t| t.object_id)
            .collect();
        let b_ids: Vec<u64> = cable
            .b_terminations
            .iter()
            .filter(|t| t.object_type == "dcim.interface")
            .map(|t| t.object_id)
            .collect();
        (a_ids.contains(&intf_a) && b_ids.contains(&intf_b))
            || (a_ids.contains(&intf_b) && b_ids.contains(&intf_a))
    });

    if exists {
        return Ok(false);
    }

    client
        .post_json(
            "/api/dcim/cables/",
            &json!({
                "a_terminations": [{ "object_type": "dcim.interface", "object_id": intf_a }],
                "b_terminations": [{ "object_type": "dcim.interface", "object_id": intf_b }],
                "status": "connected"
            }),
        )
        .await?;
    Ok(true)
}
