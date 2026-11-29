//! 29 Nov 2026. A signed datapoint goes to our own node by P2P first, through the local
//! `oracle-p2p serve --arm` service (https://github.com/kayolo-ergoscan/oracle-p2p), and then
//! by REST exactly as before. The REST post stays: if P2P did not deliver, nothing is lost.
//!
//! Switch without a restart: the flag file `FLAG` exists = on, removed = off. The flag files
//! are read from the oracle's working directory, so every pool has its own switch.
//!
//! The refresh goes the same way, with its own flag `REFRESH_FLAG`. It is handed over at the moment its bytes may leave (after the block L−1 check),
//! on its own thread, next to the REST post and the peer wave, which stay as they were. Our node
//! takes tx Invs only once block L−1 is appended in full; before that it ignores them silently
//! (no penalty), so the service repeats the Inv every 20 ms until the node asks.

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use ergo_lib::chain::transaction::Transaction;
use ergo_lib::ergotree_ir::serialization::SigmaSerializable;

/// Relative to the oracle's working directory.
const FLAG: &str = "p2p-datapoint.on";
const REFRESH_FLAG: &str = "p2p-refresh.on";
const CONTROL: &str = "127.0.0.1:9077";
/// The whole wait in the main loop. A datapoint is not in a race; our node answers in tens of ms.
const WAIT: Duration = Duration::from_millis(1500);

/// What the service said about one push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PushOutcome {
    Off,
    Accepted,
    NotAccepted(String),
}

#[derive(Debug, Clone, Copy)]
struct Timing {
    resend_ms: u64,
    deadline_ms: u64,
    echo_wait_ms: u64,
    wait: Duration,
}

const DATAPOINT_TIMING: Timing = Timing { resend_ms: 50, deadline_ms: 1400, echo_wait_ms: 1000, wait: WAIT };
/// A refresh may wait out a slow block body (seconds); its own thread, nothing waits on it.
const REFRESH_TIMING: Timing = Timing {
    resend_ms: 20,
    deadline_ms: 6000,
    echo_wait_ms: 2000,
    wait: Duration::from_millis(6500),
};

pub(crate) fn job_json(tx_id: &str, bytes: &[u8]) -> String {
    job_json_with(tx_id, bytes, DATAPOINT_TIMING)
}

fn job_json_with(tx_id: &str, bytes: &[u8], t: Timing) -> String {
    serde_json::json!({
        "tx_id": tx_id,
        "tx_bytes_hex": base16::encode_lower(bytes),
        "resend_ms": t.resend_ms,
        "deadline_ms": t.deadline_ms,
        "echo_wait_ms": t.echo_wait_ms,
    })
    .to_string()
}

/// One reply datagram: `Some(outcome)` when the job is over, `None` for the ack.
pub(crate) fn read_reply(reply: &str) -> Option<PushOutcome> {
    let value: serde_json::Value = match serde_json::from_str(reply) {
        Ok(v) => v,
        Err(_) => return Some(PushOutcome::NotAccepted(format!("bad reply {reply}"))),
    };
    if value.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        return Some(PushOutcome::NotAccepted(reply.to_string()));
    }
    if value.get("event").and_then(|v| v.as_str()) == Some("done") {
        return Some(
            if value.get("outcome").and_then(|v| v.as_str()) == Some("accepted") {
                PushOutcome::Accepted
            } else {
                PushOutcome::NotAccepted(reply.to_string())
            },
        );
    }
    if value.get("armed").and_then(|v| v.as_bool()) == Some(false) {
        return Some(PushOutcome::NotAccepted("service is not armed".to_string()));
    }
    None
}

pub(crate) fn push_datapoint(tx: &Transaction) -> PushOutcome {
    if !std::path::Path::new(FLAG).exists() {
        return PushOutcome::Off;
    }
    let started = Instant::now();
    let tx_id = tx.id().to_string();
    let (outcome, _) = push(&tx_id, tx, DATAPOINT_TIMING);
    let ms = started.elapsed().as_millis();
    match &outcome {
        PushOutcome::Accepted => log::info!("Datapoint p2p: accepted by our node in {ms} ms: tx={tx_id}"),
        PushOutcome::NotAccepted(why) => {
            log::warn!("Datapoint p2p: not accepted in {ms} ms, REST as before: tx={tx_id} {why}")
        }
        PushOutcome::Off => {}
    }
    outcome
}

/// Refresh bytes, as JSON from the signer. Returns at once; the push and its log line run on
/// their own thread. Called once per signed refresh (first peer wave of that tx id).
pub(crate) fn push_refresh_json_async(tx_id: &str, tx_json: &str) {
    if !std::path::Path::new(REFRESH_FLAG).exists() {
        return;
    }
    let tx_id = tx_id.to_string();
    let tx_json = tx_json.to_string();
    let spawned = std::thread::Builder::new()
        .name("refresh-p2p".to_string())
        .spawn(move || {
            let started = Instant::now();
            let tx: Transaction = match serde_json::from_str(&tx_json) {
                Ok(tx) => tx,
                Err(err) => {
                    log::warn!("Refresh p2p: cannot read signed json: tx={tx_id} {err}");
                    return;
                }
            };
            if tx.id().to_string() != tx_id {
                log::warn!("Refresh p2p: id mismatch, not pushed: tx={tx_id}");
                return;
            }
            let (outcome, reply) = push(&tx_id, &tx, REFRESH_TIMING);
            let ms = started.elapsed().as_millis();
            match outcome {
                PushOutcome::Accepted => log::info!("Refresh p2p: accepted by our node in {ms} ms: tx={tx_id} {reply}"),
                PushOutcome::NotAccepted(why) => log::info!("Refresh p2p: not accepted in {ms} ms: tx={tx_id} {why}"),
                PushOutcome::Off => {}
            }
        });
    if let Err(err) = spawned {
        log::warn!("Refresh p2p: thread failed: {err}");
    }
}

/// The outcome and the last reply line of the service.
fn push(tx_id: &str, tx: &Transaction, timing: Timing) -> (PushOutcome, String) {
    let bytes = match tx.sigma_serialize_bytes() {
        Ok(b) => b,
        Err(err) => return (PushOutcome::NotAccepted(format!("serialize: {err}")), String::new()),
    };
    let body = job_json_with(tx_id, &bytes, timing);
    if body.len() > 65_000 {
        let why = format!("tx too large for one datagram: {} bytes", body.len());
        return (PushOutcome::NotAccepted(why), String::new());
    }
    let socket = match UdpSocket::bind("127.0.0.1:0") {
        Ok(s) => s,
        Err(err) => return (PushOutcome::NotAccepted(format!("bind: {err}")), String::new()),
    };
    if let Err(err) = socket.send_to(body.as_bytes(), CONTROL) {
        return (PushOutcome::NotAccepted(format!("send: {err}")), String::new());
    }
    let deadline = Instant::now() + timing.wait;
    let mut buf = vec![0u8; 8192];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            let why = "no answer from oracle-p2p in time".to_string();
            return (PushOutcome::NotAccepted(why), String::new());
        }
        if socket.set_read_timeout(Some(left)).is_err() {
            return (PushOutcome::NotAccepted("socket timeout".to_string()), String::new());
        }
        match socket.recv_from(&mut buf) {
            Ok((n, _)) => {
                let reply = String::from_utf8_lossy(&buf[..n]).to_string();
                if let Some(outcome) = read_reply(&reply) {
                    return (outcome, reply);
                }
            }
            Err(err) => return (PushOutcome::NotAccepted(format!("recv: {err}")), String::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_read_as_the_service_writes_them() {
        assert_eq!(read_reply(r#"{"ok":true,"job":1,"tx_id":"ab","trigger":"now","armed":true}"#), None);
        assert_eq!(
            read_reply(r#"{"job":1,"event":"done","outcome":"accepted","invs_sent":1,"served":1}"#),
            Some(PushOutcome::Accepted)
        );
        assert!(matches!(
            read_reply(r#"{"job":1,"event":"done","outcome":"expired"}"#),
            Some(PushOutcome::NotAccepted(_))
        ));
        assert!(matches!(
            read_reply(r#"{"ok":false,"error":"bad tx"}"#),
            Some(PushOutcome::NotAccepted(_))
        ));
        assert!(matches!(
            read_reply(r#"{"ok":true,"job":1,"armed":false}"#),
            Some(PushOutcome::NotAccepted(_))
        ));
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(16))]
        /// The refresh push reads the signer's JSON back; id and wire bytes must survive.
        #[test]
        fn signed_json_reads_back_to_the_same_bytes(tx in proptest::prelude::any::<Transaction>()) {
            let json = serde_json::to_string(&tx).unwrap();
            let back: Transaction = serde_json::from_str(&json).unwrap();
            proptest::prop_assert_eq!(back.id(), tx.id());
            proptest::prop_assert_eq!(back.sigma_serialize_bytes().unwrap(), tx.sigma_serialize_bytes().unwrap());
        }
    }

    #[test]
    fn job_has_the_fields_the_service_reads() {
        let job: serde_json::Value = serde_json::from_str(&job_json("ab", &[1, 2, 255])).unwrap();
        assert_eq!(job["tx_id"], "ab");
        assert_eq!(job["tx_bytes_hex"], "0102ff");
        assert!(job.get("after_header_id").is_none(), "datapoint: trigger now");
        let refresh: serde_json::Value =
            serde_json::from_str(&job_json_with("cd", &[7], REFRESH_TIMING)).unwrap();
        assert_eq!(refresh["resend_ms"], 20);
        assert!(refresh["deadline_ms"].as_u64().unwrap() < REFRESH_TIMING.wait.as_millis() as u64);
        assert!(refresh.get("after_header_id").is_none(), "refresh: sent only after the L−1 check");
    }
}
