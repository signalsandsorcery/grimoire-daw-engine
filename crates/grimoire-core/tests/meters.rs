//! A clip loops in any meter: odd, compound and changing ones.
//!
//! A bar of `n/d` is `n · 4/d` quarter notes, and tempo counts quarter notes in every meter. The expected frames come
//! from whole-number arithmetic here, and not from the crate.

use grimoire_core::transport::{ClipTransport, Gate};

const METERS: [(u64, u64); 18] = [
    (4, 4),
    (3, 4),
    (5, 4),
    (6, 4),
    (7, 4),
    (1, 4),
    (2, 2),
    (3, 2),
    (3, 8),
    (5, 8),
    (6, 8),
    (7, 8),
    (9, 8),
    (11, 8),
    (12, 8),
    (5, 16),
    (13, 16),
    (15, 32),
];

/// A tempo in hundredths of a beat a minute, and a sample rate.
const CLOCKS: [(u64, u64); 4] = [
    (12_000, 48_000),
    (13_725, 44_100),
    (9_333, 48_000),
    (20_001, 96_000),
];

/// The length of a bar in quarter notes.
fn bar_beats(n: u64, d: u64) -> f64 {
    n as f64 * 4. / d as f64
}

/// The frame at `units` notes of `1/d` after the start, halves rounded up.
fn frame(units: u64, d: u64, (tempo, rate): (u64, u64)) -> u64 {
    // units · 4/d quarter notes of 60 · rate / (tempo / 100) frames each.
    let (num, den) = (units * 4 * 60 * 100 * rate, d * tempo);
    (2 * num + den) / (2 * den)
}

/// Every gate that starts before `until`, in blocks of these sizes.
fn play(clip: &mut ClipTransport, from: u64, until: u64, blocks: &[u64]) -> Vec<Gate> {
    let (mut gates, mut now) = (Vec::new(), from);
    for block in blocks.iter().cycle() {
        let size = (*block).min(until - now);
        assert!(clip.process(now, size as u32, |gate| {
            assert!((now..now + size).contains(&gate.start));
            gates.push(gate);
            true
        }));
        now += size;
        if now == until {
            return gates;
        }
    }
    unreachable!("the blocks repeat until the end")
}

/// A clip of `bars` bars of `n/d` with a note on each `1/d`. Its length is given, or found from the notes.
fn clip(
    (n, d): (u64, u64),
    bars: u64,
    (tempo, rate): (u64, u64),
    given: bool,
    first_key: u8,
) -> ClipTransport {
    let bar = bar_beats(n, d);
    let mut clip = ClipTransport::new(rate as u32, 128);
    let length = if given { bar * bars as f64 } else { 0. };
    assert!(clip.prepare(tempo as f64 / 100., bar, length));
    let unit = 4. / d as f64;
    for i in 0..n * bars {
        assert!(clip.note(first_key + (i % n) as u8, 1., i as f64 * unit, unit));
    }
    clip
}

#[test]
fn every_bar_line_of_every_meter_is_on_its_frame() {
    for meter @ (n, d) in METERS {
        for clock in CLOCKS {
            for given in [true, false] {
                let mut clip = clip(meter, 2, clock, given, 36);
                assert!(clip.start(0, 0., false));
                // Fifty passes of two bars. The first note of a bar has the lowest key.
                let gates = play(&mut clip, 0, frame(100 * n, d, clock), &[128, 1, 511]);
                assert_eq!(gates.len() as u64, 100 * n, "{n}/{d} at {clock:?}");
                for (i, gate) in (0..).zip(&gates) {
                    let want = (
                        36 + (i % n) as u8,
                        frame(i, d, clock),
                        frame(i + 1, d, clock),
                    );
                    assert_eq!(
                        (gate.key, gate.start, gate.end),
                        want,
                        "note {i} of {n}/{d} at {clock:?}, length given: {given}"
                    );
                }
            }
        }
    }
}

/// The length is rounded up to whole bars of the clip's own meter: a note past the first bar line makes two bars.
#[test]
fn a_length_that_is_not_given_is_whole_bars_of_the_meter() {
    let clock = (12_000, 48_000);
    for (n, d) in METERS {
        let bar = bar_beats(n, d);
        for (end, bars) in [(bar / 2., 1), (bar, 1), (bar * 1.25, 2), (bar * 2., 2)] {
            let mut clip = ClipTransport::new(48_000, 1);
            assert!(clip.prepare(120., bar, 0.));
            assert!(clip.note(60, 1., 0., end));
            assert!(clip.start(0, 0., false));
            let pass = frame(bars * n, d, clock);
            let starts: Vec<u64> = play(&mut clip, 0, 3 * pass, &[256])
                .iter()
                .map(|gate| gate.start)
                .collect();
            assert_eq!(
                starts,
                [0, pass, 2 * pass],
                "{n}/{d}, a note of {end} beats"
            );
        }
    }
}

/// A start in the middle of a bar, after five passes: the next notes are on the frames that they would have had.
#[test]
fn a_start_inside_an_odd_bar_keeps_the_grid() {
    let clock = (12_000, 48_000);
    for meter @ (n, d) in METERS {
        let mut clip = clip(meter, 2, clock, true, 36);
        // Half a unit before a note in the eleventh bar.
        let unit = 10 * n + 2;
        let beat = (unit as f64 - 0.5) * 4. / d as f64;
        let before = frame(2 * unit - 1, 2 * d, clock);
        assert!(clip.start(1_000, beat, false));
        let until = 1_000 + frame(unit + 4 * n, d, clock) - before;
        let gates = play(&mut clip, 1_000, until, &[128]);
        assert_eq!(gates.len() as u64, 4 * n, "{n}/{d}");
        for (i, gate) in (unit..).zip(&gates) {
            let want = (36 + (i % n) as u8, 1_000 + frame(i, d, clock) - before);
            assert_eq!((gate.key, gate.start), want, "note {i} of {n}/{d}");
        }
    }
}

/// A song that goes 4/4, 7/8, 3/4, 12/8, 5/16 and 5/4: each clip starts on the frame where the one before it ends.
#[test]
fn clips_of_changing_meters_follow_each_other_on_the_bar_line() {
    let clock = (12_000, 48_000);
    // At 120 a sixteenth is 6 000 frames.
    let song = [
        ((4, 4), 2, 0, 192_000),
        ((7, 8), 3, 192_000, 444_000),
        ((3, 4), 1, 444_000, 516_000),
        ((12, 8), 2, 516_000, 804_000),
        ((5, 16), 4, 804_000, 924_000),
        ((5, 4), 1, 924_000, 1_044_000),
    ];
    for (meter @ (n, d), bars, from, until) in song {
        let mut clip = clip(meter, 1, clock, true, 36);
        assert!(clip.start(from, 0., true));
        let gates = play(&mut clip, from, until, &[128, 64]);
        let down: Vec<u64> = gates
            .iter()
            .filter(|gate| gate.key == 36)
            .map(|gate| gate.start)
            .collect();
        let want: Vec<u64> = (0..bars)
            .map(|bar| from + bar * (until - from) / bars)
            .collect();
        assert_eq!(down, want, "the bar lines of {n}/{d}");
        assert_eq!(gates.len() as u64, bars * n, "the notes of {n}/{d}");
        assert_eq!(
            gates.last().expect("a note").end,
            until,
            "{n}/{d} ends on the line"
        );
    }
}
