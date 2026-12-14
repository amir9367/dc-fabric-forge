use fabric_model::FabricTopology;
use std::fmt::Write;

/// Generates a GitHub-renderable Mermaid flowchart representing the Spine-Leaf fabric,
/// point-to-point underlay subnets, and tenant-grouped Linux endpoints.
pub fn render_mermaid(topo: &FabricTopology) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "graph TD");
    let _ = writeln!(
        out,
        "    subgraph Spines[\"Spine Layer — EVPN Route Reflectors (Overlay AS {})\"]",
        topo.overlay_asn
    );
    for s in &topo.spines {
        let _ = writeln!(
            out,
            "        {}[\"{}\\nAS {} | {}\"]",
            mermaid_id(&s.name),
            s.name,
            s.asn,
            s.system0_ip
        );
    }
    let _ = writeln!(out, "    end");

    let _ = writeln!(out, "    subgraph Leafs[\"Leaf Layer — EVPN-VXLAN VTEPs\"]");
    for l in &topo.leafs {
        let _ = writeln!(
            out,
            "        {}[\"{}\\nAS {} | {}\"]",
            mermaid_id(&l.name),
            l.name,
            l.asn,
            l.system0_ip
        );
    }
    let _ = writeln!(out, "    end");

    for tenant in &topo.tenants {
        let _ = writeln!(
            out,
            "    subgraph {}[\"Tenant VRF: {} (L3 VNI {})\"]",
            mermaid_id(&tenant.name),
            tenant.name,
            tenant.l3_vni
        );
        for h in topo.hosts.iter().filter(|h| h.tenant_vrf == tenant.name) {
            let _ = writeln!(
                out,
                "        {}[\"{}\\nVLAN {} | {}\"]",
                mermaid_id(&h.name),
                h.name,
                h.vlan_vid,
                h.data_ip_cidr
            );
        }
        let _ = writeln!(out, "    end");
    }

    // Spine <-> Leaf underlay edges
    for s in &topo.spines {
        for peer in &s.underlay_peers {
            let _ = writeln!(
                out,
                "    {} ---|\"{} ↔ {} ({})\"| {}",
                mermaid_id(&s.name),
                peer.local_interface,
                peer.peer_interface,
                peer.local_ip_cidr,
                mermaid_id(&peer.peer_name)
            );
        }
    }

    // Leaf <-> Host access edges
    for h in &topo.hosts {
        let _ = writeln!(
            out,
            "    {} ---|\"{} (VLAN {})\"| {}",
            mermaid_id(&h.leaf_name),
            h.leaf_interface,
            h.vlan_vid,
            mermaid_id(&h.name)
        );
    }

    out
}

/// Generates a Graphviz DOT file suitable for rendering SVG/PNG diagrams via `dot -Tsvg`.
pub fn render_graphviz_dot(topo: &FabricTopology) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "graph \"{}\" {{", topo.lab_name);
    let _ = writeln!(out, "  rankdir=TB;");
    let _ = writeln!(out, "  node [shape=box, style=filled, fontname=\"Helvetica\"];");

    let _ = writeln!(out, "  subgraph cluster_spines {{");
    let _ = writeln!(out, "    label=\"Spines (EVPN RR AS {})\";", topo.overlay_asn);
    let _ = writeln!(out, "    style=dashed;");
    for s in &topo.spines {
        let _ = writeln!(
            out,
            "    \"{}\" [fillcolor=\"#ffebee\", label=\"{}\\nAS {} | {}\"];",
            s.name, s.name, s.asn, s.system0_ip
        );
    }
    let _ = writeln!(out, "  }}");

    let _ = writeln!(out, "  subgraph cluster_leafs {{");
    let _ = writeln!(out, "    label=\"Leafs (EVPN-VXLAN VTEPs)\";");
    let _ = writeln!(out, "    style=dashed;");
    for l in &topo.leafs {
        let _ = writeln!(
            out,
            "    \"{}\" [fillcolor=\"#e3f2fd\", label=\"{}\\nAS {} | {}\"];",
            l.name, l.name, l.asn, l.system0_ip
        );
    }
    let _ = writeln!(out, "  }}");

    let _ = writeln!(out, "  subgraph cluster_hosts {{");
    let _ = writeln!(out, "    label=\"Tenant Endpoints\";");
    let _ = writeln!(out, "    style=dashed;");
    for h in &topo.hosts {
        let _ = writeln!(
            out,
            "    \"{}\" [fillcolor=\"#e8f5e9\", label=\"{}\\n{} | VLAN {} | {}\"];",
            h.name, h.name, h.tenant_vrf, h.vlan_vid, h.data_ip_cidr
        );
    }
    let _ = writeln!(out, "  }}");

    for s in &topo.spines {
        for p in &s.underlay_peers {
            let _ = writeln!(
                out,
                "  \"{}\" -- \"{}\" [label=\"{} <-> {} ({})\"];",
                s.name, p.peer_name, p.local_interface, p.peer_interface, p.local_ip_cidr
            );
        }
    }
    for h in &topo.hosts {
        let _ = writeln!(
            out,
            "  \"{}\" -- \"{}\" [label=\"{} (VLAN {})\"];",
            h.leaf_name, h.name, h.leaf_interface, h.vlan_vid
        );
    }

    let _ = writeln!(out, "}}");
    out
}

fn mermaid_id(name: &str) -> String {
    name.replace('-', "_")
}
