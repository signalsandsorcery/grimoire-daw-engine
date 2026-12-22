//! `grimoire-rpc`: JSON-RPC 2.0 wire and storage-scheme adapter over [`grimoire_core`].
//!
//! Keeps string parsing, scheme dispatch (`"fs"`, `"opfs"`, `"memory"`), and product [`MethodModule`]
//! routing out of `grimoire-core`.
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

pub mod scenes;

use std::collections::BTreeMap;

use grimoire_core::{CoreCommand, CoreError, GrimoireCore, PluginHost, ProjectId, WorkBudget};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// External storage handle mapped by this adapter to an opaque [`ProjectId`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageHandle {
    /// Storage provider scheme (`"fs"`, `"opfs"`, `"memory"`).
    pub scheme: String,
    /// Provider-scoped identifier.
    pub id: String,
}

/// Extension module for product-specific JSON-RPC namespaces (e.g. Studio, Arranger).
pub trait MethodModule {
    /// Namespace prefix.
    fn namespace(&self) -> &str;
    /// Handles a method within this namespace.
    fn call(&mut self, method: &str, params: Value) -> Result<Value, CoreError>;
}

#[derive(Deserialize)]
struct RpcRequest {
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

/// JSON-RPC 2.0 adapter wrapping [`GrimoireCore`].
pub struct RpcAdapter<H: PluginHost> {
    core: GrimoireCore<H>,
    handles: BTreeMap<(String, String), ProjectId>,
    next_project_id: u64,
    modules: BTreeMap<String, Box<dyn MethodModule>>,
}

impl<H: PluginHost> RpcAdapter<H> {
    /// Wraps a [`GrimoireCore`].
    pub fn new(core: GrimoireCore<H>) -> Self {
        Self {
            core,
            handles: BTreeMap::new(),
            next_project_id: 1,
            modules: BTreeMap::new(),
        }
    }

    /// Registers a product-specific [`MethodModule`].
    pub fn register_module(&mut self, module: Box<dyn MethodModule>) {
        self.modules.insert(module.namespace().to_string(), module);
    }

    /// Accesses the underlying [`GrimoireCore`].
    pub fn core_mut(&mut self) -> &mut GrimoireCore<H> {
        &mut self.core
    }

    /// Processes one JSON-RPC 2.0 request line.
    pub fn handle_json(&mut self, line: &str, budget: WorkBudget) -> String {
        let req: RpcRequest = match serde_json::from_str(line) {
            Ok(r) => r,
            Err(e) => {
                return json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                })
                .to_string();
            }
        };

        if req.jsonrpc.as_deref() != Some("2.0") {
            return json!({
                "jsonrpc": "2.0",
                "id": req.id.unwrap_or(Value::Null),
                "error": { "code": -32600, "message": "invalid jsonrpc version" }
            })
            .to_string();
        }

        let id = req.id.unwrap_or(Value::Null);
        match self.dispatch(&req.method, req.params, budget) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
            Err(CoreError::Unsupported { reason }) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32001, "message": reason }
            })
            .to_string(),
            Err(e) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32000, "message": e.to_string() }
            })
            .to_string(),
        }
    }

    fn dispatch(
        &mut self,
        method: &str,
        params: Value,
        budget: WorkBudget,
    ) -> Result<Value, CoreError> {
        match method {
            "system.ping" | "ping" => Ok(json!("pong")),
            "system.version" => Ok(json!({
                "engine": "grimoire-core",
                "version": env!("CARGO_PKG_VERSION"),
                "pluginBackend": self.core.plugin_backend_name(),
            })),
            "project.open" => {
                let handle: StorageHandle =
                    serde_json::from_value(params.get("handle").cloned().unwrap_or(Value::Null))
                        .map_err(|e| CoreError::Unsupported {
                            reason: format!("invalid handle: {e}"),
                        })?;
                let key = (handle.scheme, handle.id);
                let pid = if let Some(&existing) = self.handles.get(&key) {
                    existing
                } else {
                    let id = ProjectId(self.next_project_id);
                    self.next_project_id += 1;
                    self.handles.insert(key, id);
                    id
                };
                self.core.submit(
                    CoreCommand::OpenProject {
                        project: pid,
                        initial_revision: 1,
                    },
                    budget,
                )?;
                Ok(json!({ "ok": true, "projectId": pid.0 }))
            }
            "transport.play" => {
                let stamp = self.core.submit(
                    CoreCommand::Play {
                        activation_frame: 0,
                        tone_hz: 440.0,
                    },
                    budget,
                )?;
                Ok(json!({ "playing": true, "seq": stamp.seq }))
            }
            "transport.stop" => {
                let stamp = self.core.submit(
                    CoreCommand::Stop {
                        activation_frame: 0,
                    },
                    budget,
                )?;
                Ok(json!({ "playing": false, "seq": stamp.seq }))
            }
            _ => {
                if let Some((ns, rest)) = method.split_once('.')
                    && let Some(module) = self.modules.get_mut(ns)
                {
                    return module.call(rest, params);
                }
                Err(CoreError::Unsupported {
                    reason: format!("method not found: {method}"),
                })
            }
        }
    }
}
