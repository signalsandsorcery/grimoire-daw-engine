//! Studio DAW session state (`WebTrack`, `WebScene`, freeze/unfreeze, plugin selection)
//! and `studio.*` JSON-RPC 2.0 [`MethodModule`] for `grimoire-web`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use cantrips::biquad::{Biquad, BiquadConfig, BiquadMode};
use cantrips::resample::Resampler;
use familiar_wasm_abi::{FAMILIAR_ABI_V1, FamiliarProcessor, GainProcessor, validate_and_process};
use grimoire_core::CoreError;
use grimoire_rpc::MethodModule;
use procession::{
    AudioId, AudioSource, Body as ProcBody, Caps, Config as ProcConfig, Lane, LaneId, LaneKind,
    PPQ, Plan, Player as ProcPlayer, PlayerCaps, Region, RegionId, Sequencer, Source, TestMap,
    Timeline, Window,
};
use scriptorium_codec::decode_any_bytes;
use serde_json::{Value, json};
use summoner_web::{LoadResolution, Wam2Descriptor, WebPluginHost, WebPluginSource};

/// Plugin id of the Surge XT WebAssembly port (`signalsandsorcery/surge-wasm-headless`, GPL-3.0-or-later), a web
/// instrument loaded by the browser at runtime and never linked into this crate.
pub const SURGE_XT_WASM: &str = "surge-xt-wasm";

/// Where the browser finds the Surge XT web instrument: its `.wasm`, registration module and preset manifest, as
/// served by `grimoire-web-serve` (`/plugins/` and `/patches/`).
pub fn surge_xt_web_instrument() -> WebPluginSource {
    WebPluginSource::WebInstrument {
        instrument_id: "surge-xt".into(),
        module_url: "/plugins/surge_headless.wasm".into(),
        register_url: "/plugins/surge_headless.worklet.mjs".into(),
        preset_manifest_url: Some("/patches/preset-manifest.json".into()),
    }
}

/// Nominal 1-minute freeze ceiling at 48 kHz (scaled dynamically per session sample rate in [`StudioSession::max_frozen_frames`]).
pub const MAX_FROZEN_FRAMES: usize = 48_000 * 60;

/// Decodes WAV, RF64, BW64, AIFF, AIFC, QOA, or FLAC bytes into stereo `(left, right, source_sample_rate)`
/// and resamples to `target_rate` via [`cantrips::resample::Resampler`] (compensating filter group delay)
/// whenever the file's sample rate differs from `target_rate`.
pub fn decode_and_resample_stereo(
    bytes: &[u8],
    target_rate: u32,
) -> Result<(Vec<f32>, Vec<f32>, u32), String> {
    let decoded = decode_any_bytes(bytes, 2).map_err(|e| format!("{e}"))?;
    if decoded.frames == 0 || decoded.channels == 0 {
        return Err("empty audio clip".into());
    }
    let src_rate = (decoded.sample_rate.round() as u32).clamp(4_000, 768_000);
    let dst_rate = target_rate.clamp(4_000, 768_000);
    let ch0_slice = decoded.channel(0);
    let ch1_slice = if decoded.channels >= 2 {
        decoded.channel(1)
    } else {
        ch0_slice
    };
    if src_rate == dst_rate {
        return Ok((ch0_slice.to_vec(), ch1_slice.to_vec(), src_rate));
    }

    let mut resampler =
        Resampler::new(2, src_rate, dst_rate).map_err(|e| format!("resample init: {e}"))?;
    let lead_out = resampler.latency_frames().round() as usize;
    let expected = ((ch0_slice.len() as u128 * u128::from(dst_rate) + u128::from(src_rate) / 2)
        / u128::from(src_rate))
    .max(1) as usize;
    let total_target = expected + lead_out;
    let mut out_l = vec![0.0f32; total_target + 64];
    let mut out_r = vec![0.0f32; total_target + 64];

    let mut in_pos = 0usize;
    let mut out_pos = 0usize;
    while in_pos < ch0_slice.len() && out_pos < out_l.len() {
        let (cons, prod) = resampler.process(
            &[&ch0_slice[in_pos..], &ch1_slice[in_pos..]],
            &mut [&mut out_l[out_pos..], &mut out_r[out_pos..]],
        );
        if cons == 0 && prod == 0 {
            break;
        }
        in_pos += cons;
        out_pos += prod;
    }
    let zero_tail = [0.0f32; 1_088];
    let mut flushes = 0usize;
    while out_pos < total_target && flushes < 8 {
        let (_, prod) = resampler.process(
            &[&zero_tail, &zero_tail],
            &mut [&mut out_l[out_pos..], &mut out_r[out_pos..]],
        );
        out_pos += prod;
        flushes += 1;
        if prod == 0 {
            break;
        }
    }
    let trim_start = lead_out.min(out_pos);
    let end = (trim_start + expected).min(out_pos);
    Ok((
        out_l[trim_start..end].to_vec(),
        out_r[trim_start..end].to_vec(),
        src_rate,
    ))
}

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
    /// Stereo balance pan (`-1.0` = full left, `0.0` = center, `+1.0` = full right).
    pub pan: f32,
    /// Whether the track is muted.
    pub muted: bool,
    /// Whether the track is soloed.
    pub solo: bool,
    /// Chosen plugin ID (resolved via `SummonerWeb`).
    pub plugin_id: String,
    /// Whether the host renders this track's live sound (a web instrument, played from a Worker ring), so the
    /// engine renders only its frozen audio or clip and never its test tone.
    pub host_rendered: bool,
    /// Preset chosen for the track's instrument (a `preset-manifest.json` id), if any.
    pub preset_id: Option<String>,
    /// Bumped on every preset choice, so a host applying presets asynchronously can drop stale loads.
    pub preset_generation: u64,
    /// Whether the track is currently frozen.
    pub frozen: bool,
    /// Frozen left-channel PCM buffer (played back when `frozen == true`).
    pub frozen_audio: Vec<f32>,
    /// Frozen right-channel PCM buffer (if empty while `frozen_audio` is non-empty, `frozen_audio` is duplicated).
    pub frozen_audio_r: Vec<f32>,
    /// Playback cursor into `frozen_audio`.
    pub frozen_cursor: usize,
    /// Phase for live synthesis.
    pub phase: f32,
    /// Optional decoded left-channel audio clip (`Scriptorium` WAV/RF64/BW64/AIFF/QOA/FLAC) played by this track.
    pub clip: Vec<f32>,
    /// Optional decoded right-channel audio clip (if empty while `clip` is non-empty, `clip` is duplicated).
    pub clip_r: Vec<f32>,
    /// Playback cursor into `clip`.
    pub clip_cursor: usize,
}

/// A launchable scene using the numeric Studio handle space.
pub type WebScene = grimoire_core::scenes::Scene<u32, u32>;

const MAX_RECORD_FRAMES: usize = 48_000 * 10;

/// Active polyphonic WebMIDI / virtual keyboard voice.
#[derive(Clone, Copy, Debug)]
pub struct MidiVoice {
    /// MIDI note number (`0..=127`).
    pub key: u8,
    /// Normalized velocity (`0.0..=1.0`).
    pub velocity: f32,
    /// Oscillator phase (`0.0..1.0`).
    pub phase: f32,
}

/// Active `Procession` timeline region state.
#[derive(Clone, Copy, Debug)]
pub struct TimelinePlayback {
    /// Whether `Procession` timeline gating is enabled.
    pub enabled: bool,
    /// Current sample frame cursor.
    pub frame_cursor: u64,
    /// Whether the timeline region is currently active.
    pub region_active: bool,
}

/// Shared Studio DAW session state (tracks, scenes, timeline, MIDI, recording, plugin host).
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
    /// `Procession` timeline player (pre-allocated).
    pub proc_player: ProcPlayer,
    /// Pre-allocated block events scratch for `Procession`.
    pub proc_events: Vec<(u32, ProcBody)>,
    /// Timeline playback state.
    pub timeline: TimelinePlayback,
    /// Active MIDI voices (pre-allocated capacity).
    pub midi_voices: Vec<MidiVoice>,
    /// Whether audio input recording is armed.
    pub record_armed: bool,
    /// Pre-allocated recording buffer.
    pub recorded_pcm: Vec<f32>,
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
        web_host.register(SURGE_XT_WASM, surge_xt_web_instrument());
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

        let rate = sample_rate.clamp(4_000, 768_000);
        let max_rec = (rate as usize).saturating_mul(10);
        let default_track = WebTrack {
            id: 1,
            name: "Track 1".into(),
            tone_hz: 220.0,
            gain: 0.8,
            pan: 0.0,
            muted: false,
            solo: false,
            plugin_id: "familiar:gain".into(),
            host_rendered: false,
            preset_id: None,
            preset_generation: 0,
            frozen: false,
            frozen_audio: Vec::new(),
            frozen_audio_r: Vec::new(),
            frozen_cursor: 0,
            phase: 0.0,
            clip: Vec::new(),
            clip_r: Vec::new(),
            clip_cursor: 0,
        };

        Self {
            sample_rate: rate,
            playing: false,
            tracks: vec![default_track],
            scenes: Vec::new(),
            web_host,
            proc_player: ProcPlayer::new(PlayerCaps {
                queued_events: 256,
                held_notes: 32,
                lanes: 8,
            }),
            proc_events: Vec::with_capacity(64),
            timeline: TimelinePlayback {
                enabled: false,
                frame_cursor: 0,
                region_active: false,
            },
            midi_voices: Vec::with_capacity(16),
            record_armed: false,
            recorded_pcm: Vec::with_capacity(max_rec),
            next_track_id: 2,
            next_scene_id: 1,
        }
    }

    /// Rate-scaled 60-second freeze frame cap for this session (`sample_rate * 60`).
    pub fn max_frozen_frames(&self) -> usize {
        (self.sample_rate as usize)
            .saturating_mul(60)
            .max(MAX_FROZEN_FRAMES)
    }

    /// Rate-scaled 10-second live recording frame cap for this session (`sample_rate * 10`).
    pub fn max_record_frames(&self) -> usize {
        (self.sample_rate as usize)
            .saturating_mul(10)
            .max(MAX_RECORD_FRAMES)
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
            pan: 0.0,
            muted: false,
            solo: false,
            host_rendered: self.is_web_instrument(&resolved),
            plugin_id: resolved,
            preset_id: None,
            preset_generation: 0,
            frozen: false,
            frozen_audio: Vec::new(),
            frozen_audio_r: Vec::new(),
            frozen_cursor: 0,
            phase: 0.0,
            clip: Vec::new(),
            clip_r: Vec::new(),
            clip_cursor: 0,
        });
        Ok(id)
    }

    /// Sets stereo pan (`-1.0..=1.0`, `0.0` = center) on `track_id`.
    pub fn set_track_pan(&mut self, track_id: u32, pan: f32) -> Result<(), CoreError> {
        let track = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .ok_or_else(|| CoreError::Unsupported {
                reason: format!("unknown track {track_id}"),
            })?;
        if pan.is_finite() {
            track.pan = pan.clamp(-1.0, 1.0);
        }
        Ok(())
    }

    /// Decodes WAV/RF64/BW64/AIFF/AIFC/QOA/FLAC audio bytes via `Scriptorium`, resamples automatically
    /// to `self.sample_rate` via `Cantrips` if the clip rate differs, and attaches stereo channels to `track_id`.
    pub fn load_clip_bytes(&mut self, track_id: u32, bytes: &[u8]) -> Result<usize, CoreError> {
        let (clip_l, clip_r, _src_rate) = decode_and_resample_stereo(bytes, self.sample_rate)
            .map_err(|e| CoreError::Unsupported {
                reason: format!("audio decode failed: {e}"),
            })?;
        let len = clip_l.len();
        let track = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .ok_or_else(|| CoreError::Unsupported {
                reason: format!("unknown track {track_id}"),
            })?;
        track.clip = clip_l;
        track.clip_r = clip_r;
        track.clip_cursor = 0;
        Ok(len)
    }

    /// Chooses a plugin for `track_id`, resolving desktop fallbacks via `SummonerWeb`.
    pub fn choose_plugin(&mut self, track_id: u32, plugin_id: &str) -> Result<String, CoreError> {
        let resolved = self.resolve_effective_plugin(plugin_id)?;
        let host_rendered = self.is_web_instrument(&resolved);
        let track = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .ok_or_else(|| CoreError::Unsupported {
                reason: format!("unknown track {track_id}"),
            })?;
        track.plugin_id = resolved.clone();
        track.host_rendered = host_rendered;
        Ok(resolved)
    }

    /// Whether `plugin_id` is a web instrument, whose sound the host renders.
    pub fn is_web_instrument(&self, plugin_id: &str) -> bool {
        matches!(
            self.web_host.source(plugin_id),
            Some(WebPluginSource::WebInstrument { .. })
        )
    }

    /// How the browser loads `plugin_id`: for a web instrument, its id, `.wasm`, registration module and preset
    /// manifest as JSON (`instrumentId`, `moduleUrl`, `registerUrl`, `presetManifestUrl`); `None` otherwise.
    pub fn web_instrument_info(&self, plugin_id: &str) -> Option<Value> {
        match self.web_host.resolve_load(plugin_id).ok()? {
            LoadResolution::InBrowserInstrument {
                instrument_id,
                module_url,
                register_url,
                preset_manifest_url,
            } => Some(json!({
                "instrumentId": instrument_id,
                "moduleUrl": module_url,
                "registerUrl": register_url,
                "presetManifestUrl": preset_manifest_url,
            })),
            _ => None,
        }
    }

    /// Freezes `track_id` with stereo audio the host rendered (a web instrument's offline render), keeping
    /// both `left` and `right` channels up to [`StudioSession::max_frozen_frames`].
    pub fn freeze_track_pcm(
        &mut self,
        track_id: u32,
        left: &[f32],
        right: &[f32],
    ) -> Result<usize, CoreError> {
        let cap = self.max_frozen_frames();
        let n = left.len().min(right.len()).min(cap);
        if n == 0 {
            return Err(CoreError::Unsupported {
                reason: "no frames to freeze".into(),
            });
        }
        let track = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .ok_or_else(|| CoreError::Unsupported {
                reason: format!("unknown track {track_id}"),
            })?;
        let mut fl = Vec::with_capacity(n);
        let mut fr = Vec::with_capacity(n);
        for (&l, &r) in left[..n].iter().zip(&right[..n]) {
            if l.is_finite() && r.is_finite() {
                fl.push(l);
                fr.push(r);
            } else {
                fl.push(0.0);
                fr.push(0.0);
            }
        }
        track.frozen_audio = fl;
        track.frozen_audio_r = fr;
        track.frozen_cursor = 0;
        track.frozen = true;
        Ok(n)
    }

    /// Chooses `preset_id` for `track_id`'s instrument and returns the choice's generation.
    ///
    /// The engine only records the choice. The host fetches the preset and its assets, loads them into a standby
    /// instrument instance and crossfades to it; it applies a load only if its generation is still the track's.
    pub fn choose_preset(&mut self, track_id: u32, preset_id: &str) -> Result<u64, CoreError> {
        if preset_id.is_empty() || preset_id.len() > 512 {
            return Err(CoreError::Unsupported {
                reason: "a preset id is 1 to 512 bytes".into(),
            });
        }
        let track = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .ok_or_else(|| CoreError::Unsupported {
                reason: format!("unknown track {track_id}"),
            })?;
        track.preset_id = Some(preset_id.to_string());
        track.preset_generation += 1;
        Ok(track.preset_generation)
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
            | LoadResolution::InBrowserInstrument { .. }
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
        let max_frozen = self.max_frozen_frames();
        let track = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id)
            .ok_or_else(|| CoreError::Unsupported {
                reason: format!("unknown track {track_id}"),
            })?;
        if track.host_rendered {
            return Err(CoreError::Unsupported {
                reason: format!(
                    "track {track_id} plays a web instrument: the host renders its freeze (grimoire_freeze_track_pcm)"
                ),
            });
        }

        let n = frames.clamp(64, max_frozen.min((rate as usize).max(48_000)));
        let mut dry = vec![0.0f32; n];
        let step = track.tone_hz.clamp(20.0, 4_000.0) / rate as f32;
        let mut phase = 0.0f32;
        for s in &mut dry {
            *s = 0.35 * (phase * core::f32::consts::TAU).sin();
            phase = (phase + step).fract();
        }

        let nyq_cap = (0.45 * f64::from(rate)).max(40.0);
        let mut eq = Biquad::new(
            f64::from(rate),
            BiquadConfig {
                mode: BiquadMode::LowPass,
                freq_hz: 6_000.0f64.min(nyq_cap),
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
        track.frozen_audio_r = wet_r;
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
        track.frozen_audio_r.clear();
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
        let active = grimoire_core::scenes::launch(&mut self.scenes, &scene_id)?;
        for track in &mut self.tracks {
            track.muted = !active.contains(&track.id);
        }
        Ok(())
    }

    /// Configures a `Procession` timeline arrangement of `bars` bars at `bpm` and compiles it.
    pub fn setup_timeline(&mut self, bars: u32, bpm: f64) -> Result<u64, CoreError> {
        let rate = self.sample_rate;
        let bars = bars.clamp(1, 16);
        let millibpm = (bpm.clamp(20.0, 300.0) * 1000.0).round() as u32;
        let length_ticks = i64::from(bars) * 4 * PPQ;
        let map = Arc::new(TestMap::new(rate, millibpm));
        let total_frames = ((f64::from(bars) * 4.0 * 60.0 / bpm.clamp(20.0, 300.0))
            * f64::from(rate))
        .round() as u64;

        let timeline = Timeline {
            lanes: vec![
                Lane::new(LaneId(1), LaneKind::Audio).with_region(Region::new(
                    RegionId(1),
                    0,
                    length_ticks,
                    Source::Audio {
                        id: AudioId(1),
                        window: Window::at(0),
                    },
                )),
            ],
            sources: vec![AudioSource {
                id: AudioId(1),
                frames: total_frames.max(1),
                sample_rate: rate,
            }],
            ..Timeline::default()
        };
        let cfg = ProcConfig::defaults(rate, 512, Caps::fitting(&timeline));
        let mut seq = Sequencer::new(cfg, map).map_err(|e| CoreError::Unsupported {
            reason: format!("procession sequencer error: {e:?}"),
        })?;
        seq.set_timeline(&timeline, 0)
            .map_err(|e| CoreError::Unsupported {
                reason: format!("procession timeline error: {e:?}"),
            })?;
        seq.play(0).map_err(|e| CoreError::Unsupported {
            reason: format!("procession play error: {e:?}"),
        })?;

        self.proc_player.clear();
        let mut plan = Plan::with_capacity(256);
        loop {
            plan.clear();
            let compiled = seq.compile(total_frames + 1024, &mut plan).map_err(|e| {
                CoreError::Unsupported {
                    reason: format!("procession compile error: {e:?}"),
                }
            })?;
            for &ev in plan.events() {
                self.proc_player
                    .push(ev)
                    .map_err(|_| CoreError::QueueFull {
                        kind: "procession_events",
                        capacity: 256,
                    })?;
            }
            if compiled.complete {
                break;
            }
        }
        self.timeline = TimelinePlayback {
            enabled: true,
            frame_cursor: 0,
            region_active: false,
        };
        Ok(total_frames)
    }

    /// Triggers a MIDI Note On (`key` 0..=127, `velocity` 0..=127).
    pub fn note_on(&mut self, key: u8, velocity: u8) {
        if velocity == 0 {
            self.note_off(key);
            return;
        }
        self.midi_voices.retain(|v| v.key != key);
        if self.midi_voices.len() < 16 {
            self.midi_voices.push(MidiVoice {
                key,
                velocity: f32::from(velocity) / 127.0,
                phase: 0.0,
            });
        }
    }

    /// Triggers a MIDI Note Off for `key`.
    pub fn note_off(&mut self, key: u8) {
        self.midi_voices.retain(|v| v.key != key);
    }

    /// Arms or disarms audio input recording (clearing prior buffer when arming).
    pub fn arm_record(&mut self, armed: bool) {
        if armed && !self.record_armed {
            self.recorded_pcm.clear();
        }
        self.record_armed = armed;
    }

    /// Appends captured microphone/input frames into the pre-allocated recording buffer.
    pub fn record_input(&mut self, samples: &[f32]) {
        if !self.record_armed {
            return;
        }
        let avail = self
            .recorded_pcm
            .capacity()
            .saturating_sub(self.recorded_pcm.len());
        let count = samples.len().min(avail);
        self.recorded_pcm.extend_from_slice(&samples[..count]);
    }

    /// Commits the recorded audio buffer to a new `WebTrack` and returns `(track_id, frames)`.
    pub fn commit_recording_to_track(&mut self, name: &str) -> Result<(u32, usize), CoreError> {
        if self.recorded_pcm.is_empty() {
            return Err(CoreError::Unsupported {
                reason: "no recorded audio frames to commit".into(),
            });
        }
        let frames = self.recorded_pcm.len();
        let id = self.next_track_id;
        self.next_track_id += 1;
        let clip = core::mem::take(&mut self.recorded_pcm);
        let clip_r = clip.clone();
        self.recorded_pcm = Vec::with_capacity(self.max_record_frames());
        self.record_armed = false;
        self.tracks.push(WebTrack {
            id,
            name: name.to_string(),
            tone_hz: 220.0,
            gain: 1.0,
            pan: 0.0,
            muted: false,
            solo: false,
            plugin_id: "familiar:gain".into(),
            host_rendered: false,
            preset_id: None,
            preset_generation: 0,
            frozen: false,
            frozen_audio: Vec::new(),
            frozen_audio_r: Vec::new(),
            frozen_cursor: 0,
            phase: 0.0,
            clip,
            clip_r,
            clip_cursor: 0,
        });
        Ok((id, frames))
    }

    /// Renders `frames` of summed active/frozen/clip tracks, `Procession` timeline gate, and MIDI voices into mono `out`.
    pub fn render_tracks(&mut self, out: &mut [f32]) {
        let n = out.len();
        let mut right = vec![0.0f32; n];
        self.render_tracks_stereo(out, &mut right);
        for (l, &r) in out.iter_mut().zip(right.iter()) {
            *l = 0.5 * (*l + r);
        }
    }

    /// Renders `min(out_l.len(), out_r.len())` stereo frames of summed active/frozen/clip tracks,
    /// `Procession` timeline gate, and MIDI voices with zero heap allocation.
    pub fn render_tracks_stereo(&mut self, out_l: &mut [f32], out_r: &mut [f32]) {
        let n = out_l.len().min(out_r.len());
        let out_l = &mut out_l[..n];
        let out_r = &mut out_r[..n];
        out_l.fill(0.0);
        out_r.fill(0.0);
        let rate = self.sample_rate as f32;

        // Render polyphonic MIDI voices even if timeline transport is stopped (live keyboard play)
        for voice in &mut self.midi_voices {
            let hz = 440.0 * 2.0f32.powf((f32::from(voice.key) - 69.0) / 12.0);
            let step = hz / rate;
            let amp = 0.25 * voice.velocity;
            for i in 0..n {
                let s = amp * (voice.phase * core::f32::consts::TAU).sin();
                out_l[i] += s;
                out_r[i] += s;
                voice.phase = (voice.phase + step).fract();
            }
        }

        if !self.playing {
            return;
        }

        if self.timeline.enabled {
            self.proc_events.clear();
            let proc_events = &mut self.proc_events;
            self.proc_player
                .render(self.timeline.frame_cursor, n as u32, &mut |off, ev| {
                    proc_events.push((off, ev.body));
                });
            let mut ev_idx = 0usize;
            for i in 0..n {
                while ev_idx < self.proc_events.len() && self.proc_events[ev_idx].0 <= i as u32 {
                    match self.proc_events[ev_idx].1 {
                        ProcBody::RegionStart { .. } => self.timeline.region_active = true,
                        ProcBody::RegionStop { .. } => self.timeline.region_active = false,
                        _ => {}
                    }
                    ev_idx += 1;
                }
            }
            self.timeline.frame_cursor += n as u64;
            if !self.timeline.region_active {
                return;
            }
        }

        let any_solo = self.tracks.iter().any(|t| t.solo);

        for track in &mut self.tracks {
            let enabled = if any_solo { track.solo } else { !track.muted };
            if !enabled {
                continue;
            }
            let pan = track.pan.clamp(-1.0, 1.0);
            // Balance pan law: unity (1.0, 1.0) at center 0.0, tapering opposite channel smoothly to 0.0 at extremes.
            let pan_l = (1.0 - pan).min(1.0);
            let pan_r = (1.0 + pan).min(1.0);

            if track.frozen && !track.frozen_audio.is_empty() {
                let len = track.frozen_audio.len();
                let has_r = track.frozen_audio_r.len() == len;
                for i in 0..n {
                    let idx = track.frozen_cursor % len;
                    let sl = track.frozen_audio[idx];
                    let sr = if has_r { track.frozen_audio_r[idx] } else { sl };
                    out_l[i] += sl * pan_l;
                    out_r[i] += sr * pan_r;
                    track.frozen_cursor = (track.frozen_cursor + 1) % len;
                }
            } else if !track.clip.is_empty() {
                let len = track.clip.len();
                let has_r = track.clip_r.len() == len;
                let g = track.gain.clamp(0.0, 2.0);
                for i in 0..n {
                    let idx = track.clip_cursor % len;
                    let sl = track.clip[idx] * g;
                    let sr = if has_r { track.clip_r[idx] * g } else { sl };
                    out_l[i] += sl * pan_l;
                    out_r[i] += sr * pan_r;
                    track.clip_cursor = (track.clip_cursor + 1) % len;
                }
            } else if !track.host_rendered {
                let step = track.tone_hz.clamp(20.0, 4_000.0) / rate;
                let g = track.gain.clamp(0.0, 2.0);
                for i in 0..n {
                    let s = 0.35 * g * (track.phase * core::f32::consts::TAU).sin();
                    out_l[i] += s * pan_l;
                    out_r[i] += s * pan_r;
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
                let resolved = s
                    .tracks
                    .iter()
                    .find(|t| t.id == id)
                    .map(|t| t.plugin_id.clone())
                    .unwrap_or_default();
                Ok(json!({
                    "trackId": id,
                    "trackCount": s.tracks.len(),
                    "pluginId": resolved,
                    "instrument": s.web_instrument_info(&resolved),
                }))
            }
            "track.choose_preset" => {
                let track_id = params.get("trackId").and_then(Value::as_u64).unwrap_or(0) as u32;
                let preset_id = params
                    .get("presetId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let generation = s.choose_preset(track_id, preset_id)?;
                Ok(json!({ "trackId": track_id, "presetId": preset_id, "generation": generation }))
            }
            "track.choose_plugin" => {
                let track_id = params.get("trackId").and_then(Value::as_u64).unwrap_or(1) as u32;
                let plugin_id = params
                    .get("pluginId")
                    .and_then(Value::as_str)
                    .unwrap_or("familiar:gain");
                let resolved = s.choose_plugin(track_id, plugin_id)?;
                Ok(json!({
                    "trackId": track_id,
                    "pluginId": resolved,
                    "instrument": s.web_instrument_info(&resolved),
                }))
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
            "timeline.setup" => {
                let bars = params.get("bars").and_then(Value::as_u64).unwrap_or(2) as u32;
                let bpm = params.get("bpm").and_then(Value::as_f64).unwrap_or(120.0);
                let total_frames = s.setup_timeline(bars, bpm)?;
                Ok(json!({ "bars": bars, "bpm": bpm, "totalFrames": total_frames }))
            }
            "midi.note_on" => {
                let key = params.get("key").and_then(Value::as_u64).unwrap_or(60) as u8;
                let velocity = params
                    .get("velocity")
                    .and_then(Value::as_u64)
                    .unwrap_or(100) as u8;
                s.note_on(key, velocity);
                Ok(json!({ "key": key, "velocity": velocity, "voices": s.midi_voices.len() }))
            }
            "midi.note_off" => {
                let key = params.get("key").and_then(Value::as_u64).unwrap_or(60) as u8;
                s.note_off(key);
                Ok(json!({ "key": key, "voices": s.midi_voices.len() }))
            }
            "record.arm" => {
                let armed = params.get("armed").and_then(Value::as_bool).unwrap_or(true);
                s.arm_record(armed);
                Ok(json!({ "armed": s.record_armed }))
            }
            "record.commit" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("Recorded Take");
                let (track_id, frames) = s.commit_recording_to_track(name)?;
                Ok(json!({ "trackId": track_id, "frames": frames }))
            }
            "track.list" => Ok(json!({
                "tracks": s.tracks.iter().map(|t| json!({
                    "trackId": t.id,
                    "name": t.name,
                    "pluginId": t.plugin_id,
                    "hostRendered": t.host_rendered,
                    "presetId": t.preset_id,
                    "presetGeneration": t.preset_generation,
                    "frozen": t.frozen,
                })).collect::<Vec<_>>(),
            })),
            "state" => Ok(json!({
                "tracks": s.tracks.len(),
                "scenes": s.scenes.len(),
                "midiVoices": s.midi_voices.len(),
                "recordArmed": s.record_armed,
                "recordedFrames": s.recorded_pcm.len(),
                "timelineEnabled": s.timeline.enabled,
            })),
            _ => Err(CoreError::Unsupported {
                reason: format!("unknown studio method: {method}"),
            }),
        }
    }
}
