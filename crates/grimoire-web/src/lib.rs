//! `grimoire-web`: zero-bundler Studio-on-Web WASM + `AudioWorklet` vertical slice.
//!
//! Wires `GrimoireCore` + `RpcAdapter`, `Leyline` audio graph, `Cantrips` (`Biquad`,
//! `StereoDelay`, `Limiter`), `Familiar` (`FAMILIAR_ABI_V1` `GainProcessor`),
//! `SummonerWeb` plugin resolution, and `Tapestry` OPFS split-transaction persistence.
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub mod studio;

use cantrips::biquad::{Biquad, BiquadConfig, BiquadMode};
use cantrips::delay::{DelayConfig, StereoDelay};
use cantrips::limiter::{Limiter, LimiterConfig};
use familiar_wasm_abi::{FAMILIAR_ABI_V1, FamiliarProcessor, GainProcessor, validate_and_process};
use grimoire_core::{CoreCommand, GrimoireCore, NullPluginHost, ProjectId, TxStatus, WorkBudget};
use grimoire_rpc::RpcAdapter;
use grimoire_tapestry_bridge::TapestryCommitAdapter;
use leyline::{
    Audio, Config as LeylineConfig, ConnectOptions, Control, Description, Env, Io, Node, NodeId,
    Ports, Process, When,
};
use summoner_web::{LoadResolution, WebPluginHost, WebPluginSource};
use tapestry_opfs::{OpfsSlabIo, OpfsSlabPool};
use tapestry_store::{AppInfo, FilePath, OpenOptions, Store};

use self::studio::{StudioRpcModule, StudioSession};

const MAX_RENDER_FRAMES: usize = 4_096;

#[inline]
fn delay_max_samples_for_rate(sample_rate: u32) -> usize {
    // 100 ms delay line capacity scaled to sample_rate (4,800 samples at 48 kHz; 76,800 at 768 kHz).
    ((sample_rate as usize) / 10).max(64)
}

/// Lock-free Studio parameters shared between control/RPC and the `Leyline` audio graph.
#[derive(Debug)]
pub struct StudioParams {
    tone_hz_bits: AtomicU32,
    track_gain_bits: AtomicU32,
    track_muted: AtomicBool,
    eq_freq_bits: AtomicU32,
    delay_mix_bits: AtomicU32,
}

impl Default for StudioParams {
    fn default() -> Self {
        Self {
            tone_hz_bits: AtomicU32::new(220.0f32.to_bits()),
            track_gain_bits: AtomicU32::new(0.8f32.to_bits()),
            track_muted: AtomicBool::new(false),
            eq_freq_bits: AtomicU32::new(6_000.0f32.to_bits()),
            delay_mix_bits: AtomicU32::new(0.25f32.to_bits()),
        }
    }
}

impl StudioParams {
    fn tone_hz(&self) -> f32 {
        f32::from_bits(self.tone_hz_bits.load(Ordering::Relaxed))
    }

    fn effective_gain(&self) -> f64 {
        if self.track_muted.load(Ordering::Relaxed) {
            0.0
        } else {
            f64::from(f32::from_bits(self.track_gain_bits.load(Ordering::Relaxed)))
        }
    }

    fn eq_freq(&self) -> f64 {
        f64::from(f32::from_bits(self.eq_freq_bits.load(Ordering::Relaxed)))
    }

    fn delay_mix(&self) -> f32 {
        f32::from_bits(self.delay_mix_bits.load(Ordering::Relaxed))
    }
}

#[derive(Clone, PartialEq)]
enum StudioNodeKind {
    BiquadEq,
    FamiliarGain,
    DelaySend,
    SafetyLimiter,
}

#[derive(Clone)]
struct StudioNode {
    kind: StudioNodeKind,
    params: Arc<StudioParams>,
}

enum StudioState {
    BiquadEq {
        eq_l: Biquad,
        eq_r: Biquad,
        last_freq: f64,
    },
    FamiliarGain {
        proc: GainProcessor,
    },
    DelaySend {
        delay: StereoDelay,
        delay_samples: usize,
        last_mix: f32,
    },
    SafetyLimiter {
        limiter: Option<Limiter>,
    },
}

impl Node for StudioNode {
    type State = StudioState;
    type Event = ();

    fn ports(&self) -> Ports<'_> {
        match self.kind {
            StudioNodeKind::BiquadEq
            | StudioNodeKind::FamiliarGain
            | StudioNodeKind::DelaySend
            | StudioNodeKind::SafetyLimiter => Ports::new(&[2], &[2]),
        }
    }

    fn compatible_with(&self, older: &Self) -> bool {
        self.kind == older.kind
    }

    fn make_state(&self, env: &Env) -> StudioState {
        match self.kind {
            StudioNodeKind::BiquadEq => {
                let nyq_cap = (0.45 * f64::from(env.sample_rate)).max(40.0);
                let freq_hz = self.params.eq_freq().clamp(40.0, nyq_cap);
                let cfg = BiquadConfig {
                    mode: BiquadMode::LowPass,
                    freq_hz,
                    q: core::f64::consts::FRAC_1_SQRT_2,
                };
                StudioState::BiquadEq {
                    eq_l: Biquad::new(f64::from(env.sample_rate), cfg),
                    eq_r: Biquad::new(f64::from(env.sample_rate), cfg),
                    last_freq: freq_hz,
                }
            }
            StudioNodeKind::FamiliarGain => {
                let mut proc = GainProcessor::default();
                proc.prepare(env.sample_rate, env.max_block as usize);
                StudioState::FamiliarGain { proc }
            }
            StudioNodeKind::DelaySend => {
                let mix = self.params.delay_mix().clamp(0.0, 1.0);
                let max_samples = delay_max_samples_for_rate(env.sample_rate);
                let delay_samples = (max_samples / 2).max(1);
                StudioState::DelaySend {
                    delay: StereoDelay::new(
                        max_samples,
                        DelayConfig {
                            delay_samples,
                            feedback: 0.3,
                            damping: 0.25,
                            mix,
                        },
                    ),
                    delay_samples,
                    last_mix: mix,
                }
            }
            StudioNodeKind::SafetyLimiter => StudioState::SafetyLimiter {
                limiter: Limiter::new(env.sample_rate, 2, LimiterConfig::SAFETY).ok(),
            },
        }
    }

    fn process(&self, state: &mut StudioState, cx: &mut Process<'_, ()>) {
        let frames = cx.frames();
        let sample_rate = cx.env().sample_rate;
        match state {
            StudioState::BiquadEq {
                eq_l,
                eq_r,
                last_freq,
            } => {
                let nyq_cap = (0.45 * f64::from(sample_rate)).max(40.0);
                let freq = self.params.eq_freq().clamp(40.0, nyq_cap);
                if (freq - *last_freq).abs() > 0.5 {
                    let cfg = BiquadConfig {
                        mode: BiquadMode::LowPass,
                        freq_hz: freq,
                        q: core::f64::consts::FRAC_1_SQRT_2,
                    };
                    eq_l.set_config(f64::from(sample_rate), cfg);
                    eq_r.set_config(f64::from(sample_rate), cfg);
                    *last_freq = freq;
                }
                let (inputs, mut outputs) = cx.split();
                let in_port = inputs.port(0);
                let (in_l, in_r) = (in_port.channel(0), in_port.channel(1));
                let mut out_port = outputs.port(0);
                let mut out_chs = out_port.iter_mut();
                let (Some(out_l), Some(out_r)) = (out_chs.next(), out_chs.next()) else {
                    return;
                };
                out_l[..frames].copy_from_slice(&in_l[..frames]);
                out_r[..frames].copy_from_slice(&in_r[..frames]);
                eq_l.process_block(&mut out_l[..frames]);
                eq_r.process_block(&mut out_r[..frames]);
            }
            StudioState::FamiliarGain { proc } => {
                proc.set_param(0, self.params.effective_gain().clamp(0.0, 2.0) as f32);
                let (inputs, mut outputs) = cx.split();
                let in_port = inputs.port(0);
                let (in_l, in_r) = (in_port.channel(0), in_port.channel(1));
                let mut out_port = outputs.port(0);
                let mut out_chs = out_port.iter_mut();
                let (Some(out_l), Some(out_r)) = (out_chs.next(), out_chs.next()) else {
                    return;
                };
                let _ = validate_and_process(
                    proc,
                    FAMILIAR_ABI_V1,
                    &[&in_l[..frames], &in_r[..frames]],
                    &mut [&mut out_l[..frames], &mut out_r[..frames]],
                    frames,
                );
            }
            StudioState::DelaySend {
                delay,
                delay_samples,
                last_mix,
            } => {
                let mix = self.params.delay_mix().clamp(0.0, 1.0);
                if (mix - *last_mix).abs() > 0.001 {
                    delay.set_config(DelayConfig {
                        delay_samples: *delay_samples,
                        feedback: 0.3,
                        damping: 0.25,
                        mix,
                    });
                    *last_mix = mix;
                }
                let (inputs, mut outputs) = cx.split();
                let in_port = inputs.port(0);
                let (in_l, in_r) = (in_port.channel(0), in_port.channel(1));
                let mut out_port = outputs.port(0);
                let mut out_chs = out_port.iter_mut();
                let (Some(out_l), Some(out_r)) = (out_chs.next(), out_chs.next()) else {
                    return;
                };
                for i in 0..frames {
                    let (ol, or) = delay.process_sample(in_l[i], in_r[i]);
                    out_l[i] = ol;
                    out_r[i] = or;
                }
            }
            StudioState::SafetyLimiter { limiter } => {
                let (inputs, mut outputs) = cx.split();
                let in_port = inputs.port(0);
                let (in_l, in_r) = (in_port.channel(0), in_port.channel(1));
                let mut out_port = outputs.port(0);
                let mut out_chs = out_port.iter_mut();
                let (Some(out_l), Some(out_r)) = (out_chs.next(), out_chs.next()) else {
                    return;
                };
                out_l[..frames].copy_from_slice(&in_l[..frames]);
                out_r[..frames].copy_from_slice(&in_r[..frames]);
                if let Some(lim) = limiter {
                    let _ = lim.process(&mut [&mut out_l[..frames], &mut out_r[..frames]]);
                }
            }
        }
    }
}

/// Stateful Studio-on-Web WASM engine wrapping `GrimoireCore`, `RpcAdapter`, `Leyline`,
/// `Cantrips`, `Familiar`, `SummonerWeb`, and `Tapestry` OPFS persistence.
pub struct WebEngine {
    rpc: RpcAdapter<NullPluginHost>,
    studio: Rc<RefCell<StudioSession>>,
    _graph_control: Control<StudioNode>,
    graph_audio: Audio<StudioNode>,
    params: Arc<StudioParams>,
    web_host: WebPluginHost,
    store: Store<OpfsSlabIo>,
    dry_in_l: Vec<f32>,
    dry_in_r: Vec<f32>,
    wet_out_l: Vec<f32>,
    wet_out_r: Vec<f32>,
    out_buf: Vec<f32>,
    sample_rate: u32,
    rpc_out: Vec<u8>,
    frame_cursor: u64,
    last_peak: f32,
}

impl WebEngine {
    /// Creates a new Studio-on-Web [`WebEngine`] at `sample_rate` (`4,000..=768,000` Hz).
    pub fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.clamp(4_000, 768_000);
        let pool = OpfsSlabPool::new();
        let mut opts = OpenOptions::read_write(AppInfo::new("grimoire-web", "0.1.0"));
        opts.volume_policy.allow_opfs_slab = true;
        let store =
            Store::create(pool.io(), opts).expect("in-memory OPFS slab store creates cleanly");
        let initial_rev = store.manifest().generation();

        let mut core = GrimoireCore::new(NullPluginHost, rate);
        let budget = WorkBudget {
            max_units: 16,
            has_background_executor: false,
        };
        let _ = core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(1),
                initial_revision: initial_rev,
            },
            budget,
        );

        let params = Arc::new(StudioParams::default());
        let mut lcfg = LeylineConfig::new(rate, MAX_RENDER_FRAMES as u32);
        lcfg.max_nodes = 16;
        lcfg.max_connections = 16;
        lcfg.max_fading_nodes = 16;
        lcfg.max_fading_connections = 16;
        lcfg.input_channels = 2;
        lcfg.output_channels = 2;
        let (mut graph_control, graph_audio) =
            leyline::new::<StudioNode>(lcfg).expect("valid Studio leyline config");

        let quiet = ConnectOptions::new().with_fade(false);
        let (n_eq, n_gain, n_delay, n_lim) = (NodeId(2), NodeId(3), NodeId(4), NodeId(5));
        let mut desc = Description::new();
        desc.add(
            n_eq,
            StudioNode {
                kind: StudioNodeKind::BiquadEq,
                params: Arc::clone(&params),
            },
        )
        .add(
            n_gain,
            StudioNode {
                kind: StudioNodeKind::FamiliarGain,
                params: Arc::clone(&params),
            },
        )
        .add(
            n_delay,
            StudioNode {
                kind: StudioNodeKind::DelaySend,
                params: Arc::clone(&params),
            },
        )
        .add(
            n_lim,
            StudioNode {
                kind: StudioNodeKind::SafetyLimiter,
                params: Arc::clone(&params),
            },
        )
        .connect_input_with(0, n_eq.port(0), quiet)
        .connect_with(n_eq.port(0), n_gain.port(0), quiet)
        .connect_with(n_gain.port(0), n_delay.port(0), quiet)
        .connect_with(n_delay.port(0), n_lim.port(0), quiet)
        .connect_output_with(n_lim.port(0), 0, quiet);
        graph_control
            .publish(desc, When::Asap)
            .expect("Studio leyline graph compiles");

        let mut web_host = WebPluginHost::default();
        web_host.register(
            "familiar:gain",
            WebPluginSource::FamiliarWasm {
                module_uri: "/wasm/gain.wasm".into(),
            },
        );
        web_host.register(
            "vst3:native-only",
            WebPluginSource::CompanionNative {
                native_id: "vst3:native-only".into(),
                fallback_id: None,
            },
        );

        let studio = Rc::new(RefCell::new(StudioSession::new(rate)));
        let mut rpc = RpcAdapter::new(core);
        rpc.register_module(Box::new(StudioRpcModule::new(Rc::clone(&studio))));

        Self {
            rpc,
            studio,
            _graph_control: graph_control,
            graph_audio,
            params,
            web_host,
            store,
            dry_in_l: vec![0.0; MAX_RENDER_FRAMES],
            dry_in_r: vec![0.0; MAX_RENDER_FRAMES],
            wet_out_l: vec![0.0; MAX_RENDER_FRAMES],
            wet_out_r: vec![0.0; MAX_RENDER_FRAMES],
            out_buf: vec![0.0; MAX_RENDER_FRAMES * 2],
            sample_rate: rate,
            rpc_out: Vec::new(),
            frame_cursor: 0,
            last_peak: 0.0,
        }
    }

    /// Active sample rate in Hz (`4,000..=768,000`).
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Starts deterministic playback at `tone_hz`.
    pub fn play(&mut self, tone_hz: f32) -> bool {
        let clamped_hz = if tone_hz.is_finite() {
            tone_hz.clamp(20.0, 4_000.0)
        } else {
            220.0
        };
        self.params
            .tone_hz_bits
            .store(clamped_hz.to_bits(), Ordering::Relaxed);
        {
            let mut st = self.studio.borrow_mut();
            st.playing = true;
            if let Some(t1) = st.tracks.first_mut() {
                t1.tone_hz = clamped_hz;
            }
        }
        let budget = WorkBudget {
            max_units: 16,
            has_background_executor: false,
        };
        self.rpc
            .core_mut()
            .submit(
                CoreCommand::Play {
                    activation_frame: self.frame_cursor,
                    tone_hz,
                },
                budget,
            )
            .is_ok()
    }

    /// Stops playback.
    pub fn stop(&mut self) -> bool {
        self.studio.borrow_mut().playing = false;
        let budget = WorkBudget {
            max_units: 16,
            has_background_executor: false,
        };
        self.rpc
            .core_mut()
            .submit(
                CoreCommand::Stop {
                    activation_frame: self.frame_cursor,
                },
                budget,
            )
            .is_ok()
    }

    /// Sets Track 1 gain (`0.0..=2.0`).
    pub fn set_track_gain(&self, gain: f32) {
        self.params
            .track_gain_bits
            .store(gain.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
    }

    /// Sets Track 1 mute state.
    pub fn set_track_mute(&self, muted: bool) {
        self.params.track_muted.store(muted, Ordering::Relaxed);
    }

    /// Sets `Cantrips` `Biquad` low-pass cutoff frequency in Hz (`40.0..=0.45 * sample_rate`).
    pub fn set_eq_freq(&self, freq_hz: f32) {
        let nyq_cap = (0.45 * self.sample_rate as f32).max(40.0);
        let clamped = if freq_hz.is_finite() {
            freq_hz.clamp(40.0, nyq_cap)
        } else {
            6_000.0f32.min(nyq_cap)
        };
        self.params
            .eq_freq_bits
            .store(clamped.to_bits(), Ordering::Relaxed);
    }

    /// Sets `Cantrips` `StereoDelay` wet/dry mix (`0.0..=1.0`).
    pub fn set_delay_mix(&self, mix: f32) {
        self.params
            .delay_mix_bits
            .store(mix.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    /// Resolves a plugin ID via `SummonerWeb`.
    pub fn resolve_plugin(&self, id: &str) -> Result<LoadResolution, String> {
        self.web_host.resolve_load(id).map_err(|e| e.to_string())
    }

    /// Commits the current Studio session parameters to `Tapestry` OPFS storage via split-tx ack.
    pub fn save_snapshot(&mut self) -> Result<u64, String> {
        let expected = self.rpc.core_mut().project_revision();
        // Each track's plugin and preset, so a reopened session loads the same sounds.
        let tracks: Vec<serde_json::Value> = self
            .studio
            .borrow()
            .tracks
            .iter()
            .map(|t| {
                serde_json::json!({
                    "trackId": t.id,
                    "pluginId": t.plugin_id,
                    "presetId": t.preset_id,
                })
            })
            .collect();
        let payload = format!(
            "{{\"gain\":{},\"muted\":{},\"eqHz\":{},\"delayMix\":{},\"toneHz\":{},\"tracks\":{}}}",
            f32::from_bits(self.params.track_gain_bits.load(Ordering::Relaxed)),
            self.params.track_muted.load(Ordering::Relaxed),
            self.params.eq_freq(),
            self.params.delay_mix(),
            self.params.tone_hz(),
            serde_json::Value::Array(tracks),
        )
        .into_bytes();

        let path = FilePath::new("session.json").map_err(|e| format!("{e:?}"))?;
        let status = TapestryCommitAdapter::commit_file(
            self.rpc.core_mut(),
            &mut self.store,
            expected,
            path,
            payload,
        )
        .map_err(|e| format!("{e:?}"))?;

        match status {
            TxStatus::Committed { revision, .. } => Ok(revision),
            other => Err(format!("unexpected tx status: {other:?}")),
        }
    }

    /// Reads the saved `session.json` snapshot back from `Tapestry` OPFS storage.
    pub fn read_snapshot(&self) -> Result<String, String> {
        let path = FilePath::new("session.json").map_err(|e| format!("{e:?}"))?;
        let bytes = self.store.read_file(&path).map_err(|e| format!("{e:?}"))?;
        String::from_utf8(bytes).map_err(|e| e.to_string())
    }

    /// Renders `frames` interleaved stereo samples through `StudioSession` + `Leyline` graph and returns count.
    pub fn render(&mut self, frames: usize) -> usize {
        let n = frames.min(MAX_RENDER_FRAMES);
        self.studio
            .borrow_mut()
            .render_tracks_stereo(&mut self.dry_in_l[..n], &mut self.dry_in_r[..n]);
        let mut outs = [&mut self.wet_out_l[..n], &mut self.wet_out_r[..n]];
        self.graph_audio.process(Io::new(
            n,
            &[&self.dry_in_l[..n], &self.dry_in_r[..n]],
            &mut outs,
        ));

        let mut peak = 0.0f32;
        for i in 0..n {
            let l = self.wet_out_l[i];
            let r = self.wet_out_r[i];
            peak = peak.max(l.abs()).max(r.abs());
            self.out_buf[i * 2] = l;
            self.out_buf[i * 2 + 1] = r;
        }
        self.frame_cursor += n as u64;
        self.last_peak = peak;
        n
    }

    /// Renders arbitrarily large blocks (`out_interleaved.len() / 2` stereo frames, even exceeding `4,096`)
    /// by slicing into zero-allocation `MAX_RENDER_FRAMES` sub-blocks. Returns total stereo frames written.
    pub fn render_into(&mut self, out_interleaved: &mut [f32]) -> usize {
        let total_frames = out_interleaved.len() / 2;
        let mut done = 0usize;
        let mut max_peak = 0.0f32;
        while done < total_frames {
            let chunk = (total_frames - done).min(MAX_RENDER_FRAMES);
            let n = self.render(chunk);
            max_peak = max_peak.max(self.last_peak);
            out_interleaved[done * 2..(done + n) * 2].copy_from_slice(&self.out_buf[..n * 2]);
            done += n;
            if n == 0 {
                break;
            }
        }
        self.last_peak = max_peak;
        done
    }

    /// Dispatches one JSON-RPC 2.0 request line and returns the JSON response bytes.
    pub fn handle_rpc(&mut self, req_json: &str) -> &[u8] {
        let budget = WorkBudget {
            max_units: 16,
            has_background_executor: false,
        };
        let resp = self.rpc.handle_json(req_json, budget);
        self.rpc_out.clear();
        self.rpc_out.extend_from_slice(resp.as_bytes());
        &self.rpc_out
    }

    /// Returns the interleaved stereo output slice from the last [`Self::render`] call.
    pub fn output_interleaved(&self, frames: usize) -> &[f32] {
        let n = frames.min(MAX_RENDER_FRAMES);
        &self.out_buf[..n * 2]
    }

    /// Returns the peak linear amplitude of the last rendered block.
    pub fn last_peak(&self) -> f32 {
        self.last_peak
    }

    /// Accesses the shared [`StudioSession`] (tracks, scenes, freeze/unfreeze, plugins).
    pub fn studio(&self) -> &Rc<RefCell<StudioSession>> {
        &self.studio
    }
}

thread_local! {
    static ENGINE: RefCell<Option<WebEngine>> = const { RefCell::new(None) };
}

fn with_engine<R>(f: impl FnOnce(&mut WebEngine) -> R) -> Option<R> {
    ENGINE.with(|cell| cell.borrow_mut().as_mut().map(f))
}

/// Initializes the global WASM `Grimoire` engine at `sample_rate`.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_init(sample_rate: u32) -> i32 {
    ENGINE.with(|cell| {
        *cell.borrow_mut() = Some(WebEngine::new(sample_rate));
    });
    0
}

/// Starts playback at `tone_hz`.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_play(tone_hz: f32) -> i32 {
    match with_engine(|e| e.play(tone_hz)) {
        Some(true) => 0,
        _ => -1,
    }
}

/// Stops playback.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_stop() -> i32 {
    match with_engine(|e| e.stop()) {
        Some(true) => 0,
        _ => -1,
    }
}

/// Sets Track 1 gain (`0.0..=2.0`).
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_set_track_gain(gain: f32) -> i32 {
    match with_engine(|e| e.set_track_gain(gain)) {
        Some(()) => 0,
        None => -1,
    }
}

/// Sets Track 1 mute (`0` = unmuted, non-zero = muted).
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_set_track_mute(muted: i32) -> i32 {
    match with_engine(|e| e.set_track_mute(muted != 0)) {
        Some(()) => 0,
        None => -1,
    }
}

/// Sets `Cantrips` `Biquad` EQ cutoff in Hz.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_set_eq_freq(freq_hz: f32) -> i32 {
    match with_engine(|e| e.set_eq_freq(freq_hz)) {
        Some(()) => 0,
        None => -1,
    }
}

/// Sets `Cantrips` `StereoDelay` wet/dry mix (`0.0..=1.0`).
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_set_delay_mix(mix: f32) {
    let _ = with_engine(|e| e.set_delay_mix(mix));
}

/// Triggers a MIDI Note On (`key` 0..=127, `velocity` 0..=127).
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_note_on(key: u8, velocity: u8) {
    let _ = with_engine(|e| e.studio.borrow_mut().note_on(key, velocity));
}

/// Triggers a MIDI Note Off for `key`.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_note_off(key: u8) {
    let _ = with_engine(|e| e.studio.borrow_mut().note_off(key));
}

/// Arms (`armed != 0`) or disarms (`0`) audio input recording.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_record_arm(armed: i32) {
    let _ = with_engine(|e| e.studio.borrow_mut().arm_record(armed != 0));
}

/// Records `frames` mono `f32` samples from `ptr` into the pre-allocated recording buffer.
///
/// # Safety
/// `ptr` must be valid for reads of `frames` `f32` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn grimoire_record_input(ptr: *const f32, frames: u32) {
    if ptr.is_null() || frames == 0 {
        return;
    }
    // SAFETY: caller guarantees `ptr` is valid for `frames` f32 elements.
    let samples = unsafe { core::slice::from_raw_parts(ptr, frames as usize) };
    let _ = with_engine(|e| e.studio.borrow_mut().record_input(samples));
}

/// Freezes `track_id` with `frames` frames of host-rendered stereo audio at `left` and `right` (a web instrument's
/// offline render). Returns the frames kept, or `-1` (no engine, unknown track, no frames).
///
/// # Safety
/// `left` and `right` must each be valid for reads of `frames` `f32` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn grimoire_freeze_track_pcm(
    track_id: u32,
    left: *const f32,
    right: *const f32,
    frames: u32,
) -> i32 {
    if left.is_null() || right.is_null() || frames == 0 {
        return -1;
    }
    // SAFETY: the caller guarantees both pointers are valid for `frames` f32 elements.
    let (l, r) = unsafe {
        (
            core::slice::from_raw_parts(left, frames as usize),
            core::slice::from_raw_parts(right, frames as usize),
        )
    };
    match with_engine(|e| e.studio.borrow_mut().freeze_track_pcm(track_id, l, r)) {
        Some(Ok(n)) => n as i32,
        _ => -1,
    }
}

/// Commits a `Tapestry` OPFS session snapshot and returns the committed revision (or `-1`).
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_save_snapshot() -> i64 {
    match with_engine(|e| e.save_snapshot()) {
        Some(Ok(rev)) => rev as i64,
        _ => -1,
    }
}

/// Tests `SummonerWeb` plugin resolution (`0` = `familiar:gain`, `1` = `vst3:native-only`).
/// Returns `1` if runnable in AudioWorklet, `0` if unavailable, `-1` on error.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_test_plugin(kind: u32) -> i32 {
    let id = match kind {
        0 => "familiar:gain",
        _ => "vst3:native-only",
    };
    match with_engine(|e| e.resolve_plugin(id)) {
        Some(Ok(LoadResolution::InWorkletWasm { .. })) => 1,
        Some(Ok(LoadResolution::Unavailable { .. })) => 0,
        _ => -1,
    }
}

/// Renders `frames` interleaved stereo `f32` samples and returns the frame count rendered.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_render(frames: u32) -> u32 {
    with_engine(|e| e.render(frames as usize) as u32).unwrap_or(0)
}

/// Returns the pointer to the interleaved stereo `f32` output buffer in WASM linear memory.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_out_ptr() -> *const f32 {
    with_engine(|e| e.out_buf.as_ptr()).unwrap_or(core::ptr::null())
}

/// Returns the peak amplitude of the last rendered block.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_peak() -> f32 {
    with_engine(|e| e.last_peak()).unwrap_or(0.0)
}

/// Allocates `len` bytes in WASM linear memory for host-to-guest JSON-RPC strings.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len.max(1));
    let ptr = buf.as_mut_ptr();
    core::mem::forget(buf);
    ptr
}

/// Frees a buffer previously allocated by [`grimoire_alloc`].
///
/// # Safety
/// `ptr` must have been returned by [`grimoire_alloc`] with the same `len`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn grimoire_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        // SAFETY: caller guarantees `ptr` and `len` came from `grimoire_alloc`.
        unsafe {
            drop(Vec::from_raw_parts(ptr, 0, len));
        }
    }
}

/// Dispatches a UTF-8 JSON-RPC 2.0 request at `(ptr, len)` and returns a pointer to the response bytes.
///
/// # Safety
/// `ptr` must be valid for reads of `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn grimoire_rpc(ptr: *const u8, len: usize) -> *const u8 {
    if ptr.is_null() || len == 0 {
        return core::ptr::null();
    }
    // SAFETY: caller guarantees `ptr` is valid for `len` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    let Ok(text) = core::str::from_utf8(bytes) else {
        return core::ptr::null();
    };
    with_engine(|e| e.handle_rpc(text).as_ptr()).unwrap_or(core::ptr::null())
}

/// Returns the byte length of the last JSON-RPC response produced by [`grimoire_rpc()`].
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_rpc_out_len() -> usize {
    with_engine(|e| e.rpc_out.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_on_web_leyline_cantrips_familiar_summoner_and_tapestry_roundtrip() {
        let mut eng = WebEngine::new(48_000);

        // 1. Play through Leyline -> Cantrips Biquad -> Familiar GainProcessor -> StereoDelay -> Limiter
        assert!(eng.play(220.0));
        eng.set_track_gain(0.9);
        eng.set_eq_freq(3_000.0);
        eng.set_delay_mix(0.2);

        for _ in 0..4 {
            assert_eq!(eng.render(128), 128);
        }
        assert!(eng.last_peak() > 0.05 && eng.last_peak() <= 0.72);
        let out = eng.output_interleaved(128);
        assert_eq!(out.len(), 256);
        assert_eq!(out[2], out[3]);

        // 2. Mute Track 1 -> Familiar GainProcessor zeroes dry signal; drain delay tail -> silence
        eng.set_track_mute(true);
        for _ in 0..64 {
            eng.render(128);
        }
        assert!(
            eng.last_peak() < 1e-4,
            "muted track should decay to silence"
        );

        // 3. SummonerWeb plugin resolution
        assert!(matches!(
            eng.resolve_plugin("familiar:gain").unwrap(),
            LoadResolution::InWorkletWasm { .. }
        ));
        assert!(matches!(
            eng.resolve_plugin("vst3:native-only").unwrap(),
            LoadResolution::Unavailable { .. }
        ));

        // 4. Tapestry OPFS split-transaction save & readback
        let rev = eng.save_snapshot().expect("OPFS snapshot commit succeeds");
        assert!(rev >= 1);
        let json = eng
            .read_snapshot()
            .expect("OPFS snapshot readback succeeds");
        assert!(json.contains("\"eqHz\":3000"));
        assert!(json.contains("\"muted\":true"));

        // 5. JSON-RPC dispatch
        let resp = std::str::from_utf8(
            eng.handle_rpc(r#"{"jsonrpc":"2.0","id":1,"method":"session.info","params":{}}"#),
        )
        .unwrap();
        assert!(resp.contains("\"jsonrpc\":\"2.0\""));
    }
}
