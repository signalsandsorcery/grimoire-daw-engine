//! Several tracks in one instance. Each has a sampler, a synth and a transport of its own. Every other export acts on
//! the selected track. A client that selects none plays track 0, as when an instance held one track.
use std::cell::{Cell, RefCell};
use std::thread::LocalKey;

/// More than one instance should hold. A client that wants a fault to reach fewer tracks shares less.
const MAX_TRACKS: usize = 1024;

/// One part (sampler, synth or transport) of every track. Boxed: a page keeps the address of a track's output.
pub(crate) struct Parts<T>(RefCell<Vec<Option<Box<T>>>>);

impl<T> Parts<T> {
    pub(crate) const fn new() -> Self {
        Self(RefCell::new(Vec::new()))
    }

    /// Give the selected track this part, in place of the one it had.
    pub(crate) fn set(&self, part: T) {
        let at = SELECTED.get();
        let mut parts = self.0.borrow_mut();
        if parts.len() <= at {
            parts.resize_with(at + 1, || None);
        }
        parts[at] = Some(Box::new(part));
    }

    /// Work on the selected track's part. The default answer without one.
    pub(crate) fn with<R: Default>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let mut parts = self.0.borrow_mut();
        match parts.get_mut(SELECTED.get()) {
            Some(Some(part)) => f(part),
            _ => R::default(),
        }
    }

    fn remove(&self, at: usize) {
        if let Some(part) = self.0.borrow_mut().get_mut(at) {
            *part = None;
        }
    }
}

thread_local! {
    static SELECTED: Cell<usize> = const { Cell::new(0) };
    /// Which tracks exist, beyond track 0.
    static ADDED: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
}

fn exists(track: usize) -> bool {
    track == 0 || ADDED.with_borrow(|a| a.get(track - 1).copied().unwrap_or(false))
}

/// Add an empty track and select it. Its number, or 0 when the instance is full. A removed track's number is used again.
#[unsafe(no_mangle)]
pub extern "C" fn track_add() -> u32 {
    let track = ADDED.with_borrow_mut(|a| {
        let at = a.iter().position(|used| !used).unwrap_or(a.len());
        if at + 1 >= MAX_TRACKS {
            return 0;
        }
        if at == a.len() {
            a.push(false);
        }
        a[at] = true;
        at + 1
    });
    if track > 0 {
        SELECTED.set(track);
    }
    track as u32
}

/// The track the other exports act on from now. False, and nothing changes, when there is no such track.
#[unsafe(no_mangle)]
pub extern "C" fn track_select(track: u32) -> bool {
    let ok = exists(track as usize);
    if ok {
        SELECTED.set(track as usize);
    }
    ok
}

/// Remove a track and free its sounds. Track 0 stays, emptied. Track 0 is selected afterwards if this one was.
#[unsafe(no_mangle)]
pub extern "C" fn track_remove(track: u32) -> bool {
    let at = track as usize;
    if !exists(at) {
        return false;
    }
    fn drop_part<T>(parts: &'static LocalKey<Parts<T>>, at: usize) {
        parts.with(|p| p.remove(at));
    }
    drop_part(&super::PLAYER, at);
    drop_part(&super::synth::PLAYER, at);
    drop_part(&super::transport::HOST, at);
    if at > 0 {
        ADDED.with_borrow_mut(|a| a[at - 1] = false);
    }
    if SELECTED.get() == at {
        SELECTED.set(0);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::super::{synth::*, transport::*};
    use super::*;

    const BLOCKS: u32 = 400;

    fn synth(wave: u32) -> *const f32 {
        let pcm = synth_init(
            48000, wave, 1, 7., 1., 0.3, 0, 1900., 1., 500., 0.004, 0.1, 0.6, 0.08, 0.4, 4., 3.,
        );
        assert!(!pcm.is_null() && transport_init(48000, true, false));
        assert!(transport_plan(131., 4., 1.5));
        for (key, at) in [(48, 0.), (55, 0.5), (60 + wave, 0.75)] {
            assert!(transport_note(key, 0.8, at, 0.6));
        }
        assert!(transport_start(64., 0.));
        pcm
    }

    fn block(pcm: *const f32, n: u32) -> Vec<f32> {
        let frame = f64::from(n * 128);
        assert!(transport_process(frame) && synth_render(frame));
        // SAFETY: the selected track's own boxed output, which lives until the track is removed.
        unsafe { std::slice::from_raw_parts(pcm, 128) }.to_vec()
    }

    fn alone(wave: u32) -> Vec<f32> {
        let track = track_add();
        let pcm = synth(wave);
        let out = (0..BLOCKS).flat_map(|n| block(pcm, n)).collect();
        assert!(track_remove(track));
        out
    }

    #[test]
    fn each_track_sounds_as_it_does_alone_while_others_come_and_go() {
        let want: Vec<Vec<f32>> = (0..4).map(alone).collect();
        assert!(want.iter().all(|w| w.iter().any(|v| v.abs() > 0.05)));
        let tracks: Vec<_> = (0..4).map(|wave| (track_add(), synth(wave))).collect();
        let mut got = vec![Vec::new(); 4];
        for n in 0..BLOCKS {
            if n == 100 {
                assert!(track_remove(tracks[2].0));
            }
            if n % 7 == 3 {
                let guest = track_add();
                synth(1);
                assert!(track_remove(guest));
            }
            for (i, &(track, pcm)) in tracks.iter().enumerate() {
                if i == 2 && n >= 100 {
                    continue;
                }
                assert!(track_select(track));
                got[i].extend(block(pcm, n));
            }
        }
        for (i, (got, want)) in got.iter().zip(&want).enumerate() {
            assert!(got[..] == want[..got.len()], "track {i}");
        }
        assert_eq!(got[2].len(), 100 * 128);
    }

    #[test]
    fn a_track_that_is_not_there_is_refused_and_its_number_is_used_again() {
        assert!(track_select(0) && !track_select(1));
        let (a, b) = (track_add(), track_add());
        assert_eq!((a, b), (1, 2));
        synth(0);
        assert!(track_select(a));
        synth(0);
        assert!(track_select(b));
        assert!(track_remove(a) && !track_remove(a) && !track_select(a));
        assert!(transport_process(0.), "b is still selected and plays");
        assert_eq!(track_add(), a);
        assert!(
            !transport_plan(120., 4., 0.) && !synth_render(0.),
            "a new track is empty"
        );
        assert!(crate::init(48000, true) && track_remove(a));
        assert!(crate::init(48000, true), "now for track 0");
        assert_eq!(track_add(), a);
        assert!(crate::render().is_null(), "a new track has no sampler");
        assert!(track_select(0) && !crate::render().is_null());
        assert!(track_remove(0) && crate::render().is_null());
        assert!(track_remove(b) && track_remove(a));
        assert!(!transport_process(0.), "track 0 never had a part");
        while track_add() > 0 {}
        assert!(track_select(MAX_TRACKS as u32 - 1) && !track_select(MAX_TRACKS as u32));
    }
}
