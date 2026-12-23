//! The adapter's methods as a client sees them: one request line in, one answer line out.
use grimoire_core::{CoreError, GrimoireCore, NullPluginHost, WorkBudget};
use grimoire_rpc::scenes::SceneModule;
use grimoire_rpc::{MethodModule, RpcAdapter};
use serde_json::{Value, json};

const BUDGET: WorkBudget = WorkBudget {
    max_units: 64,
    has_background_executor: false,
};

struct Client(RpcAdapter<NullPluginHost>);

impl Client {
    fn new() -> Self {
        Self(RpcAdapter::new(GrimoireCore::new(NullPluginHost, 48_000)))
    }

    fn line(&mut self, line: &str) -> Value {
        let answer = self.0.handle_json(line, BUDGET);
        assert!(!answer.contains('\n'), "one line: {answer}");
        let answer: Value = serde_json::from_str(&answer).expect("an answer is JSON");
        assert_eq!(answer["jsonrpc"], "2.0", "{answer}");
        assert!(
            answer.get("result").is_some() != answer.get("error").is_some(),
            "a result or an error, never both: {answer}"
        );
        answer
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params});
        let answer = self.line(&request.to_string());
        assert_eq!(answer["id"], 7, "{answer}");
        answer
    }

    fn open(&mut self, scheme: &str, id: &str) -> Value {
        let handle = json!({"handle": {"scheme": scheme, "id": id}});
        self.call("project.open", handle)["result"]["projectId"].clone()
    }

    fn peak(&mut self) -> f32 {
        let mut out = [0.0f32; 512];
        self.0.core_mut().render_block(&mut out);
        out.iter().fold(0.0, |m, v| m.max(v.abs()))
    }
}

#[test]
fn ping_and_version_need_no_project() {
    let mut c = Client::new();
    for name in ["ping", "system.ping"] {
        assert_eq!(c.call(name, Value::Null)["result"], "pong");
    }
    let version = c.call("system.version", Value::Null)["result"].clone();
    assert_eq!(version["engine"], "grimoire-core");
    assert_eq!(version["pluginBackend"], "none");
    assert_eq!(version["version"], env!("CARGO_PKG_VERSION"));
}

#[test]
fn an_answer_carries_the_id_of_its_request() {
    let mut c = Client::new();
    for id in [json!("a"), json!(0), json!(12.5)] {
        let request = json!({"jsonrpc": "2.0", "id": id, "method": "ping"});
        assert_eq!(c.line(&request.to_string())["id"], id);
    }
}

#[test]
fn a_broken_line_or_another_version_is_an_error_and_the_next_request_is_served() {
    let mut c = Client::new();
    let broken = c.line("{\"jsonrpc\": \"2.0\", ");
    assert_eq!(broken["error"]["code"], -32700, "{broken}");
    assert_eq!(broken["id"], Value::Null);
    for request in [
        json!({"id": 3, "method": "ping"}),
        json!({"jsonrpc": "1.0", "id": 3, "method": "ping"}),
    ] {
        let old = c.line(&request.to_string());
        assert_eq!(old["error"]["code"], -32600, "{old}");
        assert_eq!(old["id"], 3);
    }
    assert_eq!(c.call("ping", Value::Null)["result"], "pong");
}

#[test]
fn the_same_handle_is_the_same_project_and_the_scheme_counts() {
    let mut c = Client::new();
    let first = c.open("fs", "song");
    let other = c.open("opfs", "song");
    assert_ne!(first, other);
    assert_ne!(c.open("fs", "song 2"), first);
    assert_eq!(c.open("fs", "song"), first);
    assert_eq!(c.open("opfs", "song"), other);
}

#[test]
fn a_project_without_a_whole_handle_is_refused_and_none_is_open() {
    let mut c = Client::new();
    for params in [
        Value::Null,
        json!({}),
        json!({"handle": "fs:song"}),
        json!({"handle": {"scheme": "fs"}}),
    ] {
        let refused = c.call("project.open", params);
        let message = refused["error"]["message"].as_str().unwrap();
        assert!(message.contains("invalid handle"), "{refused}");
    }
    let play = c.call("transport.play", Value::Null);
    assert!(play.get("error").is_some(), "no project is open: {play}");
}

#[test]
fn play_is_heard_and_stop_is_silent() {
    let mut c = Client::new();
    c.open("memory", "song");
    assert_eq!(c.peak(), 0.0, "an opened project stands still");
    let play = c.call("transport.play", Value::Null)["result"].clone();
    assert_eq!(play["playing"], true);
    assert!(c.peak() > 0.0);
    let stop = c.call("transport.stop", Value::Null)["result"].clone();
    assert_eq!(stop["playing"], false);
    assert!(stop["seq"].as_u64() > play["seq"].as_u64(), "{play} {stop}");
    c.peak();
    assert_eq!(c.peak(), 0.0);
}

/// Answers with what it was asked.
struct Echo(&'static str);

impl MethodModule for Echo {
    fn namespace(&self) -> &str {
        self.0
    }
    fn call(&mut self, method: &str, params: Value) -> Result<Value, CoreError> {
        Ok(json!({"method": method, "params": params}))
    }
}

#[test]
fn a_module_gets_its_namespace_only_and_never_a_method_of_the_adapter() {
    let mut c = Client::new();
    let unknown = c.call("shop.item.buy", json!({"n": 1}));
    let message = unknown["error"]["message"].as_str().unwrap();
    assert!(message.contains("shop.item.buy"), "{unknown}");

    c.0.register_module(Box::new(Echo("shop")));
    c.0.register_module(Box::new(Echo("system")));
    let bought = c.call("shop.item.buy", json!({"n": 1}))["result"].clone();
    assert_eq!(bought, json!({"method": "item.buy", "params": {"n": 1}}));
    assert_eq!(c.call("system.ping", Value::Null)["result"], "pong");
    for other in ["shopping.buy", "shop", "store.buy"] {
        assert!(c.call(other, Value::Null).get("error").is_some(), "{other}");
    }
}

fn scenes(id: &str) -> Value {
    json!({
        "sceneId": id,
        "scenes": ["verse", "chorus", "empty"],
        "tracks": [["bass", "verse"], ["lead", "chorus"], ["drums", "verse"], ["lost", "bridge"]],
    })
}

#[test]
fn a_scene_starts_with_its_own_tracks_in_their_order() {
    let mut c = Client::new();
    c.0.register_module(Box::new(SceneModule));
    for (id, tracks) in [
        ("verse", json!(["bass", "drums"])),
        ("chorus", json!(["lead"])),
        ("empty", json!([])),
    ] {
        let launched = c.call("studio.scene.launch", scenes(id))["result"].clone();
        assert_eq!(launched["sceneId"], id);
        assert_eq!(launched["launched"], true);
        assert_eq!(launched["activeTracks"], tracks, "{id}");
    }
}

#[test]
fn a_scene_that_is_not_there_or_there_twice_is_refused() {
    let mut c = Client::new();
    c.0.register_module(Box::new(SceneModule));
    let mut twice = scenes("verse");
    twice["scenes"] = json!(["verse", "verse"]);
    let mut nameless = scenes("verse");
    nameless["scenes"] = json!(["verse", ""]);
    let mut no_tracks = scenes("verse");
    no_tracks.as_object_mut().unwrap().remove("tracks");
    for params in [scenes("bridge"), twice, nameless, no_tracks, Value::Null] {
        let refused = c.call("studio.scene.launch", params.clone());
        assert!(refused.get("error").is_some(), "{params}: {refused}");
    }
    let unknown = c.call("studio.scene.stop", scenes("verse"));
    assert!(unknown.get("error").is_some(), "{unknown}");
}
