//! `grimoire-core`: host-driven, sans-thread DAW engine core.
//!
//! - **Typed commands & opaque storage IDs:** No JSON-RPC strings or storage-scheme dispatch here
//!   (those live in `grimoire-rpc` and host adapters).
//! - **Activation order:** Every admitted command carries `(seq, activation_frame, generation)`.
//! - **Cooperative work:** Bounded [`WorkBudget`] units pumped on control/worker—never on the audio callback.
//!   Stale jobs (older generation) are refused with [`CoreError::StaleGeneration`].
//! - **Split storage transactions:** [`GrimoireCore::begin_commit`] returns [`TxStatus::Accepted`] and
//!   never reports [`TxStatus::Committed`] until [`GrimoireCore::ack_commit`] is called by the storage adapter.
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

pub mod scenes;
pub mod transport;

use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use orrery_time::{MeterChange, TempoChange, TempoMap};

/// Opaque project identifier (scheme-agnostic).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProjectId(pub u64);

/// Plugin binary/protocol format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PluginFormat {
    /// Portable `Familiar` WASM DSP processor.
    FamiliarWasm,
    /// Web Audio Modules 2.0.
    Wam2,
    /// Desktop VST3.
    Vst3,
    /// macOS Audio Unit v2.
    Au,
    /// iOS/macOS Audio Unit v3.
    Auv3,
    /// Android Audio Plugin.
    Aap,
    /// Open MIT CLAP (CLever Audio Plug-in).
    Clap,
}

/// Plugin load descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginSpec {
    /// Stable plugin identifier.
    pub id: String,
    /// Required format.
    pub format: PluginFormat,
}

/// Bounded cooperative work budget supplied by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkBudget {
    /// Maximum deterministic work units to execute in this pump call.
    pub max_units: u32,
    /// Whether the host provides a background worker for monolithic jobs.
    pub has_background_executor: bool,
}

/// Result of one cooperative [`GrimoireCore::pump_work`] call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkProgress {
    /// Units completed in this call.
    pub units_done: u32,
    /// Remaining queued units.
    pub remaining: u32,
}

/// Admitted command ordering metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActivationStamp {
    /// Monotonic acceptance sequence number.
    pub seq: u64,
    /// Target activation frame.
    pub activation_frame: u64,
    /// Active session/device generation.
    pub generation: u64,
}

/// Storage transaction state separating acceptance from durable completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxStatus {
    /// Accepted into the storage queue; durable completion pending adapter acknowledgement.
    Accepted {
        /// Transaction ID.
        tx_id: u64,
        /// Revision expected at commit time.
        expected_revision: u64,
    },
    /// Durably committed after storage adapter acknowledgement.
    Committed {
        /// Transaction ID.
        tx_id: u64,
        /// New monotonic project revision.
        revision: u64,
    },
    /// Rejected because `expected_revision` did not match current revision.
    RevisionConflict {
        /// Transaction ID.
        tx_id: u64,
        /// Actual current revision.
        actual_revision: u64,
    },
    /// Cancelled before commit.
    Cancelled {
        /// Transaction ID.
        tx_id: u64,
    },
}

/// Acknowledgement delivered by the host storage adapter to [`GrimoireCore::ack_commit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitAck {
    /// Storage durably committed and advanced to `revision`.
    Committed {
        /// New revision.
        revision: u64,
    },
    /// Storage detected a revision conflict.
    RevisionConflict {
        /// Actual current revision.
        actual_revision: u64,
    },
    /// Transaction was cancelled before durable write.
    Cancelled,
}

/// Typed commands admitted by [`GrimoireCore`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum CoreCommand {
    /// Open project by opaque ID at `initial_revision`.
    OpenProject {
        /// Opaque project handle.
        project: ProjectId,
        /// Initial revision from storage.
        initial_revision: u64,
    },
    /// Close active project.
    CloseProject,
    /// Start transport at `activation_frame` with `tone_hz` test oscillator.
    Play {
        /// Frame at which playback activates.
        activation_frame: u64,
        /// Tone frequency in Hz for deterministic render proof.
        tone_hz: f32,
    },
    /// Stop transport at `activation_frame`.
    Stop {
        /// Frame at which playback stops.
        activation_frame: u64,
    },
    /// Enqueue a bounded cooperative job tagged with `job_generation`.
    EnqueueJob {
        /// Job ID.
        job_id: u64,
        /// Generation under which the job was issued.
        job_generation: u64,
        /// Work units required.
        units: u32,
        /// Whether the job is monolithic (requires background executor).
        monolithic: bool,
    },
    /// Attempt to load a plugin.
    LoadPlugin(PluginSpec),
}

/// Deterministic outbound events emitted by [`GrimoireCore`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CoreEvent {
    /// Project opened.
    ProjectOpened {
        /// Project ID.
        project: ProjectId,
        /// Revision.
        revision: u64,
    },
    /// Project closed.
    ProjectClosed,
    /// Transport state changed.
    TransportChanged {
        /// Whether playing.
        playing: bool,
        /// Activation stamp.
        stamp: ActivationStamp,
    },
    /// Cooperative job completed.
    JobCompleted {
        /// Job ID.
        job_id: u64,
    },
    /// Queued cooperative job was cancelled because the session/device generation advanced.
    JobCancelled {
        /// Job ID.
        job_id: u64,
        /// Stale generation under which the job was queued.
        job_generation: u64,
    },
    /// Storage transaction status updated.
    TxUpdated(TxStatus),
}

/// Fixed capacity of the cooperative job queue (the callback's work is bounded).
pub const MAX_PENDING_JOBS: usize = 64;

/// Fixed capacity of the scheduled transport activation queue.
pub const MAX_SCHEDULED_EVENTS: usize = 64;

/// Fixed capacity of the realtime-owned outbound event buffer.
pub const MAX_CALLBACK_EVENTS: usize = 256;

/// Errors returned by [`GrimoireCore`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CoreError {
    /// No project is open.
    NoProjectOpen,
    /// Job was issued for an older session/device generation.
    StaleGeneration {
        /// Job's generation.
        job_generation: u64,
        /// Current core generation.
        current_generation: u64,
    },
    /// Fixed-capacity callback/work queue is full.
    QueueFull {
        /// Queue name (`"jobs"` or `"scheduled_events"`).
        kind: &'static str,
        /// Fixed capacity.
        capacity: usize,
    },
    /// Unknown transaction ID.
    UnknownTx(u64),
    /// Transaction already reached a different terminal status.
    TxAlreadyTerminal {
        /// Transaction ID.
        tx_id: u64,
    },
    /// Actionable unsupported capability (e.g., monolithic job without worker, or VST3 on Web).
    Unsupported {
        /// What is unsupported and why.
        reason: String,
    },
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoreError::NoProjectOpen => write!(f, "no project is open"),
            CoreError::StaleGeneration {
                job_generation,
                current_generation,
            } => write!(
                f,
                "stale generation {job_generation} (current {current_generation})"
            ),
            CoreError::QueueFull { kind, capacity } => {
                write!(f, "{kind} queue full (capacity {capacity})")
            }
            CoreError::UnknownTx(id) => write!(f, "unknown transaction {id}"),
            CoreError::TxAlreadyTerminal { tx_id } => {
                write!(f, "transaction {tx_id} is already terminal")
            }
            CoreError::Unsupported { reason } => write!(f, "unsupported: {reason}"),
        }
    }
}

impl std::error::Error for CoreError {}

/// Abstract plugin host backend.
pub trait PluginHost {
    /// Backend identifier.
    fn backend_name(&self) -> &str;
    /// Validates/loads a plugin, returning [`CoreError::Unsupported`] if unavailable.
    fn load_plugin(&mut self, spec: &PluginSpec) -> Result<(), CoreError>;
}

/// No-op [`PluginHost`] that refuses external formats while keeping the graph running.
#[derive(Default)]
pub struct NullPluginHost;

impl PluginHost for NullPluginHost {
    fn backend_name(&self) -> &str {
        "none"
    }

    fn load_plugin(&mut self, spec: &PluginSpec) -> Result<(), CoreError> {
        Err(CoreError::Unsupported {
            reason: format!(
                "plugin '{}' ({:?}) is unsupported on host 'none'",
                spec.id, spec.format
            ),
        })
    }
}

#[derive(Clone, Copy)]
struct ScheduledTransport {
    seq: u64,
    activation_frame: u64,
    generation: u64,
    project: ProjectId,
    playing: bool,
    tone_hz: f32,
}

#[derive(Clone, Copy)]
struct TxEntry {
    project: ProjectId,
    session_generation: u64,
    status: TxStatus,
}

struct QueuedJob {
    job_id: u64,
    job_generation: u64,
    remaining_units: u32,
}

/// Maximum number of terminal (committed/conflicted/cancelled) transactions retained for `tx_status` lookups.
const MAX_TERMINAL_TXS: usize = 1024;

/// Host-driven, sans-thread DAW engine core.
pub struct GrimoireCore<H: PluginHost> {
    plugins: H,
    active_project: Option<ProjectId>,
    project_revision: u64,
    pending_txs: BTreeMap<u64, TxEntry>,
    next_tx_id: u64,
    next_seq: u64,
    generation: u64,
    sample_rate: u32,
    tempo_map: TempoMap,
    playing: bool,
    tone_hz: f32,
    rendered_frames: u64,
    scheduled: VecDeque<ScheduledTransport>,
    jobs: VecDeque<QueuedJob>,
    events: VecDeque<CoreEvent>,
    dropped_callback_events: u64,
}

impl<H: PluginHost> GrimoireCore<H> {
    /// Creates a new `GrimoireCore` at `sample_rate` (clamped to `4,000..=768,000` Hz).
    pub fn new(plugins: H, sample_rate: u32) -> Self {
        let rate = sample_rate.clamp(4_000, 768_000);
        let tempo_map = TempoMap::new(
            rate,
            &[TempoChange::new(0, 120_000)],
            &[MeterChange::new(0, 4, 4)],
        )
        .expect("default 120 bpm 4/4 tempo map is valid");

        Self {
            plugins,
            active_project: None,
            project_revision: 0,
            pending_txs: BTreeMap::new(),
            next_tx_id: 1,
            next_seq: 1,
            generation: 1,
            sample_rate: rate,
            tempo_map,
            playing: false,
            tone_hz: 0.0,
            rendered_frames: 0,
            scheduled: VecDeque::with_capacity(MAX_SCHEDULED_EVENTS),
            jobs: VecDeque::with_capacity(MAX_PENDING_JOBS),
            events: VecDeque::with_capacity(MAX_CALLBACK_EVENTS),
            dropped_callback_events: 0,
        }
    }

    fn push_event(&mut self, ev: CoreEvent) {
        if self.events.len() < MAX_CALLBACK_EVENTS {
            self.events.push_back(ev);
        } else {
            self.dropped_callback_events += 1;
        }
    }

    /// Number of outbound events dropped due to bounded callback event capacity.
    pub fn dropped_callback_events(&self) -> u64 {
        self.dropped_callback_events
    }

    /// Plugin backend name.
    pub fn plugin_backend_name(&self) -> &str {
        self.plugins.backend_name()
    }

    /// Current session/device generation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Advances device/session generation (purging stale scheduled activations on the control side).
    pub fn bump_generation(&mut self) -> u64 {
        self.generation += 1;
        self.scheduled
            .retain(|s| s.generation == self.generation && Some(s.project) == self.active_project);
        self.generation
    }

    /// Current project revision.
    pub fn project_revision(&self) -> u64 {
        self.project_revision
    }

    /// Current sample rate in Hz (`4,000..=768,000`).
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Current tempo map.
    pub fn tempo_map(&self) -> &TempoMap {
        &self.tempo_map
    }

    /// Drains deterministic [`CoreEvent`]s while preserving pre-allocated buffer capacity.
    pub fn drain_events(&mut self) -> Vec<CoreEvent> {
        self.events.drain(..).collect()
    }

    /// Submits a typed [`CoreCommand`] under `budget`.
    pub fn submit(
        &mut self,
        cmd: CoreCommand,
        budget: WorkBudget,
    ) -> Result<ActivationStamp, CoreError> {
        let seq = self.next_seq;
        self.next_seq += 1;
        let stamp = ActivationStamp {
            seq,
            activation_frame: self.rendered_frames,
            generation: self.generation,
        };

        match cmd {
            CoreCommand::OpenProject {
                project,
                initial_revision,
            } => {
                if self.active_project.is_some() {
                    self.generation += 1;
                }
                self.scheduled.clear();
                self.playing = false;
                self.tone_hz = 0.0;
                self.active_project = Some(project);
                self.project_revision = initial_revision;
                self.push_event(CoreEvent::ProjectOpened {
                    project,
                    revision: initial_revision,
                });
            }
            CoreCommand::CloseProject => {
                self.generation += 1;
                self.scheduled.clear();
                self.active_project = None;
                self.project_revision = 0;
                self.playing = false;
                self.tone_hz = 0.0;
                self.push_event(CoreEvent::ProjectClosed);
            }
            CoreCommand::Play {
                activation_frame,
                tone_hz,
            } => {
                let Some(project) = self.active_project else {
                    return Err(CoreError::NoProjectOpen);
                };
                if self.scheduled.len() >= MAX_SCHEDULED_EVENTS {
                    return Err(CoreError::QueueFull {
                        kind: "scheduled_events",
                        capacity: MAX_SCHEDULED_EVENTS,
                    });
                }
                self.scheduled.push_back(ScheduledTransport {
                    seq,
                    activation_frame,
                    generation: self.generation,
                    project,
                    playing: true,
                    tone_hz,
                });
                self.scheduled
                    .make_contiguous()
                    .sort_by_key(|s| (s.activation_frame, s.seq));
                return Ok(ActivationStamp {
                    seq,
                    activation_frame,
                    generation: self.generation,
                });
            }
            CoreCommand::Stop { activation_frame } => {
                let Some(project) = self.active_project else {
                    return Err(CoreError::NoProjectOpen);
                };
                if self.scheduled.len() >= MAX_SCHEDULED_EVENTS {
                    return Err(CoreError::QueueFull {
                        kind: "scheduled_events",
                        capacity: MAX_SCHEDULED_EVENTS,
                    });
                }
                self.scheduled.push_back(ScheduledTransport {
                    seq,
                    activation_frame,
                    generation: self.generation,
                    project,
                    playing: false,
                    tone_hz: 0.0,
                });
                self.scheduled
                    .make_contiguous()
                    .sort_by_key(|s| (s.activation_frame, s.seq));
                return Ok(ActivationStamp {
                    seq,
                    activation_frame,
                    generation: self.generation,
                });
            }
            CoreCommand::EnqueueJob {
                job_id,
                job_generation,
                units,
                monolithic,
            } => {
                if job_generation != self.generation {
                    return Err(CoreError::StaleGeneration {
                        job_generation,
                        current_generation: self.generation,
                    });
                }
                if monolithic && !budget.has_background_executor {
                    return Err(CoreError::Unsupported {
                        reason: "monolithic job requires a background worker executor".into(),
                    });
                }
                if self.jobs.len() >= MAX_PENDING_JOBS {
                    return Err(CoreError::QueueFull {
                        kind: "jobs",
                        capacity: MAX_PENDING_JOBS,
                    });
                }
                self.jobs.push_back(QueuedJob {
                    job_id,
                    job_generation,
                    remaining_units: units.max(1),
                });
            }
            CoreCommand::LoadPlugin(spec) => {
                self.plugins.load_plugin(&spec)?;
            }
        }

        Ok(stamp)
    }

    /// Pumps up to `budget.max_units` of cooperative work.
    pub fn pump_work(&mut self, budget: WorkBudget) -> WorkProgress {
        let mut done = 0u32;
        while done < budget.max_units {
            let Some(front) = self.jobs.front_mut() else {
                break;
            };
            if front.job_generation != self.generation {
                let stale = self.jobs.pop_front().expect("front exists");
                self.push_event(CoreEvent::JobCancelled {
                    job_id: stale.job_id,
                    job_generation: stale.job_generation,
                });
                continue;
            }
            let take = front.remaining_units.min(budget.max_units - done);
            front.remaining_units -= take;
            done += take;
            if front.remaining_units == 0 {
                let finished = self.jobs.pop_front().expect("front exists");
                self.push_event(CoreEvent::JobCompleted {
                    job_id: finished.job_id,
                });
            }
        }
        let remaining: u32 = self.jobs.iter().map(|j| j.remaining_units).sum();
        WorkProgress {
            units_done: done,
            remaining,
        }
    }

    /// Begins a storage commit; returns [`TxStatus::Accepted`] and never reports Committed until [`Self::ack_commit`].
    pub fn begin_commit(&mut self, expected_revision: u64) -> Result<TxStatus, CoreError> {
        let Some(project) = self.active_project else {
            return Err(CoreError::NoProjectOpen);
        };
        let tx_id = self.next_tx_id;
        self.next_tx_id += 1;
        let status = TxStatus::Accepted {
            tx_id,
            expected_revision,
        };
        self.pending_txs.insert(
            tx_id,
            TxEntry {
                project,
                session_generation: self.generation,
                status,
            },
        );
        self.push_event(CoreEvent::TxUpdated(status));
        Ok(status)
    }

    /// Queries the status of a previously accepted transaction.
    pub fn tx_status(&self, tx_id: u64) -> Option<TxStatus> {
        self.pending_txs.get(&tx_id).map(|e| e.status)
    }

    /// Delivers the storage adapter's durable completion acknowledgement.
    pub fn ack_commit(&mut self, tx_id: u64, ack: CommitAck) -> Result<TxStatus, CoreError> {
        let Some(entry) = self.pending_txs.get(&tx_id).copied() else {
            return Err(CoreError::UnknownTx(tx_id));
        };
        let next_status = match ack {
            CommitAck::Committed { revision } => TxStatus::Committed { tx_id, revision },
            CommitAck::RevisionConflict { actual_revision } => TxStatus::RevisionConflict {
                tx_id,
                actual_revision,
            },
            CommitAck::Cancelled => TxStatus::Cancelled { tx_id },
        };
        if !matches!(entry.status, TxStatus::Accepted { .. }) {
            if entry.status == next_status {
                return Ok(entry.status);
            }
            return Err(CoreError::TxAlreadyTerminal { tx_id });
        }
        if let CommitAck::Committed { revision } = ack
            && self.active_project == Some(entry.project)
            && entry.session_generation == self.generation
            && revision > self.project_revision
        {
            self.project_revision = revision;
        }
        self.pending_txs.insert(
            tx_id,
            TxEntry {
                project: entry.project,
                session_generation: entry.session_generation,
                status: next_status,
            },
        );
        self.prune_terminal_txs();
        self.push_event(CoreEvent::TxUpdated(next_status));
        Ok(next_status)
    }

    fn prune_terminal_txs(&mut self) {
        let terminal_count = self
            .pending_txs
            .values()
            .filter(|e| !matches!(e.status, TxStatus::Accepted { .. }))
            .count();
        if terminal_count <= MAX_TERMINAL_TXS {
            return;
        }
        let mut drop_count = terminal_count - MAX_TERMINAL_TXS;
        self.pending_txs.retain(|_, e| {
            if drop_count > 0 && !matches!(e.status, TxStatus::Accepted { .. }) {
                drop_count -= 1;
                false
            } else {
                true
            }
        });
    }

    /// Renders `frames` of deterministic mono PCM into `out` (applying scheduled activations at exact frames).
    pub fn render_block(&mut self, out: &mut [f32]) {
        for sample in out.iter_mut() {
            let f = self.rendered_frames;
            // Activate only commands due at frame `f` that still belong to the active project & generation.
            while let Some(next) = self.scheduled.front().copied() {
                if next.activation_frame > f {
                    break;
                }
                self.scheduled.pop_front();
                if next.generation != self.generation || Some(next.project) != self.active_project {
                    continue;
                }
                self.playing = next.playing;
                self.tone_hz = next.tone_hz;
                self.push_event(CoreEvent::TransportChanged {
                    playing: self.playing,
                    stamp: ActivationStamp {
                        seq: next.seq,
                        activation_frame: f,
                        generation: self.generation,
                    },
                });
            }
            *sample = if self.playing && self.tone_hz > 0.0 {
                let t = f as f32 / self.sample_rate as f32;
                0.25 * (t * self.tone_hz * core::f32::consts::TAU).sin()
            } else {
                0.0
            };
            self.rendered_frames += 1;
        }
    }

    /// Renders `min(left.len(), right.len())` frames of deterministic stereo PCM into `left` and `right`
    /// (applying scheduled activations at exact frames).
    pub fn render_stereo_block(&mut self, left: &mut [f32], right: &mut [f32]) {
        let n = left.len().min(right.len());
        self.render_block(&mut left[..n]);
        right[..n].copy_from_slice(&left[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s1027_identical_pcm_and_events_under_two_host_schedules() {
        let run_schedule = |block_size: usize, pump_budget: u32| -> (Vec<f32>, Vec<CoreEvent>) {
            let mut core = GrimoireCore::new(NullPluginHost, 48_000);
            let wb = WorkBudget {
                max_units: pump_budget,
                has_background_executor: true,
            };
            core.submit(
                CoreCommand::OpenProject {
                    project: ProjectId(7),
                    initial_revision: 1,
                },
                wb,
            )
            .unwrap();
            core.submit(
                CoreCommand::EnqueueJob {
                    job_id: 10,
                    job_generation: 1,
                    units: 4,
                    monolithic: false,
                },
                wb,
            )
            .unwrap();
            core.submit(
                CoreCommand::Play {
                    activation_frame: 137,
                    tone_hz: 440.0,
                },
                wb,
            )
            .unwrap();
            core.submit(
                CoreCommand::Stop {
                    activation_frame: 901,
                },
                wb,
            )
            .unwrap();

            // Drain all cooperative work before audio starts
            while core.pump_work(wb).remaining > 0 {}

            let total_frames = 1024;
            let mut pcm = vec![0.0f32; total_frames];
            for chunk in pcm.chunks_mut(block_size) {
                core.render_block(chunk);
            }
            (pcm, core.drain_events())
        };

        // Schedule A: 128-frame AudioWorklet blocks, 1-unit pump
        let (pcm_a, events_a) = run_schedule(128, 1);
        // Schedule B: 512-frame Desktop blocks, 16-unit pump
        let (pcm_b, events_b) = run_schedule(512, 16);

        assert_eq!(
            pcm_a, pcm_b,
            "PCM must be bit-identical across host schedules"
        );
        assert_eq!(
            events_a, events_b,
            "event ordering must be identical across host schedules"
        );
    }

    #[test]
    fn s1027_stale_job_refusal_split_tx_ack_and_unsupported_plugin() {
        let mut core = GrimoireCore::new(NullPluginHost, 48_000);
        let no_worker = WorkBudget {
            max_units: 4,
            has_background_executor: false,
        };
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(1),
                initial_revision: 1,
            },
            no_worker,
        )
        .unwrap();

        // Monolithic job refused without background executor
        let err = core
            .submit(
                CoreCommand::EnqueueJob {
                    job_id: 1,
                    job_generation: 1,
                    units: 1,
                    monolithic: true,
                },
                no_worker,
            )
            .unwrap_err();
        assert!(matches!(err, CoreError::Unsupported { .. }));

        // Bump generation -> old generation job refused
        core.bump_generation();
        let stale = core
            .submit(
                CoreCommand::EnqueueJob {
                    job_id: 2,
                    job_generation: 1,
                    units: 1,
                    monolithic: false,
                },
                no_worker,
            )
            .unwrap_err();
        assert!(matches!(stale, CoreError::StaleGeneration { .. }));

        // Storage commit stays Accepted until adapter acknowledges it
        let tx = core.begin_commit(1).unwrap();
        let TxStatus::Accepted { tx_id, .. } = tx else {
            panic!("expected Accepted");
        };
        assert!(matches!(
            core.tx_status(tx_id),
            Some(TxStatus::Accepted { .. })
        ));

        core.ack_commit(tx_id, CommitAck::Committed { revision: 2 })
            .unwrap();
        assert_eq!(core.project_revision(), 2);
        assert!(matches!(
            core.tx_status(tx_id),
            Some(TxStatus::Committed { revision: 2, .. })
        ));

        // Unsupported plugin returns actionable error while render still works
        let plug_err = core
            .submit(
                CoreCommand::LoadPlugin(PluginSpec {
                    id: "surge-xt".into(),
                    format: PluginFormat::Vst3,
                }),
                no_worker,
            )
            .unwrap_err();
        assert!(matches!(plug_err, CoreError::Unsupported { .. }));

        core.submit(
            CoreCommand::Play {
                activation_frame: 0,
                tone_hz: 440.0,
            },
            no_worker,
        )
        .unwrap();
        let mut out = [0.0f32; 64];
        core.render_block(&mut out);
        assert!(out.iter().any(|&s| s.abs() > 0.05));
    }

    #[test]
    fn s1027_stress_command_burst_work_budget_and_two_schedule_parity() {
        let run_burst = |block_size: usize, max_units: u32| -> (Vec<f32>, Vec<CoreEvent>, u64) {
            let mut core = GrimoireCore::new(NullPluginHost, 48_000);
            let wb = WorkBudget {
                max_units,
                has_background_executor: true,
            };
            core.submit(
                CoreCommand::OpenProject {
                    project: ProjectId(42),
                    initial_revision: 1,
                },
                wb,
            )
            .unwrap();

            // Burst 64 jobs across 4 generation epochs, asserting stale-gen refusal at each bump
            let mut stale_refused = 0usize;
            for epoch in 1..=4u64 {
                if epoch > 1 {
                    core.bump_generation();
                    let stale = core.submit(
                        CoreCommand::EnqueueJob {
                            job_id: epoch * 1000,
                            job_generation: epoch - 1,
                            units: 3,
                            monolithic: false,
                        },
                        wb,
                    );
                    assert!(matches!(stale, Err(CoreError::StaleGeneration { .. })));
                    stale_refused += 1;
                }
                for j in 0..16u64 {
                    core.submit(
                        CoreCommand::EnqueueJob {
                            job_id: epoch * 100 + j,
                            job_generation: epoch,
                            units: 2,
                            monolithic: false,
                        },
                        wb,
                    )
                    .unwrap();
                }
            }
            assert_eq!(stale_refused, 3);

            // Interleave 32 commit acks (both Committed and RevisionConflict)
            let mut rev = 1u64;
            for i in 0..32u64 {
                let TxStatus::Accepted { tx_id, .. } = core.begin_commit(rev).unwrap() else {
                    panic!("expected Accepted");
                };
                if i % 4 == 3 {
                    core.ack_commit(
                        tx_id,
                        CommitAck::RevisionConflict {
                            actual_revision: rev,
                        },
                    )
                    .unwrap();
                    assert!(matches!(
                        core.tx_status(tx_id),
                        Some(TxStatus::RevisionConflict { .. })
                    ));
                } else {
                    rev += 1;
                    core.ack_commit(tx_id, CommitAck::Committed { revision: rev })
                        .unwrap();
                }
            }

            // Interleaved Play/Stop bursts with bounded cooperative pumping during rendering
            for k in 0..16u64 {
                let start = 64 + k * 256;
                core.submit(
                    CoreCommand::Play {
                        activation_frame: start,
                        tone_hz: 220.0 + (k as f32) * 15.0,
                    },
                    wb,
                )
                .unwrap();
                core.submit(
                    CoreCommand::Stop {
                        activation_frame: start + 192,
                    },
                    wb,
                )
                .unwrap();
            }

            let total_frames = 4608;
            let mut pcm = vec![0.0f32; total_frames];
            for chunk in pcm.chunks_mut(block_size) {
                let _ = core.pump_work(wb);
                core.render_block(chunk);
            }
            while core.pump_work(wb).remaining > 0 {}

            (pcm, core.drain_events(), core.project_revision())
        };

        // Schedule A: 128-frame AudioWorklet quantum, 2-unit cooperative budget
        let (pcm_a, events_a, rev_a) = run_burst(128, 2);
        // Schedule B: 512-frame Desktop block, 16-unit cooperative budget
        let (pcm_b, events_b, rev_b) = run_burst(512, 16);

        assert_eq!(rev_a, 25);
        assert_eq!(rev_a, rev_b);
        assert_eq!(
            pcm_a, pcm_b,
            "burst PCM must be bit-identical across schedules"
        );

        let transport_a: Vec<_> = events_a
            .iter()
            .filter(|e| matches!(e, CoreEvent::TransportChanged { .. }))
            .collect();
        let transport_b: Vec<_> = events_b
            .iter()
            .filter(|e| matches!(e, CoreEvent::TransportChanged { .. }))
            .collect();
        assert_eq!(transport_a, transport_b);
        assert_eq!(transport_a.len(), 32);

        let jobs_a: Vec<_> = events_a
            .iter()
            .filter(|e| matches!(e, CoreEvent::JobCompleted { .. }))
            .collect();
        let jobs_b: Vec<_> = events_b
            .iter()
            .filter(|e| matches!(e, CoreEvent::JobCompleted { .. }))
            .collect();
        assert_eq!(jobs_a, jobs_b);
        assert_eq!(jobs_a.len(), 16);

        let cancelled_a: Vec<_> = events_a
            .iter()
            .filter(|e| matches!(e, CoreEvent::JobCancelled { .. }))
            .collect();
        let cancelled_b: Vec<_> = events_b
            .iter()
            .filter(|e| matches!(e, CoreEvent::JobCancelled { .. }))
            .collect();
        assert_eq!(cancelled_a, cancelled_b);
        assert_eq!(cancelled_a.len(), 48);

        let txs_a: Vec<_> = events_a
            .iter()
            .filter(|e| matches!(e, CoreEvent::TxUpdated(_)))
            .collect();
        let txs_b: Vec<_> = events_b
            .iter()
            .filter(|e| matches!(e, CoreEvent::TxUpdated(_)))
            .collect();
        assert_eq!(txs_a, txs_b);
    }

    #[test]
    fn s1027_queued_job_cancelled_when_generation_bumps() {
        let mut core = GrimoireCore::new(NullPluginHost, 48_000);
        let wb = WorkBudget {
            max_units: 2,
            has_background_executor: true,
        };
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(7),
                initial_revision: 1,
            },
            wb,
        )
        .unwrap();

        // Queue a 5-unit job under generation 1 and partially pump 2 units.
        core.submit(
            CoreCommand::EnqueueJob {
                job_id: 99,
                job_generation: 1,
                units: 5,
                monolithic: false,
            },
            wb,
        )
        .unwrap();
        let p1 = core.pump_work(wb);
        assert_eq!(p1.units_done, 2);
        assert_eq!(p1.remaining, 3);

        // Advance generation; already-queued job 99 must be cancelled, never completed.
        core.bump_generation();
        let p2 = core.pump_work(wb);
        assert_eq!(p2.units_done, 0);
        assert_eq!(p2.remaining, 0);

        let events = core.drain_events();
        assert!(events.contains(&CoreEvent::JobCancelled {
            job_id: 99,
            job_generation: 1,
        }));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, CoreEvent::JobCompleted { job_id: 99 }))
        );
    }

    #[test]
    fn s1027_saturation_enforces_fixed_callback_capacity() {
        let mut core = GrimoireCore::new(NullPluginHost, 48_000);
        let wb = WorkBudget {
            max_units: 8,
            has_background_executor: true,
        };
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(8),
                initial_revision: 1,
            },
            wb,
        )
        .unwrap();

        // Saturate both fixed-capacity queues (`MAX_PENDING_JOBS` and `MAX_SCHEDULED_EVENTS`).
        for i in 0..MAX_PENDING_JOBS {
            core.submit(
                CoreCommand::EnqueueJob {
                    job_id: i as u64,
                    job_generation: 1,
                    units: 1,
                    monolithic: false,
                },
                wb,
            )
            .unwrap();
        }
        let job_overflow = core.submit(
            CoreCommand::EnqueueJob {
                job_id: 999,
                job_generation: 1,
                units: 1,
                monolithic: false,
            },
            wb,
        );
        assert!(matches!(
            job_overflow,
            Err(CoreError::QueueFull {
                kind: "jobs",
                capacity: MAX_PENDING_JOBS
            })
        ));

        for i in 0..MAX_SCHEDULED_EVENTS {
            core.submit(
                CoreCommand::Play {
                    activation_frame: (i as u64) * 16,
                    tone_hz: 440.0,
                },
                wb,
            )
            .unwrap();
        }
        let sched_overflow = core.submit(
            CoreCommand::Stop {
                activation_frame: 2048,
            },
            wb,
        );
        assert!(matches!(
            sched_overflow,
            Err(CoreError::QueueFull {
                kind: "scheduled_events",
                capacity: MAX_SCHEDULED_EVENTS
            })
        ));

        // Audio callback still renders cleanly and draining restores capacity.
        let mut out = [0.0f32; 1024];
        core.render_block(&mut out);
        while core.pump_work(wb).remaining > 0 {}

        core.submit(
            CoreCommand::EnqueueJob {
                job_id: 1000,
                job_generation: 1,
                units: 1,
                monolithic: false,
            },
            wb,
        )
        .unwrap();
        core.submit(
            CoreCommand::Stop {
                activation_frame: 2048,
            },
            wb,
        )
        .unwrap();
    }

    #[test]
    fn s1027_stale_scheduled_transport_refused_before_dsp_mutation() {
        let mut core = GrimoireCore::new(NullPluginHost, 48_000);
        let wb = WorkBudget {
            max_units: 4,
            has_background_executor: true,
        };
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(1),
                initial_revision: 1,
            },
            wb,
        )
        .unwrap();
        core.submit(
            CoreCommand::Play {
                activation_frame: 8,
                tone_hz: 440.0,
            },
            wb,
        )
        .unwrap();
        core.bump_generation();
        let _ = core.drain_events();

        let mut out = [0.0f32; 16];
        core.render_block(&mut out);
        assert!(
            out.iter().all(|&s| s == 0.0),
            "stale generation Play must not mutate PCM"
        );
        assert!(
            core.drain_events().is_empty(),
            "stale generation Play must not emit TransportChanged"
        );
    }

    #[test]
    fn s1027_callback_events_bounded_and_zero_alloc_after_drain() {
        let mut core = GrimoireCore::new(NullPluginHost, 48_000);
        let wb = WorkBudget {
            max_units: 64,
            has_background_executor: true,
        };
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(9),
                initial_revision: 1,
            },
            wb,
        )
        .unwrap();
        let _ = core.drain_events();
        let cap_before = core.events.capacity();
        assert!(cap_before >= MAX_CALLBACK_EVENTS);

        // Overflow outbound event buffer intentionally across multiple cycles
        for cycle in 0..5 {
            for j in 0..MAX_PENDING_JOBS {
                core.submit(
                    CoreCommand::EnqueueJob {
                        job_id: (cycle * 100 + j) as u64,
                        job_generation: core.generation(),
                        units: 1,
                        monolithic: false,
                    },
                    wb,
                )
                .unwrap();
            }
            let _ = core.pump_work(wb);
        }
        assert!(core.dropped_callback_events() > 0);
        assert_eq!(core.events.len(), MAX_CALLBACK_EVENTS);
        assert_eq!(core.events.capacity(), cap_before);
        let drained = core.drain_events();
        assert_eq!(drained.len(), MAX_CALLBACK_EVENTS);
        assert_eq!(core.events.capacity(), cap_before);
    }

    #[test]
    fn s1027_late_tx_ack_for_closed_project_does_not_mutate_new_project_and_rejects_conflicting_reack()
     {
        let mut core = GrimoireCore::new(NullPluginHost, 48_000);
        let wb = WorkBudget {
            max_units: 4,
            has_background_executor: true,
        };
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(10),
                initial_revision: 4,
            },
            wb,
        )
        .unwrap();
        let TxStatus::Accepted { tx_id: tx_a, .. } = core.begin_commit(4).unwrap() else {
            panic!("expected Accepted");
        };

        core.submit(CoreCommand::CloseProject, wb).unwrap();
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(20),
                initial_revision: 41,
            },
            wb,
        )
        .unwrap();

        // Late ack for Project 10 must preserve its terminal status without clobbering Project 20.
        let late = core
            .ack_commit(tx_a, CommitAck::Committed { revision: 5 })
            .unwrap();
        assert_eq!(
            late,
            TxStatus::Committed {
                tx_id: tx_a,
                revision: 5
            }
        );
        assert_eq!(core.project_revision(), 41);

        // Identical re-ack is idempotent; conflicting terminal re-ack is refused.
        assert_eq!(
            core.ack_commit(tx_a, CommitAck::Committed { revision: 5 })
                .unwrap(),
            late
        );
        assert!(matches!(
            core.ack_commit(tx_a, CommitAck::Cancelled),
            Err(CoreError::TxAlreadyTerminal { tx_id }) if tx_id == tx_a
        ));
    }

    #[test]
    fn s1027_generation_rollover_purges_stale_scheduled_queue_for_new_admission() {
        let mut core = GrimoireCore::new(NullPluginHost, 48_000);
        let wb = WorkBudget {
            max_units: 4,
            has_background_executor: true,
        };
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(1),
                initial_revision: 1,
            },
            wb,
        )
        .unwrap();

        // Fill scheduled queue to capacity in generation 1
        for _ in 0..MAX_SCHEDULED_EVENTS {
            core.submit(
                CoreCommand::Play {
                    activation_frame: 10_000,
                    tone_hz: 220.0,
                },
                wb,
            )
            .unwrap();
        }
        assert!(matches!(
            core.submit(
                CoreCommand::Play {
                    activation_frame: 10_001,
                    tone_hz: 220.0,
                },
                wb,
            ),
            Err(CoreError::QueueFull {
                kind: "scheduled_events",
                capacity: MAX_SCHEDULED_EVENTS
            })
        ));

        // Roll over generation: stale gen-1 activations are purged so gen-2 admits & renders
        let gen2 = core.bump_generation();
        assert_eq!(gen2, 2);
        let _ = core.drain_events();

        let stamp = core
            .submit(
                CoreCommand::Play {
                    activation_frame: 0,
                    tone_hz: 440.0,
                },
                wb,
            )
            .expect("gen-2 Play must admit after generation rollover");
        assert_eq!(stamp.generation, 2);

        let mut out = [0.0f32; 16];
        core.render_block(&mut out);
        assert!(out.iter().any(|&s| s.abs() > 0.05));
        let events = core.drain_events();
        assert_eq!(
            events,
            vec![CoreEvent::TransportChanged {
                playing: true,
                stamp: ActivationStamp {
                    seq: stamp.seq,
                    activation_frame: 0,
                    generation: 2,
                },
            }]
        );
    }

    #[test]
    fn s1027_same_project_reopen_ignores_prior_session_late_tx_ack() {
        let mut core = GrimoireCore::new(NullPluginHost, 48_000);
        let wb = WorkBudget {
            max_units: 4,
            has_background_executor: true,
        };
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(10),
                initial_revision: 4,
            },
            wb,
        )
        .unwrap();
        let TxStatus::Accepted { tx_id: tx_old, .. } = core.begin_commit(4).unwrap() else {
            panic!("expected Accepted");
        };

        core.submit(CoreCommand::CloseProject, wb).unwrap();
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(10),
                initial_revision: 41,
            },
            wb,
        )
        .unwrap();

        let status = core
            .ack_commit(tx_old, CommitAck::Committed { revision: 4 })
            .unwrap();
        assert_eq!(
            status,
            TxStatus::Committed {
                tx_id: tx_old,
                revision: 4
            }
        );
        assert_eq!(
            core.project_revision(),
            41,
            "same-project reopen rev 41 must not be overwritten by prior session rev 4"
        );
    }

    #[test]
    fn s1027_out_of_order_older_tx_ack_never_rolls_back_newer_revision() {
        let mut core = GrimoireCore::new(NullPluginHost, 48_000);
        let wb = WorkBudget {
            max_units: 4,
            has_background_executor: true,
        };
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(10),
                initial_revision: 3,
            },
            wb,
        )
        .unwrap();
        let TxStatus::Accepted { tx_id: tx_1, .. } = core.begin_commit(3).unwrap() else {
            panic!("expected Accepted");
        };
        let TxStatus::Accepted { tx_id: tx_2, .. } = core.begin_commit(4).unwrap() else {
            panic!("expected Accepted");
        };

        core.ack_commit(tx_2, CommitAck::Committed { revision: 5 })
            .unwrap();
        assert_eq!(core.project_revision(), 5);

        core.ack_commit(tx_1, CommitAck::Committed { revision: 4 })
            .unwrap();
        assert_eq!(
            core.project_revision(),
            5,
            "older rev 4 ack must not roll back newer rev 5"
        );
    }

    #[test]
    fn terminal_txs_are_bounded_and_do_not_leak() {
        let mut core = GrimoireCore::new(NullPluginHost, 48_000);
        let wb = WorkBudget {
            max_units: 4,
            has_background_executor: true,
        };
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(1),
                initial_revision: 0,
            },
            wb,
        )
        .unwrap();
        let total = MAX_TERMINAL_TXS as u64 + 200;
        for rev in 0..total {
            let TxStatus::Accepted { tx_id, .. } = core.begin_commit(rev).unwrap() else {
                panic!("expected Accepted");
            };
            core.ack_commit(tx_id, CommitAck::Committed { revision: rev + 1 })
                .unwrap();
        }
        assert!(core.pending_txs.len() <= MAX_TERMINAL_TXS);
        assert!(core.tx_status(1).is_none());
        assert!(core.tx_status(total).is_some());
    }
}
