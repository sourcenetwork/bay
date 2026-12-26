//! Opening a local queue can retire offers. Never call it as a passive observation.
use super::{current, history, pager};
use crate::{Error, Result};
use serde::Deserialize;
use serde_json::Value;
use std::{fmt::Write, path::Path};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[derive(Deserialize)]
struct Queue {
    workspace: Uuid,
    pending: Vec<Offer>,
    unavailable: Vec<Uuid>,
}

#[derive(Deserialize)]
struct Offer {
    exchange_id: Uuid,
    source: Uuid,
    target: Uuid,
    expires_at: i64,
    channel: String,
    #[serde(rename = "type")]
    kind: String,
}

impl Queue {
    fn display(&self) -> String {
        let mut body = format!("Bay: {}\n", self.workspace);
        if !self.unavailable.is_empty() {
            body.push_str("Incomplete. Check busy peers and approvals.\n");
            for peer in &self.unavailable {
                writeln!(body, "Unavailable: {peer}").unwrap();
            }
        }
        writeln!(
            body,
            "Visible decisions: {}. Snapshot only.",
            self.pending.len()
        )
        .unwrap();
        body.push_str("Review separately on the host. No offers accepted or sent.\n");
        for offer in &self.pending {
            let (direction, peer, action) = if offer.source == self.workspace {
                ("To", offer.target, "release")
            } else if offer.kind == "files.v1" {
                ("From", offer.source, "accept-file")
            } else {
                ("From", offer.source, "receive")
            };
            let expiry = OffsetDateTime::from_unix_timestamp(offer.expires_at)
                .ok()
                .and_then(|t| t.format(&Rfc3339).ok())
                .unwrap_or_else(|| "unknown".into());
            writeln!(body, "\n{direction} {peer}\nExchange: {}\n{} / {} / review: {action} -n\nExpires: {expiry}",
                offer.exchange_id, offer.channel.escape_default(), offer.kind.escape_default()).unwrap();
        }
        body
    }
}

pub(super) fn review(root: &Path, row: &Value) -> Result<String> {
    if row["phase"] != "stopped" {
        return Ok("Stop the selected Bay before checking peer offers.".into());
    }
    let cfg = current(root, row)?;
    if !history::confirm_pages(
        crossterm::terminal::size()?, "Peer check", "Local offers", "This can permanently retire pending offers.",
        &[
            format!("Bay: {}", cfg.id),
            "Expire overdue offers and status across this registry.".into(),
            "Changed or invalid approvals and guest custody can revoke offers, including with other peers, and erase saved device status answers and receipts.".into(),
            "Skip busy peers. No network, payloads or acceptance.".into(),
        ],
    )? {
        return Ok("Cancelled".into());
    }
    require!(
        current(root, row)? == cfg,
        "Workspace changed; refresh first"
    );
    let snapshot = cfg
        .peers
        .pending(root, cfg.id, cfg.generation, &cfg.owner)
        .map_err(|_| {
            Error::Refused(
                "Check approvals and stopped state. Offers and device status may have been retired."
                    .into(),
            )
        })?;
    let queue: Queue = serde_json::from_value(snapshot)?;
    pager("Peer queue", &queue.display())?;
    Ok(String::new())
}
