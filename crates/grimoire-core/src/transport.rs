//! Finite MIDI clips on an absolute audio-frame clock.
//!
//! The host prepares a plan in preallocated storage, supplies the frame of
//! activation, then visits successive half-open render windows. Each onset
//! and end is rounded independently from the same origin, ties forward.
//! No per-step or per-loop rounding, host timers or render allocations.

const TICKS: u64 = 960_000_000; // millionths of a 960 PPQ tick
const MICRO: u64 = 1_000_000;
const MAX_BEATS: f64 = 1_000_000.0;

fn ticks(beats: f64) -> Option<u64> {
    (0.0..=MAX_BEATS)
        .contains(&beats)
        .then(|| (beats * TICKS as f64).round() as u64)
}

/// Recover the loop in quarter notes from clip bounds at the recorded tempo.
/// Trailing rests survive tempo edits. The last onset is relative to the clip,
/// and must precede the end on the transport tick grid. Releases may cross it.
/// Invalid bounds return zero so [`ClipTransport::prepare`] infers whole bars.
pub fn clip_loop_beats(
    start_seconds: f64,
    end_seconds: f64,
    recorded_bpm: f64,
    last_onset: f64,
) -> f64 {
    let beats = (end_seconds - start_seconds) * recorded_bpm / 60.;
    if recorded_bpm > 0.
        && let (Some(last), Some(end)) = (ticks(last_onset), ticks(beats))
        && last < end
    {
        beats
    } else {
        0.
    }
}

/// One MIDI gate, with both endpoints on the absolute sample clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gate {
    /// MIDI key.
    pub key: u8,
    /// Normalized attack velocity.
    pub velocity: f32,
    /// Inclusive start frame.
    pub start: u64,
    /// Exclusive end frame, at least one frame beyond the start.
    pub end: u64,
    /// Absolute tick of the gate release, before frame rounding. Retain across tempo changes.
    pub end_tick: u128,
}

#[derive(Clone, Copy, PartialEq)]
struct Note {
    start: u64,
    end: u64,
    order: usize,
    key: u8,
    velocity: f32,
}

/// A looping clip with a rational frame-to-tick ratio and a monotonic render cursor.
/// Beat parameters use quarter notes, including in compound and odd meters.
pub struct ClipTransport {
    notes: Vec<Note>,
    rate: u32,
    frame_num: u64,
    frame_den: u64,
    bar: u64,
    length: u64,
    anchor: u64,
    seek: u64,
    cycle: u128,
    index: usize,
    next: u64,
    last_end: Option<u64>,
    ready: bool,
    running: bool,
    chase: bool,
}

impl ClipTransport {
    /// Allocate once per clip. Additional notes beyond the requested capacity are refused.
    pub fn new(rate: u32, capacity: usize) -> Self {
        Self {
            notes: Vec::with_capacity(capacity),
            rate,
            frame_num: u64::from(rate) * 60,
            frame_den: 0,
            bar: 0,
            length: 0,
            anchor: 0,
            seek: 0,
            cycle: 0,
            index: 0,
            next: 0,
            last_end: None,
            ready: false,
            running: false,
            chase: false,
        }
    }

    /// Begin a new clip. A zero length rounds the final gate up to a whole bar.
    /// Explicit lengths preserve trailing rests and allow releases across a wrap.
    pub fn prepare(&mut self, bpm: f64, bar_beats: f64, loop_beats: f64) -> bool {
        self.notes.clear();
        self.ready = false;
        self.running = false;
        self.frame_den = 0;
        let (Some(bar), Some(length)) = (ticks(bar_beats), ticks(loop_beats)) else {
            return false;
        };
        if self.rate == 0
            || !(1.0..=1000.0).contains(&bpm)
            || bar == 0
            || (length == 0 && loop_beats != 0.)
        {
            return false;
        }
        self.bar = bar;
        self.length = length;
        self.frame_den = (bpm * MICRO as f64).round() as u64 * (TICKS / MICRO);
        true
    }

    /// Append a gate before arming the clip. Ties retain the original submission order.
    pub fn note(&mut self, key: u8, velocity: f32, beat: f64, duration: f64) -> bool {
        let (Some(start), Some(len)) = (ticks(beat), ticks(duration)) else {
            return false;
        };
        if self.ready
            || self.frame_den == 0
            || self.notes.len() == self.notes.capacity()
            || key > 127
            || !(velocity > 0. && velocity <= 1.)
            || len == 0
            || (self.length != 0 && start >= self.length)
        {
            return false;
        }
        self.notes.push(Note {
            start,
            end: start + len,
            order: self.notes.len(),
            key,
            velocity,
        });
        true
    }

    /// Validate and sort on the control side before promising a launch.
    pub fn finalize(&mut self) -> bool {
        if self.ready {
            return true;
        }
        if self.frame_den == 0 {
            return false;
        }
        self.notes.sort_unstable_by_key(|n| (n.start, n.order));
        if self.length == 0 {
            let end = self.notes.iter().map(|n| n.end).max().unwrap_or(self.bar);
            self.length = end.div_ceil(self.bar) * self.bar;
        }
        // Reject sub-frame loops. Cursor progression must be bounded.
        if u128::from(self.length) * u128::from(self.frame_num) < u128::from(self.frame_den) {
            return false;
        }
        self.ready = true;
        true
    }

    /// Whether two prepared clips share the same content, ignoring tempo.
    pub fn same_clip(&self, other: &Self) -> bool {
        self.ready
            && other.ready
            && self.rate == other.rate
            && self.bar == other.bar
            && self.length == other.length
            && self.notes == other.notes
    }

    /// For a continuous tempo edit of the same clip, inherit the first
    /// unrendered attack if it rounded onto the cutover frame. Seeking by
    /// beat alone skips attacks just under half a frame before that beat.
    /// The caller has already checked same_clip before arming the change.
    pub fn continue_at_boundary(&mut self, previous: &Self) {
        if previous.last_end == Some(self.anchor)
            && previous.next == self.anchor
            && previous.index < self.notes.len()
        {
            self.cycle = previous.cycle;
            self.index = previous.index;
            self.advance();
        }
    }

    /// Map a held gate's original musical endpoint through the new tempo.
    /// A gate ending at or before the activation beat releases immediately.
    pub fn release_frame(&self, tick: u128) -> u64 {
        self.frame(tick)
    }

    /// Arm the clip. Seek is a position from the start of the song.
    /// Enable chase for pitched instruments to re-attack held notes for their remainder.
    pub fn start(&mut self, frame: u64, beat: f64, chase: bool) -> bool {
        if self.running || !self.finalize() || !(0.0..=1e9).contains(&beat) {
            return false;
        }
        self.anchor = frame;
        self.seek = (beat * TICKS as f64).round() as u64;
        self.chase = chase;
        self.last_end = None;
        self.running = true;
        self.reposition(frame);
        true
    }

    // frame_num / frame_den = samples per tick. Use a wide product even when
    // the clip has played longer than a 32-bit sample counter.
    fn frame(&self, absolute_tick: u128) -> u64 {
        let d = u128::from(self.frame_den);
        let frames = (absolute_tick.saturating_sub(u128::from(self.seek))
            * u128::from(self.frame_num)
            + d / 2)
            / d;
        self.anchor
            .saturating_add(frames.min(u128::from(u64::MAX)) as u64)
    }

    fn reposition(&mut self, now: u64) {
        if self.notes.is_empty() {
            return;
        }
        // Find the first onset that rounds to now or later. Never pile missed
        // drum hits onto the first frame after a gap.
        let d = u128::from(self.frame_den);
        let elapsed = u128::from(now - self.anchor);
        let tick = u128::from(self.seek)
            + (elapsed * d)
                .saturating_sub(d / 2)
                .div_ceil(u128::from(self.frame_num));
        let length = u128::from(self.length);
        self.cycle = tick / length * length;
        let phase = (tick % length) as u64;
        self.index = self.notes.partition_point(|note| note.start < phase);
        self.advance();
    }

    fn advance(&mut self) {
        if self.index == self.notes.len() {
            self.index = 0;
            self.cycle += u128::from(self.length);
        }
        self.next = self.frame(self.cycle + u128::from(self.notes[self.index].start));
    }

    /// Emit every onset in [now, now + frames), in order. A gap skips missed
    /// attacks. Repeated or overlapping windows and sink rejections fail closed.
    pub fn process(&mut self, now: u64, frames: u32, mut emit: impl FnMut(Gate) -> bool) -> bool {
        let Some(end) = now.checked_add(u64::from(frames)) else {
            return false;
        };
        if !self.running || frames == 0 || end <= self.anchor || self.notes.is_empty() {
            return true;
        }
        let begin = now.max(self.anchor);
        if self.last_end.is_some_and(|last| begin < last) {
            return false;
        }
        if self.last_end.is_none() && self.chase && self.seek > 0 && begin == self.anchor {
            for n in &self.notes {
                if n.start >= self.seek {
                    break;
                }
                let cycle = (self.seek - 1 - n.start) / self.length * self.length;
                if n.end + cycle > self.seek {
                    let off = self.frame(u128::from(cycle + n.end));
                    if off > begin
                        && !emit(Gate {
                            key: n.key,
                            velocity: n.velocity,
                            start: begin,
                            end: off,
                            end_tick: u128::from(cycle + n.end),
                        })
                    {
                        self.running = false;
                        return false;
                    }
                }
            }
        }
        if self.next < begin {
            self.reposition(begin)
        }
        self.last_end = Some(end);
        while self.next < end {
            let n = self.notes[self.index];
            let off = self
                .frame(self.cycle + u128::from(n.end))
                .max(self.next + 1);
            if !emit(Gate {
                key: n.key,
                velocity: n.velocity,
                start: self.next,
                end: off,
                end_tick: self.cycle + u128::from(n.end),
            }) {
                self.running = false;
                return false;
            }
            self.index += 1;
            self.advance();
        }
        true
    }
}
