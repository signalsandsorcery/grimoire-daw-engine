//! Crash-safe multi-tenant `Tapestry` project storage, CAS media blobs, Studio tool execution,
//! and headless `Grimoire` WAV/QOA export.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use cantrips::biquad::{Biquad, BiquadConfig, BiquadMode};
use familiar_wasm_abi::{FAMILIAR_ABI_V1, FamiliarProcessor, GainProcessor, validate_and_process};
use grimoire_web::WebEngine;
use scriptorium_codec::{SampleFormat, decode as decode_wav_aiff, encode_wav, qoa};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use summoner_web::{LoadResolution, Wam2Descriptor, WebPluginHost, WebPluginSource};
use tapestry_store::{
    AppInfo, Commit, CommitError, CommitOutcome, FilePath, LogName, OpenError, OpenOptions, Store,
};

use crate::auth::VerifiedIdentity;

/// HTTP-mappable error returned by [`SaasStorage`].
#[derive(Debug)]
pub enum ApiError {
    /// Invalid request payload or hash mismatch (`400`).
    BadRequest(String),
    /// Caller lacks permission for the requested project (`403`).
    Forbidden(String),
    /// Requested resource does not exist (`404`).
    NotFound(String),
    /// Optimistic concurrency generation conflict (`409`).
    Conflict {
        /// Actual current generation in the `Tapestry` store.
        actual_generation: u64,
        /// Human-readable message.
        message: String,
    },
    /// Storage or codec internal error (`500`).
    Internal(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (code, reason) = self.status();
        match self {
            Self::BadRequest(words)
            | Self::Forbidden(words)
            | Self::NotFound(words)
            | Self::Internal(words) => write!(f, "{code} {reason}: {words}"),
            Self::Conflict {
                actual_generation,
                message,
            } => write!(
                f,
                "{code} {reason}: {message} (the project is at generation {actual_generation}: load it and try again)"
            ),
        }
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    /// HTTP status code and reason phrase.
    pub fn status(&self) -> (u16, &'static str) {
        match self {
            Self::BadRequest(_) => (400, "Bad Request"),
            Self::Forbidden(_) => (403, "Forbidden"),
            Self::NotFound(_) => (404, "Not Found"),
            Self::Conflict { .. } => (409, "Conflict"),
            Self::Internal(_) => (500, "Internal Server Error"),
        }
    }

    /// JSON error body.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Conflict {
                actual_generation,
                message,
            } => json!({
                "error": "conflict",
                "message": message,
                "actual_generation": actual_generation,
            }),
            Self::BadRequest(msg) => json!({ "error": "bad_request", "message": msg }),
            Self::Forbidden(msg) => json!({ "error": "forbidden", "message": msg }),
            Self::NotFound(msg) => json!({ "error": "not_found", "message": msg }),
            Self::Internal(msg) => json!({ "error": "internal_error", "message": msg }),
        }
    }
}

/// Clerk-aligned user catalog record.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UserRecord {
    /// External subject ID (`user_...`).
    pub id: String,
    /// User email.
    pub email: String,
    /// Display name.
    pub display_name: String,
    /// Storage quota in bytes.
    pub quota_bytes: u64,
    /// Creation timestamp (epoch ms).
    pub created_at_ms: u64,
    /// Last seen timestamp (epoch ms).
    pub last_seen_at_ms: u64,
}

/// Catalog metadata for a persisted DAW project.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectMeta {
    /// Stable project UUID.
    pub id: String,
    /// Owner Clerk-shaped user ID.
    pub owner_user_id: String,
    /// Collaborator role map (`user_id -> "editor" | "viewer"`).
    pub collaborators: BTreeMap<String, String>,
    /// Project title.
    pub title: String,
    /// Current `Tapestry` manifest generation.
    pub current_generation: u64,
    /// SHA-256 digest of the canonical `Tapestry` manifest bytes.
    pub manifest_checksum: String,
    /// Creation timestamp (epoch ms).
    pub created_at_ms: u64,
    /// Last commit timestamp (epoch ms).
    pub updated_at_ms: u64,
    /// Soft-archived flag.
    pub archived: bool,
}

/// Content-addressed audio/peak blob metadata.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BlobMeta {
    /// Lowercase 64-hex SHA-256 digest.
    pub sha256: String,
    /// File extension (`wav`, `qoa`, etc.).
    pub ext: String,
    /// Payload size in bytes.
    pub byte_size: u64,
    /// Uploader user ID.
    pub owner_user_id: String,
    /// Blob kind (`raw_take`, `track_freeze`, `stem`, `export`).
    pub kind: String,
    /// Sample rate in Hz (if audio).
    pub sample_rate: Option<u32>,
    /// Channel count (if audio).
    pub channels: Option<u16>,
    /// Total frames (if audio).
    pub duration_frames: Option<u64>,
    /// Creation timestamp (epoch ms).
    pub created_at_ms: u64,
}

/// Canonical `project.json` document.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectDocument {
    /// Project UUID.
    pub id: String,
    /// Project title.
    pub title: String,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Tempo in BPM.
    pub bpm: f64,
    /// Time signature numerator.
    pub meter_num: u16,
    /// Time signature denominator.
    pub meter_den: u16,
    /// Timeline length in bars.
    pub timeline_bars: u32,
    /// Currently launched scene ID (if any).
    pub active_scene_id: Option<u32>,
}

/// Persisted track entry inside `mixer_graph.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackRecord {
    /// Stable track ID (`sasTrackId` equivalent).
    pub id: u32,
    /// Track display name.
    pub name: String,
    /// Generator frequency in Hz.
    pub tone_hz: f32,
    /// Linear gain (`0.0..=2.0`).
    pub gain: f32,
    /// Mute toggle.
    pub muted: bool,
    /// Solo toggle.
    pub solo: bool,
    /// Chosen plugin ID.
    pub plugin_id: String,
    /// Preset chosen for the track's web instrument (a `preset-manifest.json` id), if any. Absent in documents
    /// written before presets were kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    /// Whether this track is frozen.
    pub frozen: bool,
    /// Optional CAS SHA-256 of frozen audio stem.
    pub frozen_blob_sha256: Option<String>,
    /// Optional CAS SHA-256 of attached audio clip.
    pub clip_blob_sha256: Option<String>,
}

/// Persisted scene entry inside `scenes.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SceneRecord {
    /// Scene ID.
    pub id: u32,
    /// Scene name.
    pub name: String,
    /// Track IDs unmuted when this scene launches.
    pub active_tracks: Vec<u32>,
    /// Whether this scene is currently launched.
    pub launched: bool,
}

/// Canonical `scenes.json` document.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScenesDocument {
    /// Scenes in this project.
    pub scenes: Vec<SceneRecord>,
    /// Next scene ID allocator.
    pub next_scene_id: u32,
}

/// Arrangement region record inside `arrangement.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArrangementRegionRecord {
    /// Region ID.
    pub id: u32,
    /// Owning track ID.
    pub track_id: u32,
    /// Start beat offset.
    pub start_beat: u32,
    /// Length in beats.
    pub length_beats: u32,
    /// Optional CAS blob SHA-256.
    pub blob_sha256: Option<String>,
}

/// Canonical `arrangement.json` document.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArrangementDocument {
    /// Timeline bar count.
    pub timeline_bars: u32,
    /// Placed regions.
    pub regions: Vec<ArrangementRegionRecord>,
}

/// Canonical `mixer_graph.json` document.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MixerGraphDocument {
    /// Tracks in the mixer.
    pub tracks: Vec<TrackRecord>,
    /// Next track ID allocator.
    pub next_track_id: u32,
    /// Master low-pass EQ cutoff in Hz.
    pub master_eq_hz: f32,
    /// Master delay wet/dry mix (`0.0..=1.0`).
    pub master_delay_mix: f32,
}

/// Immutable full-project snapshot stored under `revisions/<gen>.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RevisionSnapshot {
    /// Generation number at commit time.
    pub generation: u64,
    /// Author user ID.
    pub author_user_id: String,
    /// Commit summary.
    pub summary: String,
    /// Timestamp (epoch ms).
    pub committed_at_ms: u64,
    /// Canonical `project.json`.
    pub project: ProjectDocument,
    /// Canonical `scenes.json`.
    pub scenes: ScenesDocument,
    /// Canonical `arrangement.json`.
    pub arrangement: ArrangementDocument,
    /// Canonical `mixer_graph.json`.
    pub mixer_graph: MixerGraphDocument,
}

/// Lightweight summary returned by revision history listing.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RevisionSummary {
    /// Generation number.
    pub generation: u64,
    /// Author user ID.
    pub author_user_id: String,
    /// Summary message.
    pub summary: String,
    /// Timestamp (epoch ms).
    pub committed_at_ms: u64,
}

/// Full hydrated project response returned by `GET /api/v1/projects/{id}`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectDetail {
    /// Catalog metadata.
    pub meta: ProjectMeta,
    /// Canonical `project.json`.
    pub project: ProjectDocument,
    /// Canonical `scenes.json`.
    pub scenes: ScenesDocument,
    /// Canonical `arrangement.json`.
    pub arrangement: ArrangementDocument,
    /// Canonical `mixer_graph.json`.
    pub mixer_graph: MixerGraphDocument,
}

/// Commit request payload (`POST /api/v1/projects/{id}/commits`).
#[derive(Clone, Debug, Deserialize)]
pub struct CommitRequest {
    /// Expected current generation (optimistic concurrency guard).
    pub expected_generation: u64,
    /// Updated `project.json` (optional).
    pub project: Option<ProjectDocument>,
    /// Updated `scenes.json` (optional).
    pub scenes: Option<ScenesDocument>,
    /// Updated `arrangement.json` (optional).
    pub arrangement: Option<ArrangementDocument>,
    /// Updated `mixer_graph.json` (optional).
    pub mixer_graph: Option<MixerGraphDocument>,
    /// Human-readable commit summary.
    pub summary: Option<String>,
}

/// Commit response returned after atomic `Tapestry` commit.
#[derive(Clone, Debug, Serialize)]
pub struct CommitResponse {
    /// Committed generation.
    pub generation: u64,
    /// Canonical manifest SHA-256 checksum.
    pub manifest_checksum: String,
    /// Updated project detail.
    pub detail: ProjectDetail,
}

/// Waveform min/max bucket for `Glyphwork` rendering.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct PeakBucket {
    /// Minimum amplitude in bucket.
    pub min: f32,
    /// Maximum amplitude in bucket.
    pub max: f32,
}

/// Returned CAS blob bytes with optional byte-range metadata.
#[derive(Clone, Debug)]
pub struct BlobPayload {
    /// Blob metadata.
    pub meta: BlobMeta,
    /// Full or ranged payload bytes.
    pub bytes: Vec<u8>,
    /// `(start, end, total)` when served for a byte `Range` request.
    pub range: Option<(u64, u64, u64)>,
}

/// Headless audio export response (`POST /api/v1/projects/{id}/export`).
#[derive(Clone, Debug, Serialize)]
pub struct ExportResponse {
    /// CAS SHA-256 digest.
    pub sha256: String,
    /// Format (`"wav"` or `"qoa"`).
    pub format: String,
    /// Size in bytes.
    pub byte_size: u64,
    /// Download route.
    pub url: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CatalogState {
    users: BTreeMap<String, UserRecord>,
    projects: BTreeMap<String, ProjectMeta>,
    blobs: BTreeMap<String, BlobMeta>,
}

/// Thread-safe local-disk SaaS storage backed by `tapestry-store` (`real-io`).
pub struct SaasStorage {
    data_dir: PathBuf,
    catalog_lock: Mutex<()>,
    project_lock: Mutex<()>,
    next_id_seq: Mutex<u64>,
    plugin_host: WebPluginHost,
}

impl SaasStorage {
    /// Opens or initializes `<data_dir>` (`_catalog`, `projects/`, `blobs/`).
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(data_dir).map_err(|e| format!("create data_dir: {e}"))?;
        fs::create_dir_all(data_dir.join("projects"))
            .map_err(|e| format!("create projects dir: {e}"))?;
        fs::create_dir_all(data_dir.join("blobs")).map_err(|e| format!("create blobs dir: {e}"))?;

        let storage = Self {
            data_dir: data_dir.to_path_buf(),
            catalog_lock: Mutex::new(()),
            project_lock: Mutex::new(()),
            next_id_seq: Mutex::new(1),
            plugin_host: default_plugin_host(),
        };
        // Ensure catalog store initializes cleanly on startup.
        storage
            .with_catalog(|_state| Ok(()))
            .map_err(|e| format!("init catalog: {e:?}"))?;
        Ok(storage)
    }

    /// Upserts the authenticated user in `_catalog` and returns their [`UserRecord`].
    pub fn upsert_user(&self, identity: &VerifiedIdentity) -> Result<UserRecord, ApiError> {
        let now = now_ms();
        self.with_catalog(|cat| {
            let rec = cat
                .users
                .entry(identity.user_id.clone())
                .and_modify(|u| {
                    u.email = identity.email.clone();
                    u.display_name = identity.display_name.clone();
                    u.last_seen_at_ms = now;
                })
                .or_insert_with(|| UserRecord {
                    id: identity.user_id.clone(),
                    email: identity.email.clone(),
                    display_name: identity.display_name.clone(),
                    quota_bytes: 512 * 1024 * 1024,
                    created_at_ms: now,
                    last_seen_at_ms: now,
                })
                .clone();
            Ok(rec)
        })
    }

    /// Lists all non-archived projects owned by or shared with `user_id`.
    pub fn list_projects(&self, user_id: &str) -> Result<Vec<ProjectMeta>, ApiError> {
        self.with_catalog_ro(|cat| {
            let mut items: Vec<ProjectMeta> = cat
                .projects
                .values()
                .filter(|p| {
                    !p.archived
                        && (p.owner_user_id == user_id || p.collaborators.contains_key(user_id))
                })
                .cloned()
                .collect();
            items.sort_by_key(|a| std::cmp::Reverse(a.updated_at_ms));
            Ok(items)
        })
    }

    /// Creates a new project backed by its own `tapestry-store` folder on disk.
    pub fn create_project(
        &self,
        identity: &VerifiedIdentity,
        title: &str,
    ) -> Result<ProjectDetail, ApiError> {
        let _ = self.upsert_user(identity)?;
        let clean_title = if title.trim().is_empty() {
            "Untitled Studio Project".to_owned()
        } else {
            title.trim().to_owned()
        };

        let now = now_ms();
        let seq = {
            let mut g = self
                .next_id_seq
                .lock()
                .map_err(|_| ApiError::Internal("id lock poisoned".into()))?;
            let cur = *g;
            *g += 1;
            cur
        };
        let project_id = format!("proj-{now}-{seq}");
        let proj_dir = self.project_dir(&project_id);

        let project = ProjectDocument {
            id: project_id.clone(),
            title: clean_title.clone(),
            sample_rate: 48_000,
            bpm: 120.0,
            meter_num: 4,
            meter_den: 4,
            timeline_bars: 2,
            active_scene_id: None,
        };
        let scenes = ScenesDocument {
            scenes: Vec::new(),
            next_scene_id: 1,
        };
        let arrangement = ArrangementDocument {
            timeline_bars: 2,
            regions: vec![ArrangementRegionRecord {
                id: 1,
                track_id: 1,
                start_beat: 0,
                length_beats: 8,
                blob_sha256: None,
            }],
        };
        let mixer_graph = MixerGraphDocument {
            tracks: vec![TrackRecord {
                id: 1,
                name: "Track 1".to_owned(),
                tone_hz: 220.0,
                gain: 0.8,
                muted: false,
                solo: false,
                plugin_id: "familiar:gain".to_owned(),
                preset_id: None,
                frozen: false,
                frozen_blob_sha256: None,
                clip_blob_sha256: None,
            }],
            next_track_id: 2,
            master_eq_hz: 6_000.0,
            master_delay_mix: 0.25,
        };

        let (generation, manifest_checksum) = {
            let _guard = self
                .project_lock
                .lock()
                .map_err(|_| ApiError::Internal("project lock poisoned".into()))?;
            let mut store = Store::create_at(&proj_dir, rw_opts()).map_err(map_open_err)?;
            let next_gen = store.generation() + 1;
            let snap = RevisionSnapshot {
                generation: next_gen,
                author_user_id: identity.user_id.clone(),
                summary: "Project created".to_owned(),
                committed_at_ms: now,
                project: project.clone(),
                scenes: scenes.clone(),
                arrangement: arrangement.clone(),
                mixer_graph: mixer_graph.clone(),
            };

            let mut c = Commit::new();
            let log = LogName::new("logs/edits.log").map_err(map_name_err)?;
            c.create_log(log);
            write_project_files(&mut c, &project, &scenes, &arrangement, &mixer_graph, &snap)?;
            let outcome = store.commit(c).map_err(map_commit_err)?;
            let committed_gen = match outcome {
                CommitOutcome::Committed { generation, .. } => generation,
                CommitOutcome::Unchanged => store.generation(),
            };
            let checksum = manifest_checksum_hex(&store);
            store
                .close()
                .map_err(|e| ApiError::Internal(format!("close store: {e}")))?;
            (committed_gen, checksum)
        };

        let meta = ProjectMeta {
            id: project_id.clone(),
            owner_user_id: identity.user_id.clone(),
            collaborators: BTreeMap::new(),
            title: clean_title,
            current_generation: generation,
            manifest_checksum: manifest_checksum.clone(),
            created_at_ms: now,
            updated_at_ms: now,
            archived: false,
        };

        self.with_catalog(|cat| {
            cat.projects.insert(project_id.clone(), meta.clone());
            Ok(())
        })?;

        Ok(ProjectDetail {
            meta,
            project,
            scenes,
            arrangement,
            mixer_graph,
        })
    }

    /// Reads full project state for `project_id`, enforcing tenant ACL.
    pub fn get_project(
        &self,
        identity: &VerifiedIdentity,
        project_id: &str,
    ) -> Result<ProjectDetail, ApiError> {
        let meta = self.require_project_access(identity, project_id, false)?;
        let _guard = self
            .project_lock
            .lock()
            .map_err(|_| ApiError::Internal("project lock poisoned".into()))?;
        let (store, _) =
            Store::open_at(&self.project_dir(project_id), ro_opts()).map_err(map_open_err)?;
        read_project_detail(&store, meta)
    }

    /// Updates project title or archived status.
    pub fn update_project_meta(
        &self,
        identity: &VerifiedIdentity,
        project_id: &str,
        title: Option<String>,
        archived: Option<bool>,
    ) -> Result<ProjectMeta, ApiError> {
        let _ = self.require_project_access(identity, project_id, true)?;
        let now = now_ms();
        self.with_catalog(|cat| {
            let meta = cat
                .projects
                .get_mut(project_id)
                .ok_or_else(|| ApiError::NotFound(format!("project {project_id} not found")))?;
            if let Some(t) = title {
                let clean = t.trim();
                if !clean.is_empty() {
                    meta.title = clean.to_owned();
                }
            }
            if let Some(arch) = archived {
                meta.archived = arch;
            }
            meta.updated_at_ms = now;
            Ok(meta.clone())
        })
    }

    /// Atomically commits project documents to `tapestry-store` if `expected_generation` matches.
    pub fn commit_project(
        &self,
        identity: &VerifiedIdentity,
        project_id: &str,
        req: CommitRequest,
    ) -> Result<CommitResponse, ApiError> {
        let mut meta = self.require_project_access(identity, project_id, true)?;
        let now = now_ms();
        let summary = req
            .summary
            .unwrap_or_else(|| "Save project snapshot".to_owned());

        let detail = {
            let _guard = self
                .project_lock
                .lock()
                .map_err(|_| ApiError::Internal("project lock poisoned".into()))?;
            let (mut store, _) =
                Store::open_at(&self.project_dir(project_id), rw_opts()).map_err(map_open_err)?;

            let current_gen = store.generation();
            if current_gen != req.expected_generation {
                let _ = store.close();
                return Err(ApiError::Conflict {
                    actual_generation: current_gen,
                    message: format!(
                        "expected generation {}, but store is at generation {}",
                        req.expected_generation, current_gen
                    ),
                });
            }

            let cur = read_project_detail(&store, meta.clone())?;
            let mut project = req.project.unwrap_or(cur.project);
            let scenes = req.scenes.unwrap_or(cur.scenes);
            let arrangement = req.arrangement.unwrap_or(cur.arrangement);
            let mixer_graph = req.mixer_graph.unwrap_or(cur.mixer_graph);
            meta.title = project.title.clone();
            project.id = project_id.to_owned();

            let next_gen = current_gen + 1;
            let snap = RevisionSnapshot {
                generation: next_gen,
                author_user_id: identity.user_id.clone(),
                summary: summary.clone(),
                committed_at_ms: now,
                project: project.clone(),
                scenes: scenes.clone(),
                arrangement: arrangement.clone(),
                mixer_graph: mixer_graph.clone(),
            };

            let log = LogName::new("logs/edits.log").map_err(map_name_err)?;
            let log_line = json!({
                "at_ms": now,
                "user": identity.user_id,
                "summary": summary,
            })
            .to_string();
            let seq = store
                .append(&log, log_line.as_bytes())
                .map_err(|e| ApiError::Internal(format!("append log: {e}")))?;

            let mut c = Commit::new();
            c.commit_log(log, seq);
            write_project_files(&mut c, &project, &scenes, &arrangement, &mixer_graph, &snap)?;
            let outcome = store.commit(c).map_err(map_commit_err)?;
            let committed_gen = match outcome {
                CommitOutcome::Committed { generation, .. } => generation,
                CommitOutcome::Unchanged => store.generation(),
            };
            meta.current_generation = committed_gen;
            meta.manifest_checksum = manifest_checksum_hex(&store);
            meta.updated_at_ms = now;
            store
                .close()
                .map_err(|e| ApiError::Internal(format!("close store: {e}")))?;

            ProjectDetail {
                meta: meta.clone(),
                project,
                scenes,
                arrangement,
                mixer_graph,
            }
        };

        self.with_catalog(|cat| {
            cat.projects.insert(project_id.to_owned(), meta.clone());
            Ok(())
        })?;

        Ok(CommitResponse {
            generation: detail.meta.current_generation,
            manifest_checksum: detail.meta.manifest_checksum.clone(),
            detail,
        })
    }

    /// Lists all immutable revision snapshots recorded in the project's `Tapestry` store.
    pub fn list_revisions(
        &self,
        identity: &VerifiedIdentity,
        project_id: &str,
    ) -> Result<Vec<RevisionSummary>, ApiError> {
        let _ = self.require_project_access(identity, project_id, false)?;
        let _guard = self
            .project_lock
            .lock()
            .map_err(|_| ApiError::Internal("project lock poisoned".into()))?;
        let (store, _) =
            Store::open_at(&self.project_dir(project_id), ro_opts()).map_err(map_open_err)?;

        let mut revs = Vec::new();
        for (path, _) in store.manifest().files() {
            if path.as_str().starts_with("revisions/")
                && let Ok(snap) = store.read_json::<RevisionSnapshot>(path)
            {
                revs.push(RevisionSummary {
                    generation: snap.generation,
                    author_user_id: snap.author_user_id,
                    summary: snap.summary,
                    committed_at_ms: snap.committed_at_ms,
                });
            }
        }
        revs.sort_by_key(|a| std::cmp::Reverse(a.generation));
        Ok(revs)
    }

    /// Restores `target_generation` by committing its snapshot as a new monotonic generation.
    pub fn restore_revision(
        &self,
        identity: &VerifiedIdentity,
        project_id: &str,
        target_generation: u64,
    ) -> Result<CommitResponse, ApiError> {
        let detail = self.get_project(identity, project_id)?;
        let snap = {
            let _guard = self
                .project_lock
                .lock()
                .map_err(|_| ApiError::Internal("project lock poisoned".into()))?;
            let (store, _) =
                Store::open_at(&self.project_dir(project_id), ro_opts()).map_err(map_open_err)?;
            let rev_path = FilePath::new(&format!("revisions/{target_generation}.json"))
                .map_err(map_name_err)?;
            store
                .read_json::<RevisionSnapshot>(&rev_path)
                .map_err(|e| match e {
                    tapestry_store::ReadError::Missing => {
                        ApiError::NotFound(format!("revision {target_generation} not found"))
                    }
                    other => ApiError::Internal(format!("read revision: {other}")),
                })?
        };

        self.commit_project(
            identity,
            project_id,
            CommitRequest {
                expected_generation: detail.meta.current_generation,
                project: Some(snap.project),
                scenes: Some(snap.scenes),
                arrangement: Some(snap.arrangement),
                mixer_graph: Some(snap.mixer_graph),
                summary: Some(format!("Restored revision {target_generation}")),
            },
        )
    }

    /// Executes a Studio DAW mutation tool and persists the result atomically in `Tapestry`.
    pub fn execute_tool(
        &self,
        identity: &VerifiedIdentity,
        project_id: &str,
        method: &str,
        params: &Value,
    ) -> Result<(Value, CommitResponse), ApiError> {
        let mut detail = self.get_project(identity, project_id)?;
        let expected_gen = detail.meta.current_generation;
        let result: Value;
        let summary: String;

        match method {
            "generate_track" | "studio.track.generate" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("Synth Track")
                    .to_owned();
                let tone_hz = params
                    .get("toneHz")
                    .and_then(Value::as_f64)
                    .unwrap_or(330.0)
                    .clamp(20.0, 4_000.0) as f32;
                let requested_plugin = params
                    .get("pluginId")
                    .and_then(Value::as_str)
                    .unwrap_or("familiar:gain");
                let resolved_plugin = self.resolve_plugin_id(requested_plugin)?;
                let id = detail.mixer_graph.next_track_id;
                detail.mixer_graph.next_track_id += 1;
                detail.mixer_graph.tracks.push(TrackRecord {
                    id,
                    name: name.clone(),
                    tone_hz,
                    gain: 0.8,
                    muted: false,
                    solo: false,
                    plugin_id: resolved_plugin.clone(),
                    preset_id: None,
                    frozen: false,
                    frozen_blob_sha256: None,
                    clip_blob_sha256: None,
                });
                let next_reg_id = detail
                    .arrangement
                    .regions
                    .iter()
                    .map(|r| r.id)
                    .max()
                    .unwrap_or(0)
                    + 1;
                detail.arrangement.regions.push(ArrangementRegionRecord {
                    id: next_reg_id,
                    track_id: id,
                    start_beat: 0,
                    length_beats: detail.project.timeline_bars * 4,
                    blob_sha256: None,
                });
                result = json!({
                    "trackId": id,
                    "name": name,
                    "pluginId": resolved_plugin,
                    "trackCount": detail.mixer_graph.tracks.len(),
                });
                summary = format!("Generated track '{name}'");
            }
            "choose_plugin" | "studio.track.choose_plugin" => {
                let track_id = params.get("trackId").and_then(Value::as_u64).unwrap_or(1) as u32;
                let plugin_id = params
                    .get("pluginId")
                    .and_then(Value::as_str)
                    .unwrap_or("familiar:gain");
                let resolved = self.resolve_plugin_id(plugin_id)?;
                let track = detail
                    .mixer_graph
                    .tracks
                    .iter_mut()
                    .find(|t| t.id == track_id)
                    .ok_or_else(|| ApiError::NotFound(format!("track {track_id} not found")))?;
                if track.plugin_id != resolved {
                    track.preset_id = None;
                }
                track.plugin_id = resolved.clone();
                result = json!({ "trackId": track_id, "pluginId": resolved });
                summary = format!("Chose plugin '{resolved}' on track {track_id}");
            }
            "choose_preset" | "studio.track.choose_preset" => {
                let track_id = params.get("trackId").and_then(Value::as_u64).unwrap_or(1) as u32;
                let preset_id = params
                    .get("presetId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if preset_id.is_empty() || preset_id.len() > 512 {
                    return Err(ApiError::BadRequest("a preset id is 1 to 512 bytes".into()));
                }
                let track = detail
                    .mixer_graph
                    .tracks
                    .iter_mut()
                    .find(|t| t.id == track_id)
                    .ok_or_else(|| ApiError::NotFound(format!("track {track_id} not found")))?;
                if !self.is_web_instrument(&track.plugin_id) {
                    return Err(ApiError::BadRequest(format!(
                        "track {track_id} plays '{}', which has no presets",
                        track.plugin_id
                    )));
                }
                track.preset_id = Some(preset_id.clone());
                result = json!({ "trackId": track_id, "presetId": preset_id });
                summary = format!("Chose preset '{preset_id}' on track {track_id}");
            }
            "freeze_track" | "studio.track.freeze" => {
                let track_id = params.get("trackId").and_then(Value::as_u64).unwrap_or(1) as u32;
                let track_idx = detail
                    .mixer_graph
                    .tracks
                    .iter()
                    .position(|t| t.id == track_id)
                    .ok_or_else(|| ApiError::NotFound(format!("track {track_id} not found")))?;
                let (tone_hz, gain, plugin_id) = {
                    let t = &detail.mixer_graph.tracks[track_idx];
                    (t.tone_hz, t.gain, t.plugin_id.clone())
                };
                // A web instrument renders in the browser: the client uploads its freeze (WAV or QOA) as a blob and
                // names it here. The server renders only its own tracks.
                let sha = if let Some(sha) = params.get("blobSha256").and_then(Value::as_str) {
                    let sha = sha.to_ascii_lowercase();
                    if self.head_blob(&sha)?.is_none() {
                        return Err(ApiError::NotFound(format!("blob {sha} not found")));
                    }
                    sha
                } else if self.is_web_instrument(&plugin_id) {
                    return Err(ApiError::BadRequest(format!(
                        "track {track_id} plays the web instrument '{plugin_id}': upload its freeze and pass blobSha256"
                    )));
                } else {
                    let frozen_bytes = render_track_freeze_qoa(
                        detail.project.sample_rate,
                        tone_hz,
                        gain,
                        detail.mixer_graph.master_eq_hz,
                    )?;
                    let sha = sha256_hex(&frozen_bytes);
                    let _ = self.put_blob(identity, &sha, "qoa", "track_freeze", &frozen_bytes)?;
                    sha
                };
                detail.mixer_graph.tracks[track_idx].frozen = true;
                detail.mixer_graph.tracks[track_idx].frozen_blob_sha256 = Some(sha.clone());
                result = json!({
                    "trackId": track_id,
                    "frozen": true,
                    "blobSha256": sha,
                });
                summary = format!("Froze track {track_id}");
            }
            "unfreeze_track" | "studio.track.unfreeze" => {
                let track_id = params.get("trackId").and_then(Value::as_u64).unwrap_or(1) as u32;
                let track = detail
                    .mixer_graph
                    .tracks
                    .iter_mut()
                    .find(|t| t.id == track_id)
                    .ok_or_else(|| ApiError::NotFound(format!("track {track_id} not found")))?;
                track.frozen = false;
                track.frozen_blob_sha256 = None;
                let plugin_id = track.plugin_id.clone();
                result = json!({
                    "trackId": track_id,
                    "frozen": false,
                    "pluginId": plugin_id,
                });
                summary = format!("Unfroze track {track_id}");
            }
            "create_scene" | "studio.scene.create" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("Scene")
                    .to_owned();
                let active_tracks: Vec<u32> = params
                    .get("tracks")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_u64)
                            .map(|v| v as u32)
                            .collect()
                    })
                    .unwrap_or_else(|| detail.mixer_graph.tracks.iter().map(|t| t.id).collect());
                let id = detail.scenes.next_scene_id;
                detail.scenes.next_scene_id += 1;
                detail.scenes.scenes.push(SceneRecord {
                    id,
                    name: name.clone(),
                    active_tracks: active_tracks.clone(),
                    launched: false,
                });
                result = json!({
                    "sceneId": id,
                    "name": name,
                    "tracks": active_tracks,
                });
                summary = format!("Created scene '{name}'");
            }
            "launch_scene" | "studio.scene.launch" => {
                let scene_id = params.get("sceneId").and_then(Value::as_u64).unwrap_or(1) as u32;
                let active = detail
                    .scenes
                    .scenes
                    .iter()
                    .find(|s| s.id == scene_id)
                    .map(|s| s.active_tracks.clone())
                    .ok_or_else(|| ApiError::NotFound(format!("scene {scene_id} not found")))?;
                for sc in &mut detail.scenes.scenes {
                    sc.launched = sc.id == scene_id;
                }
                for tr in &mut detail.mixer_graph.tracks {
                    tr.muted = !active.contains(&tr.id);
                }
                detail.project.active_scene_id = Some(scene_id);
                result = json!({ "sceneId": scene_id, "launched": true });
                summary = format!("Launched scene {scene_id}");
            }
            "set_track_mix" | "studio.track.mix" => {
                let track_id = params.get("trackId").and_then(Value::as_u64).unwrap_or(1) as u32;
                let track = detail
                    .mixer_graph
                    .tracks
                    .iter_mut()
                    .find(|t| t.id == track_id)
                    .ok_or_else(|| ApiError::NotFound(format!("track {track_id} not found")))?;
                if let Some(g) = params.get("gain").and_then(Value::as_f64) {
                    track.gain = g.clamp(0.0, 2.0) as f32;
                }
                if let Some(m) = params.get("muted").and_then(Value::as_bool) {
                    track.muted = m;
                }
                if let Some(s) = params.get("solo").and_then(Value::as_bool) {
                    track.solo = s;
                }
                if let Some(hz) = params.get("toneHz").and_then(Value::as_f64) {
                    track.tone_hz = hz.clamp(20.0, 4_000.0) as f32;
                }
                result = json!({ "trackId": track_id, "updated": true });
                summary = format!("Updated mix on track {track_id}");
            }
            "set_musical_context" | "studio.musical_context" => {
                if let Some(bpm) = params.get("bpm").and_then(Value::as_f64) {
                    detail.project.bpm = bpm.clamp(20.0, 300.0);
                }
                if let Some(bars) = params.get("timelineBars").and_then(Value::as_u64) {
                    let b = bars.clamp(1, 64) as u32;
                    detail.project.timeline_bars = b;
                    detail.arrangement.timeline_bars = b;
                }
                if let Some(eq) = params.get("masterEqHz").and_then(Value::as_f64) {
                    detail.mixer_graph.master_eq_hz = eq.clamp(40.0, 18_000.0) as f32;
                }
                if let Some(mix) = params.get("masterDelayMix").and_then(Value::as_f64) {
                    detail.mixer_graph.master_delay_mix = mix.clamp(0.0, 1.0) as f32;
                }
                result = json!({ "bpm": detail.project.bpm, "timelineBars": detail.project.timeline_bars });
                summary = "Updated musical context / master FX".to_owned();
            }
            "attach_blob_clip" | "studio.track.attach_blob" => {
                let track_id = params.get("trackId").and_then(Value::as_u64).unwrap_or(1) as u32;
                let sha = params
                    .get("sha256")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ApiError::BadRequest("missing sha256".into()))?
                    .to_ascii_lowercase();
                if self.head_blob(&sha)?.is_none() {
                    return Err(ApiError::NotFound(format!("blob {sha} not found")));
                }
                let track = detail
                    .mixer_graph
                    .tracks
                    .iter_mut()
                    .find(|t| t.id == track_id)
                    .ok_or_else(|| ApiError::NotFound(format!("track {track_id} not found")))?;
                track.clip_blob_sha256 = Some(sha.clone());
                result = json!({ "trackId": track_id, "clipBlobSha256": sha });
                summary = format!("Attached audio blob to track {track_id}");
            }
            other => {
                return Err(ApiError::BadRequest(format!(
                    "unknown studio tool: {other}"
                )));
            }
        }

        let commit = self.commit_project(
            identity,
            project_id,
            CommitRequest {
                expected_generation: expected_gen,
                project: Some(detail.project),
                scenes: Some(detail.scenes),
                arrangement: Some(detail.arrangement),
                mixer_graph: Some(detail.mixer_graph),
                summary: Some(summary),
            },
        )?;
        Ok((result, commit))
    }

    /// Verifies SHA-256 and stores an immutable content-addressed blob + `.peaks` file.
    pub fn put_blob(
        &self,
        identity: &VerifiedIdentity,
        expected_sha256: &str,
        ext: &str,
        kind: &str,
        bytes: &[u8],
    ) -> Result<BlobMeta, ApiError> {
        let expected = expected_sha256.trim().to_ascii_lowercase();
        if !is_valid_sha256(&expected) {
            return Err(ApiError::BadRequest("invalid sha256 hex digest".into()));
        }
        let actual = sha256_hex(bytes);
        if actual != expected {
            return Err(ApiError::BadRequest(format!(
                "sha256 mismatch: expected {expected}, got {actual}"
            )));
        }

        let clean_ext = match ext.trim().to_ascii_lowercase().as_str() {
            "wav" => "wav",
            "qoa" => "qoa",
            _ => "bin",
        };

        if let Some(existing) = self.head_blob(&actual)? {
            return Ok(existing);
        }

        let (sample_rate, channels, duration_frames, peaks) =
            extract_audio_info_and_peaks(clean_ext, bytes);

        let shard_dir = self.data_dir.join("blobs").join(&actual[0..2]);
        fs::create_dir_all(&shard_dir).map_err(|e| ApiError::Internal(e.to_string()))?;

        let blob_path = shard_dir.join(format!("{actual}.{clean_ext}"));
        let tmp_path = shard_dir.join(format!("{actual}.tmp"));
        fs::write(&tmp_path, bytes).map_err(|e| ApiError::Internal(e.to_string()))?;
        fs::rename(&tmp_path, &blob_path).map_err(|e| ApiError::Internal(e.to_string()))?;

        if let Some(pk) = peaks {
            let peaks_path = shard_dir.join(format!("{actual}.peaks"));
            let pk_bytes =
                serde_json::to_vec(&pk).map_err(|e| ApiError::Internal(e.to_string()))?;
            let _ = fs::write(&peaks_path, pk_bytes);
        }

        let meta = BlobMeta {
            sha256: actual.clone(),
            ext: clean_ext.to_owned(),
            byte_size: bytes.len() as u64,
            owner_user_id: identity.user_id.clone(),
            kind: kind.to_owned(),
            sample_rate,
            channels,
            duration_frames,
            created_at_ms: now_ms(),
        };

        self.with_catalog(|cat| {
            cat.blobs
                .entry(actual.clone())
                .or_insert_with(|| meta.clone());
            Ok(meta.clone())
        })
    }

    /// Checks whether a CAS blob exists.
    pub fn head_blob(&self, sha256: &str) -> Result<Option<BlobMeta>, ApiError> {
        let clean = sha256.trim().to_ascii_lowercase();
        if !is_valid_sha256(&clean) {
            return Err(ApiError::BadRequest("invalid sha256".into()));
        }
        self.with_catalog_ro(|cat| Ok(cat.blobs.get(&clean).cloned()))
    }

    /// Reads full or byte-ranged CAS blob data.
    pub fn get_blob(
        &self,
        sha256: &str,
        range: Option<(u64, Option<u64>)>,
    ) -> Result<BlobPayload, ApiError> {
        let meta = self
            .head_blob(sha256)?
            .ok_or_else(|| ApiError::NotFound(format!("blob {sha256} not found")))?;
        let path = self
            .data_dir
            .join("blobs")
            .join(&meta.sha256[0..2])
            .join(format!("{}.{}", meta.sha256, meta.ext));
        let all = fs::read(&path).map_err(|e| ApiError::Internal(e.to_string()))?;
        let total = all.len() as u64;
        if let Some((start, end_opt)) = range {
            if total == 0 || start >= total {
                return Err(ApiError::BadRequest("range start out of bounds".into()));
            }
            let end = end_opt.unwrap_or(total - 1).min(total - 1);
            if end < start {
                return Err(ApiError::BadRequest("invalid byte range".into()));
            }
            let slice = all[start as usize..=end as usize].to_vec();
            return Ok(BlobPayload {
                meta,
                bytes: slice,
                range: Some((start, end, total)),
            });
        }
        Ok(BlobPayload {
            meta,
            bytes: all,
            range: None,
        })
    }

    /// Reads precomputed waveform peak buckets for `sha256`.
    pub fn get_blob_peaks(&self, sha256: &str) -> Result<Vec<PeakBucket>, ApiError> {
        let clean = sha256.trim().to_ascii_lowercase();
        if !is_valid_sha256(&clean) {
            return Err(ApiError::BadRequest("invalid sha256".into()));
        }
        let peaks_path = self
            .data_dir
            .join("blobs")
            .join(&clean[0..2])
            .join(format!("{clean}.peaks"));
        let bytes = fs::read(&peaks_path)
            .map_err(|_| ApiError::NotFound(format!("peaks for {clean} not found")))?;
        serde_json::from_slice(&bytes).map_err(|e| ApiError::Internal(e.to_string()))
    }

    /// Returns the plugin catalog available to Studio on Web.
    pub fn list_plugins(&self) -> Value {
        json!([
            { "id": "familiar:gain", "kind": "familiarWasm", "url": "/plugins/familiar_gain.wasm", "loadable": true },
            {
                "id": grimoire_web::studio::SURGE_XT_WASM,
                "kind": "webInstrument",
                "instrumentId": "surge-xt",
                "url": "/plugins/surge_headless.wasm",
                "registerUrl": "/plugins/surge_headless.worklet.mjs",
                "presetManifestUrl": "/patches/preset-manifest.json",
                "license": "GPL-3.0-or-later",
                "sourceUrl": "https://github.com/signalsandsorcery/surge-wasm-headless",
                "loadable": true
            },
            { "id": "wam2:dexed", "kind": "wam2", "url": "/wam2/dexed", "loadable": true },
            { "id": "vst3:surge-xt", "kind": "companionNative", "fallbackId": "surge-xt-wasm", "loadable": true },
            { "id": "vst3:native-only", "kind": "companionNative", "fallbackId": null, "loadable": false }
        ])
    }

    /// Renders `project_id` deterministically through `grimoire_web::WebEngine`, encodes WAV/QOA,
    /// and stores the export in CAS blobs.
    pub fn export_project(
        &self,
        identity: &VerifiedIdentity,
        project_id: &str,
        format: &str,
    ) -> Result<ExportResponse, ApiError> {
        let detail = self.get_project(identity, project_id)?;
        let fmt = match format.trim().to_ascii_lowercase().as_str() {
            "qoa" => "qoa",
            "wav" => "wav",
            other => {
                return Err(ApiError::BadRequest(format!(
                    "unsupported export format '{other}'"
                )));
            }
        };

        let rate = detail.project.sample_rate.max(8_000);
        let mut eng = WebEngine::new(rate);
        eng.set_eq_freq(detail.mixer_graph.master_eq_hz);
        eng.set_delay_mix(detail.mixer_graph.master_delay_mix);
        {
            let mut st = eng.studio().borrow_mut();
            st.tracks.clear();
            for tr in &detail.mixer_graph.tracks {
                let mut clip = Vec::new();
                let mut frozen_audio = Vec::new();
                if tr.frozen
                    && let Some(sha) = &tr.frozen_blob_sha256
                    && let Ok(blob) = self.get_blob(sha, None)
                    && let Ok(ch0) = decode_mono_audio(&blob.bytes)
                {
                    frozen_audio = ch0;
                }
                let host_rendered = st.is_web_instrument(&tr.plugin_id);
                if let Some(sha) = &tr.clip_blob_sha256
                    && let Ok(blob) = self.get_blob(sha, None)
                    && let Ok(ch0) = decode_mono_audio(&blob.bytes)
                {
                    clip = ch0;
                }
                st.tracks.push(grimoire_web::studio::WebTrack {
                    id: tr.id,
                    name: tr.name.clone(),
                    tone_hz: tr.tone_hz,
                    gain: tr.gain,
                    muted: tr.muted,
                    solo: tr.solo,
                    plugin_id: tr.plugin_id.clone(),
                    host_rendered,
                    frozen: tr.frozen && !frozen_audio.is_empty(),
                    frozen_audio,
                    frozen_cursor: 0,
                    phase: 0.0,
                    clip,
                    clip_cursor: 0,
                    preset_generation: u64::from(tr.preset_id.is_some()),
                    preset_id: tr.preset_id.clone(),
                });
            }
        }

        let initial_hz = detail
            .mixer_graph
            .tracks
            .first()
            .map_or(220.0, |t| t.tone_hz);
        let _ = eng.play(initial_hz);

        let block_frames = 512usize;
        let blocks = (rate as usize) / block_frames; // ~1 second bounce
        let mut left = Vec::with_capacity(blocks * block_frames);
        let mut right = Vec::with_capacity(blocks * block_frames);
        for _ in 0..blocks {
            let rendered = eng.render(block_frames);
            let inter = eng.output_interleaved(rendered);
            for frame in inter.as_chunks::<2>().0 {
                left.push(frame[0]);
                right.push(frame[1]);
            }
        }

        let encoded = if fmt == "qoa" {
            qoa::encode_qoa(&[&left, &right], rate)
                .map_err(|e| ApiError::Internal(format!("qoa encode: {e}")))?
        } else {
            encode_wav(&[&left, &right], rate, SampleFormat::F32)
                .map_err(|e| ApiError::Internal(format!("wav encode: {e:?}")))?
        };
        let sha = sha256_hex(&encoded);
        let meta = self.put_blob(identity, &sha, fmt, "export", &encoded)?;

        Ok(ExportResponse {
            sha256: meta.sha256.clone(),
            format: fmt.to_owned(),
            byte_size: meta.byte_size,
            url: format!("/api/v1/blobs/{}", meta.sha256),
        })
    }

    fn project_dir(&self, project_id: &str) -> PathBuf {
        self.data_dir.join("projects").join(project_id)
    }

    fn catalog_dir(&self) -> PathBuf {
        self.data_dir.join("_catalog")
    }

    fn require_project_access(
        &self,
        identity: &VerifiedIdentity,
        project_id: &str,
        write: bool,
    ) -> Result<ProjectMeta, ApiError> {
        let meta = self.with_catalog_ro(|cat| {
            cat.projects
                .get(project_id)
                .cloned()
                .ok_or_else(|| ApiError::NotFound(format!("project {project_id} not found")))
        })?;
        if meta.owner_user_id == identity.user_id {
            return Ok(meta);
        }
        if let Some(role) = meta.collaborators.get(&identity.user_id)
            && (!write || role == "editor")
        {
            return Ok(meta);
        }
        Err(ApiError::Forbidden(format!(
            "user '{}' lacks access to project '{}'",
            identity.user_id, project_id
        )))
    }

    fn is_web_instrument(&self, plugin_id: &str) -> bool {
        matches!(
            self.plugin_host.source(plugin_id),
            Some(WebPluginSource::WebInstrument { .. })
        )
    }

    fn resolve_plugin_id(&self, plugin_id: &str) -> Result<String, ApiError> {
        let res = self
            .plugin_host
            .resolve_load(plugin_id)
            .map_err(|e| ApiError::BadRequest(e.to_string()))?;
        match res {
            LoadResolution::InWorkletWasm { .. }
            | LoadResolution::InBrowserWam2 { .. }
            | LoadResolution::InBrowserInstrument { .. }
            | LoadResolution::ViaCompanionBridge { .. } => Ok(plugin_id.to_owned()),
            LoadResolution::Unavailable {
                fallback_id: Some(fb),
                ..
            } => Ok(fb),
            LoadResolution::Unavailable { reason, .. } => Err(ApiError::BadRequest(reason)),
            _ => Err(ApiError::BadRequest("unsupported plugin resolution".into())),
        }
    }

    fn with_catalog_ro<R>(
        &self,
        f: impl FnOnce(&CatalogState) -> Result<R, ApiError>,
    ) -> Result<R, ApiError> {
        let _guard = self
            .catalog_lock
            .lock()
            .map_err(|_| ApiError::Internal("catalog lock poisoned".into()))?;
        let (store, _) = Store::open_at(&self.catalog_dir(), ro_opts()).map_err(map_open_err)?;
        let state = read_catalog_state(&store)?;
        f(&state)
    }

    fn with_catalog<R>(
        &self,
        f: impl FnOnce(&mut CatalogState) -> Result<R, ApiError>,
    ) -> Result<R, ApiError> {
        let _guard = self
            .catalog_lock
            .lock()
            .map_err(|_| ApiError::Internal("catalog lock poisoned".into()))?;
        let dir = self.catalog_dir();
        let mut store = match Store::open_at(&dir, rw_opts()) {
            Ok((s, _)) => s,
            Err(OpenError::NotAProject) => {
                Store::create_at(&dir, rw_opts()).map_err(map_open_err)?
            }
            Err(e) => return Err(map_open_err(e)),
        };

        let mut state = read_catalog_state(&store)?;
        let before = serde_json::to_vec(&state).map_err(|e| ApiError::Internal(e.to_string()))?;
        let out = f(&mut state)?;
        let after = serde_json::to_vec(&state).map_err(|e| ApiError::Internal(e.to_string()))?;

        if before != after {
            let mut c = Commit::new();
            c.write_json(
                FilePath::new("users.json").map_err(map_name_err)?,
                &state.users,
            )
            .map_err(|e| ApiError::Internal(format!("canonical json: {e}")))?
            .write_json(
                FilePath::new("projects.json").map_err(map_name_err)?,
                &state.projects,
            )
            .map_err(|e| ApiError::Internal(format!("canonical json: {e}")))?
            .write_json(
                FilePath::new("blobs.json").map_err(map_name_err)?,
                &state.blobs,
            )
            .map_err(|e| ApiError::Internal(format!("canonical json: {e}")))?;
            store.commit(c).map_err(map_commit_err)?;
        }
        store
            .close()
            .map_err(|e| ApiError::Internal(format!("close catalog store: {e}")))?;
        Ok(out)
    }
}

fn default_plugin_host() -> WebPluginHost {
    let mut host = WebPluginHost::default();
    host.register(
        "familiar:gain",
        WebPluginSource::FamiliarWasm {
            module_uri: "/plugins/familiar_gain.wasm".into(),
        },
    );
    host.register(
        grimoire_web::studio::SURGE_XT_WASM,
        grimoire_web::studio::surge_xt_web_instrument(),
    );
    host.register(
        "wam2:dexed",
        WebPluginSource::Wam2 {
            bundle_url: "/wam2/dexed".into(),
            descriptor: Wam2Descriptor {
                name: "Dexed".into(),
                vendor: "Digital Suburban".into(),
                version: "1.0.0".into(),
                sdk_version: "2.0.0".into(),
                has_audio_input: false,
                has_audio_output: true,
                has_midi_input: true,
                is_instrument: true,
            },
        },
    );
    host.register(
        "vst3:surge-xt",
        WebPluginSource::CompanionNative {
            native_id: "vst3:surge-xt".into(),
            fallback_id: Some("surge-xt-wasm".into()),
        },
    );
    host.register(
        "vst3:native-only",
        WebPluginSource::CompanionNative {
            native_id: "vst3:native-only".into(),
            fallback_id: None,
        },
    );
    host
}

fn read_catalog_state(store: &Store<tapestry_store::io::RealIo>) -> Result<CatalogState, ApiError> {
    let users = match store.read_json(&FilePath::new("users.json").map_err(map_name_err)?) {
        Ok(u) => u,
        Err(tapestry_store::ReadError::Missing) => BTreeMap::new(),
        Err(e) => return Err(ApiError::Internal(format!("read users.json: {e}"))),
    };
    let projects = match store.read_json(&FilePath::new("projects.json").map_err(map_name_err)?) {
        Ok(p) => p,
        Err(tapestry_store::ReadError::Missing) => BTreeMap::new(),
        Err(e) => return Err(ApiError::Internal(format!("read projects.json: {e}"))),
    };
    let blobs = match store.read_json(&FilePath::new("blobs.json").map_err(map_name_err)?) {
        Ok(b) => b,
        Err(tapestry_store::ReadError::Missing) => BTreeMap::new(),
        Err(e) => return Err(ApiError::Internal(format!("read blobs.json: {e}"))),
    };
    Ok(CatalogState {
        users,
        projects,
        blobs,
    })
}

fn write_project_files(
    c: &mut Commit,
    project: &ProjectDocument,
    scenes: &ScenesDocument,
    arrangement: &ArrangementDocument,
    mixer_graph: &MixerGraphDocument,
    snap: &RevisionSnapshot,
) -> Result<(), ApiError> {
    c.write_json(
        FilePath::new("project.json").map_err(map_name_err)?,
        project,
    )
    .map_err(|e| ApiError::Internal(format!("canonical json: {e}")))?
    .write_json(FilePath::new("scenes.json").map_err(map_name_err)?, scenes)
    .map_err(|e| ApiError::Internal(format!("canonical json: {e}")))?
    .write_json(
        FilePath::new("arrangement.json").map_err(map_name_err)?,
        arrangement,
    )
    .map_err(|e| ApiError::Internal(format!("canonical json: {e}")))?
    .write_json(
        FilePath::new("mixer_graph.json").map_err(map_name_err)?,
        mixer_graph,
    )
    .map_err(|e| ApiError::Internal(format!("canonical json: {e}")))?
    .write_json(
        FilePath::new(&format!("revisions/{}.json", snap.generation)).map_err(map_name_err)?,
        snap,
    )
    .map_err(|e| ApiError::Internal(format!("canonical json: {e}")))?;
    Ok(())
}

fn read_project_detail(
    store: &Store<tapestry_store::io::RealIo>,
    meta: ProjectMeta,
) -> Result<ProjectDetail, ApiError> {
    let project: ProjectDocument = store
        .read_json(&FilePath::new("project.json").map_err(map_name_err)?)
        .map_err(|e| ApiError::Internal(format!("read project.json: {e}")))?;
    let scenes: ScenesDocument = store
        .read_json(&FilePath::new("scenes.json").map_err(map_name_err)?)
        .map_err(|e| ApiError::Internal(format!("read scenes.json: {e}")))?;
    let arrangement: ArrangementDocument = store
        .read_json(&FilePath::new("arrangement.json").map_err(map_name_err)?)
        .map_err(|e| ApiError::Internal(format!("read arrangement.json: {e}")))?;
    let mixer_graph: MixerGraphDocument = store
        .read_json(&FilePath::new("mixer_graph.json").map_err(map_name_err)?)
        .map_err(|e| ApiError::Internal(format!("read mixer_graph.json: {e}")))?;
    Ok(ProjectDetail {
        meta,
        project,
        scenes,
        arrangement,
        mixer_graph,
    })
}

fn render_track_freeze_qoa(
    rate: u32,
    tone_hz: f32,
    gain: f32,
    eq_hz: f32,
) -> Result<Vec<u8>, ApiError> {
    let n = rate.max(8_000) as usize;
    let mut dry = vec![0.0f32; n];
    let step = tone_hz.clamp(20.0, 4_000.0) / n as f32;
    let mut phase = 0.0f32;
    for s in &mut dry {
        *s = 0.35 * (phase * core::f32::consts::TAU).sin();
        phase = (phase + step).fract();
    }
    let mut eq = Biquad::new(
        f64::from(rate.max(8_000)),
        BiquadConfig {
            mode: BiquadMode::LowPass,
            freq_hz: f64::from(eq_hz.clamp(40.0, 18_000.0)),
            q: core::f64::consts::FRAC_1_SQRT_2,
        },
    );
    eq.process_block(&mut dry);

    let mut proc = GainProcessor::default();
    proc.prepare(rate.max(8_000), n);
    proc.set_param(0, gain.clamp(0.0, 2.0));
    let mut wet_l = vec![0.0f32; n];
    let mut wet_r = vec![0.0f32; n];
    validate_and_process(
        &mut proc,
        FAMILIAR_ABI_V1,
        &[&dry, &dry],
        &mut [&mut wet_l, &mut wet_r],
        n,
    )
    .map_err(|e| ApiError::Internal(format!("freeze dsp: {e:?}")))?;

    qoa::encode_qoa(&[&wet_l, &wet_r], rate.max(8_000))
        .map_err(|e| ApiError::Internal(format!("freeze qoa encode: {e}")))
}

fn decode_mono_audio(bytes: &[u8]) -> Result<Vec<f32>, String> {
    if bytes.len() >= 4 && &bytes[0..4] == b"qoaf" {
        let dec = qoa::decode_qoa(bytes).map_err(|e| e.to_string())?;
        return dec
            .channels
            .into_iter()
            .next()
            .ok_or_else(|| "empty qoa".to_owned());
    }
    let sound = decode_wav_aiff(bytes, 1).map_err(|e| e.to_string())?;
    Ok(sound.channel(0).to_vec())
}

fn extract_audio_info_and_peaks(
    ext: &str,
    bytes: &[u8],
) -> (
    Option<u32>,
    Option<u16>,
    Option<u64>,
    Option<Vec<PeakBucket>>,
) {
    if ext == "qoa"
        && let Ok(dec) = qoa::decode_qoa(bytes)
        && let Some(ch0) = dec.channels.first()
    {
        let peaks = downsample_peaks(ch0, 128);
        return (
            Some(dec.header.sample_rate),
            Some(dec.channels.len() as u16),
            Some(ch0.len() as u64),
            Some(peaks),
        );
    }
    if ext == "wav"
        && let Ok(sound) = decode_wav_aiff(bytes, 2)
    {
        let rate = sound.header.format.sample_rate.round() as u32;
        let ch = sound.header.format.channels;
        let ch0 = sound.channel(0);
        let peaks = downsample_peaks(ch0, 128);
        return (Some(rate), Some(ch), Some(ch0.len() as u64), Some(peaks));
    }
    (None, None, None, None)
}

fn downsample_peaks(samples: &[f32], bucket_count: usize) -> Vec<PeakBucket> {
    if samples.is_empty() || bucket_count == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(bucket_count);
    let step = samples.len() as f64 / bucket_count as f64;
    for b in 0..bucket_count {
        let start = (b as f64 * step).floor() as usize;
        let end = (((b + 1) as f64 * step).floor() as usize)
            .max(start + 1)
            .min(samples.len());
        let mut min = f32::INFINITY;
        let mut max = f32::NEG_INFINITY;
        for &v in &samples[start..end] {
            if v.is_finite() {
                min = min.min(v);
                max = max.max(v);
            }
        }
        out.push(if min <= max {
            PeakBucket { min, max }
        } else {
            PeakBucket { min: 0.0, max: 0.0 }
        });
    }
    out
}

fn manifest_checksum_hex(store: &Store<tapestry_store::io::RealIo>) -> String {
    format!("sha256:{}", sha256_hex(&store.manifest().to_bytes()))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn is_valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn rw_opts() -> OpenOptions {
    OpenOptions::read_write(AppInfo::new(
        "grimoire-saas-server",
        env!("CARGO_PKG_VERSION"),
    ))
}

fn ro_opts() -> OpenOptions {
    OpenOptions::read_only(AppInfo::new(
        "grimoire-saas-server",
        env!("CARGO_PKG_VERSION"),
    ))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn map_open_err(e: OpenError) -> ApiError {
    match e {
        OpenError::NotAProject => ApiError::NotFound("project not found".into()),
        other => ApiError::Internal(format!("tapestry open error: {other}")),
    }
}

fn map_commit_err(e: CommitError) -> ApiError {
    ApiError::Internal(format!("tapestry commit error: {e}"))
}

fn map_name_err(e: tapestry_store::NameError) -> ApiError {
    ApiError::BadRequest(format!("invalid path: {e}"))
}
