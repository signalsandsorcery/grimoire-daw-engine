use grimoire_web::WebEngine;
use scriptorium_codec::{SampleFormat, encode_wav};

#[test]
fn true_stereo_separation_through_leyline_graph_and_freeze_pcm() {
    let mut eng = WebEngine::new(48_000);
    {
        let mut st = eng.studio().borrow_mut();
        // Freeze distinct Left (positive DC/sine) and Right (silence) into Track 1
        let left: Vec<f32> = (0..512)
            .map(|i| 0.4 * (i as f32 * 2.0 * core::f32::consts::PI / 64.0).sin())
            .collect();
        let right = vec![0.0f32; 512];
        st.freeze_track_pcm(1, &left, &right).unwrap();
        st.playing = true;
    }
    eng.set_delay_mix(0.0);
    eng.set_track_gain(1.0);
    eng.set_eq_freq(18_000.0);

    assert_eq!(eng.render(256), 256);
    let inter = eng.output_interleaved(256);
    let energy_l: f32 = inter.iter().step_by(2).map(|x| x * x).sum();
    let energy_r: f32 = inter.iter().skip(1).step_by(2).map(|x| x * x).sum();
    assert!(
        energy_l > 1.0,
        "left channel must carry frozen signal: {energy_l}"
    );
    assert!(
        energy_r < 1e-6,
        "right channel must remain discrete silence (no mono collapse!): {energy_r}"
    );
}

#[test]
fn track_pan_steers_stereo_image_and_high_sample_rates_up_to_768khz_work() {
    for &rate in &[8_000u32, 44_100, 96_000, 192_000, 384_000, 768_000] {
        let mut eng = WebEngine::new(rate);
        assert_eq!(eng.sample_rate(), rate);
        eng.studio().borrow_mut().set_track_pan(1, -1.0).unwrap();
        eng.set_delay_mix(0.0);
        assert!(eng.play(440.0));

        // Test oversized >4096-frame render_into slicing as well!
        let mut big = vec![0.0f32; 5_000 * 2];
        assert_eq!(eng.render_into(&mut big), 5_000);
        assert!(big.iter().all(|s| s.is_finite()));

        let l_energy: f32 = big.iter().step_by(2).map(|s| s * s).sum();
        let r_energy: f32 = big.iter().skip(1).step_by(2).map(|s| s * s).sum();
        assert!(l_energy > 0.1, "hard-left pan at {rate} Hz has left energy");
        assert!(
            r_energy < 1e-6,
            "hard-left pan at {rate} Hz has silent right channel"
        );
    }
}

#[test]
fn automatic_clip_resampling_preserves_duration_and_stereo_channels() {
    // Build a 0.1-second stereo WAV at 44,100 Hz (4,410 frames): 440 Hz on L, 880 Hz on R
    let src_rate = 44_100u32;
    let src_frames = 4_410usize;
    let left_in: Vec<f32> = (0..src_frames)
        .map(|i| 0.5 * (2.0 * core::f32::consts::PI * 440.0 * i as f32 / src_rate as f32).sin())
        .collect();
    let right_in: Vec<f32> = (0..src_frames)
        .map(|i| 0.25 * (2.0 * core::f32::consts::PI * 880.0 * i as f32 / src_rate as f32).sin())
        .collect();
    let wav = encode_wav(&[&left_in, &right_in], src_rate, SampleFormat::F32).unwrap();

    // Load into a 96,000 Hz session -> must resample to ~9,600 frames!
    let eng = WebEngine::new(96_000);
    let loaded_frames = eng
        .studio()
        .borrow_mut()
        .load_clip_bytes(1, &wav)
        .expect("44.1 kHz clip loads and resamples into 96 kHz session");
    assert_eq!(loaded_frames, 9_600);

    let st = eng.studio().borrow();
    let tr = &st.tracks[0];
    assert_eq!(tr.clip.len(), 9_600);
    assert_eq!(tr.clip_r.len(), 9_600);
    // Left and right channels must remain distinct after stereo resampling!
    let diff_energy: f32 = tr
        .clip
        .iter()
        .zip(tr.clip_r.iter())
        .map(|(l, r)| (l - r) * (l - r))
        .sum();
    assert!(diff_energy > 10.0);
}
