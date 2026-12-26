//! Private, host-side Bay protocol. A client must already own the registry.
//! No process inside a workspace receives this transport.
mod group;
pub use group::{
    GROUP_CHECK, GROUP_INVENTORY, GROUP_WRITERS, GroupCheck, GroupInventory, GroupMember,
    GroupWriters, MemberCheck, Resource, WriterReview,
};
pub mod history;
mod progress;
pub mod resources;
pub mod status;
pub mod terminals;
pub mod traffic;
pub mod trials;
pub use progress::{TRANSFER_ADVANCE, TRANSFER_INSPECT, TransferPhase, TransferProgress};
mod pipes;
mod transfer;
pub use pipes::{Control, Output};
pub use transfer::{Bundle, Entry};
pub type Result<T, E = Error> = std::result::Result<T, E>;
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("execution I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("malformed execution envelope: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unexpected or excessive frame")]
    Frame,
    #[error("incompatible execution protocol")]
    Unsupported,
    #[error("group inventory unavailable: {0:?}")]
    Group(State),
    #[error("transfer inspection unavailable: {0:?}")]
    Transfer(State),
    #[error("resource observation unavailable: {0:?}")]
    Resources(State),
    #[error("broker observation unavailable: {0:?}")]
    Traffic(State),
    #[error("terminal observation unavailable: {0:?}")]
    Terminals(State),
    #[error("workspace status unavailable: {0:?}")]
    Status(State),
    #[error("Trial inventory unavailable: {0:?}")]
    Trials(State),
    #[error("checkpoint history unavailable: {0:?}")]
    History(State),
}
pub fn run(
    command: &mut std::process::Command,
    input: &[u8],
    control: Control<'_>,
) -> Result<Output> {
    Ok(pipes::run(command, input, control)?)
}
pub fn upload(root: &std::path::Path, bundle: &Bundle, data: &[u8]) -> Result<()> {
    Ok(transfer::upload(root, bundle, data)?)
}
pub fn download(root: &std::path::Path, path: &str) -> Result<(Bundle, Vec<u8>)> {
    Ok(transfer::download(root, path)?)
}
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::{self, Read, Write};
use uuid::Uuid;

pub const MAX_DATA: usize = 8 << 20;
pub const MAX_META: usize = 64 << 10;
pub const MAX_MS: u64 = 300_000;
pub const FEATURES: &[&str] = &[
    "process_draft_offline",
    "batch",
    "cancel",
    "receipt",
    "checkpoint",
    "transfer",
    "trial_batch",
    "trial_lifecycle",
    "trial_tools",
    "trial_model",
    GROUP_INVENTORY,
    GROUP_CHECK,
    GROUP_WRITERS,
];

#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub major: u16,
    pub required: Vec<String>,
}
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Welcome {
    pub major: u16,
    pub features: Vec<String>,
    pub owner: String,
    pub max_data: usize,
    pub max_ms: u64,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub workspace: Uuid,
    pub owner: String,
    pub generation: u64,
    pub policy: String,
}

#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub request: Uuid,
    pub action: Action,
}
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Provision {
    pub operation: Uuid,
    pub parent: Uuid,
    pub point: String,
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub ttl: u64,
    pub approval: String,
}
#[derive(Deserialize, Serialize, Debug)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Traffic {
        owner: String,
        workspace: Uuid,
        generation: u64,
    },
    History {
        owner: String,
        workspace: Uuid,
        generation: u64,
    },
    Trials {
        owner: String,
        workspace: Uuid,
        generation: u64,
    },
    Status {
        owner: String,
        workspace: Uuid,
        generation: u64,
        git: bool,
    },
    Terminals {
        owner: String,
        workspace: Uuid,
        generation: u64,
    },
    Resources {
        owner: String,
        workspace: Uuid,
        generation: u64,
    },
    TransferAdvance {
        owner: String,
        transfer: Uuid,
        verified_bytes: u64,
    },
    TransferInspect {
        owner: String,
        transfer: Uuid,
    },
    GroupInventory {
        owner: String,
        group: Uuid,
        revision: u64,
    },
    GroupWriters {
        owner: String,
        group: Uuid,
        revision: u64,
    },
    GroupCheck {
        owner: String,
        group: Uuid,
        revision: u64,
    },
    Provision(Provision),
    Dispose {
        operation: Uuid,
        approval: String,
    },
    Inspect {
        workspace: Uuid,
    },
    Run {
        target: Target,
        operation: Uuid,
        task: Task,
    },
    Receipt {
        workspace: Uuid,
        operation: Uuid,
    },
    Cancel {
        target: Target,
        operation: Uuid,
    },
    Download {
        target: Target,
        path: String,
    },
}
#[derive(Deserialize, Serialize, Debug)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Task {
    Exec {
        argv: Vec<String>,
        timeout_ms: u64,
        limit: usize,
    },
    Upload {
        bundle: transfer::Bundle,
    },
    Checkpoint {},
}

#[derive(Deserialize, Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Ready,
    Unsupported,
    PolicyDenied,
    Stale,
    Capacity,
    SetupFailed,
    TimedOut,
    Cancelled,
    Lost,
    Exited,
    CleanupPending,
    Running,
    Collected,
    CancelRequested,
}
#[derive(Deserialize, Serialize, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub elapsed_ms: u64,
    pub cpu_us: Option<u64>,
    pub peak_bytes: Option<u64>,
    pub input_bytes: usize,
    pub stdout_bytes: usize,
    pub stderr_bytes: usize,
}
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub operation: Uuid,
    pub target: Target,
    pub digest: String,
    pub state: State,
    pub checkpoint: Option<String>,
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub usage: Usage,
}
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub request: Uuid,
    pub state: State,
    pub target: Option<Target>,
    pub receipt: Option<Receipt>,
    pub bundle: Option<transfer::Bundle>,
    pub replay: bool,
}
impl Reply {
    pub fn new(request: Uuid, state: State) -> Self {
        Self {
            request,
            state,
            target: None,
            receipt: None,
            bundle: None,
            replay: false,
        }
    }
}

/// Every frame consists of a one-byte kind, big-endian u32 size and payload.
/// Even empty streams carry a frame: the end of a frame is explicit EOF.
#[derive(Clone, Copy)]
#[repr(u8)]
pub enum Kind {
    Json = 1,
    Input = 2,
    Output = 3,
    Error = 4,
}
impl Kind {
    fn check(self, len: usize) -> io::Result<()> {
        let max = if matches!(self, Self::Json) {
            MAX_META
        } else {
            MAX_DATA
        };
        if len > max {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
    pub fn read(self, r: &mut impl Read) -> Result<Vec<u8>> {
        let mut header = [0; 5];
        r.read_exact(&mut header)?;
        if header[0] != self as u8 {
            return Err(Error::Frame);
        }
        let len = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
        self.check(len)?;
        let mut bytes = vec![0; len];
        r.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    pub fn write(self, w: &mut impl Write, bytes: &[u8]) -> Result<()> {
        self.check(bytes.len())?;
        w.write_all(&[self as u8])?;
        w.write_all(&(bytes.len() as u32).to_be_bytes())?;
        Ok(w.write_all(bytes)?)
    }
}
pub fn read_json<T>(r: &mut impl Read) -> Result<T>
where
    T: DeserializeOwned,
{
    Ok(serde_json::from_slice(&Kind::Json.read(r)?)?)
}
pub fn write_json(w: &mut impl Write, value: &impl Serialize) -> Result<()> {
    Kind::Json.write(w, &serde_json::to_vec(value)?)
}

/// Client of an already-open host pipe. Calls are synchronous. Use a second
/// host pipe for cancellation or receipt lookup during a running command.
pub struct Client<R, W> {
    reader: R,
    writer: W,
    pub welcome: Welcome,
}
type ObservationFailure = fn(State) -> Error;

impl<R, W> Client<R, W>
where
    R: Read,
    W: Write,
{
    pub fn connect(mut reader: R, mut writer: W, required: Vec<String>) -> Result<Self> {
        write_json(
            &mut writer,
            &Hello {
                major: 1,
                required: required.clone(),
            },
        )?;
        writer.flush()?;
        let welcome: Welcome = read_json(&mut reader)?;
        if welcome.major != 1 || !required.iter().all(|k| welcome.features.contains(k)) {
            return Err(Error::Unsupported);
        }
        Ok(Self {
            reader,
            writer,
            welcome,
        })
    }
    fn observation<T>(
        &mut self,
        feature: &str,
        owner: &str,
        action: Action,
        failure: ObservationFailure,
    ) -> Result<T>
    where
        T: DeserializeOwned,
    {
        if !self.welcome.features.iter().any(|s| s == feature) {
            return Err(Error::Unsupported);
        }
        if self.welcome.owner != owner {
            return Err(failure(State::Stale));
        }
        let request = Request {
            request: Uuid::new_v4(),
            action,
        };
        let (reply, out, err) = self.call(&request, &[])?;
        if !err.is_empty()
            || out.len() > MAX_META
            || reply.receipt.is_some()
            || reply.target.is_some()
            || reply.bundle.is_some()
            || reply.replay
        {
            return Err(Error::Frame);
        }
        if reply.state != State::Ready {
            return Err(failure(reply.state));
        }
        Ok(serde_json::from_slice(&out)?)
    }

    pub fn call(&mut self, req: &Request, input: &[u8]) -> Result<(Reply, Vec<u8>, Vec<u8>)> {
        Kind::Input.check(input.len())?;
        write_json(&mut self.writer, req)?;
        Kind::Input.write(&mut self.writer, input)?;
        self.writer.flush()?;
        let reply: Reply = read_json(&mut self.reader)?;
        if reply.request != req.request {
            return Err(Error::Frame);
        }
        Ok((
            reply,
            Kind::Output.read(&mut self.reader)?,
            Kind::Error.read(&mut self.reader)?,
        ))
    }
}
