//! Standalone `FAMILIAR_ABI_V1` external WASM plugin (`GainProcessor`) for dynamic
//! `AudioWorklet` instantiation in `grimoire-web`.
#![deny(missing_docs)]

use std::cell::RefCell;

use familiar_wasm_abi::{FAMILIAR_ABI_V1, FamiliarProcessor, GainProcessor, validate_and_process};

const MAX_FRAMES: usize = 4_096;

struct PluginState {
    proc: GainProcessor,
    in_l: Vec<f32>,
    in_r: Vec<f32>,
    out_l: Vec<f32>,
    out_r: Vec<f32>,
}

impl PluginState {
    fn new() -> Self {
        Self {
            proc: GainProcessor::default(),
            in_l: vec![0.0; MAX_FRAMES],
            in_r: vec![0.0; MAX_FRAMES],
            out_l: vec![0.0; MAX_FRAMES],
            out_r: vec![0.0; MAX_FRAMES],
        }
    }
}

thread_local! {
    static PLUGIN: RefCell<PluginState> = RefCell::new(PluginState::new());
}

/// Returns the `FAMILIAR_ABI_V1` magic version (`0x4641_4D01`).
#[unsafe(no_mangle)]
pub extern "C" fn familiar_abi_version() -> u32 {
    FAMILIAR_ABI_V1
}

/// Prepares the external plugin for `sample_rate` and `max_frames`.
#[unsafe(no_mangle)]
pub extern "C" fn familiar_prepare(sample_rate: u32, max_frames: u32) {
    PLUGIN.with(|p| {
        p.borrow_mut()
            .proc
            .prepare(sample_rate, max_frames as usize);
    });
}

/// Sets parameter `id` to `value`.
#[unsafe(no_mangle)]
pub extern "C" fn familiar_set_param(id: u32, value: f32) {
    PLUGIN.with(|p| {
        p.borrow_mut().proc.set_param(id, value);
    });
}

/// Returns pointer to left/right input buffers (`ch`: 0 or 1).
#[unsafe(no_mangle)]
pub extern "C" fn familiar_in_ptr(ch: u32) -> *mut f32 {
    PLUGIN.with(|p| {
        let mut s = p.borrow_mut();
        if ch == 0 {
            s.in_l.as_mut_ptr()
        } else {
            s.in_r.as_mut_ptr()
        }
    })
}

/// Returns pointer to left/right output buffers (`ch`: 0 or 1).
#[unsafe(no_mangle)]
pub extern "C" fn familiar_out_ptr(ch: u32) -> *const f32 {
    PLUGIN.with(|p| {
        let s = p.borrow();
        if ch == 0 {
            s.out_l.as_ptr()
        } else {
            s.out_r.as_ptr()
        }
    })
}

/// Processes `frames` samples through `GainProcessor` using `FAMILIAR_ABI_V1`.
#[unsafe(no_mangle)]
pub extern "C" fn familiar_process(frames: u32) -> i32 {
    let n = (frames as usize).min(MAX_FRAMES);
    PLUGIN.with(|p| {
        let mut s = p.borrow_mut();
        let PluginState {
            proc,
            in_l,
            in_r,
            out_l,
            out_r,
        } = &mut *s;
        match validate_and_process(
            proc,
            FAMILIAR_ABI_V1,
            &[&in_l[..n], &in_r[..n]],
            &mut [&mut out_l[..n], &mut out_r[..n]],
            n,
        ) {
            Ok(()) => 0,
            Err(_) => -1,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_familiar_gain_wasm_abi_roundtrip() {
        assert_eq!(familiar_abi_version(), FAMILIAR_ABI_V1);
        familiar_prepare(48_000, 128);
        familiar_set_param(0, 0.5);

        let in0 = familiar_in_ptr(0);
        let in1 = familiar_in_ptr(1);
        // SAFETY: buffers are pre-allocated with MAX_FRAMES capacity.
        unsafe {
            for i in 0..4 {
                *in0.add(i) = 1.0;
                *in1.add(i) = -0.5;
            }
        }
        assert_eq!(familiar_process(4), 0);

        let out0 = familiar_out_ptr(0);
        let out1 = familiar_out_ptr(1);
        // SAFETY: buffers are pre-allocated with MAX_FRAMES capacity.
        unsafe {
            assert_eq!(std::slice::from_raw_parts(out0, 4), &[0.5; 4]);
            assert_eq!(std::slice::from_raw_parts(out1, 4), &[-0.25; 4]);
        }
    }
}
