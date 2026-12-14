pub mod intent;
pub mod ir;
pub mod validate;

pub use intent::FabricIntent;
pub use ir::{
    srl_interface_to_clab, AccessPort, FabricTopology, HostNode, MacVrf, OverlayPeer, SwitchNode,
    SwitchRole, TenantVrf, TopologyLink, UnderlayPeer,
};
pub use validate::{validate_topology, ValidationError, ValidationReport};
