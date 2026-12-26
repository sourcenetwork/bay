//! Read-only terminal occupancy for a single workspace. Not an attachment lease.
use crate::{Action, Client, Error, Result, resources};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const FEATURE: &str = "terminal_occupancy_v1";
pub const MAX_VIEWERS: usize = 16;
pub const MAX_SHELLS: usize = 4;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Primary {
    Controlled,
    Detached,
    Absent,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, tag = "state", rename_all = "snake_case")]
pub enum Occupancy {
    Stopped {},
    Unsupported {},
    Unavailable {},
    Observed {
        run_epoch: Uuid,
        primary: Primary,
        viewers: usize,
        shells: usize,
        attached: usize,
        request_pending: bool,
        needs_attention: bool,
    },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub workspace_id: Uuid,
    pub generation: u64,
    pub monotonic_ms: u64,
    pub occupancy: Occupancy,
}

impl Observation {
    pub fn valid_for(&self, workspace: Uuid, generation: u64, now_ms: u64) -> bool {
        if self.workspace_id != workspace
            || workspace.is_nil()
            || generation == 0
            || self.generation != generation
            || now_ms
                .checked_sub(self.monotonic_ms)
                .is_none_or(|age| age >= 2000)
        {
            return false;
        }
        match self.occupancy {
            Occupancy::Observed {
                run_epoch,
                primary,
                viewers,
                shells,
                attached,
                request_pending,
                ..
            } => {
                resources::valid_epoch(run_epoch)
                    && viewers <= MAX_VIEWERS
                    && shells <= MAX_SHELLS
                    && attached <= shells
                    && (primary != Primary::Absent || viewers == 0)
                    && (primary == Primary::Controlled || !request_pending)
            }
            _ => true,
        }
    }
}

impl<R, W> Client<R, W>
where
    R: std::io::Read,
    W: std::io::Write,
{
    pub fn terminals(
        &mut self,
        owner: &str,
        workspace: Uuid,
        generation: u64,
    ) -> Result<Observation> {
        let value: Observation = self.observation(
            FEATURE,
            owner,
            Action::Terminals {
                owner: owner.into(),
                workspace,
                generation,
            },
            Error::Terminals,
        )?;
        if !value.valid_for(workspace, generation, resources::now_ms()) {
            return Err(Error::Frame);
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_running_reports_must_not_carry_session_details() {
        for state in ["stopped", "unavailable", "unsupported"] {
            let raw = serde_json::json!({"state":state});
            assert!(serde_json::from_value::<Occupancy>(raw.clone()).is_ok());
            for field in [
                "primary",
                "run_epoch",
                "viewers",
                "shells",
                "attached",
                "request_pending",
                "needs_attention",
            ] {
                let mut invalid = raw.clone();
                invalid[field] = serde_json::json!(1);
                assert!(
                    serde_json::from_value::<Occupancy>(invalid).is_err(),
                    "{state} accepted {field}"
                );
            }
        }
    }

    #[test]
    fn reject_late_or_impossible_occupancy() {
        let id = Uuid::new_v4();
        let mut sample = Observation {
            workspace_id: id,
            generation: 4,
            monotonic_ms: 500,
            occupancy: Occupancy::Observed {
                run_epoch: Uuid::new_v4(),
                primary: Primary::Detached,
                viewers: 1,
                shells: 1,
                attached: 1,
                request_pending: false,
                needs_attention: false,
            },
        };
        assert!(sample.valid_for(id, 4, 2499));
        for (generation, now) in [(3, 500), (4, 499), (4, 2500)] {
            assert!(!sample.valid_for(id, generation, now));
        }
        if let Occupancy::Observed {
            request_pending, ..
        } = &mut sample.occupancy
        {
            *request_pending = true;
        }
        assert!(!sample.valid_for(id, 4, 500));
    }
}
