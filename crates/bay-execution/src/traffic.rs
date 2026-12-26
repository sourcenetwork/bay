//! Listener-side totals for one run. Never total network use or proof of delivery.
use crate::{Action, Client, Error, Result, resources};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const FEATURE: &str = "broker_traffic_v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state", deny_unknown_fields)]
pub enum Traffic {
    Stopped {},
    Disabled {},
    Unsupported {},
    Unavailable {},
    Observed {
        run_epoch: Uuid,
        from_workspace_bytes: u64,
        to_workspace_bytes: u64,
    },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub workspace_id: Uuid,
    pub generation: u64,
    pub monotonic_ms: u64,
    pub traffic: Traffic,
}

impl Observation {
    pub fn valid_for(&self, workspace: Uuid, generation: u64, now: u64) -> bool {
        !workspace.is_nil()
            && self.workspace_id == workspace
            && generation > 0
            && self.generation == generation
            && now
                .checked_sub(self.monotonic_ms)
                .is_some_and(|age| age < 2000)
            && match self.traffic {
                Traffic::Observed { run_epoch, .. } => resources::valid_epoch(run_epoch),
                _ => true,
            }
    }
}

impl<R, W> Client<R, W>
where
    R: std::io::Read,
    W: std::io::Write,
{
    pub fn traffic(
        &mut self,
        owner: &str,
        workspace: Uuid,
        generation: u64,
    ) -> Result<Observation> {
        let value: Observation = self.observation(
            FEATURE,
            owner,
            Action::Traffic {
                owner: owner.into(),
                workspace,
                generation,
            },
            Error::Traffic,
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
    fn unobserved_states_cannot_claim_counters_or_a_run() {
        for state in ["stopped", "disabled", "unsupported", "unavailable"] {
            let clean = serde_json::json!({"state":state});
            assert!(serde_json::from_value::<Traffic>(clean.clone()).is_ok());
            for key in ["from_workspace_bytes", "to_workspace_bytes", "run_epoch"] {
                let mut invalid = clean.clone();
                invalid[key] = if key == "run_epoch" {
                    serde_json::json!(Uuid::new_v4())
                } else {
                    42.into()
                };
                assert!(
                    serde_json::from_value::<Traffic>(invalid).is_err(),
                    "{state} accepted {key}"
                );
            }
        }
    }

    #[test]
    fn observed_totals_require_a_fresh_identifiable_run() {
        let id = Uuid::new_v4();
        let reading = |epoch| Observation {
            workspace_id: id,
            generation: 1,
            monotonic_ms: 60,
            traffic: Traffic::Observed {
                run_epoch: epoch,
                from_workspace_bytes: 0,
                to_workspace_bytes: 0,
            },
        };
        let current = reading(Uuid::new_v4());
        assert!(current.valid_for(id, 1, 2059));
        assert!(!current.valid_for(id, 1, 2060));
        assert!(!current.valid_for(id, 1, 59));
        assert!(!current.valid_for(id, 2, 60));
        assert!(!current.valid_for(Uuid::new_v4(), 1, 60));
        assert!(!reading(Uuid::nil()).valid_for(id, 1, 60));
    }
}
