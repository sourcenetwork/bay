//! A balanced run gets one private Unix stream socket. Bind only the socket
//! into the sandbox and relay `127.0.0.1:48891` to it; do not mount its parent.
//!
//! In managed Bay workspaces, use [`run`] to approve routes bound to `bay.lock`.
//! Unbound version-1 records are withheld. Only standalone brokers without
//! a workspace lock accept the following legacy `broker.json` format.
//! Use a regular, single-link `0600` file owned by the operator. Example (replace
//! the example expiry with Unix seconds at most 24 hours in the future):
//!
//! ```json
//! {"version":1,"grants":[
//!   {"name":"local","kind":"model","model":"demo","expires":1700000000,
//!    "url":"http://127.0.0.1:8080/v1/chat/completions"},
//!   {"name":"origin","kind":"git","operation":"fetch","expires":1700000000,
//!    "url":"https://git.example.org/team/demo.git"}
//! ]}
//! ```
//!
//! Use `http://127.0.0.1:48891/local/v1` as the text Chat Completions base
//! URL, or `http://127.0.0.1:48891/origin/team/demo.git` for smart Git HTTP.
//! Push requires its own `push` route and authorizes any ref accepted by that
//! upstream. Every process within the same run can use these routes. Only
//! explicit loopback IPs on unprivileged ports may use HTTP; HTTPS uses
//! Mozilla roots. No proxy, redirects, inline credentials or login discovery.
//!
//! For operator-managed grants use [`run`]. Only those versioned approvals can
//! reference a complete header value in an operator-provided, private tmpfs
//! file. The operator controls the file's lifetime; Bay never copies it to disk.
//! Keep the file outside all inputs and exports. The endpoint (including any
//! service occupying an approved loopback port) must not echo its credentials.
//!
//! Missing file or empty grants means no authority. Expired grants are inert.
//! Unlink or atomically replace this file to withdraw **all** grants and
//! interrupt active streams; only a new run reads new grants. Drop the broker
//! for synchronous shutdown. Neither can undo operations already sent.

mod audit;
mod credential;
mod endpoint;
mod model;
mod policy;
mod server;

pub use credential::ContentPin;
pub use policy::TrialModel;
pub use policy::decisions::{AuditCapacity, audit_capacity, policy_history, verify_policy_history};
pub use policy::operator::{
    AccountFilter, RouteSummary, check_ungranted, require_ungranted, revoke_all, routes, run,
};
pub use policy::publication::Publication;

use policy::Policy;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::sync::oneshot;

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("broker I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid broker policy: {0}")]
    Invalid(&'static str),
    #[error("policy change in progress")]
    Busy,
    #[error("withdraw all service grants before migrating")]
    Granted,
    #[error("policy withdrawn but local requests have not drained")]
    Draining,
    #[error("broker decision journal unavailable")]
    Audit,
    #[error("invalid or unavailable temporary credential reference")]
    Credential,
    #[error("invalid service URI")]
    Uri(#[from] hyper::http::uri::InvalidUri),
    #[error("invalid service name")]
    Name(#[from] tokio_rustls::rustls::pki_types::InvalidDnsNameError),
    #[error("cannot inspect local networks")]
    Interfaces(#[from] nix::errno::Errno),
    #[error("broker operation timed out")]
    Timeout(#[from] tokio::time::error::Elapsed),
    #[error("invalid request")]
    Request(#[from] hyper::http::Error),
    #[error("service unavailable")]
    Transport(#[from] hyper::Error),
    #[error("route not granted")]
    Denied,
    #[error("request too large")]
    TooLarge,
    #[error("service rejected request")]
    Rejected,
}

fn verify(valid: bool, reason: &'static str) -> Result<()> {
    if valid {
        Ok(())
    } else {
        Err(Error::Invalid(reason))
    }
}

/// Holds the run's listener and all admitted requests, including live streams.
#[must_use = "dropping the broker revokes the run's routes"]
pub struct Broker {
    policy: Arc<Policy>,
    _directory: TempDir,
    path: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl Broker {
    /// Check the policy actually admitted by this listener, not a replacement
    /// file which can only authorize a later run. No upstream request.
    pub fn admits(&self, name: &str, operation: &str) -> bool {
        if self.worker.as_ref().is_none_or(JoinHandle::is_finished) {
            return false;
        }
        self.policy.route(name).is_ok_and(|route| {
            route.service.operation() == operation
                && route
                    .lease
                    .credential
                    .as_ref()
                    .is_none_or(|c| c.inject(&mut hyper::HeaderMap::new()).is_ok())
        })
    }

    /// Bytes read from and written to this listener's workspace sockets,
    /// including HTTP framing and refusals. Not upstream or delivery counts.
    pub fn traffic(&self) -> Option<(u64, u64)> {
        use std::sync::atomic::Ordering;
        if self.worker.as_ref()?.is_finished() {
            return None;
        }
        Some((
            self.policy.from_workspace.load(Ordering::Relaxed),
            self.policy.to_workspace.load(Ordering::Relaxed),
        ))
    }

    pub fn socket(&self) -> &Path {
        &self.path
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Standalone relay. Use `start_managed` for Bay workspace launches.
pub fn start(ws: &Path) -> Result<Broker> {
    launch(Policy::load(ws, None)?)
}

/// A lost workspace lock must never select the standalone policy format.
pub fn start_managed(ws: &Path, generation: u64) -> Result<Broker> {
    launch(Policy::load(ws, Some(generation))?)
}

pub fn start_trial(parent: &Path, approved: &TrialModel) -> Result<Broker> {
    launch(approved.policy(parent)?)
}

fn launch(policy: Policy) -> Result<Broker> {
    // The workspace path can exceed sockaddr_un.sun_path. Never rely on an
    // ambient TMPDIR or reuse an address from another run.
    let directory = tempfile::Builder::new()
        .prefix("bay-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in("/tmp")?;
    let path = directory.path().join("broker.sock");
    let listener = UnixListener::bind(&path)?;
    fs::set_permissions(&path, Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let runtime = Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?;
    let listener = {
        let _entered = runtime.enter();
        tokio::net::UnixListener::from_std(listener)?
    };
    let (stop, shutdown) = oneshot::channel();
    let admitted = Arc::new(policy);
    let policy = admitted.clone();
    let worker = thread::Builder::new()
        .name("bay-broker".into())
        .spawn(move || {
            runtime.block_on(server::serve(listener, policy, shutdown));
            // All socket tasks run on this thread. A blocking resolver call need
            // not complete for revocation; it has no socket or request authority.
            runtime.shutdown_timeout(Duration::ZERO);
        })?;
    Ok(Broker {
        policy: admitted,
        _directory: directory,
        path,
        stop: Some(stop),
        worker: Some(worker),
    })
}
