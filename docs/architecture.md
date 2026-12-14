# Architecture Design — `dc-fabric-forge`

## Source-of-Truth Compilation Pipeline

`dc-fabric-forge` enforces a unidirectional automation flow modeled on enterprise NetDevOps pipelines, implemented natively in Rust:

```mermaid
flowchart TD
    A[intent/fabric.yaml] -->|fabric-forge seed| B[(NetBox 4.x SoT)]
    B -->|REST API Pagination| C[netbox-client::compile_from_netbox]
    C --> D[fabric-model::FabricTopology IR]
    D --> E[fabric-model::validate_topology]
    E -->|Invariant Pass| F[template-engine::FabricRenderer]
    F --> G[topology.clab.yml]
    F --> H[configs/*.cfg - Nokia SR Linux]
    F --> I[hosts/*.sh - Linux Endpoints]
    F --> J[inventory.json + checksums.json]
    D -->|fabric-forge docs| K[AS_BUILT.md + Mermaid + DOT]
    G & H & I -->|fabric-forge deploy| L[Containerlab EVPN-VXLAN Fabric]
    L <-->|JSON-RPC 2.0 + docker exec| M[fabric-verifier / push / backup / chaos / metrics]
```

## Control-Plane Architecture

- **Underlay (RFC 7938 eBGP)**:
  - Spines share ASN `65100`; each Leaf uses a unique private ASN (`65201`–`65204`).
  - Point-to-point `/31` subnets derived directly from NetBox cables (`172.16.<spine>.<offset>/31`).
  - Explicit RFC 8212 `routing-policy` (`export-underlay` / `accept-all`) advertises `system0/32` VTEP loopbacks with ECMP `maximum-paths 4`.
- **Overlay (MP-BGP EVPN over iBGP Route Reflectors)**:
  - Loopback-to-loopback (`system0` ↔ `system0`) peering under unified Overlay ASN `65000` (`local-as` with `prepend-global-as false`).
  - Spines operate as EVPN Route Reflectors (`route-reflector client true`, `cluster-id <system0>`).
  - Multi-tenant EVPN-VXLAN Symmetric IRB with Distributed Anycast Gateways (`irb0.<vid>`, virtual MAC `00:00:5e:00:01:01`).

## Multi-Tenant Isolation Model

| Tenant IP-VRF | L3 VNI | Route Target | MAC-VRFs / VLANs | Isolation Guarantee |
| :--- | :---: | :---: | :--- | :--- |
| `tenant-prod` | `50001` | `target:65000:50001` | `bd-vlan10` (VNI `10010`), `bd-vlan20` (VNI `10020`) | Full L2 VXLAN + L3 Symmetric IRB within `tenant-prod` |
| `tenant-db` | `50002` | `target:65000:50002` | `bd-vlan30` (VNI `10030`) | Strict VRF isolation — zero reachability to/from `tenant-prod` |
