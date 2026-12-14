# dc-fabric-forge

[![Fabric Forge CI](https://github.com/amir9367/dc-fabric-forge/actions/workflows/ci.yml/badge.svg)](https://github.com/amir9367/dc-fabric-forge/actions/workflows/ci.yml)

Automated **Multi-Tenant Spine-Leaf EVPN-VXLAN Data Center Fabric** running **Nokia SR Linux** inside **Containerlab**, generated 100% from a self-contained **NetBox 4.x** Source of Truth using a custom **8-crate Rust automation engine** (`fabric-forge`).

## Architecture

- **Source of Truth**: Self-contained NetBox 4.2 stack (`infra/netbox/docker-compose.yml`) holding Sites, Devices, Interfaces, IPAM (`/31` underlay links, `/32` `system0` VTEP loopbacks), Cables, ASNs, VRFs (`ip-vrf`), VLANs, Prefixes, Route Targets, and L2VPNs (`vxlan` VNIs).
- **Rust Automation Engine** (replaces Ansible/Nornir):
  - `fabric-model` — Strongly typed Fabric IR + pre-render structural & enterprise policy validator (RFC 6996 private ASNs, 24-bit VNI range, unicast Anycast GW MAC, `/31` pairs, overlapping subnet detection).
  - `netbox-client` — Async NetBox 4.x REST client, idempotent bootstrap seeder (`seed`), and strict SoT compiler (`render`).
  - `template-engine` — Strict **MiniJinja** template compiler + SHA-256 manifest + unified diff engine.
  - `fabric-docs` — Automatic **As-Built Documentation**, **Mermaid**, and **Graphviz DOT** topology diagram generator (`docs`).
  - `srl-client` — Async **Nokia SR Linux JSON-RPC 2.0** client for Day-2 config push, LLDP/BGP/interface/VXLAN state queries, running-config backups, and fault injection.
  - `clab-runner` — Containerlab & `docker exec` wrapper with transparent Linux/WSL2 support.
  - `fabric-verifier` — Concurrent control-plane (eBGP underlay, iBGP-EVPN overlay, LLDP cabling), data-plane (Anycast GW, L2 VXLAN, L3 Symmetric IRB, **Cross-Tenant VRF Isolation**), and SoT drift verification suite with **JSON, JUnit XML, and Markdown** reporting.
  - `fabric-cli` (`fabric-forge`) — Single binary CLI for the full Day-0, Day-1, and Day-2 lifecycle (`seed`, `render`, `diff`, `docs`, `deploy`, `status`, `backup`, `export-metrics`, `push`, `verify`, `chaos`, `destroy`).

## Multi-Tenant EVPN-VXLAN Topology (12 Nodes / 14 Cables)

- **2 Spines** (`spine-01`, `spine-02` — Nokia 7220 IXR-D3L, Global AS `65100`, EVPN Route Reflector AS `65000`)
- **4 Leafs** (`leaf-01..04` — Nokia 7220 IXR-D2L, AS `65201..65204`, EVPN-VXLAN VTEPs with Distributed Anycast Gateway)
- **2 Isolated Tenant IP-VRFs**:
  - `tenant-prod` (L3 VNI `50001`, RT `65000:50001`): `vlan-10` (VNI `10010`, `host-01` & `host-03`) + `vlan-20` (VNI `10020`, `host-02` & `host-04`)
  - `tenant-db` (L3 VNI `50002`, RT `65000:50002`): `vlan-30` (VNI `10030`, `host-05` & `host-06`) — strictly isolated from `tenant-prod`

See [docs/architecture.md](docs/architecture.md) for full protocol and addressing details.

## Quick Start

```bash
# 1. Run offline unit, snapshot & 12-node stateful NetBox E2E integration tests
cargo test --workspace

# 2. Start self-contained NetBox 4.2 (Web UI: http://127.0.0.1:8000, admin/admin)
docker compose -f infra/netbox/docker-compose.yml up -d

# 3. Seed NetBox idempotently from declarative intent
cargo run -p fabric-cli -- seed --intent intent/fabric.yaml

# 4. Compile NetBox SoT -> Containerlab topology, SR Linux configs, host scripts & As-Built docs
cargo run -p fabric-cli -- render
cargo run -p fabric-cli -- docs --out generated/docs
cargo run -p fabric-cli -- diff --fail-on-diff

# 5. Deploy inside Containerlab (on Linux or Containerlab WSL2 distro)
cargo run -p fabric-cli -- deploy --sudo

# 6. Live observability, backups & Prometheus metrics
cargo run -p fabric-cli -- status
cargo run -p fabric-cli -- backup --out generated/backups
cargo run -p fabric-cli -- export-metrics --out generated/fabric.prom

# 7. Run full control-plane, LLDP, multi-tenant data-plane & SoT drift verification
cargo run -p fabric-cli -- verify --json generated/verify-report.json --junit generated/junit.xml

# 8. Run automated Spine Failover Chaos Drill (disables spine-02, verifies ECMP failover, restores)
cargo run -p fabric-cli -- chaos --spine spine-02

# 9. Day-2 config sync after editing NetBox
cargo run -p fabric-cli -- render && cargo run -p fabric-cli -- push && cargo run -p fabric-cli -- verify
```

## Windows + WSL2 Note

Containerlab requires native Linux network namespace access to wire `veth` pairs and bridges and does **not** support running against Docker Desktop's WSL2 proxy backend. On Windows, run `deploy` / `verify` / `chaos` inside either:
1. The official dedicated **Containerlab WSL2 distribution** (`srl-labs/wsl-containerlab`), or
2. A WSL2 Linux distro with native **Docker CE + Containerlab** installed (`curl -sL https://containerlab.dev/setup | sudo -E bash -s "all"`).
