//! Remote control surfaces: JSON-RPC 2.0 Unix-socket IPC, optional built-in LAN web remote
//! (responsive dark-glass HTML/CSS/JS control panel with optional bearer token auth),
//! and plugin manifest contract for post-v1.0 Lua/Wasm extensions.

pub mod rpc;
pub mod web;

pub use rpc::{RpcRequest, RpcResponse, start_rpc_server};
pub use web::{WebRemoteConfig, WebRemoteState, start_web_remote};

use serde::{Deserialize, Serialize};

/// Declarative sandbox manifest reserved for post-v1.0 plugin extensions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub permissions: Vec<String>,
}
