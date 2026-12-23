//! Equivalent Studio / DAW engine test suite executed against `grimoire-web` (`WebEngine` + C-ABI).
//!
//! Covers:
//! 1. Zero audio-thread allocations/reallocs/frees across 128-frame AudioWorklet quantums.
//! 2. Bit-identical 128-frame vs 512-frame block-size parity + safety limiter ceiling (`<= 0.72`).
//! 3. Extreme / non-finite parameter clamping (`NaN`, `INFINITY`, out-of-range) -> finite PCM.
//! 4. `grimoire-rpc` JSON-RPC 2.0 wire protocol & error codes (`-32700`, `-32600`, `-32001`).
//! 5. `Tapestry` OPFS sequential split-transaction commits & snapshot readback parity.
//! 6. C-ABI WASM export roundtrip (`grimoire_init`..`grimoire_rpc`..`grimoire_dealloc`).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use grimoire_web::{
    WebEngine, grimoire_alloc, grimoire_dealloc, grimoire_init, grimoire_out_ptr, grimoire_peak,
    grimoire_play, grimoire_render, grimoire_rpc, grimoire_rpc_out_len, grimoire_save_snapshot,
    grimoire_set_delay_mix, grimoire_set_eq_freq, grimoire_set_track_gain, grimoire_set_track_mute,
    grimoire_stop, grimoire_test_plugin,
};
use summoner_web::LoadResolution;

thread_local! {
    static IN_AUDIO: Cell<bool> = const { Cell::new(false) };
}

static AUDIO_ALLOCS: AtomicUsize = AtomicUsize::new(0);
static AUDIO_REALLOCS: AtomicUsize = AtomicUsize::new(0);
static AUDIO_FREES: AtomicUsize = AtomicUsize::new(0);

struct CountingAlloc;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

// SAFETY: delegates directly to `System` and only increments atomic counters when `IN_AUDIO` is set.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if IN_AUDIO.with(Cell::get) {
            AUDIO_ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: caller guarantees valid `layout`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if IN_AUDIO.with(Cell::get) {
            AUDIO_FREES.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: caller guarantees `ptr` was allocated with `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if IN_AUDIO.with(Cell::get) {
            AUDIO_REALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: caller guarantees `ptr` and `layout` are valid.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[test]
fn web_zero_audio_thread_allocations_under_128_frame_worklet_quanta() {
    let mut eng = WebEngine::new(48_000);
    assert!(eng.play(220.0));
    // Warm up first quantum
    assert_eq!(eng.render(128), 128);

    AUDIO_ALLOCS.store(0, Ordering::Relaxed);
    AUDIO_REALLOCS.store(0, Ordering::Relaxed);
    AUDIO_FREES.store(0, Ordering::Relaxed);

    IN_AUDIO.with(|f| f.set(true));
    for i in 0..64 {
        eng.set_track_gain(0.5 + (i % 5) as f32 * 0.1);
        eng.set_eq_freq(2_000.0 + (i % 8) as f32 * 500.0);
        eng.set_delay_mix(0.1 + (i % 4) as f32 * 0.1);
        assert_eq!(eng.render(128), 128);
    }
    IN_AUDIO.with(|f| f.set(false));

    assert_eq!(
        AUDIO_ALLOCS.load(Ordering::Relaxed),
        0,
        "audio render allocated!"
    );
    assert_eq!(
        AUDIO_REALLOCS.load(Ordering::Relaxed),
        0,
        "audio render reallocated!"
    );
    assert_eq!(
        AUDIO_FREES.load(Ordering::Relaxed),
        0,
        "audio render freed!"
    );
}

#[test]
fn web_128_vs_512_block_size_bit_identical_parity_and_safety_limiter() {
    let mut eng_128 = WebEngine::new(48_000);
    let mut eng_512 = WebEngine::new(48_000);

    for eng in [&mut eng_128, &mut eng_512] {
        assert!(eng.play(330.0));
        eng.set_track_gain(1.8); // Drive hard to engage safety limiter
        eng.set_eq_freq(4_500.0);
        eng.set_delay_mix(0.35);
    }

    let mut pcm_128 = Vec::with_capacity(1_024 * 2);
    for _ in 0..8 {
        assert_eq!(eng_128.render(128), 128);
        pcm_128.extend_from_slice(eng_128.output_interleaved(128));
    }

    let mut pcm_512 = Vec::with_capacity(1_024 * 2);
    for _ in 0..2 {
        assert_eq!(eng_512.render(512), 512);
        pcm_512.extend_from_slice(eng_512.output_interleaved(512));
    }

    assert_eq!(
        pcm_128, pcm_512,
        "WebEngine 128-frame AudioWorklet quantum must match 512-frame block bit-for-bit"
    );
    let max_peak = pcm_128.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
    assert!(
        max_peak > 0.2 && max_peak <= 0.72,
        "safety limiter ceiling must hold: {max_peak}"
    );
}

#[test]
fn web_non_finite_and_extreme_dsp_params_clamped_safely() {
    let mut eng = WebEngine::new(48_000);
    assert!(eng.play(f32::NAN));
    eng.set_track_gain(f32::INFINITY);
    eng.set_eq_freq(-500.0);
    eng.set_delay_mix(f32::NEG_INFINITY);

    assert_eq!(eng.render(256), 256);
    for &s in eng.output_interleaved(256) {
        assert!(s.is_finite(), "non-finite sample leaked: {s}");
    }
}

#[test]
fn web_rpc_wire_protocol_and_error_codes_parity() {
    let mut eng = WebEngine::new(48_000);

    let ping = std::str::from_utf8(
        eng.handle_rpc(r#"{"jsonrpc":"2.0","id":1,"method":"system.ping","params":{}}"#),
    )
    .unwrap()
    .to_owned();
    assert!(ping.contains("\"result\":\"pong\""));

    let ver = std::str::from_utf8(
        eng.handle_rpc(r#"{"jsonrpc":"2.0","id":2,"method":"system.version","params":{}}"#),
    )
    .unwrap()
    .to_owned();
    assert!(ver.contains("grimoire-core"));

    let open = std::str::from_utf8(
        eng.handle_rpc(
            r#"{"jsonrpc":"2.0","id":3,"method":"project.open","params":{"handle":{"scheme":"opfs","id":"studio-web-1"}}}"#,
        ),
    )
    .unwrap()
    .to_owned();
    assert!(open.contains("\"ok\":true"));

    let play = std::str::from_utf8(
        eng.handle_rpc(r#"{"jsonrpc":"2.0","id":4,"method":"transport.play","params":{}}"#),
    )
    .unwrap()
    .to_owned();
    assert!(play.contains("\"playing\":true"));

    let stop = std::str::from_utf8(
        eng.handle_rpc(r#"{"jsonrpc":"2.0","id":5,"method":"transport.stop","params":{}}"#),
    )
    .unwrap()
    .to_owned();
    assert!(stop.contains("\"playing\":false"));

    let unknown = std::str::from_utf8(
        eng.handle_rpc(r#"{"jsonrpc":"2.0","id":6,"method":"unknown.op","params":{}}"#),
    )
    .unwrap()
    .to_owned();
    assert!(unknown.contains("-32001"));

    let parse_err = std::str::from_utf8(eng.handle_rpc("{bad json"))
        .unwrap()
        .to_owned();
    assert!(parse_err.contains("-32700"));

    let bad_ver = std::str::from_utf8(
        eng.handle_rpc(r#"{"jsonrpc":"1.0","id":7,"method":"ping","params":{}}"#),
    )
    .unwrap()
    .to_owned();
    assert!(bad_ver.contains("-32600"));
}

#[test]
fn web_tapestry_opfs_sequential_commits_and_reopen_readback() {
    let mut eng = WebEngine::new(48_000);
    eng.set_track_gain(0.65);
    eng.set_eq_freq(4_200.0);
    let rev1 = eng.save_snapshot().expect("first OPFS commit succeeds");

    eng.set_track_mute(true);
    eng.set_delay_mix(0.45);
    let rev2 = eng.save_snapshot().expect("second OPFS commit succeeds");
    assert!(rev2 > rev1, "revision must advance monotonically");

    let json = eng.read_snapshot().expect("OPFS readback succeeds");
    assert!(json.contains("\"muted\":true"));
    assert!(json.contains("\"eqHz\":4200"));

    assert!(matches!(
        eng.resolve_plugin("familiar:gain").unwrap(),
        LoadResolution::InWorkletWasm { .. }
    ));
}

#[test]
fn web_c_abi_exports_end_to_end_roundtrip() {
    assert_eq!(grimoire_init(48_000), 0);
    assert_eq!(grimoire_set_track_gain(0.75), 0);
    assert_eq!(grimoire_set_track_mute(0), 0);
    assert_eq!(grimoire_set_eq_freq(5_000.0), 0);
    grimoire_set_delay_mix(0.2);
    assert_eq!(grimoire_play(220.0), 0);

    assert_eq!(grimoire_render(128), 128);
    assert!(!grimoire_out_ptr().is_null());
    assert!(grimoire_peak() > 0.05 && grimoire_peak() <= 0.72);

    assert_eq!(grimoire_test_plugin(0), 1);
    assert_eq!(grimoire_test_plugin(1), 0);
    assert!(grimoire_save_snapshot() >= 1);

    let req = br#"{"jsonrpc":"2.0","id":99,"method":"system.ping","params":{}}"#;
    let ptr = grimoire_alloc(req.len());
    // SAFETY: `ptr` has capacity `req.len()` from `grimoire_alloc`.
    unsafe {
        std::ptr::copy_nonoverlapping(req.as_ptr(), ptr, req.len());
        let resp_ptr = grimoire_rpc(ptr, req.len());
        let resp_len = grimoire_rpc_out_len();
        assert!(!resp_ptr.is_null() && resp_len > 0);
        let resp = std::str::from_utf8(std::slice::from_raw_parts(resp_ptr, resp_len)).unwrap();
        assert!(resp.contains("\"pong\""));
        grimoire_dealloc(ptr, req.len());
    }

    assert_eq!(grimoire_stop(), 0);
}

#[test]
fn web_studio_generate_tracks_and_64_track_mix_saturation() {
    let eng = WebEngine::new(48_000);
    {
        let mut s = eng.studio().borrow_mut();
        for i in 2..=64 {
            let id = s
                .generate_track(
                    &format!("Track {i}"),
                    110.0 + (i as f32 * 7.5),
                    "familiar:gain",
                )
                .expect("track generates");
            assert_eq!(id, i);
        }
        assert_eq!(s.tracks.len(), 64);

        s.playing = true;
        let mut mix = [0.0f32; 256];
        s.render_tracks(&mut mix);
        assert!(mix.iter().all(|&x| x.is_finite()));
        assert!(mix.iter().any(|&x| x.abs() > 0.5));
    }
}

#[test]
fn web_studio_create_and_launch_scenes_isolates_active_tracks() {
    let mut eng = WebEngine::new(48_000);
    let rpc = |eng: &mut WebEngine, req: &str| {
        std::str::from_utf8(eng.handle_rpc(req)).unwrap().to_owned()
    };

    let t2 = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":1,"method":"studio.track.generate","params":{"name":"Bass","toneHz":110,"pluginId":"familiar:gain"}}"#,
    );
    assert!(t2.contains("\"trackId\":2"));

    let t3 = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":2,"method":"studio.track.generate","params":{"name":"Lead","toneHz":440,"pluginId":"wam2:dexed"}}"#,
    );
    assert!(t3.contains("\"trackId\":3"));

    let s1 = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":3,"method":"studio.scene.create","params":{"name":"Intro","tracks":[1]}}"#,
    );
    assert!(s1.contains("\"sceneId\":1"));

    let s2 = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":4,"method":"studio.scene.create","params":{"name":"Drop","tracks":[2,3]}}"#,
    );
    assert!(s2.contains("\"sceneId\":2"));

    let launch1 = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":5,"method":"studio.scene.launch","params":{"sceneId":1}}"#,
    );
    assert!(launch1.contains("\"launched\":true"));
    {
        let s = eng.studio().borrow();
        assert!(!s.tracks[0].muted);
        assert!(s.tracks[1].muted);
        assert!(s.tracks[2].muted);
    }

    let launch2 = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":6,"method":"studio.scene.launch","params":{"sceneId":2}}"#,
    );
    assert!(launch2.contains("\"launched\":true"));
    {
        let s = eng.studio().borrow();
        assert!(s.tracks[0].muted);
        assert!(!s.tracks[1].muted);
        assert!(!s.tracks[2].muted);
    }
}

#[test]
fn web_studio_freeze_and_unfreeze_preserves_plugin_and_audio() {
    let mut eng = WebEngine::new(48_000);
    let rpc = |eng: &mut WebEngine, req: &str| {
        std::str::from_utf8(eng.handle_rpc(req)).unwrap().to_owned()
    };

    // Choose wam2:dexed on Track 1, freeze 1024 frames, render frozen, unfreeze, verify hosted & non-silent
    let chosen = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":1,"method":"studio.track.choose_plugin","params":{"trackId":1,"pluginId":"wam2:dexed"}}"#,
    );
    assert!(chosen.contains("wam2:dexed"));

    let frozen = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":2,"method":"studio.track.freeze","params":{"trackId":1,"frames":1024}}"#,
    );
    assert!(frozen.contains("\"frozen\":true"));
    {
        let mut s = eng.studio().borrow_mut();
        s.playing = true;
        assert!(s.tracks[0].frozen);
        let mut out = [0.0f32; 256];
        s.render_tracks(&mut out);
        assert!(out.iter().any(|&x| x.abs() > 0.05));
    }

    let unfrozen = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":3,"method":"studio.track.unfreeze","params":{"trackId":1}}"#,
    );
    assert!(unfrozen.contains("\"frozen\":false"));
    assert!(unfrozen.contains("wam2:dexed"));
    {
        let mut s = eng.studio().borrow_mut();
        assert!(!s.tracks[0].frozen);
        assert_eq!(s.tracks[0].plugin_id, "wam2:dexed");
        let mut out = [0.0f32; 256];
        s.render_tracks(&mut out);
        assert!(
            out.iter().any(|&x| x.abs() > 0.05),
            "unfrozen track must remain hosted and non-silent (no #619 silent unfreeze)"
        );
    }
}

#[test]
fn web_studio_choose_plugin_fallback_and_native_only_refusal() {
    let mut eng = WebEngine::new(48_000);
    let rpc = |eng: &mut WebEngine, req: &str| {
        std::str::from_utf8(eng.handle_rpc(req)).unwrap().to_owned()
    };

    // vst3:surge-xt resolves cleanly to its portable WASM fallback surge-xt-wasm
    let fb = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":1,"method":"studio.track.choose_plugin","params":{"trackId":1,"pluginId":"vst3:surge-xt"}}"#,
    );
    assert!(fb.contains("surge-xt-wasm"));

    // vst3:native-only without companion bridge returns -32001 Unsupported without breaking track
    let err = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":2,"method":"studio.track.choose_plugin","params":{"trackId":1,"pluginId":"vst3:native-only"}}"#,
    );
    assert!(err.contains("-32001"));
    assert_eq!(eng.studio().borrow().tracks[0].plugin_id, "surge-xt-wasm");
}

#[test]
fn web_choosing_a_preset_records_it_with_a_generation_that_grows() {
    let mut eng = WebEngine::new(48_000);
    let rpc = |eng: &mut WebEngine, req: &str| {
        std::str::from_utf8(eng.handle_rpc(req)).unwrap().to_owned()
    };
    for (id, preset, generation) in [(1, "Keys/Church", 1), (2, "Pads/Bell Pad", 2)] {
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"studio.track.choose_preset","params":{{"trackId":1,"presetId":"{preset}"}}}}"#
        );
        let res: serde_json::Value = serde_json::from_str(&rpc(&mut eng, &req)).unwrap();
        assert_eq!(res["result"]["generation"], generation, "{res}");
        assert_eq!(res["result"]["presetId"], preset);
    }
    let track = eng.studio().borrow().tracks[0].clone();
    assert_eq!(
        (track.preset_id.as_deref(), track.preset_generation),
        (Some("Pads/Bell Pad"), 2)
    );
    for bad in [
        r#"{"jsonrpc":"2.0","id":3,"method":"studio.track.choose_preset","params":{"trackId":9,"presetId":"x"}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"studio.track.choose_preset","params":{"trackId":1,"presetId":""}}"#,
    ] {
        assert!(rpc(&mut eng, bad).contains("-32001"), "{bad}");
    }
    assert_eq!(
        eng.studio().borrow().tracks[0].preset_generation,
        2,
        "a refused choice changes nothing"
    );
}

#[test]
fn web_studio_scene_launch_and_frozen_track_drive_live_leyline_render() {
    let mut eng = WebEngine::new(48_000);
    {
        let mut s = eng.studio().borrow_mut();
        let t2 = s.generate_track("Lead", 440.0, "familiar:gain").unwrap();
        let sc1 = s.create_scene("Verse", vec![1]);
        let sc2 = s.create_scene("Chorus", vec![t2]);
        s.launch_scene(sc1).unwrap();
        assert!(!s.tracks[0].muted && s.tracks[1].muted);
        s.launch_scene(sc2).unwrap();
        assert!(s.tracks[0].muted && !s.tracks[1].muted);
        s.freeze_track(t2, 1_024).unwrap();
    }

    assert!(eng.play(220.0));
    for _ in 0..8 {
        assert_eq!(eng.render(128), 128);
    }
    assert!(
        eng.last_peak() > 0.05 && eng.last_peak() <= 0.72,
        "launched scene + frozen track must render through Leyline/Cantrips/Familiar"
    );
}

#[test]
fn web_studio_scriptorium_qoa_clip_playback_zero_alloc_in_leyline() {
    let rate = 48_000u32;
    let samples: Vec<f32> = (0..2_048)
        .map(|i| 0.4 * (i as f32 * 330.0 / rate as f32 * std::f32::consts::TAU).sin())
        .collect();
    let qoa_bytes = scriptorium_codec::qoa::encode_qoa(&[&samples, &samples], rate).unwrap();

    let mut eng = WebEngine::new(rate);
    let loaded_frames = eng
        .studio()
        .borrow_mut()
        .load_clip_bytes(1, &qoa_bytes)
        .unwrap();
    assert_eq!(loaded_frames, 2_048);

    assert!(eng.play(220.0));
    assert_eq!(eng.render(128), 128);

    AUDIO_ALLOCS.store(0, Ordering::Relaxed);
    AUDIO_REALLOCS.store(0, Ordering::Relaxed);
    AUDIO_FREES.store(0, Ordering::Relaxed);

    IN_AUDIO.with(|f| f.set(true));
    for _ in 0..16 {
        assert_eq!(eng.render(128), 128);
    }
    IN_AUDIO.with(|f| f.set(false));

    assert_eq!(AUDIO_ALLOCS.load(Ordering::Relaxed), 0);
    assert_eq!(AUDIO_REALLOCS.load(Ordering::Relaxed), 0);
    assert_eq!(AUDIO_FREES.load(Ordering::Relaxed), 0);
    assert!(eng.last_peak() > 0.05 && eng.last_peak() <= 0.72);
}

#[test]
fn web_studio_procession_timeline_region_gating() {
    let mut eng = WebEngine::new(48_000);
    let rpc = |eng: &mut WebEngine, req: &str| {
        std::str::from_utf8(eng.handle_rpc(req)).unwrap().to_owned()
    };

    // 1 bar at 240 bpm / 48 kHz = 48_000 frames (4 beats = 1.0s)
    let setup = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":1,"method":"studio.timeline.setup","params":{"bars":1,"bpm":240.0}}"#,
    );
    assert!(setup.contains("\"totalFrames\":48000"));
    assert!(eng.play(220.0));

    // Inside [0, 48_000): Procession region active -> audio sounds
    let mut active_peak = 0.0f32;
    for _ in 0..(48_000 / 256) {
        assert_eq!(eng.render(256), 256);
        active_peak = active_peak.max(eng.last_peak());
    }
    assert!(active_peak > 0.05 && active_peak <= 0.72);

    // Drain StereoDelay tail past RegionStop at 48_000 -> decays to silence
    for _ in 0..80 {
        eng.render(256);
    }
    assert!(
        eng.last_peak() < 1e-4,
        "after Procession RegionStop, output must decay to silence"
    );
}

#[test]
fn web_studio_midi_polyphonic_note_on_off_zero_alloc() {
    use grimoire_web::{grimoire_note_off, grimoire_note_on};

    assert_eq!(grimoire_init(48_000), 0);
    grimoire_note_on(60, 100);
    grimoire_note_on(64, 100);
    grimoire_note_on(67, 100);
    assert_eq!(grimoire_render(128), 128);

    AUDIO_ALLOCS.store(0, Ordering::Relaxed);
    AUDIO_REALLOCS.store(0, Ordering::Relaxed);
    AUDIO_FREES.store(0, Ordering::Relaxed);

    IN_AUDIO.with(|f| f.set(true));
    for _ in 0..16 {
        assert_eq!(grimoire_render(128), 128);
    }
    IN_AUDIO.with(|f| f.set(false));

    assert_eq!(AUDIO_ALLOCS.load(Ordering::Relaxed), 0);
    assert_eq!(AUDIO_REALLOCS.load(Ordering::Relaxed), 0);
    assert_eq!(AUDIO_FREES.load(Ordering::Relaxed), 0);
    assert!(grimoire_peak() > 0.05 && grimoire_peak() <= 0.72);

    grimoire_note_off(60);
    grimoire_note_off(64);
    grimoire_note_off(67);
    for _ in 0..200 {
        grimoire_render(128);
    }
    assert!(grimoire_peak() < 1e-4);
}

#[test]
fn web_studio_audio_record_and_commit_to_track() {
    let mut eng = WebEngine::new(48_000);
    let rpc = |eng: &mut WebEngine, req: &str| {
        std::str::from_utf8(eng.handle_rpc(req)).unwrap().to_owned()
    };

    let armed = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":1,"method":"studio.record.arm","params":{"armed":true}}"#,
    );
    assert!(armed.contains("\"armed\":true"));

    let mic_take: Vec<f32> = (0..1_024)
        .map(|i| 0.3 * (i as f32 * 440.0 / 48_000.0 * std::f32::consts::TAU).sin())
        .collect();
    eng.studio().borrow_mut().record_input(&mic_take);

    let committed = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":2,"method":"studio.record.commit","params":{"name":"Mic Take"}}"#,
    );
    assert!(committed.contains("\"trackId\":2"));
    assert!(committed.contains("\"frames\":1024"));

    // Mute Track 1 so only the recorded take on Track 2 plays
    eng.studio().borrow_mut().tracks[0].muted = true;
    assert!(eng.play(220.0));
    for _ in 0..8 {
        assert_eq!(eng.render(128), 128);
    }
    assert!(eng.last_peak() > 0.05 && eng.last_peak() <= 0.72);
}

#[test]
fn a_surge_track_is_a_web_instrument_the_host_renders_and_freezes() {
    let mut eng = WebEngine::new(48_000);
    let rpc = |eng: &mut WebEngine, req: &str| -> serde_json::Value {
        serde_json::from_slice(eng.handle_rpc(req)).unwrap()
    };

    // createTrack({ loadSynth: true }): the reply tells the browser where the instrument is.
    let made = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":1,"method":"studio.track.generate","params":{"name":"Surge XT","pluginId":"surge-xt-wasm"}}"#,
    );
    let track_id = made["result"]["trackId"].as_u64().unwrap();
    let inst = &made["result"]["instrument"];
    assert_eq!(inst["instrumentId"], "surge-xt", "{made}");
    assert_eq!(inst["moduleUrl"], "/plugins/surge_headless.wasm");
    assert_eq!(inst["registerUrl"], "/plugins/surge_headless.worklet.mjs");
    assert_eq!(inst["presetManifestUrl"], "/patches/preset-manifest.json");

    // The engine records preset choices; generations let the host drop stale loads.
    for (id, generation) in [("factory/pads/bell-pad", 1), ("factory/keys/church", 2)] {
        let chosen = rpc(
            &mut eng,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"studio.track.choose_preset","params":{{"trackId":{track_id},"presetId":"{id}"}}}}"#
            ),
        );
        assert_eq!(chosen["result"]["generation"], generation, "{chosen}");
    }
    let listed = rpc(
        &mut eng,
        r#"{"jsonrpc":"2.0","id":3,"method":"studio.track.list","params":{}}"#,
    );
    let t = listed["result"]["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["trackId"] == track_id)
        .unwrap()
        .clone();
    assert_eq!(t["hostRendered"], true);
    assert_eq!(t["presetId"], "factory/keys/church");

    // The engine never renders a test tone for it: with only the Surge track enabled, playback is silent.
    {
        let mut st = eng.studio().borrow_mut();
        for t in &mut st.tracks {
            t.muted = u64::from(t.id) != track_id;
        }
    }
    assert!(eng.play(220.0));
    for _ in 0..8 {
        eng.render(128);
    }
    assert!(eng.last_peak() < 1e-6, "peak {}", eng.last_peak());

    // The engine cannot render its freeze; the host's offline render becomes the frozen stem.
    let refused = rpc(
        &mut eng,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"studio.track.freeze","params":{{"trackId":{track_id}}}}}"#
        ),
    );
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("web instrument"),
        "{refused}"
    );
    let left: Vec<f32> = (0..4_800).map(|i| 0.3 * (i as f32 * 0.05).sin()).collect();
    let mut right = left.clone();
    right[7] = f32::NAN;
    let kept = unsafe {
        grimoire_init(48_000);
        grimoire_web::grimoire_freeze_track_pcm(99, left.as_ptr(), right.as_ptr(), 4_800)
    };
    assert_eq!(kept, -1, "unknown track");
    let n = eng
        .studio()
        .borrow_mut()
        .freeze_track_pcm(track_id as u32, &left, &right)
        .unwrap();
    assert_eq!(n, 4_800);
    {
        let st = eng.studio().borrow();
        let t = st
            .tracks
            .iter()
            .find(|t| u64::from(t.id) == track_id)
            .unwrap();
        assert!(t.frozen && t.frozen_audio.iter().all(|s| s.is_finite()));
        assert_eq!(t.frozen_audio[7], 0.0, "a non-finite sample is silenced");
    }
    for _ in 0..8 {
        eng.render(128);
    }
    assert!(
        eng.last_peak() > 0.05,
        "the frozen stem plays: {}",
        eng.last_peak()
    );

    // The session snapshot keeps each track's plugin and preset.
    eng.save_snapshot().unwrap();
    let snap = eng.read_snapshot().unwrap();
    assert!(
        snap.contains(r#""presetId":"factory/keys/church""#),
        "{snap}"
    );
    assert!(snap.contains(r#""pluginId":"surge-xt-wasm""#), "{snap}");
}
