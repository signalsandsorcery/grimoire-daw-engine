//! Control-thread JSON-RPC adapter. Use a separate instance from audio nodes.
use grimoire_core::{GrimoireCore, NullPluginHost, WorkBudget};
use grimoire_rpc::{RpcAdapter, scenes::SceneModule};
use std::cell::RefCell;
struct Control {
    rpc: RpcAdapter<NullPluginHost>,
    request: Vec<u8>,
    response: String,
}
impl Control {
    fn new() -> Self {
        let mut rpc = RpcAdapter::new(GrimoireCore::new(NullPluginHost, 48000));
        rpc.register_module(Box::new(SceneModule));
        Self {
            rpc,
            request: Vec::new(),
            response: String::new(),
        }
    }
    fn dispatch(&mut self) {
        self.response = self.rpc.handle_json(
            std::str::from_utf8(&self.request).unwrap_or_default(),
            WorkBudget {
                max_units: 1024,
                has_background_executor: false,
            },
        );
    }
}
thread_local!(static CONTROL:RefCell<Control>=RefCell::new(Control::new()));

#[unsafe(no_mangle)]
pub extern "C" fn rpc_input(len: usize) -> *mut u8 {
    CONTROL.with_borrow_mut(|c| {
        if len == 0 || len > 1024 * 1024 {
            return std::ptr::null_mut();
        }
        c.request.resize(len, 0);
        c.request.as_mut_ptr()
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn rpc_dispatch() -> *const u8 {
    CONTROL.with_borrow_mut(|c| {
        c.dispatch();
        c.response.as_ptr()
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn rpc_length() -> usize {
    CONTROL.with_borrow(|c| c.response.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    #[test]
    fn select_exclusively_even_when_empty() {
        let mut control = Control::new();
        for (id, want) in [
            ("a", json!(["one", "three"])),
            ("b", json!(["two"])),
            ("c", json!([])),
            ("a", json!(["one", "three"])),
            ("gone", Value::Null),
        ] {
            control.request=json!({"jsonrpc":"2.0","method":"studio.scene.launch","id":7,
                "params":{"sceneId":id,"scenes":["a","b","c"],"tracks":[["one","a"],["two","b"],["three","a"],["stale","gone"]]}}).to_string().into_bytes();
            control.dispatch();
            let reply: Value = serde_json::from_str(&control.response).unwrap();
            assert_eq!(reply["id"], 7);
            assert_eq!(reply["result"]["activeTracks"], want);
            assert_eq!(reply.get("error").is_some(), id == "gone");
        }
    }
}
