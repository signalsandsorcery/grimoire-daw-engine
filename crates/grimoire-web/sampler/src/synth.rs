//! AudioWorklet ABI for Cantrips. This node owns its absolute-frame MIDI queue.
//! All storage is allocated before the first render.
use super::BLOCK;
use cantrips::biquad::{BiquadConfig, BiquadMode};
use cantrips::synth::{Patch, Synth, Wave};
use std::cell::RefCell;

const EVENT_LIMIT: usize = 4096;

struct Event {
    frame: u64,
    id: u32,
    start: Option<(u8, f32)>,
}

struct Player {
    synth: Synth,
    pending: Vec<Event>,
    pcm: [f32; BLOCK],
}

impl Player {
    fn insert(&mut self, event: Event) {
        // Reverse order for O(1) removal in render. Equal timestamps retain
        // submission order when popped.
        let index = self.pending.partition_point(|e| e.frame > event.frame);
        self.pending.insert(index, event);
    }

    fn render(&mut self, frame: u64) {
        let mut offset = 0;
        while self
            .pending
            .last()
            .is_some_and(|e| e.frame < frame + BLOCK as u64)
        {
            let event = self.pending.pop().unwrap();
            let next = event.frame.saturating_sub(frame) as usize;
            if next > offset {
                self.synth.render(&mut self.pcm[offset..next]);
                offset = next;
            }
            match event.start {
                Some((key, velocity)) => self.synth.note_on(event.id, key, velocity),
                None => self.synth.note_off(event.id),
            }
        }
        self.synth.render(&mut self.pcm[offset..]);
    }
}

thread_local!(static PLAYER: RefCell<Option<Player>> = const { RefCell::new(None) });

fn with<T: Default>(f: impl FnOnce(&mut Player) -> T) -> T {
    PLAYER.with_borrow_mut(|p| p.as_mut().map(f).unwrap_or_default())
}

// WebSynthPreset in field order, with enumerated oscillator and filter shapes.
// Return a stable mono PCM address. Each instance has only one synth track.
#[unsafe(no_mangle)]
pub extern "C" fn synth_init(
    rate: u32,
    first: u32,
    second: u32,
    detune: f32,
    octaves: f32,
    mix: f32,
    filter: u32,
    freq_hz: f64,
    q: f64,
    sweep: f32,
    attack: f32,
    decay: f32,
    sustain: f32,
    release: f32,
    gain: f32,
    vibrato_hz: f32,
    depth: f32,
) -> *const f32 {
    let waves = [Wave::Sine, Wave::Triangle, Wave::Saw, Wave::Square];
    let modes = [
        BiquadMode::LowPass,
        BiquadMode::BandPass,
        BiquadMode::HighPass,
    ];
    let (Some(&a), Some(&b), Some(&mode)) = (
        waves.get(first as usize),
        waves.get(second as usize),
        modes.get(filter as usize),
    ) else {
        return std::ptr::null();
    };
    let patch = Patch {
        waves: [a, b],
        cents: 1200.0 * octaves + detune,
        mix,
        filter: BiquadConfig { mode, freq_hz, q },
        sweep,
        adsr: [attack, decay, sustain, release],
        gain,
        vibrato: [vibrato_hz, depth],
    };
    let Some(synth) = Synth::new(rate, patch) else {
        return std::ptr::null();
    };
    PLAYER.set(Some(Player {
        synth,
        pending: Vec::with_capacity(EVENT_LIMIT),
        pcm: [0.0; BLOCK],
    }));
    with(|p| p.pcm.as_ptr())
}

// JS hands over exact integer frames as Numbers. Keep the full range when
// currentFrame passes 2^32 in long-running contexts.
fn valid_frame(t: f64) -> bool {
    (0.0..=9_007_199_254_740_991.0).contains(&t) && t.fract() == 0.0
}

#[unsafe(no_mangle)]
pub extern "C" fn synth_schedule(id: u32, key: u32, velocity: f32, frame: f64, end: f64) -> bool {
    if key > 127
        || !(velocity > 0.0 && velocity <= 1.0)
        || !valid_frame(frame)
        || !valid_frame(end)
        || end <= frame
    {
        return false;
    }
    with(|p| {
        if p.pending.len() + 2 > EVENT_LIMIT {
            return false;
        }
        p.insert(Event {
            frame: frame as u64,
            id,
            start: Some((key as u8, velocity)),
        });
        p.insert(Event {
            frame: end as u64,
            id,
            start: None,
        });
        true
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn synth_render(frame: f64) -> bool {
    valid_frame(frame)
        && with(|p| {
            p.render(frame as u64);
            true
        })
}

#[unsafe(no_mangle)]
pub extern "C" fn synth_reset() {
    with(|p| {
        p.pending.clear();
        p.synth.reset();
        p.pcm.fill(0.0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn init() {
        assert!(
            !synth_init(
                48000, 0, 1, 7., 1., 0.3, 0, 1900., 1., 500., 0.004, 0.1, 0.6, 0.002, 0.4, 4., 3.
            )
            .is_null()
        );
    }
    #[test]
    fn absolute_frames_and_reset() {
        init();
        let frame = 4_294_967_300.0;
        assert!(synth_schedule(2, 64, 0.8, frame + 128., frame + 320.));
        assert!(synth_schedule(1, 60, 0.6, frame + 80., frame + 135.));
        assert!(synth_render(frame));
        with(|p| {
            assert!(p.pcm[..80].iter().all(|x| *x == 0.));
            assert!(p.pcm[80..].iter().any(|x| x.abs() > 0.0001));
            assert_eq!(p.pending.len(), 3);
        });
        synth_reset();
        assert!(synth_render(frame + 128.));
        with(|p| assert_eq!(p.pcm, [0.; BLOCK]));
    }
    #[test]
    fn bounded_queue_rejects_bad_or_unpaired_events() {
        init();
        assert!(!synth_schedule(1, 128, 0.5, 0., 1.));
        assert!(!synth_schedule(1, 60, f32::NAN, 0., 1.));
        assert!(!synth_schedule(1, 60, 0.8, 1., 1.));
        assert!(!synth_schedule(1, 60, 0.8, 0.5, 1.));
        for id in 0..(EVENT_LIMIT / 2) as u32 {
            assert!(synth_schedule(id, 60, 1., 0., 128.));
        }
        assert!(!synth_schedule(3000, 60, 1., 0., 128.));
        assert!(synth_render(0.));
        with(|p| assert_eq!(p.pending.len(), EVENT_LIMIT / 2));
    }
}
