//! Audio-thread ABI. The control host submits an entire timeline once.
//! A live plan, pending replacement and staging area never alias each other.
use super::{BLOCK, synth, tracks::Parts};
use grimoire_core::transport::ClipTransport;
use std::{cmp::Reverse, collections::BinaryHeap};

const LIMIT: usize = 4096;
const MAX_FRAME: f64 = 9_007_199_254_740_991.;

// Heap order is absolute frame, submission order, original release tick.
type Releases = BinaryHeap<Reverse<(u64, u32, u128)>>;

fn release_before(releases: &mut Releases, synth: bool, frame: u64, end: u64) -> bool {
    while let Some(&Reverse((at, id, _))) = releases.peek() {
        if at >= end {
            break;
        }
        releases.pop();
        if synth {
            if !synth::transport_event(id, at.max(frame), None) {
                return false;
            }
        } else {
            // A short sample may have already ended or its voice been stolen.
            super::note_off(id, at.saturating_sub(frame) as usize);
        }
    }
    true
}

pub(crate) struct Host {
    synth: bool,
    drums: bool,
    active: ClipTransport,
    pending: ClipTransport,
    staging: ClipTransport,
    preparing: bool,
    playing: bool,
    activation: Option<u64>,
    late: u64,
    serial: u32,
    releases: Releases,
    preserve: bool,
}

impl Host {
    fn silence(&mut self) {
        self.releases.clear();
        if self.synth {
            synth::synth_reset()
        } else {
            super::reset()
        }
    }

    fn process(&mut self, frame: u64) -> bool {
        let end = frame + BLOCK as u64;
        if let Some(at) = self.activation
            && at < end
        {
            self.late = frame.saturating_sub(at);
            if self.preserve {
                self.pending.continue_at_boundary(&self.active);
                // Both conversions reuse the original backing allocation.
                let mut held = std::mem::take(&mut self.releases).into_vec();
                for Reverse((at, _, tick)) in &mut held {
                    *at = self.pending.release_frame(*tick);
                }
                self.releases = BinaryHeap::from(held);
            } else {
                self.silence();
            }
            std::mem::swap(&mut self.active, &mut self.pending);
            self.activation = None;
            self.playing = true;
        }
        if !self.playing {
            return true;
        }
        let mut count = 0;
        let ok = self.active.process(frame, BLOCK as u32, |gate| {
            count += 1;
            if count > LIMIT {
                return false;
            }
            self.serial = self.serial.wrapping_add(1);
            let id = self.serial;
            let key = u32::from(gate.key);
            if !self.drums {
                if !release_before(&mut self.releases, self.synth, frame, gate.start + 1)
                    || self.releases.len() >= LIMIT
                {
                    return false;
                }
                self.releases.push(Reverse((gate.end, id, gate.end_tick)));
            }
            if self.synth {
                synth::transport_event(id, gate.start, Some((gate.key, gate.velocity)))
            } else {
                super::note_on(id, key, gate.velocity, (gate.start - frame) as usize)
            }
        });
        if !ok || !release_before(&mut self.releases, self.synth, frame, end) {
            self.playing = false;
            self.silence();
            return false;
        }
        true
    }
}
thread_local!(pub(crate) static HOST: Parts<Host> = const { Parts::new() });
fn with<T: Default>(f: impl FnOnce(&mut Host) -> T) -> T {
    HOST.with(|h| h.with(f))
}

fn frame_ok(frame: f64) -> bool {
    (0.0..=MAX_FRAME).contains(&frame) && frame.fract() == 0.
}

#[unsafe(no_mangle)]
pub extern "C" fn transport_clip_beats(start: f64, end: f64, recorded_bpm: f64, last: f64) -> f64 {
    grimoire_core::transport::clip_loop_beats(start, end, recorded_bpm, last)
}

#[unsafe(no_mangle)]
pub extern "C" fn transport_position(rate: u32, bpm: f64, beat: f64, elapsed: f64) -> f64 {
    if rate == 0 || !(1.0..=1000.0).contains(&bpm) || !beat.is_finite() || !elapsed.is_finite() {
        return 0.;
    }
    beat.max(0.) + elapsed.max(0.) * ((bpm * 1e6).round() / 1e6) / (60. * f64::from(rate))
}

#[unsafe(no_mangle)]
pub extern "C" fn transport_init(rate: u32, synth: bool, drums: bool) -> bool {
    if !(8000..=192000).contains(&rate) || (synth && drums) {
        return false;
    }
    let plan = || ClipTransport::new(rate, LIMIT);
    HOST.with(|h| {
        h.set(Host {
            synth,
            drums,
            active: plan(),
            pending: plan(),
            staging: plan(),
            preparing: false,
            playing: false,
            activation: None,
            late: 0,
            serial: 0,
            preserve: false,
            releases: BinaryHeap::with_capacity(if drums { 0 } else { LIMIT }),
        })
    });
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn transport_clear() {
    with(|h| {
        h.preparing = false;
        h.playing = false;
        h.activation = None;
        h.late = 0;
        h.silence();
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn transport_plan(bpm: f64, bar_beats: f64, loop_beats: f64) -> bool {
    with(|h| {
        h.preparing = h.staging.prepare(bpm, bar_beats, loop_beats);
        h.preparing
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn transport_note(key: u32, velocity: f32, start: f64, duration: f64) -> bool {
    with(|h| {
        h.preparing =
            h.preparing && key <= 127 && h.staging.note(key as u8, velocity, start, duration);
        h.preparing
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn transport_finalize() -> bool {
    with(|h| h.preparing && h.staging.finalize())
}

#[unsafe(no_mangle)]
pub extern "C" fn transport_start(frame: f64, beat: f64) -> bool {
    arm(frame, beat, false)
}

#[unsafe(no_mangle)]
pub extern "C" fn transport_tempo(frame: f64, beat: f64) -> bool {
    arm(frame, beat, true)
}

fn arm(frame: f64, beat: f64, tempo: bool) -> bool {
    with(|h| {
        if !h.preparing
            || !frame_ok(frame)
            || (h.playing && !(frame as u64).is_multiple_of(BLOCK as u64))
            || !h.staging.finalize()
        {
            return false;
        }
        let preserve = tempo && h.playing && h.active.same_clip(&h.staging);
        if !h.staging.start(frame as u64, beat, !preserve && !h.drums) {
            return false;
        }
        h.preserve = preserve;
        std::mem::swap(&mut h.staging, &mut h.pending);
        h.preparing = false;
        h.activation = Some(frame as u64);
        h.late = 0;
        true
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn transport_late_frames() -> f64 {
    with(|h| h.late as f64)
}

#[unsafe(no_mangle)]
pub extern "C" fn transport_process(frame: f64) -> bool {
    frame_ok(frame) && with(|h| h.process(frame as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use grimoire_core::transport::Gate;

    fn collect(plan: &mut ClipTransport, from: u64, count: u32) -> Vec<Gate> {
        let mut notes = Vec::new();
        assert!(plan.process(from, count, |gate| {
            notes.push(gate);
            true
        }));
        notes
    }

    #[test]
    fn clip_bounds_use_recording_tempo_and_retain_trailing_rests() {
        let beats = transport_clip_beats(2., 5.5, 120., 0.);
        assert_eq!(beats, 7.);
        let mut plan = ClipTransport::new(48_000, 1);
        assert!(plan.prepare(90., 3.5, beats));
        assert!(plan.note(60, 1., 0., 1.));
        assert!(plan.start(0, 0., false));
        let notes = collect(&mut plan, 0, 224_001);
        assert_eq!(notes.len(), 2);
        assert_eq!((notes[0].start, notes[1].start), (0, 224_000));
    }

    #[test]
    fn invalid_or_rounded_outside_bounds_infer_whole_bars() {
        for (start, end, bpm, last) in [
            (0., 2., 120., 4.),
            (0., 2., 120., 5.),
            (0., 2., 120., 4. - 1e-10),
            (0., 0., 120., 0.),
            (1., 0., -120., 0.),
            (0., f64::INFINITY, 120., 0.),
            (0., 2., f64::NAN, 0.),
            (0., 2., 120., f64::NAN),
            (0., 1_000_001., 60., 0.),
        ] {
            assert_eq!(transport_clip_beats(start, end, bpm, last), 0.);
        }
        // A late onset that rounds onto the end would otherwise reject the
        // entire plan. The fallback still plays it and wraps after two bars.
        let last = 4. - 1e-10;
        let mut plan = ClipTransport::new(48_000, 1);
        assert!(plan.prepare(120., 4., transport_clip_beats(0., 2., 120., last)));
        assert!(plan.note(60, 1., last, 0.25));
        assert!(plan.start(0, 0., false));
        let notes = collect(&mut plan, 0, 288_001);
        assert_eq!(notes.len(), 2);
        assert_eq!((notes[0].start, notes[1].start), (96_000, 288_000));
    }

    #[test]
    fn ten_minute_absolute_frames_are_partition_independent() {
        // 137.25 BPM, 7/8, two attacks per bar at 0 and 1/3 quarter notes.
        // Oracle uses the reduced tempo fraction 549/4 and sixths of a beat,
        // independent of the tick resolution or arithmetic in ClipTransport.
        let anchor = 4_294_967_296 + 37;
        for rate in [44_100, 48_000] {
            let expected = |sixths: u64| anchor + (sixths * 40 * rate + 274) / 549;
            let end = anchor + rate * 600;
            for partitions in [&[128][..], &[1, 63, 257, 129, 64, 31, 512][..]] {
                let mut plan = ClipTransport::new(rate as u32, 2);
                assert!(plan.prepare(137.25, 3.5, 3.5));
                assert!(plan.note(62, 0.9, 1. / 3., 1. / 6.));
                assert!(plan.note(60, 1., 0., 1. / 6.));
                assert!(plan.start(anchor, 0., true));
                let mut now = anchor - 37;
                let mut i = 0u64;
                let next = |i: u64| i / 2 * 21 + i % 2 * 2;
                for &frames in partitions.iter().cycle() {
                    let size = u64::min(frames, end - now);
                    assert!(plan.process(now, size as u32, |g| {
                        let t = next(i);
                        assert_eq!((g.start, g.end), (expected(t), expected(t + 1)));
                        assert!((now..now + size).contains(&g.start));
                        i += 1;
                        true
                    }));
                    now += size;
                    if now == end {
                        break;
                    }
                }
                assert!(i > 700 && expected(next(i)) >= end);
            }
        }
    }

    #[test]
    fn half_frames_round_forward_and_preserve_chord_order_and_rests() {
        let mut p = ClipTransport::new(48000, 3);
        assert!(p.prepare(120., 4., 8.));
        for k in [62, 60, 61] {
            assert!(p.note(k, 1., 127.5 / 24000., 1. / 24000.));
        }
        assert!(!p.note(70, 1., 1., 1.));
        assert!(p.start(0, 0., false));
        assert!(collect(&mut p, 0, 128).is_empty());
        let chord = collect(&mut p, 128, 192000);
        assert_eq!(
            chord.iter().map(|g| g.key).collect::<Vec<_>>(),
            [62, 60, 61]
        );
        assert!(chord.iter().all(|g| g.start == 128 && g.end == 129));
        assert_eq!(collect(&mut p, 192128, 1).len(), 3);
    }

    #[test]
    fn seek_preserves_remaining_gate_without_replaying_drum_hits() {
        for chase in [false, true] {
            let mut p = ClipTransport::new(48000, 2);
            assert!(p.prepare(120., 3., 3.));
            assert!(p.note(55, 0.75, 2.5, 1.));
            assert!(p.note(61, 1., 0.5, 0.25));
            assert!(p.start(120, 3.25, chase));
            let held = collect(&mut p, 0, 128);
            assert_eq!(held.len(), usize::from(chase));
            if chase {
                assert_eq!((held[0].start, held[0].end), (120, 6120));
            }
            let next = collect(&mut p, 128, 6000);
            assert_eq!(next.len(), 1);
            assert_eq!((next[0].key, next[0].start), (61, 6120));
        }
    }

    #[test]
    fn skip_missed_events_without_shifting_the_grid() {
        let mut p = ClipTransport::new(48000, 1);
        assert!(p.prepare(120., 3., 0.));
        assert!(p.note(60, 1., 0., 0.01));
        assert!(p.start(0, 0., false));
        assert!(collect(&mut p, 128, 128).is_empty());
        let notes = collect(&mut p, 215999, 128);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].start, 216000);
        assert!(!p.process(215999, 128, |_| true));
    }

    #[test]
    fn staging_is_transactional_and_clear_cancels_armed_commands() {
        assert!(!transport_init(0, true, false));
        assert!(transport_init(44100, true, false));
        assert!(!transport_plan(f64::NAN, 4., 0.));
        assert!(transport_plan(120., 4., 0.));
        assert!(transport_note(60, 1., 0., 1.));
        assert!(!transport_start(-1., 0.));
        assert!(transport_start(0., 0.));
        assert!(transport_plan(120., 4., 0.));
        assert!(!transport_note(255, 1., 0., 1.));
        assert!(!transport_start(128., 0.));
        assert!(transport_process(128.)); // Missed attack skipped
        assert_eq!(transport_late_frames(), 128.);
        assert!(transport_plan(90., 4., 0.));
        assert!(transport_note(60, 1., 0., 1.));
        assert!(!transport_start(257., 0.));
        assert!(transport_start(256., 0.));
        transport_clear();
        assert!(transport_process(256.));
        assert!(!with(|h| h.playing
            || h.activation.is_some()
            || h.preparing));
        assert_eq!(transport_position(48000, 120., 3.5, -400.), 3.5);
        assert_eq!(transport_position(48000, 120., 3.5, 12000.), 4.);
    }
}
