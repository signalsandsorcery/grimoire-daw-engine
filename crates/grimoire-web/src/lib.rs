//! `grimoire-web`: zero-bundler WASM + `AudioWorklet` entrypoint for `Grimoire`.
//!
//! Exposes a C-ABI WASM interface (`grimoire_init`, `grimoire_play`, `grimoire_stop`,
//! `grimoire_render`, `grimoire_rpc`, etc.) so any browser can load `grimoire_web.wasm`
//! directly with no `wasm-bindgen`, `node`, or bundler required.
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

use std::cell::RefCell;

use grimoire_core::{CoreCommand, GrimoireCore, NullPluginHost, ProjectId, WorkBudget};
use grimoire_rpc::RpcAdapter;

const MAX_RENDER_FRAMES: usize = 4_096;

/// Stateful Web WASM engine wrapping [`RpcAdapter`] and a pre-allocated render buffer.
pub struct WebEngine {
    rpc: RpcAdapter<NullPluginHost>,
    out_buf: Vec<f32>,
    rpc_out: Vec<u8>,
    frame_cursor: u64,
    last_peak: f32,
}

impl WebEngine {
    /// Creates a new [`WebEngine`] at `sample_rate` and opens a default project.
    pub fn new(sample_rate: u32) -> Self {
        let mut core = GrimoireCore::new(NullPluginHost, sample_rate);
        let budget = WorkBudget {
            max_units: 16,
            has_background_executor: false,
        };
        let _ = core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(1),
                initial_revision: 1,
            },
            budget,
        );
        Self {
            rpc: RpcAdapter::new(core),
            out_buf: vec![0.0; MAX_RENDER_FRAMES * 2],
            rpc_out: Vec::new(),
            frame_cursor: 0,
            last_peak: 0.0,
        }
    }

    /// Starts deterministic tone playback at the current frame cursor.
    pub fn play(&mut self, tone_hz: f32) -> bool {
        let budget = WorkBudget {
            max_units: 16,
            has_background_executor: false,
        };
        self.rpc
            .core_mut()
            .submit(
                CoreCommand::Play {
                    activation_frame: self.frame_cursor,
                    tone_hz,
                },
                budget,
            )
            .is_ok()
    }

    /// Stops playback at the current frame cursor.
    pub fn stop(&mut self) -> bool {
        let budget = WorkBudget {
            max_units: 16,
            has_background_executor: false,
        };
        self.rpc
            .core_mut()
            .submit(
                CoreCommand::Stop {
                    activation_frame: self.frame_cursor,
                },
                budget,
            )
            .is_ok()
    }

    /// Renders `frames` interleaved stereo samples into `out_buf` and returns frame count rendered.
    pub fn render(&mut self, frames: usize) -> usize {
        let n = frames.min(MAX_RENDER_FRAMES);
        // Render mono into first half of out_buf, then duplicate to interleaved stereo in-place.
        self.rpc.core_mut().render_block(&mut self.out_buf[..n]);
        let mut peak = 0.0f32;
        for i in (0..n).rev() {
            let s = self.out_buf[i];
            peak = peak.max(s.abs());
            self.out_buf[i * 2] = s;
            self.out_buf[i * 2 + 1] = s;
        }
        self.frame_cursor += n as u64;
        self.last_peak = peak;
        n
    }

    /// Dispatches one JSON-RPC 2.0 request line and returns the JSON response bytes.
    pub fn handle_rpc(&mut self, req_json: &str) -> &[u8] {
        let budget = WorkBudget {
            max_units: 16,
            has_background_executor: false,
        };
        let resp = self.rpc.handle_json(req_json, budget);
        self.rpc_out.clear();
        self.rpc_out.extend_from_slice(resp.as_bytes());
        &self.rpc_out
    }

    /// Returns the interleaved stereo output slice from the last [`Self::render`] call.
    pub fn output_interleaved(&self, frames: usize) -> &[f32] {
        let n = frames.min(MAX_RENDER_FRAMES);
        &self.out_buf[..n * 2]
    }

    /// Returns the peak linear amplitude of the last rendered block.
    pub fn last_peak(&self) -> f32 {
        self.last_peak
    }
}

thread_local! {
    static ENGINE: RefCell<Option<WebEngine>> = const { RefCell::new(None) };
}

fn with_engine<R>(f: impl FnOnce(&mut WebEngine) -> R) -> Option<R> {
    ENGINE.with(|cell| cell.borrow_mut().as_mut().map(f))
}

/// Initializes the global WASM `Grimoire` engine at `sample_rate`.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_init(sample_rate: u32) -> i32 {
    ENGINE.with(|cell| {
        *cell.borrow_mut() = Some(WebEngine::new(sample_rate));
    });
    0
}

/// Starts playback at `tone_hz` on the next rendered sample.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_play(tone_hz: f32) -> i32 {
    match with_engine(|e| e.play(tone_hz)) {
        Some(true) => 0,
        _ => -1,
    }
}

/// Stops playback on the next rendered sample.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_stop() -> i32 {
    match with_engine(|e| e.stop()) {
        Some(true) => 0,
        _ => -1,
    }
}

/// Renders `frames` interleaved stereo `f32` samples and returns the frame count rendered.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_render(frames: u32) -> u32 {
    with_engine(|e| e.render(frames as usize) as u32).unwrap_or(0)
}

/// Returns the pointer to the interleaved stereo `f32` output buffer in WASM linear memory.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_out_ptr() -> *const f32 {
    with_engine(|e| e.out_buf.as_ptr()).unwrap_or(core::ptr::null())
}

/// Returns the peak amplitude of the last rendered block.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_peak() -> f32 {
    with_engine(|e| e.last_peak()).unwrap_or(0.0)
}

/// Allocates `len` bytes in WASM linear memory for host-to-guest JSON-RPC strings.
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len.max(1));
    let ptr = buf.as_mut_ptr();
    core::mem::forget(buf);
    ptr
}

/// Frees a buffer previously allocated by [`grimoire_alloc`].
///
/// # Safety
/// `ptr` must have been returned by [`grimoire_alloc`] with the same `len`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn grimoire_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        // SAFETY: caller guarantees `ptr` and `len` came from `grimoire_alloc`.
        unsafe {
            drop(Vec::from_raw_parts(ptr, 0, len));
        }
    }
}

/// Dispatches a UTF-8 JSON-RPC 2.0 request at `(ptr, len)` and returns a pointer to the response bytes.
///
/// # Safety
/// `ptr` must be valid for reads of `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn grimoire_rpc(ptr: *const u8, len: usize) -> *const u8 {
    if ptr.is_null() || len == 0 {
        return core::ptr::null();
    }
    // SAFETY: caller guarantees `ptr` is valid for `len` bytes.
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    let Ok(text) = core::str::from_utf8(bytes) else {
        return core::ptr::null();
    };
    with_engine(|e| e.handle_rpc(text).as_ptr()).unwrap_or(core::ptr::null())
}

/// Returns the byte length of the last JSON-RPC response produced by [`grimoire_rpc`].
#[unsafe(no_mangle)]
pub extern "C" fn grimoire_rpc_out_len() -> usize {
    with_engine(|e| e.rpc_out.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_engine_play_render_stop_and_rpc_roundtrip() {
        let mut eng = WebEngine::new(48_000);
        assert!(eng.play(220.0));
        let n = eng.render(128);
        assert_eq!(n, 128);
        assert!(eng.last_peak() > 0.05);
        let out = eng.output_interleaved(128);
        assert_eq!(out.len(), 256);
        assert_eq!(out[2], out[3]);

        assert!(eng.stop());
        eng.render(128);
        assert_eq!(eng.last_peak(), 0.0);

        let resp = std::str::from_utf8(
            eng.handle_rpc(r#"{"jsonrpc":"2.0","id":1,"method":"session.info","params":{}}"#),
        )
        .unwrap();
        assert!(resp.contains("\"jsonrpc\":\"2.0\""));
    }
}
