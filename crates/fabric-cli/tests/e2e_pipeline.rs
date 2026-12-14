use fabric_model::{validate_topology, FabricIntent};
use netbox_client::{compile_from_netbox, seed_netbox, NetBoxClient};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use template_engine::{DiffStatus, FabricRenderer};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// Stateful in-memory NetBox 4.2 REST API simulator for deterministic offline E2E testing.
/// Stores objects by endpoint collection, resolves nested foreign keys on GET (matching NetBox 4.x DTOs),
/// and supports query filtering (`slug`, `name`, `vid`, `site`, `device_id`, `address`, `l2vpn_id`, etc.).
#[derive(Default)]
struct FakeNetBoxState {
    next_id: u64,
    collections: HashMap<String, Vec<Value>>,
}

impl FakeNetBoxState {
    fn alloc_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn find_by_id(&self, collection: &str, id: u64) -> Option<Value> {
        self.collections
            .get(collection)?
            .iter()
            .find(|v| v["id"].as_u64() == Some(id))
            .cloned()
    }

    /// Expands integer FK IDs into nested NetBox 4.x DTO objects on GET responses.
    fn expand(&self, collection: &str, mut obj: Value) -> Value {
        match collection {
            "/api/dcim/devices/" => {
                if let Some(rid) = obj["role"].as_u64() {
                    if let Some(r) = self.find_by_id("/api/dcim/device-roles/", rid) {
                        obj["role"] = json!({"id": rid, "name": r["name"], "slug": r["slug"]});
                    }
                }
                if let Some(dtid) = obj["device_type"].as_u64() {
                    if let Some(dt) = self.find_by_id("/api/dcim/device-types/", dtid) {
                        obj["device_type"] = json!({"id": dtid, "model": dt["model"], "slug": dt["slug"]});
                    }
                }
                if let Some(sid) = obj["site"].as_u64() {
                    if let Some(s) = self.find_by_id("/api/dcim/sites/", sid) {
                        obj["site"] = json!({"id": sid, "name": s["name"], "slug": s["slug"]});
                    }
                }
                if let Some(ipid) = obj["primary_ip4"].as_u64() {
                    if let Some(ip) = self.find_by_id("/api/ipam/ip-addresses/", ipid) {
                        obj["primary_ip4"] = json!({"id": ipid, "address": ip["address"]});
                    }
                }
            }
            "/api/dcim/interfaces/" => {
                if let Some(did) = obj["device"].as_u64() {
                    if let Some(d) = self.find_by_id("/api/dcim/devices/", did) {
                        obj["device"] = json!({"id": did, "name": d["name"], "slug": ""});
                    }
                }
                if let Some(vid) = obj["untagged_vlan"].as_u64() {
                    if let Some(v) = self.find_by_id("/api/ipam/vlans/", vid) {
                        obj["untagged_vlan"] = json!({"id": vid, "vid": v["vid"], "name": v["name"]});
                    }
                }
            }
            "/api/ipam/vrfs/" | "/api/vpn/l2vpns/" => {
                for key in ["import_targets", "export_targets"] {
                    if let Some(arr) = obj[key].as_array() {
                        let expanded: Vec<Value> = arr
                            .iter()
                            .filter_map(|idv| {
                                let id = idv.as_u64()?;
                                let rt = self.find_by_id("/api/ipam/route-targets/", id)?;
                                Some(json!({"id": id, "name": rt["name"]}))
                            })
                            .collect();
                        obj[key] = Value::Array(expanded);
                    }
                }
            }
            "/api/ipam/prefixes/" => {
                if let Some(vrf_id) = obj["vrf"].as_u64() {
                    if let Some(vrf) = self.find_by_id("/api/ipam/vrfs/", vrf_id) {
                        obj["vrf"] = json!({"id": vrf_id, "name": vrf["name"], "slug": ""});
                    }
                }
                if let Some(vlan_id) = obj["vlan"].as_u64() {
                    if let Some(vlan) = self.find_by_id("/api/ipam/vlans/", vlan_id) {
                        obj["vlan"] = json!({"id": vlan_id, "vid": vlan["vid"], "name": vlan["name"]});
                    }
                }
            }
            "/api/vpn/l2vpn-terminations/" => {
                if let Some(lid) = obj["l2vpn"].as_u64() {
                    if let Some(l) = self.find_by_id("/api/vpn/l2vpns/", lid) {
                        obj["l2vpn"] = json!({"id": lid, "name": l["name"], "slug": l["slug"]});
                    }
                }
            }
            _ => {}
        }
        obj
    }

    fn matches_query(&self, collection: &str, raw: &Value, key: &str, val: &str) -> bool {
        match key {
            "limit" | "offset" => true,
            "site_id" => raw["site"].as_u64().map(|n| n.to_string()) == Some(val.to_string()),
            "device_id" => raw["device"].as_u64().map(|n| n.to_string()) == Some(val.to_string()),
            "vrf_id" => raw["vrf"].as_u64().map(|n| n.to_string()) == Some(val.to_string()),
            "l2vpn_id" => raw["l2vpn"].as_u64().map(|n| n.to_string()) == Some(val.to_string()),
            "site" => {
                if let Some(sid) = raw["site"].as_u64() {
                    if let Some(s) = self.find_by_id("/api/dcim/sites/", sid) {
                        return s["slug"].as_str() == Some(val);
                    }
                }
                // Devices/VLANs filtered by site slug
                collection == "/api/dcim/sites/" && raw["slug"].as_str() == Some(val)
            }
            other => match &raw[other] {
                Value::String(s) => s == val,
                Value::Number(n) => n.to_string() == val,
                _ => false,
            },
        }
    }
}

struct FakeNetBox(Arc<Mutex<FakeNetBoxState>>);

impl Respond for FakeNetBox {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut state = self.0.lock().unwrap();
        let path = request.url.path().to_string();

        if path == "/api/status/" {
            return ResponseTemplate::new(200).set_body_json(json!({"netbox-version": "4.2.0"}));
        }

        match request.method.as_str() {
            "GET" => {
                let query_pairs: Vec<(String, String)> = request
                    .url
                    .query_pairs()
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                let list = state.collections.get(&path).cloned().unwrap_or_default();
                let filtered: Vec<Value> = list
                    .into_iter()
                    .filter(|item| {
                        query_pairs
                            .iter()
                            .all(|(k, v)| state.matches_query(&path, item, k, v))
                    })
                    .map(|item| state.expand(&path, item))
                    .collect();
                ResponseTemplate::new(200).set_body_json(json!({
                    "count": filtered.len(),
                    "next": null,
                    "results": filtered
                }))
            }
            "POST" => {
                let mut body: Value = serde_json::from_slice(&request.body).unwrap();
                let id = state.alloc_id();
                body["id"] = json!(id);
                state.collections.entry(path).or_default().push(body.clone());
                ResponseTemplate::new(201).set_body_json(body)
            }
            "PATCH" => {
                // Path shape: /api/<app>/<model>/<id>/
                let trimmed = path.trim_end_matches('/');
                let (coll_prefix, id_str) = trimmed.rsplit_once('/').unwrap();
                let collection = format!("{coll_prefix}/");
                let id: u64 = id_str.parse().unwrap();
                let patch: Value = serde_json::from_slice(&request.body).unwrap();

                let entry = state
                    .collections
                    .get_mut(&collection)
                    .unwrap()
                    .iter_mut()
                    .find(|v| v["id"].as_u64() == Some(id))
                    .unwrap();
                if let (Some(dst), Some(src)) = (entry.as_object_mut(), patch.as_object()) {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                }
                ResponseTemplate::new(200).set_body_json(entry.clone())
            }
            other => ResponseTemplate::new(405).set_body_string(format!("unsupported {other}")),
        }
    }
}

#[tokio::test]
async fn full_e2e_seed_idempotency_compile_render_and_diff_pipeline() {
    let server = MockServer::start().await;
    let fake_nb = FakeNetBox(Arc::new(Mutex::new(FakeNetBoxState::default())));
    Mock::given(any()).respond_with(fake_nb).mount(&server).await;

    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..");
    let intent = FabricIntent::from_file(workspace_root.join("intent/fabric.yaml")).unwrap();
    let client = NetBoxClient::new(server.uri(), "0123456789abcdef0123456789abcdef01234567")
        .unwrap();

    // 1. Wait for NetBox readiness
    client.wait_until_ready(5).await.unwrap();

    // 2. First seed: populates NetBox from declarative intent
    let first = seed_netbox(&client, &intent).await.unwrap();
    assert!(first.created > 60, "expected full multi-tenant DCIM/IPAM/VPN seed");
    assert_eq!(first.cables_created, 14, "8 spine-leaf + 6 leaf-host cables");

    // 3. Second seed: proves 100% idempotency (zero duplicate creates or cables)
    let second = seed_netbox(&client, &intent).await.unwrap();
    assert_eq!(second.created, 0, "second seed must not create duplicates");
    assert_eq!(second.cables_created, 0, "second seed must not duplicate cables");

    // 4. Compile Fabric IR strictly from NetBox REST API
    let topo = compile_from_netbox(&client, "dc-west-01").await.unwrap();
    let report = validate_topology(&topo);
    assert!(report.is_ok(), "validation errors: {:?}", report.errors);

    assert_eq!(topo.spines.len(), 2);
    assert_eq!(topo.leafs.len(), 4);
    assert_eq!(topo.hosts.len(), 6);
    assert_eq!(topo.links.len(), 14);
    assert_eq!(topo.tenants.len(), 2);

    // Every spine peers with all 4 leafs (underlay + EVPN RR); every leaf peers with both spines
    for spine in &topo.spines {
        assert_eq!(spine.underlay_peers.len(), 4);
        assert_eq!(spine.overlay_peers.len(), 4);
    }
    let mut total_access_ports = 0usize;
    for leaf in &topo.leafs {
        assert_eq!(leaf.underlay_peers.len(), 2);
        assert_eq!(leaf.overlay_peers.len(), 2);
        assert!(!leaf.access_ports.is_empty());
        total_access_ports += leaf.access_ports.len();
    }
    assert_eq!(total_access_ports, 6);

    // 5. Render full Containerlab topology, 6 SR Linux configs, 6 host scripts, inventory & checksums
    let renderer = FabricRenderer::from_dir(workspace_root.join("templates")).unwrap();
    let bundle = renderer.render_bundle(&topo).unwrap();
    assert_eq!(
        bundle.files.len(),
        15,
        "1 clab yml + 2 spines + 4 leafs + 6 hosts + inventory.json + checksums.json"
    );

    let tmp = tempfile::tempdir().unwrap();
    FabricRenderer::write_bundle(&bundle, tmp.path()).unwrap();

    // 6. Verify zero drift immediately after render
    let diffs = FabricRenderer::diff_against_dir(&bundle, tmp.path()).unwrap();
    assert!(diffs.iter().all(|d| d.status == DiffStatus::Unchanged));

    // Spot-check critical generated SR Linux EVPN-VXLAN & Containerlab directives
    let clab_yml = &bundle.files["topology.clab.yml"];
    assert!(clab_yml.contains("spine-01:"));
    assert!(clab_yml.contains("leaf-04:"));
    assert!(clab_yml.contains("host-04:"));
    assert!(clab_yml.contains("127.0.0.1:18014:80"));

    let leaf03_cfg = &bundle.files["configs/leaf-03.cfg"];
    assert!(leaf03_cfg.contains("autonomous-system 65203"));
    assert!(leaf03_cfg.contains("network-instance bd-vlan10 interface ethernet-1/3.0"));
    assert!(leaf03_cfg.contains("network-instance bd-vlan30 interface ethernet-1/4.0"));
    assert!(leaf03_cfg.contains("network-instance tenant-prod type ip-vrf"));
    assert!(leaf03_cfg.contains("network-instance tenant-db type ip-vrf"));
    assert!(leaf03_cfg.contains("vxlan-interface 50001 ingress vni 50001"));
    assert!(leaf03_cfg.contains("vxlan-interface 50002 ingress vni 50002"));
    assert!(leaf03_cfg.contains("vxlan-interface 10 ingress vni 10010"));
    assert!(leaf03_cfg.contains("vxlan-interface 20 ingress vni 10020"));
    assert!(leaf03_cfg.contains("vxlan-interface 30 ingress vni 10030"));
}
