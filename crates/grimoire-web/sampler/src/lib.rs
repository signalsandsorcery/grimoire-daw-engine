//! Browser adapter for Scriptorium media and Cantrips voices.
//! One instance per player. Load outside the audio callback.
use cantrips::sampler::{Envelope, Note, NoteId, Pool, SamplerConfig, Source, VelocityCurve};
use scriptorium_codec::{Decoded, SliceSource, decode, parse_header};
use std::{cell::RefCell, rc::Rc};

mod control;
mod synth;
mod transport;

const BLOCK: usize = 128;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_PCM: usize = 16 * 1024 * 1024;
const MAX_ZONES: usize = 32;

struct Sound(Decoded);
impl Source for Sound {
    fn channel_count(&self) -> usize {
        self.0.channels
    }
    fn channel(&self, i: usize) -> Option<&[f32]> {
        (i < self.0.channels).then(|| self.0.channel(i))
    }
    fn rate(&self) -> Option<f64> {
        Some(self.0.header.format.sample_rate)
    }
}

struct Zone {
    root: u32,
    low: u32,
    high: u32,
    sound: Rc<Sound>,
}

struct Player {
    drums: bool,
    input: Vec<u8>,
    zones: Vec<Zone>,
    bytes: usize,
    pool: Pool<Rc<Sound>>,
    out: [[f32; BLOCK]; 2],
}

impl Player {
    fn load(&mut self, low: u32, root: u32, high: u32) -> Option<()> {
        if low > root
            || root > high
            || high > 127
            || self.zones.len() >= MAX_ZONES
            || self.zones.iter().any(|z| low <= z.high && high >= z.low)
        {
            return None;
        }
        let header = parse_header(&mut SliceSource(&self.input)).ok()?;
        let bytes = usize::try_from(header.decoded_bytes(2)?).ok()?;
        if bytes == 0 || bytes > MAX_PCM - self.bytes {
            return None;
        }
        let audio = decode(&self.input, 2).ok()?;
        self.zones.push(Zone {
            root,
            low,
            high,
            sound: Rc::new(Sound(audio)),
        });
        self.bytes += bytes;
        self.input.clear();
        Some(())
    }

    fn start(&mut self, id: u32, key: u32, velocity: f32, offset: usize) -> bool {
        if key > 127 || offset >= BLOCK || !velocity.is_finite() || velocity <= 0.0 {
            return false;
        }
        let Some(z) = self.zones.iter().find(|z| (z.low..=z.high).contains(&key)) else {
            return false;
        };
        let note = Note {
            key: if self.drums { z.root } else { key } as f32,
            root_key: z.root as f32,
            velocity,
            velocity_curve: VelocityCurve::Linear,
            one_shot: self.drums,
            envelope: Envelope {
                release_ms: 12.0,
                ..Envelope::GATE
            },
            ..Note::DEFAULT
        };
        self.pool
            .note_on(NoteId(id.into()), Rc::clone(&z.sound), &note, offset)
            .is_ok()
    }
}

thread_local!(static PLAYER: RefCell<Option<Player>> = const { RefCell::new(None) });
fn with<T: Default>(f: impl FnOnce(&mut Player) -> T) -> T {
    PLAYER.with_borrow_mut(|p| p.as_mut().map(f).unwrap_or_default())
}

#[unsafe(no_mangle)]
pub extern "C" fn init(rate: u32, drums: bool) -> bool {
    if !(8000..=192000).contains(&rate) {
        return false;
    }
    PLAYER.set(Some(Player {
        drums,
        input: Vec::new(),
        zones: Vec::new(),
        bytes: 0,
        pool: Pool::new(rate, 16, SamplerConfig::DEFAULT),
        out: [[0.0; BLOCK]; 2],
    }));
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn input(bytes: usize) -> *mut u8 {
    with(|p| {
        p.input.clear();
        if bytes == 0 || bytes > MAX_BYTES {
            return std::ptr::null_mut();
        }
        p.input.resize(bytes, 0);
        p.input.as_mut_ptr()
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn add_zone(low: u32, root: u32, high: u32) -> bool {
    with(|p| p.load(low, root, high).is_some())
}
#[unsafe(no_mangle)]
pub extern "C" fn note_on(id: u32, key: u32, velocity: f32, offset: usize) -> bool {
    with(|p| p.start(id, key, velocity, offset))
}
#[unsafe(no_mangle)]
pub extern "C" fn note_off(id: u32, offset: usize) -> bool {
    with(|p| offset < BLOCK && p.pool.note_off(NoteId(id.into()), offset))
}
#[unsafe(no_mangle)]
pub extern "C" fn render() -> *const f32 {
    with(|p| {
        let [l, r] = &mut p.out;
        l.fill(0.0);
        r.fill(0.0);
        if p.pool.process(&mut [l, r]).is_err() {
            return std::ptr::null();
        }
        p.pool.collect_finished();
        p.out[0].as_ptr()
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn reset() {
    with(|p| p.pool.reset());
}

#[cfg(test)]
mod tests;
