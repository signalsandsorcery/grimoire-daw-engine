//! Studio scene launch for hosts that supply a complete control-thread snapshot.
use crate::MethodModule;
use grimoire_core::{
    CoreError,
    scenes::{Scene, launch},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    scene_id: String,
    scenes: Vec<String>,
    tracks: Vec<(String, String)>,
}

/// Register on the control adapter. No device, plugin or transport access required.
pub struct SceneModule;

impl MethodModule for SceneModule {
    fn namespace(&self) -> &str {
        "studio"
    }
    fn call(&mut self, method: &str, params: Value) -> Result<Value, CoreError> {
        let invalid = || CoreError::Unsupported {
            reason: "invalid scene snapshot".into(),
        };
        if method != "scene.launch" {
            return Err(CoreError::Unsupported {
                reason: "unknown scene method".into(),
            });
        }
        let snap: Snapshot = serde_json::from_value(params).map_err(|_| invalid())?;
        let mut index = BTreeMap::new();
        let mut scenes = Vec::with_capacity(snap.scenes.len());
        for id in snap.scenes {
            if id.is_empty() || index.insert(id.clone(), scenes.len()).is_some() {
                return Err(invalid());
            }
            scenes.push(Scene {
                id,
                name: String::new(),
                active_tracks: Vec::new(),
                launched: false,
            });
        }
        for (track, owner) in snap.tracks {
            if let Some(&i) = index.get(&owner) {
                scenes[i].active_tracks.push(track);
            }
        }
        let tracks = launch(&mut scenes, &snap.scene_id)?;
        Ok(json!({"sceneId":snap.scene_id,"launched":true,"activeTracks":tracks}))
    }
}
