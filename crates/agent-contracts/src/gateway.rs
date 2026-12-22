use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A Clevis interface exposed through the controlled gateway.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClevisMethodDescriptor {
    pub name: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub input_schema: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClevisServiceDescriptor {
    pub path: String,
    #[serde(default)]
    pub version: Option<u32>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub methods: Vec<ClevisMethodDescriptor>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClevisDiscoverRequest {
    #[serde(default)]
    pub query: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClevisDiscoverResponse {
    #[serde(default)]
    pub services: Vec<ClevisServiceDescriptor>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClevisDescribeRequest {
    pub service: String,
    #[serde(default)]
    pub method: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClevisDescribeResponse {
    pub service: ClevisServiceDescriptor,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClevisInvokeRequest {
    pub service: String,
    pub method: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClevisInvokeResponse {
    #[serde(default)]
    pub output: Value,
}
