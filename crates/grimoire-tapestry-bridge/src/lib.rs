//! `grimoire-tapestry-bridge`: Tier 2 adapter bridging [`grimoire_core::GrimoireCore`]
//! split storage transactions to [`tapestry_store::Store`] / [`tapestry_opfs::OpfsSlabIo`].
#![forbid(unsafe_code)]
#![deny(missing_docs)]
#![deny(clippy::print_stderr, clippy::print_stdout)]

use grimoire_core::{CommitAck, CoreError, GrimoireCore, PluginHost, TxStatus};
use tapestry_store::io::Io;
use tapestry_store::{Commit, CommitError, FilePath, Store};

/// Errors from [`TapestryCommitAdapter::commit_file`].
#[derive(Debug)]
pub enum AdapterError {
    /// Core error.
    Core(CoreError),
    /// Tapestry store commit error.
    Store(CommitError),
}

impl std::fmt::Display for AdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AdapterError::Core(e) => write!(f, "the project refused the commit: {e}"),
            AdapterError::Store(e) => write!(f, "the store refused the commit: {e}"),
        }
    }
}

impl std::error::Error for AdapterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AdapterError::Core(e) => Some(e),
            AdapterError::Store(e) => Some(e),
        }
    }
}

/// Bridges `GrimoireCore` `begin_commit`/`ack_commit` to a live `tapestry_store::Store<I>`.
pub struct TapestryCommitAdapter;

impl TapestryCommitAdapter {
    /// Begins a split transaction in `core`, checks `expected_revision` against `store.manifest().generation()`,
    /// commits `file_path -> payload` durably in `store`, and delivers the matching [`CommitAck`] to `core`.
    pub fn commit_file<H: PluginHost, I: Io>(
        core: &mut GrimoireCore<H>,
        store: &mut Store<I>,
        expected_revision: u64,
        file_path: FilePath,
        payload: Vec<u8>,
    ) -> Result<TxStatus, AdapterError> {
        let TxStatus::Accepted { tx_id, .. } = core
            .begin_commit(expected_revision)
            .map_err(AdapterError::Core)?
        else {
            unreachable!("begin_commit always returns Accepted");
        };

        let actual_gen = store.manifest().generation();
        if actual_gen != expected_revision {
            return core
                .ack_commit(
                    tx_id,
                    CommitAck::RevisionConflict {
                        actual_revision: actual_gen,
                    },
                )
                .map_err(AdapterError::Core);
        }

        let mut c = Commit::new();
        c.write_file(file_path, payload);
        store.commit(c).map_err(AdapterError::Store)?;

        let new_gen = store.manifest().generation();
        core.ack_commit(tx_id, CommitAck::Committed { revision: new_gen })
            .map_err(AdapterError::Core)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grimoire_core::{CoreCommand, NullPluginHost, ProjectId, WorkBudget};
    use tapestry_opfs::OpfsSlabPool;
    use tapestry_store::io::{IoFile as _, RawPath};
    use tapestry_store::{AppInfo, OpenOptions};

    fn rw() -> OpenOptions {
        let mut opts = OpenOptions::read_write(AppInfo::new("grimoire-web", "0.1.0"));
        opts.volume_policy.allow_opfs_slab = true;
        opts
    }

    fn fp(s: &str) -> FilePath {
        FilePath::new(s).unwrap()
    }

    #[test]
    fn grimoire_tapestry_opfs_split_tx_ack_and_crash_reopen_parity() {
        let pool = OpfsSlabPool::new();
        let mut store = Store::create(pool.io(), rw()).unwrap();
        let gen0 = store.manifest().generation();

        let mut core = GrimoireCore::new(NullPluginHost, 48_000);
        let wb = WorkBudget {
            max_units: 4,
            has_background_executor: true,
        };
        core.submit(
            CoreCommand::OpenProject {
                project: ProjectId(101),
                initial_revision: gen0,
            },
            wb,
        )
        .unwrap();

        // 1. Durable commit through OpfsSlabIo -> core advances to new_gen
        let tx1 = TapestryCommitAdapter::commit_file(
            &mut core,
            &mut store,
            gen0,
            fp("session.json"),
            b"{\"tempo\":120}".to_vec(),
        )
        .unwrap();
        let TxStatus::Committed { revision: gen1, .. } = tx1 else {
            panic!("expected Committed, got {tx1:?}");
        };
        assert!(gen1 > gen0);
        assert_eq!(core.project_revision(), gen1);

        // 2. Stale expected_revision -> RevisionConflict, store & core stay at gen1
        let tx2 = TapestryCommitAdapter::commit_file(
            &mut core,
            &mut store,
            gen0,
            fp("session.json"),
            b"{\"tempo\":999}".to_vec(),
        )
        .unwrap();
        assert!(matches!(
            tx2,
            TxStatus::RevisionConflict {
                actual_revision,
                ..
            } if actual_revision == gen1
        ));
        assert_eq!(core.project_revision(), gen1);

        // Render deterministic baseline PCM at gen1
        core.submit(
            CoreCommand::Play {
                activation_frame: 0,
                tone_hz: 440.0,
            },
            wb,
        )
        .unwrap();
        let mut pcm_before_crash = [0.0f32; 256];
        core.render_block(&mut pcm_before_crash);

        // 3. Simulate mid-write Worker crash before barrier(), reopen, and verify PCM + writability
        let mut tmp = pool
            .io()
            .create_new(&RawPath::root().join("session.json.tmp"))
            .unwrap();
        tmp.write_all_at(0, b"corrupt_unflushed").unwrap();
        drop(tmp);
        drop(store);
        pool.simulate_worker_crash();

        let (mut reopened, _) = Store::open(pool.io(), rw()).unwrap();
        assert_eq!(reopened.manifest().generation(), gen1);
        assert_eq!(
            reopened.read_file(&fp("session.json")).unwrap(),
            b"{\"tempo\":120}"
        );

        let mut core2 = GrimoireCore::new(NullPluginHost, 48_000);
        core2
            .submit(
                CoreCommand::OpenProject {
                    project: ProjectId(101),
                    initial_revision: reopened.manifest().generation(),
                },
                wb,
            )
            .unwrap();
        core2
            .submit(
                CoreCommand::Play {
                    activation_frame: 0,
                    tone_hz: 440.0,
                },
                wb,
            )
            .unwrap();
        let mut pcm_after_crash = [0.0f32; 256];
        core2.render_block(&mut pcm_after_crash);
        assert_eq!(pcm_before_crash, pcm_after_crash);

        // Store remains writable for subsequent commits
        let tx3 = TapestryCommitAdapter::commit_file(
            &mut core2,
            &mut reopened,
            gen1,
            fp("session.json"),
            b"{\"tempo\":128}".to_vec(),
        )
        .unwrap();
        assert!(matches!(tx3, TxStatus::Committed { .. }));
        reopened.close().unwrap();
    }

    #[test]
    fn an_error_says_who_refused_and_keeps_the_cause() {
        use std::error::Error;
        let e = AdapterError::Core(CoreError::NoProjectOpen);
        assert_eq!(
            e.to_string(),
            "the project refused the commit: no project is open"
        );
        assert_eq!(e.source().unwrap().to_string(), "no project is open");
    }
}
