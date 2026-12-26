//! One-shot, listener-side totals. No per-route attribution or upstream inference.
use super::{Config, Path, Uuid, bytes, now_ms, runtime};
use serde::{Deserialize, Serialize};

use bay_execution::traffic::{Observation, Traffic};

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Reading {
    schema: u32,
    workspace_id: Uuid,
    generation: u64,
    monotonic_ms: u64,
    #[serde(flatten)]
    traffic: Traffic,
}

impl Reading {
    fn new(cfg: &Config, traffic: Traffic) -> Self {
        Self {
            schema: 1,
            workspace_id: cfg.id,
            generation: cfg.generation,
            monotonic_ms: now_ms(),
            traffic,
        }
    }

    pub(crate) fn current(
        cache: &mut Option<Self>,
        cfg: &Config,
        run_epoch: Uuid,
        broker: Option<&bay_broker::Broker>,
    ) -> Self {
        if let Some(last) = *cache {
            if (last.monotonic_ms..last.monotonic_ms.saturating_add(1000)).contains(&now_ms()) {
                return last;
            }
        }
        let traffic = match broker.and_then(bay_broker::Broker::traffic) {
            Some((from_workspace_bytes, to_workspace_bytes)) => Traffic::Observed {
                run_epoch,
                from_workspace_bytes,
                to_workspace_bytes,
            },
            None if cfg.network.mode == "off" => Traffic::Disabled {},
            None => Traffic::Unavailable {},
        };
        let reading = Self::new(cfg, traffic);
        *cache = Some(reading);
        reading
    }

    fn valid_for(&self, workspace: Uuid, generation: u64, enabled: bool, now: u64) -> bool {
        let valid = match self.traffic {
            Traffic::Observed { .. } => enabled,
            Traffic::Disabled {} => !enabled,
            Traffic::Unavailable {} => true,
            _ => false,
        };
        valid && self.schema == 1 && self.observation().valid_for(workspace, generation, now)
    }

    pub(crate) fn observation(&self) -> Observation {
        Observation {
            workspace_id: self.workspace_id,
            generation: self.generation,
            monotonic_ms: self.monotonic_ms,
            traffic: self.traffic,
        }
    }

    pub(crate) fn read(ws: &Path, cfg: &Config) -> Self {
        if super::current(ws, cfg).is_err() {
            return Self::new(cfg, Traffic::Unavailable {});
        }
        let reading = Self::observe(ws, cfg);
        if super::current(ws, cfg).is_err() {
            return Self::new(cfg, Traffic::Unavailable {});
        }
        reading
    }

    fn observe(ws: &Path, cfg: &Config) -> Self {
        if cfg.barrier.private_kernel() {
            return Self::new(cfg, Traffic::Unsupported {});
        }
        let Ok(mut stream) = runtime::connect(ws) else {
            return Self::new(
                cfg,
                if runtime::state(ws) == "stopped" {
                    Traffic::Stopped {}
                } else {
                    Traffic::Unavailable {}
                },
            );
        };
        let query = format!("traffic {} {} {}", cfg.owner, cfg.id, cfg.generation);
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(500)));
        runtime::request(&mut stream, &query)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .filter(|s| s.valid_for(cfg.id, cfg.generation, cfg.network.mode != "off", now_ms()))
            .unwrap_or_else(|| Self::new(cfg, Traffic::Unavailable {}))
    }

    pub(super) fn lines(&self) -> Vec<String> {
        let mut lines = vec!["Broker sockets only, not total network traffic.".into()];
        match self.traffic {
            Traffic::Stopped {} => lines.push("Stopped. No current run.".into()),
            Traffic::Disabled {} => lines.push("Network off. No workspace broker.".into()),
            Traffic::Unsupported {} => lines.push("Guest traffic is not measured.".into()),
            Traffic::Unavailable {} => lines.push("Broker reading unavailable.".into()),
            Traffic::Observed {
                run_epoch,
                from_workspace_bytes,
                to_workspace_bytes,
            } => {
                lines.push(format!("Run {run_epoch}"));
                lines.push(format!(
                    "From workspace: {}",
                    bytes(Some(from_workspace_bytes))
                ));
                lines.push(format!("To workspace: {}", bytes(Some(to_workspace_bytes))));
                lines.push(format!(
                    "Snapshot age at display: {} ms",
                    now_ms().saturating_sub(self.monotonic_ms)
                ));
                lines.push(
                    "Includes headers and refusals. Not evidence of delivery upstream.".into(),
                );
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::{Reading, Traffic, Uuid};

    #[test]
    fn only_fresh_run_bound_traffic_is_observed() {
        let workspace = Uuid::new_v4();
        let reading = |run_epoch| Reading {
            schema: 1,
            workspace_id: workspace,
            generation: 1,
            monotonic_ms: 42,
            traffic: Traffic::Observed {
                run_epoch,
                from_workspace_bytes: 12,
                to_workspace_bytes: 0,
            },
        };
        let current = reading(Uuid::new_v4());
        assert!(current.valid_for(workspace, 1, true, 42));
        assert!(!current.valid_for(workspace, 2, true, 42));
        assert!(!current.valid_for(Uuid::new_v4(), 1, true, 42));
        assert!(!current.valid_for(workspace, 1, false, 42));
        assert!(!current.valid_for(workspace, 1, true, 41));
        assert!(!current.valid_for(workspace, 1, true, 2042));
        assert!(!reading(Uuid::max()).valid_for(workspace, 1, true, 42));
    }
}
