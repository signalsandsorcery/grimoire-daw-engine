//! `grimoire-saas-server`: Local-first multi-tenant Studio SaaS persistence, CAS media,
//! headless `Grimoire` render export, and COOP/COEP web host.
#![deny(missing_docs)]

pub mod auth;
pub mod http;
pub mod storage;

use std::io;
use std::net::{SocketAddr, TcpListener, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::auth::{IdentityVerifier, LocalDevAuthProvider};
use crate::http::{AssetPaths, ServerState, handle_connection};
use crate::storage::SaasStorage;

/// Handle to a running HTTP server thread (useful for binaries and integration tests).
pub struct RunningServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl RunningServer {
    /// Starts the Studio SaaS server on `bind_addr` backed by `data_dir`. With a development sign-in
    /// ([`IdentityVerifier::is_development`]) an address that other computers can reach is refused.
    pub fn start(
        bind_addr: &str,
        data_dir: &Path,
        auth: Arc<dyn IdentityVerifier>,
    ) -> Result<Self, String> {
        Self::start_with_assets(bind_addr, data_dir, auth, AssetPaths::discover())
    }

    /// Starts the Studio SaaS server with explicit static [`AssetPaths`].
    pub fn start_with_assets(
        bind_addr: &str,
        data_dir: &Path,
        auth: Arc<dyn IdentityVerifier>,
        assets: AssetPaths,
    ) -> Result<Self, String> {
        Self::start_on(bind_addr, data_dir, auth, assets, false)
    }

    fn start_on(
        bind_addr: &str,
        data_dir: &Path,
        auth: Arc<dyn IdentityVerifier>,
        assets: AssetPaths,
        insecure_remote: bool,
    ) -> Result<Self, String> {
        // Resolved once: the addresses that are judged are those that are bound.
        let addrs: Vec<SocketAddr> = bind_addr
            .to_socket_addrs()
            .map_err(|e| format!("bind {bind_addr}: {e}"))?
            .collect();
        let remote = addrs.iter().find(|a| !a.ip().to_canonical().is_loopback());
        if let Some(a) = remote
            && auth.is_development()
            && !insecure_remote
        {
            return Err(format!(
                "{a} can be reached from other computers, and the development sign-in asks for no password: whoever \
                 connects can read and change every project. Use 127.0.0.1, or pass --allow-insecure-remote-dev"
            ));
        }

        let local_only = auth.is_development() && !insecure_remote;
        let storage = Arc::new(SaasStorage::open(data_dir)?);
        let state = Arc::new(ServerState {
            storage,
            auth,
            assets,
            local_only,
        });

        let listener =
            TcpListener::bind(&addrs[..]).map_err(|e| format!("bind {bind_addr}: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("nonblocking listener: {e}"))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let join = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let st = Arc::clone(&state);
                        thread::spawn(move || {
                            handle_connection(stream, &st);
                        });
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            addr,
            stop,
            join: Some(join),
        })
    }

    /// Starts with default [`LocalDevAuthProvider`], on this computer only.
    pub fn start_local(bind_addr: &str, data_dir: &Path) -> Result<Self, String> {
        Self::start(
            bind_addr,
            data_dir,
            Arc::new(LocalDevAuthProvider::default()),
        )
    }

    /// As [`start`](Self::start) with a [`LocalDevAuthProvider`], on an address that other computers may reach.
    /// **Everyone who reaches it can read and change every project:** the sign-in asks for no password.
    pub fn start_insecure_remote(
        bind_addr: &str,
        data_dir: &Path,
        auth: LocalDevAuthProvider,
    ) -> Result<Self, String> {
        Self::start_on(
            bind_addr,
            data_dir,
            Arc::new(auth),
            AssetPaths::discover(),
            true,
        )
    }

    /// Returns the bound local socket address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}
