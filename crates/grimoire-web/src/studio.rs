//! Studio DAW session state (`WebTrack`, `WebScene`, freeze/unfreeze, plugin selection)
//! and `studio.*` JSON-RPC 2.0 [`MethodModule`] for `grimoire-web`.

use std::cell::RefCell;
use std::rc::Rc;

use cantrips::biquad::{Biquad, BiquadConfig, BiquadMode};
use familiar_wasm_abi::{FAMILIAR_ABI_V1, FamiliarProcessor, GainProcessor, validate_and_process};
use grimoire_core::CoreError;
use grimoire_rpc::MethodModule;
use scriptorium_codec::{decode as decode_wav_aiff, qoa};
use serde_json::{Value, json};
use summoner_web::{LoadResolution, Wam2Descriptor, WebPluginHost, WebPluginSource};

/// A track in the Studio-on-Web session.
#[derive(Clone, Debug)]
pub struct WebTrack {
    /// Track identifier.
    pub id: u32,
    /// Display name.
    pub name: String,
    /// Oscillator/generator frequency in Hz.
    pub tone_hz: f32,
    /// Linear track gain (`0.0..=2.0`).
    pub gain: f32,
    /// Whether the track is muted.
    pub muted: bool,
    /// Whether the track is soloed.
    pub solo: bool,
    /// Chosen plugin ID (resolved via `SummonerWeb`).
    pub plugin_id: String,
    /// Whether the track is currently frozen.
    pub frozen: bool,
    /// Frozen mono PCM buffer (played back when `frozen == true`).
    pub frozen_audio: Vec<f32>,
    /// Playback cursor into `frozen_audio`.
    pub frozen_cursor: usize,
    /// Phase for live synthesis.
    pub phase: f32,
    /// Optional decoded audio clip (`Scriptorium` QOA/WAV/AIFF) played by this track.
    pub clip: Vec<f32>,
    /// Playback cursor into `clip`.
    pub clip_cursor: usize,
}

/// A launchable scene selecting which tracks are active.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebScene {
    /// Scene identifier.
    pub id: u32,
    /// Scene name.
    pub name: String,
    /// Track IDs enabled when this scene is launched.
    pub active_tracks: Vec<u32>,
    /// Whether this scene is currently active.
    pub launched: bool,
}

/// Shared Studio DAW session state (tracks, scenes, plugin host).
pub struct StudioSession {
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Whether transport is playing.
    pub playing: bool,
    /// Tracks in the session.
    pub tracks: Vec<WebTrack>,
    /// Scenes in the session.
    pub scenes: Vec<WebScene>,
    /// Web plugin host (`FamiliarWasm`, `Wam2`, `CompanionNative`).
    pub web_host: WebPluginHost,
    next_track_id: u32,
    next_scene_id: u32,
}

impl StudioSession {
    /// Creates a new [`StudioSession`] with a default track and registered web plugins.
    pub fn new(sample_rate: u32) -> Self {
        let mut web_host = WebPluginHost::default();
        web_host.register(
            "familiar:gain",
            WebPluginSource::FamiliarWasm {
                module_uri: "/wasm/gain.wasm".into(),
            },
        );
        web_host.register(
            "surge-xt-wasm",
            WebPluginSource::FamiliarWasm {
                module_uri: "/wasm/surge-xt.wasm".into(),
            },
        );
        web_host.register(
            "wam2:dexed",
            WebPluginSource::Wam2 {
                bundle_url: "/wam2/dexed".into(),
                descriptor: Wam2Descriptor {
                    name: "Dexed".into(),
                    vendor: "Digital Suburban".into(),
                    version: "1.0.0".into(),
                    sdk_version: "2.0.0".into(),
                    has_audio_input: false,
                    has_audio_output: true,
                    has_midi_input: true,
                    is_instrument: true,
                },
            },
        );
        web_host.register(
            "vst3:surge-xt",
            WebPluginSource::CompanionNative {
                native_id: "vst3:surge-xt".into(),
                fallback_id: Some("surge-xt-wasm".into()),
            },
        );
        web_host.register(
            "vst3:native-only",
            WebPluginSource::CompanionNative {
                native_id: "vst3:native-only".into(),
                fallback_id: None,
            },
        );

        let default_track = WebTrack {
            id: 1,
            name: "Track 1".into(),
            tone_hz: 220.0,
            gain: 0.8,
            muted: false,
            solo: false,
            plugin_id: "familiar:gain".into(),
            frozen: false,
            frozen_audio: Vec::new(),
            frozen_cursor: 0,
            phase: 0.0,
            clip: Vec::new(),
            clip_cursor: 0,
        };

        Self {
            sample_rate: sample_rate.max(8_000),
            playing: false,
            tracks: vec![default_track],
            scenes: Vec::new(),
            web_host,
            next_track_id: 2,
            next_scene_id: 1,
        }
    }

    /// Generates and appends a new track with `name`, `tone_hz`, and `plugin_id`.
    pub fn generate_track(
        &mut self,
        name: &str,
        tone_hz: f32,
        plugin_id: &str,
    ) -> Result<u32, CoreError> {
        let resolved = self.resolve_effective_plugin(plugin_id)?;
        let id = self.next_track_id;
        self.next_track_id += 1;
        self.tracks.push(WebTrack {
            id,
            name: name.to_string(),
            tone_hz: tone_hz.clamp(20.0, 4_000.0),
            gain: 0.8,
            muted: false,
            solo: false,
            plugin_id: resolved,
            frozen: false,
            frozen_audio: Vec::new(),
            frozen_cursor: 0,
            phase: 0.0,
            clip: Vec::new(),
            clip_cursor: 0,
        });
        Ok(id)
    }

    /// Decodes QOA/WAV/AIFF audio bytes via `Scriptorium` and attaches them to `track_id`.
    pub fn load_clip_bytes(&mut self, track_id: u32, bytes: &[u8]) -> Result<usize, CoreError> {
        let mono = if bytes.len() >= 4 && &bytes[0..4] == b"qoaf" {
            let decoded = qoa::decode_qoa(bytes).map_err(|e| CoreError::Unsupported {
                reason: format!("qoa decode failed: {e}"),
            })?;
            decoded.channels.into_iter().next().unwrap_or_default()
        } else {
            let sound = decode_wav_aiff(bytes, 1).map_err(|e| CoreError::Unsupported {
                reason: format!("audio decode failed: {e}"),
            })?;
            sound.channel(0).to_vec()
        };
        if mono.is_empty() {
            return Err(CoreError::Unsupported {
                reason: "empty audio clip".into(),
            });
        }
        let len = mono.len();
        let track = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .ok_or_else(|| CoreError::Unsupported {
                reason: format!("unknown track {track_id}"),
            })?;
        track.clip = mono;
        track.clip_cursor = 0;
        Ok(len)
    }

    /// Chooses a plugin for `track_id`, resolving desktop fallbacks via `SummonerWeb`.
    pub fn choose_plugin(&mut self, track_id: u32, plugin_id: &str) -> Result<String, CoreError> {
        let resolved = self.resolve_effective_plugin(plugin_id)?;
        let track = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .ok_or_else(|| CoreError::Unsupported {
                reason: format!("unknown track {track_id}"),
            })?;
        track.plugin_id = resolved.clone();
        Ok(resolved)
    }

    fn resolve_effective_plugin(&self, plugin_id: &str) -> Result<String, CoreError> {
        let res = self
            .web_host
            .resolve_load(plugin_id)
            .map_err(|e| CoreError::Unsupported {
                reason: e.to_string(),
            })?;
        match res {
            LoadResolution::InWorkletWasm { .. }
            | LoadResolution::InBrowserWam2 { .. }
            | LoadResolution::ViaCompanionBridge { .. } => Ok(plugin_id.to_string()),
            LoadResolution::Unavailable {
                fallback_id: Some(fb),
                ..
            } => Ok(fb),
            LoadResolution::Unavailable { reason, .. } => Err(CoreError::Unsupported { reason }),
            _ => Err(CoreError::Unsupported {
                reason: "unsupported plugin resolution".into(),
            }),
        }
    }

    /// Freezes `track_id` by rendering `frames` of its synth + `Cantrips` EQ + `Familiar` plugin.
    pub fn freeze_track(&mut self, track_id: u32, frames: usize) -> Result<usize, CoreError> {
        let rate = self.sample_rate;
        let track = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .ok_or_else(|| CoreError::Unsupported {
                reason: format!("unknown track {track_id}"),
            })?;

        let n = frames.clamp(64, 48_000);
        let mut dry = vec![0.0f32; n];
        let step = track.tone_hz.clamp(20.0, 4_000.0) / rate as f32;
        let mut phase = 0.0f32;
        for s in &mut dry {
            *s = 0.35 * (phase * core::f32::consts::TAU).sin();
            phase = (phase + step).fract();
        }

        let mut eq = Biquad::new(
            f64::from(rate),
            BiquadConfig {
                mode: BiquadMode::LowPass,
                freq_hz: 6_000.0,
                q: core::f64::consts::FRAC_1_SQRT_2,
            },
        );
        eq.process_block(&mut dry);

        let mut proc = GainProcessor::default();
        proc.prepare(rate, n);
        proc.set_param(0, track.gain.clamp(0.0, 2.0));
        let mut wet_l = vec![0.0f32; n];
        let mut wet_r = vec![0.0f32; n];
        validate_and_process(
            &mut proc,
            FAMILIAR_ABI_V1,
            &[&dry, &dry],
            &mut [&mut wet_l, &mut wet_r],
            n,
        )
        .map_err(|e| CoreError::Unsupported {
            reason: format!("familiar freeze error: {e:?}"),
        })?;

        track.frozen_audio = wet_l;
        track.frozen_cursor = 0;
        track.frozen = true;
        Ok(n)
    }

    /// Unfreezes `track_id`, restoring its live plugin chain without leaving it silent.
    pub fn unfreeze_track(&mut self, track_id: u32) -> Result<String, CoreError> {
        let track = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .ok_or_else(|| CoreError::Unsupported {
                reason: format!("unknown track {track_id}"),
            })?;
        track.frozen = false;
        track.frozen_audio.clear();
        track.frozen_cursor = 0;
        Ok(track.plugin_id.clone())
    }

    /// Creates a new scene enabling `active_tracks`.
    pub fn create_scene(&mut self, name: &str, active_tracks: Vec<u32>) -> u32 {
        let id = self.next_scene_id;
        self.next_scene_id += 1;
        self.scenes.push(WebScene {
            id,
            name: name.to_string(),
            active_tracks,
            launched: false,
        });
        id
    }

    /// Launches `scene_id`, muting tracks not listed in the scene and unmuting listed tracks.
    pub fn launch_scene(&mut self, scene_id: u32) -> Result<(), CoreError> {
        let active = self
            .scenes
            .iter()
            .find(|s| s.id == scene_id)
            .map(|s| s.active_tracks.clone())
            .ok_or_else(|| CoreError::Unsupported {
                reason: format!("unknown scene {scene_id}"),
            })?;

        for scene in &mut self.scenes {
            scene.launched = scene.id == scene_id;
        }
        for track in &mut self.tracks {
            track.muted = !active.contains(&track.id);
        }
        Ok(())
    }

    /// Renders `frames` of summed active/frozen/clip tracks into `out` (mono).
    pub fn render_tracks(&mut self, out: &mut [f32]) {
        out.fill(0.0);
        if !self.playing {
            return;
        }
        let rate = self.sample_rate as f32;
        let any_solo = self.tracks.iter().any(|t| t.solo);

        for track in &mut self.tracks {
            let enabled = if any_solo { track.solo } else { !track.muted };
            if !enabled {
                continue;
            }
            if track.frozen && !track.frozen_audio.is_empty() {
                let len = track.frozen_audio.len();
                for s in out.iter_mut() {
                    *s += track.frozen_audio[track.frozen_cursor % len];
                    track.frozen_cursor = (track.frozen_cursor + 1) % len;
                }
            } else if !track.clip.is_empty() {
                let len = track.clip.len();
                let g = track.gain.clamp(0.0, 2.0);
                for s in out.iter_mut() {
                    *s += track.clip[track.clip_cursor % len] * g;
                    track.clip_cursor = (track.clip_cursor + 1) % len;
                }
            } else {
                let step = track.tone_hz.clamp(20.0, 4_000.0) / rate;
                let g = track.gain.clamp(0.0, 2.0);
                for s in out.iter_mut() {
                    *s += 0.35 * g * (track.phase * core::f32::consts::TAU).sin();
                    track.phase = (track.phase + step).fract();
                }
            }
        }
    }
}

/// JSON-RPC 2.0 `studio.*` [`MethodModule`] registered on `RpcAdapter`.
pub struct StudioRpcModule {
    session: Rc<RefCell<StudioSession>>,
}

impl StudioRpcModule {
    /// Creates a new [`StudioRpcModule`] backed by `session`.
    pub fn new(session: Rc<RefCell<StudioSession>>) -> Self {
        Self { session }
    }
}

impl MethodModule for StudioRpcModule {
    fn namespace(&self) -> &str {
        "studio"
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, CoreError> {
        let mut s = self.session.borrow_mut();
        match method {
            "track.generate" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("Generated Track");
                let tone_hz = params
                    .get("toneHz")
                    .and_then(Value::as_f64)
                    .unwrap_or(330.0) as f32;
                let plugin_id = params
                    .get("pluginId")
                    .and_then(Value::as_str)
                    .unwrap_or("familiar:gain");
                let id = s.generate_track(name, tone_hz, plugin_id)?;
                Ok(json!({ "trackId": id, "trackCount": s.tracks.len() }))
            }
            "track.choose_plugin" => {
                let track_id = params.get("trackId").and_then(Value::as_u64).unwrap_or(1) as u32;
                let plugin_id = params
                    .get("pluginId")
                    .and_then(Value::as_str)
                    .unwrap_or("familiar:gain");
                let resolved = s.choose_plugin(track_id, plugin_id)?;
                Ok(json!({ "trackId": track_id, "pluginId": resolved }))
            }
            "track.freeze" => {
                let track_id = params.get("trackId").and_then(Value::as_u64).unwrap_or(1) as u32;
                let frames = params
                    .get("frames")
                    .and_then(Value::as_u64)
                    .unwrap_or(1_024) as usize;
                let rendered = s.freeze_track(track_id, frames)?;
                Ok(json!({ "trackId": track_id, "frozen": true, "frames": rendered }))
            }
            "track.unfreeze" => {
                let track_id = params.get("trackId").and_then(Value::as_u64).unwrap_or(1) as u32;
                let plugin_id = s.unfreeze_track(track_id)?;
                Ok(json!({ "trackId": track_id, "frozen": false, "pluginId": plugin_id }))
            }
            "scene.create" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("Scene");
                let tracks = params
                    .get("tracks")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_u64)
                            .map(|v| v as u32)
                            .collect()
                    })
                    .unwrap_or_else(|| vec![1]);
                let id = s.create_scene(name, tracks);
                Ok(json!({ "sceneId": id, "sceneCount": s.scenes.len() }))
            }
            "scene.launch" => {
                let scene_id = params.get("sceneId").and_then(Value::as_u64).unwrap_or(1) as u32;
                s.launch_scene(scene_id)?;
                Ok(json!({ "sceneId": scene_id, "launched": true }))
            }
            "state" => Ok(json!({
                "tracks": s.tracks.len(),
                "scenes": s.scenes.len(),
            })),
            _ => Err(CoreError::Unsupported {
                reason: format!("unknown studio method: {method}"),
            }),
        }
    }
}
