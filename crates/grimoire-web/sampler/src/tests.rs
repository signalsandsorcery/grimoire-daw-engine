use super::*;
fn sample() -> Vec<u8> {
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&2084u32.to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&[1, 0, 1, 0]);
    wav.extend_from_slice(&48000u32.to_le_bytes());
    wav.extend_from_slice(&96000u32.to_le_bytes());
    wav.extend_from_slice(&[2, 0, 16, 0]);
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&2048u32.to_le_bytes());
    for n in 0..1024 {
        wav.extend_from_slice(&(if n % 32 < 16 { 8000i16 } else { -8000i16 }).to_le_bytes());
    }
    wav
}
fn load(lo: u32, root: u32, hi: u32) -> bool {
    with(|p| p.input = sample());
    add_zone(lo, root, hi)
}
fn play(drums: bool, key: u32, release: bool) -> Vec<f32> {
    assert!(init(48000, drums));
    assert!(load(0, 60, 127));
    assert!(note_on(1, key, 1.0, 0));
    let mut frames = Vec::new();
    for i in 0..10 {
        if i == 1 && release {
            note_off(1, 0);
        }
        assert!(!render().is_null());
        with(|p| frames.extend_from_slice(&p.out[0]));
    }
    frames
}
#[test]
fn refuses_invalid_data_and_zone_overlap() {
    assert!(init(48000, false));
    assert!(input(MAX_BYTES + 1).is_null());
    assert!(!add_zone(0, 60, 127));
    assert!(!load(40, 12, 60));
    assert!(load(0, 48, 59));
    assert!(!load(59, 72, 127));
    assert!(load(60, 72, 127));
    assert!(!note_on(1, 128, 1.0, 0));
    assert!(!note_on(1, 72, 1.0, BLOCK));
    assert!(!note_on(1, 72, f32::NAN, 0));
}
#[test]
fn one_shots_ignore_pitch_and_release() {
    let a = play(true, 36, true);
    assert!(a[800].abs() > 0.01);
    assert_eq!(a, play(true, 76, false));
}
#[test]
fn pitched_note_transposes_and_releases() {
    let base = play(false, 60, false);
    assert!(base[800].abs() > 0.01);
    for b in [play(false, 72, false), play(false, 60, true)] {
        assert!(b[100].abs() > 0.01);
        assert!(b[800..].iter().all(|v| v.abs() < 0.0001));
    }
}
#[test]
fn polyphony_and_reset() {
    assert!(init(48000, false));
    assert!(load(0, 60, 127));
    assert!(note_on(1, 60, 0.5, 24));
    assert!(note_on(2, 67, 0.5, 48));
    render();
    with(|p| {
        assert_eq!(p.pool.active_voices(), 2);
        assert!(p.out[0][..24].iter().all(|v| *v == 0.0));
    });
    reset();
    render();
    with(|p| assert!(p.out.iter().flatten().all(|v| *v == 0.0)));
}
