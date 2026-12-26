use std::{io, process::ExitCode};

pub(crate) type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("{0}")]
    Refused(String),
    #[error(
        "Stop unconfirmed. Check status and checkpoint history before retrying; Bay did not resend the request."
    )]
    StopUnconfirmed,
    #[error("Already stopped by {reason} · {point}. This request did not run.")]
    StopSuperseded { reason: String, point: String },
    #[error("New checkpoint pins disabled by approved settings")]
    PinsDisabled,
    #[error("busy: {0:?}")]
    Busy(std::path::PathBuf),
    #[error(
        "Conversation ID occupied or reserved: {id}\nPreserve the journal, sidecars and recovered note.\n{guidance}\nAn occupied ID does not prove a complete import or file restore."
    )]
    ImportOccupied {
        id: String,
        guidance: String,
        inspect: bool,
    },
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Os(#[from] rustix::io::Errno),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    // Parser messages can include the source line or a rejected private value.
    #[error("invalid TOML{}", location(.0))]
    Input(#[from] toml::de::Error),
    #[error(transparent)]
    Output(#[from] toml::ser::Error),
    #[error(transparent)]
    Usage(#[from] clap::Error),
    #[error(transparent)]
    Registry(#[from] bay_core::Error),
    #[error(transparent)]
    Session(#[from] bay_entry::Error),
    #[error(transparent)]
    Peers(#[from] bay_peers::Error),
    #[error(transparent)]
    History(#[from] bay_history::Error),
    #[error(transparent)]
    Sandbox(#[from] bay_sandbox::Error),
    #[error(transparent)]
    Execution(#[from] bay_execution::Error),
    #[error(transparent)]
    Broker(#[from] bay_broker::Error),
    #[error(transparent)]
    Profiles(#[from] bay_profiles::Error),
    #[error(transparent)]
    Transfer(#[from] bay_transfer::Error),
    #[error(transparent)]
    Reconcile(#[from] bay_reconcile::Error),
    #[error(transparent)]
    Catalog(#[from] bay_catalog::Error),
    #[error(transparent)]
    Vm(#[from] bay_msb::Error),
    #[error(transparent)]
    Portable(#[from] bay_portable::Error),
    #[error("program exited with status {0}")]
    Exit(u8),
}

fn location(error: &toml::de::Error) -> String {
    error.span().map_or_else(String::new, |span| {
        format!(" at byte offset {}", span.start)
    })
}

impl Error {
    pub(crate) fn report(self) -> ExitCode {
        match self {
            Self::Usage(e) => {
                let _ = e.print();
                ExitCode::from(e.exit_code() as u8)
            }
            Self::Exit(status) => ExitCode::from(status),
            Self::Vm(e) => {
                eprintln!("bay: {e}");
                ExitCode::from(e.exit_code())
            }
            other => {
                eprintln!("bay: {other}");
                ExitCode::FAILURE
            }
        }
    }
}

macro_rules! require {
    ($ok:expr, $($msg:tt)+) => {
        if !$ok { return Err(crate::Error::Refused(format!($($msg)+))); }
    };
}
