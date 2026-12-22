//! Scene membership independent of storage, IPC, device and audio host.
use crate::CoreError;

/// A launchable scene. Hosts may retain their existing ID types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scene<K, T> {
    /// Stable scene identifier.
    pub id: K,
    /// Display name.
    pub name: String,
    /// Track identifiers enabled by this scene.
    pub active_tracks: Vec<T>,
    /// Set only for the current scene.
    pub launched: bool,
}

/// Select exactly one scene. Invalid IDs leave the previous selection intact.
/// The returned membership is independent of user mute and solo settings.
pub fn launch<'a, K: Eq, T>(scenes: &'a mut [Scene<K, T>], id: &K) -> Result<&'a [T], CoreError> {
    let selected =
        scenes
            .iter()
            .position(|s| s.id == *id)
            .ok_or_else(|| CoreError::Unsupported {
                reason: "unknown scene".into(),
            })?;
    for (i, s) in scenes.iter_mut().enumerate() {
        s.launched = i == selected;
    }
    Ok(&scenes[selected].active_tracks)
}
