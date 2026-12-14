# dc-fabric-forge

Automated **Spine-Leaf EVPN-VXLAN Data Center Fabric** running **Nokia SR Linux** inside **Containerlab**, generated 100% from a self-contained **NetBox 4.x** Source of Truth using a custom **Rust automation engine** (`fabric-forge`).

## Architecture

- **Source of Truth**: Self-contained NetBox 4.x stack (`infra/netbox/docker-compose.yml`) holding Sites, Devices, Interfaces, IPAM (`/31` underlay links, `/32` `system0` VTEP loopbacks), Cables, ASNs, VRFs (`ip-vrf`), VLANs, Prefixes, Route Targets, and L2VPNs (`vxlan` VNIs).
- **Rust Automation Engine** (replaces Ansible/Nornir):
  - `fabric-model` — Strongly typed Fabric IR + pre-render structural & addressing invariant validator.
  - `netbox-client` — Async NetBox 4.x REST client, idempotent bootstrap seeder (`seed`), and strict SoT compiler (`render`).
  - `template-engine` — Strict **MiniJinja** template compiler + SHA-256 manifest + unified diff engine.
  - `srl-client` — Async **Nokia SR Linux JSON-RPC 2.0** client for concurrent Day-2 config push and operational state queries.
  - `clab-runner` — Containerlab & `docker exec` wrapper with transparent Linux/WSL2 support.
  - `fabric-verifier` — Concurrent control-plane (eBGP underlay + iBGP-EVPN), data-plane (Anycast GW + L2 VXLAN + L3 Symmetric IRB), and SoT drift verification suite.
  - `fabric-cli` (`fabric-forge`) — Single binary CLI for the full lifecycle.

## Fabric Topology

- **2 Spines** (`spine-01`, `spine-02` — Nokia 7220 IXR-D3L, Global AS `65100`, EVPN RR AS `65000`)
- **4 Leafs** (`leaf-01..04` — Nokia 7220 IXR-D2L, AS `65201..65204`, EVPN VTEPs)
- **4 Tenant Hosts** (`host-01..04` — `network-multitool`, VLAN 10 / VNI `10010` & VLAN 20 / VNI `10020`, Tenant IP-VRF `tenant-prod` / L3 VNI `50001`)

## Quick Start

```bash
# 1. Run offline unit & mock integration tests
cargo test --workspace

# 2. Start self-contained NetBox 4.x (Web UI: http://127.0.0.1:8000, admin/admin)
docker compose -f infra/netbox/docker-compose.yml up -d

# 3. Seed NetBox idempotently from declarative intent
cargo run -p fabric-cli -- seed --intent intent/fabric.yaml

# 4. Compile NetBox SoT -> Containerlab topology, SR Linux configs & host scripts
cargo run -p fabric-cli -- render

# 5. Check zero drift
cargo run -p fabric-cli -- diff --fail-on-diff

# 6. Deploy inside Containerlab (on Linux or Containerlab WSL2 distro)
cargo run -p fabric-cli -- deploy --sudo

# 7. Run full control-plane, data-plane & SoT drift verification
cargo run -p fabric-cli -- verify

# 8. Day-2 config sync after editing NetBox
cargo run -p fabric-cli -- render && cargo run -p fabric-cli -- push && cargo run -p fabric-cli -- verify
```

## Windows + WSL2 Note

Containerlab requires native Linux network namespace access to wire `veth` pairs and bridges and does **not** support running against Docker Desktop's WSL2 proxy backend. On Windows, run `deploy` / `verify` inside either:
1. The official dedicated **Containerlab WSL2 distribution** (`srl-labs/wsl-containerlab`), or
2. A WSL2 Linux distro with native **Docker CE + Containerlab** installed (`curl -sL https://containerlab.dev/setup | sudo -E bash -s "all"`).
