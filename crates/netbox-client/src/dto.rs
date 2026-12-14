use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Deserialize)]
pub struct PaginatedResponse<T> {
    pub count: usize,
    pub next: Option<String>,
    pub results: Vec<T>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IdRef {
    pub id: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub slug: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NestedIpRef {
    pub id: u64,
    pub address: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SiteDto {
    pub id: u64,
    pub name: String,
    pub slug: String,
    #[serde(default)]
    pub custom_fields: HashMap<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceDto {
    pub id: u64,
    pub name: String,
    pub role: IdRef,
    pub device_type: DeviceTypeRef,
    pub site: IdRef,
    pub primary_ip4: Option<NestedIpRef>,
    #[serde(default)]
    pub custom_fields: HashMap<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeviceTypeRef {
    pub id: u64,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub slug: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct InterfaceDto {
    pub id: u64,
    pub device: IdRef,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub untagged_vlan: Option<VlanRef>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VlanRef {
    pub id: u64,
    pub vid: u16,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IpAddressDto {
    pub id: u64,
    pub address: String,
    pub assigned_object_type: Option<String>,
    pub assigned_object_id: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CableTerminationDto {
    pub object_type: String,
    pub object_id: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CableDto {
    pub id: u64,
    #[serde(default)]
    pub a_terminations: Vec<CableTerminationDto>,
    #[serde(default)]
    pub b_terminations: Vec<CableTerminationDto>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RouteTargetRef {
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VrfDto {
    pub id: u64,
    pub name: String,
    pub rd: Option<String>,
    #[serde(default)]
    pub import_targets: Vec<RouteTargetRef>,
    #[serde(default)]
    pub export_targets: Vec<RouteTargetRef>,
    #[serde(default)]
    pub custom_fields: HashMap<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VlanDto {
    pub id: u64,
    pub vid: u16,
    pub name: String,
    #[serde(default)]
    pub custom_fields: HashMap<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PrefixDto {
    pub id: u64,
    pub prefix: String,
    pub vrf: Option<IdRef>,
    pub vlan: Option<VlanRef>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct L2VpnDto {
    pub id: u64,
    pub name: String,
    pub slug: String,
    pub identifier: Option<u64>,
    #[serde(default)]
    pub import_targets: Vec<RouteTargetRef>,
    #[serde(default)]
    pub export_targets: Vec<RouteTargetRef>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct L2VpnTerminationDto {
    pub id: u64,
    pub l2vpn: IdRef,
    pub assigned_object_type: String,
    pub assigned_object_id: u64,
}

pub fn cf_str(map: &HashMap<String, Value>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
}

pub fn cf_u64(map: &HashMap<String, Value>, key: &str) -> Option<u64> {
    map.get(key).and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_i64().and_then(|i| u64::try_from(i).ok()))
            .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
    })
}
