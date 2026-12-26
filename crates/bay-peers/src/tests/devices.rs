use super::*;
use crate::device::transact;

struct Link {
    sender: Pair,
    receiver: Pair,
}

fn identity(p: &Pair) -> Value {
    transact(
        p.root.path(),
        &p.ws(p.a),
        &["identity".into()],
        &[],
        || Ok(1),
        || unreachable!(),
    )
    .unwrap()
}

fn config(peer: &Value, direction: &str, ttl: u64) -> String {
    let row = policy(
        uuid(peer["workspace"].as_str().unwrap()).unwrap(),
        direction,
        direction,
        1024,
        ttl,
    );
    format!(
        "{}peer_key = {}\n",
        row.replace("note.v1", "status.v1")
            .replace("each", "automatic"),
        peer["peer_key"]
    )
}

impl Link {
    fn new() -> Self {
        let sender = Pair::new();
        let receiver = Pair::new();
        let a = identity(&sender);
        let b = identity(&receiver);
        assert_eq!(a, identity(&sender));
        sender.configure(sender.a, 2, &config(&b, "out", 30));
        receiver.configure(receiver.a, 2, &config(&a, "in", 60));
        Self { sender, receiver }
    }

    fn call(
        &self,
        verb: &str,
        packet: &Value,
        now: u64,
        probe: impl crate::device::Probe,
    ) -> Result<Value> {
        let (local, remote) = if verb == "answer" {
            (&self.sender, &self.receiver)
        } else {
            (&self.receiver, &self.sender)
        };
        let args = [verb.into(), remote.a.to_string(), "review".into()];
        transact(
            local.root.path(),
            &local.ws(local.a),
            &args,
            &serde_json::to_vec(packet)?,
            || Ok(now),
            probe,
        )
    }
    fn ask(&self) -> Value {
        self.call("request", &Value::Null, 10, || unreachable!())
            .unwrap()
    }
    fn accept(&self, packet: &Value, now: u64) -> Result<Value> {
        self.call("accept", packet, now, || unreachable!())
    }
}

#[test]
fn channel_comparison_never_contacts_a_device_or_displays_its_key() -> Result<()> {
    let link = Link::new();
    let p = &link.sender;
    let journal = p.root.path().join("peers/authority");
    let before = std::fs::read(&journal)?;
    let report = p.channels(p.a)?;
    let row = &report["channels"][0];
    assert_eq!(row["comparison"], "remote_unchecked");
    assert_eq!(row["local"], "out");
    assert!(row.get("direction").is_none());
    assert!(!report.to_string().contains("peer_key"));
    assert_eq!(std::fs::read(journal)?, before);
    Ok(())
}

#[test]
fn a_direct_route_cannot_be_downgraded_to_manual_or_unpinned_transport() {
    let link = Link::new();
    let peer = identity(&link.sender);
    let receiver = &link.receiver;
    let config = format!(
        "{}[peers.channels.direct]\nlocal='192.0.2.1:45190'\nremote='192.0.2.2:45190'\npeer_node={}\npinc_sha256='{}'\nvera_sha256='{}'\n",
        config(&peer, "in", 60),
        peer["pinc_key"],
        "a".repeat(64),
        "b".repeat(64)
    );
    receiver.configure(receiver.a, 3, &config);
    assert!(matches!(
        link.call("request", &Value::Null, 10, || unreachable!()),
        Err(Error::Denied)
    ));
    for bad in [
        config.replace("192.0.2.1", "0.0.0.0"),
        config.replace("192.0.2.2", "192.0.2.1"),
        config.replace("45190", "80"),
        config.replace("192.0.2.2", "example.invalid"),
        config.replace(
            peer["pinc_key"].as_str().unwrap(),
            peer["peer_key"].as_str().unwrap(),
        ),
        config.replace(&"b".repeat(64), "not-pinned"),
    ] {
        receiver.configure(receiver.a, 4, &bad);
        assert!(matches!(
            Endpoint::load(&receiver.ws(receiver.a), receiver.a, OWNER),
            Err(Error::Policy)
        ));
    }
}

#[test]
fn refused_poll_fences_the_withdrawn_revision_before_contact() -> Result<()> {
    let link = Link::new();
    let local = &link.receiver;
    let peer = identity(&link.sender);
    let policy = config(&peer, "in", 60);
    local.configure(local.a, 3, "");
    let args = ["poll".into(), link.sender.a.to_string(), "review".into()];
    let ws = local.ws(local.a);
    let poll = device(local.root.path(), &ws, &args, |_| unreachable!());
    assert!(matches!(poll, Err(Error::Denied)));
    local.configure(local.a, 2, &policy);
    let request = || link.call("request", &Value::Null, now()?, || unreachable!());
    assert!(matches!(request(), Err(Error::Rollback)));
    local.configure(local.a, 4, &policy);
    let fresh = request()?;
    assert_eq!(fresh["body"]["source"], peer["workspace"]);
    Ok(())
}

#[test]
fn lost_answer_is_identical_and_can_be_consumed_only_once() {
    let link = Link::new();
    let question = link.ask();
    let answer = link
        .call("answer", &question, 12, || Status::Dirty)
        .unwrap();
    let retry = link
        .call("answer", &question, 13, || panic!("retried observation"))
        .unwrap();
    assert_eq!(answer, retry);
    let mut changed = answer.clone();
    changed["body"]["status"] = "clean".into();
    assert!(matches!(link.accept(&changed, 14), Err(Error::Denied)));
    assert!(matches!(
        link.call("receipt", &retry, 14, || unreachable!()),
        Err(Error::Replay)
    ));
    let receipt = link.accept(&retry, 15).unwrap();
    assert_eq!(receipt["status"], "dirty");
    assert_eq!(receipt["expires_at"], 40);
    assert_eq!(
        link.call("receipt", &retry, 15, || unreachable!()).unwrap(),
        receipt
    );
    assert!(matches!(link.accept(&answer, 15), Err(Error::Replay)));
    assert!(matches!(link.accept(&answer, 9), Err(Error::Rollback)));
}

#[test]
fn successful_device_reply_persists_the_publication_second() -> Result<()> {
    let link = Link::new();
    let request = link.ask();
    let times = std::cell::RefCell::new([11, 12, 13, 13].into_iter());
    let answer = transact(
        link.sender.root.path(),
        &link.sender.ws(link.sender.a),
        &[
            "answer".into(),
            link.receiver.a.to_string(),
            "review".into(),
        ],
        &serde_json::to_vec(&request)?,
        || Ok(times.borrow_mut().next().unwrap()),
        || Status::Dirty,
    )?;
    assert!(matches!(
        link.call("answer", &request, 12, || unreachable!()),
        Err(Error::Rollback)
    ));
    assert_eq!(
        link.call("answer", &request, 13, || unreachable!())?,
        answer
    );
    Ok(())
}

#[test]
fn expiry_during_publication_survives_clock_rollback() {
    let link = Link::new();
    let request = link.ask();
    let times = std::cell::RefCell::new([11, 12, 40].into_iter());
    let result = transact(
        link.sender.root.path(),
        &link.sender.ws(link.sender.a),
        &[
            "answer".into(),
            link.receiver.a.to_string(),
            "review".into(),
        ],
        &serde_json::to_vec(&request).unwrap(),
        || Ok(times.borrow_mut().next().unwrap()),
        || Status::Dirty,
    );
    assert!(matches!(result, Err(Error::Replay)));
    assert!(matches!(
        link.call("answer", &request, 39, || unreachable!()),
        Err(Error::Rollback)
    ));
    assert!(
        link.call("answer", &request, 40, || unreachable!())
            .is_err()
    );
}

#[test]
fn withdrawal_during_receipt_publication_survives_candidate_repair() {
    let link = Link::new();
    let answer = link
        .call("answer", &link.ask(), 12, || Status::Dirty)
        .unwrap();
    let receipt = link.accept(&answer, 13).unwrap();
    let ws = link.receiver.ws(link.receiver.a);
    let path = ws.join("bay.toml");
    let original = fs::read(&path).unwrap();
    let ticks = std::cell::Cell::new(14);
    let result = transact(
        link.receiver.root.path(),
        &ws,
        &["receipt".into(), link.sender.a.to_string(), "review".into()],
        &serde_json::to_vec(&answer).unwrap(),
        || {
            let now = ticks.get();
            if now == 15 {
                put(&path, b"withdrawn");
            }
            ticks.set(now + 1);
            Ok(now)
        },
        || unreachable!(),
    );
    assert!(matches!(result, Err(Error::Policy)));
    put(&path, &original);
    assert_eq!(receipt["status"], "dirty");
    for verb in ["receipt", "accept"] {
        assert!(matches!(
            link.call(verb, &answer, 17, || unreachable!()),
            Err(Error::Replay)
        ));
    }
}

#[test]
fn conflicting_signed_answer_cannot_replace_a_receipt() {
    let link = Link::new();
    let q = link.ask();
    // Two processes with the same synthetic pre-answer journal represent a
    // restored clone. Each produces a real, independently signed observation.
    let dir = link.sender.root.path().join("peers");
    let original: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|row| {
            let path = row.unwrap().path();
            let data = fs::read(&path).unwrap();
            (path, data)
        })
        .collect();
    let first = link.call("answer", &q, 10, || Status::Clean).unwrap();
    for (path, data) in original {
        put(&path, &data);
    }
    let second = link.call("answer", &q, 10, || Status::Dirty).unwrap();
    assert_eq!(link.accept(&first, 11).unwrap()["status"], "clean");
    assert!(matches!(link.accept(&second, 12), Err(Error::Conflict)));
    assert!(matches!(link.accept(&first, 13), Err(Error::Replay)));
}

#[test]
fn candidate_changes_during_observation_and_after_signing_retire_the_nonce() {
    let link = Link::new();
    let q = link.ask();
    let path = link.sender.ws(link.sender.a).join("bay.toml");
    let original = fs::read(&path).unwrap();
    let result = link.call("answer", &q, 12, || {
        put(&path, b"new candidate");
        Status::Dirty
    });
    assert!(result.is_err());
    put(&path, &original);
    assert!(matches!(
        link.call("answer", &q, 13, || unreachable!()),
        Err(Error::Replay)
    ));
    let q = link
        .call("request", &Value::Null, 14, || unreachable!())
        .unwrap();
    let a = link.call("answer", &q, 14, || Status::Unknown).unwrap();
    link.receiver.configure(link.receiver.a, 3, "");
    assert!(matches!(link.accept(&a, 15), Err(Error::Denied)));
    assert!(matches!(
        link.call("answer", &q, 44, || unreachable!()),
        Err(Error::Denied)
    ));
}

#[test]
fn unpaired_signer_and_expired_answer_do_not_consume_a_request() {
    let link = Link::new();
    let q = link.ask();
    let answer = link.call("answer", &q, 11, || Status::Clean).unwrap();
    let other = Link::new();
    let unrelated = other
        .call("answer", &other.ask(), 12, || Status::Dirty)
        .unwrap();
    assert!(matches!(link.accept(&unrelated, 12), Err(Error::Denied)));
    assert!(matches!(link.accept(&answer, 40), Err(Error::Replay)));
    assert!(matches!(link.accept(&answer, 39), Err(Error::Rollback)));
}
