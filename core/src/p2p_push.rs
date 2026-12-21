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
/// Optional, off by default (29 Nov 2026). A second `oracle-p2p serve` holds one connection to a
/// mining pool's node, opened from a separate public address of the server (`--bind`), never the
/// one our own node uses. The same refresh job goes to it as to our node, when this flag file
/// exists (and `REFRESH_FLAG` too). Why: measured on 29 Nov, in 4 of 13 lost races our refresh was
/// in our node first and the miner still took another one; our node relays our refresh only once
/// it has applied block L−1 itself, and a pool's node may apply it earlier. Datapoints never go
/// this way. Relative to the oracle's working directory. One service per node: each line of the
/// file is the control address of one service (`127.0.0.1:9078`, `127.0.0.1:9079`, ...); an empty
/// file means `POOL_CONTROL` only.
const POOL_FLAG: &str = "p2p-pool.on";
const POOL_CONTROL: &str = "127.0.0.1:9078";
/// The pool copy waits at most this long (our own node keeps `REFRESH_TIMING`).
const POOL_DEADLINE_MS: u64 = 3000;

/// Header id of the block the L−1 check read (`NodeApi::block_boxes_at`), by height.
/// 29 Nov 2026, review: the pool node may not have block L−1 yet when our refresh is ready. A node without that header requests our tx at once and validates it against the state
/// before it: an invalid refresh, a penalty and a 4 h "invalidated" mark on its id. So the pool
/// copy carries `have_header_id`: oracle-p2p asks the pool node for this header first and
/// announces our tx only once the node has it.
static CHECKED_HEADER: std::sync::Mutex<Option<(u64, String)>> = std::sync::Mutex::new(None);

pub(crate) fn note_checked_header(height: u64, header_id: &str) {
    *CHECKED_HEADER.lock().unwrap() = Some((height, header_id.to_string()));
}

fn pool_client() -> Option<&'static reqwest::blocking::Client> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::blocking::Client>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .connect_timeout(Duration::from_millis(300))
                .timeout(Duration::from_millis(800))
                .build()
                .ok()
        })
        .as_ref()
}

/// The header of the current tip: the one the check read, else one GET to our node. `None`
/// (unknown, or two headers at that height) = no pool copy this time.
fn header_for_pool() -> Option<String> {
    let tip = crate::height_watch::current_tip()?;
    if let Some((height, id)) = CHECKED_HEADER.lock().unwrap().clone() {
        if height == tip {
            return Some(id);
        }
    }
    let url = format!(
        "{}/blocks/at/{tip}",
        crate::oracle_config::ORACLE_CONFIG.node_url.as_str().trim_end_matches('/')
    );
    let text = pool_client()?.get(url).send().ok()?.text().ok()?;
    let ids: Vec<String> = serde_json::from_str(&text).ok()?;
    (ids.len() == 1).then(|| ids[0].clone())
}

/// The pool job: the same tx bytes, announced only once the pool node has `header_id`, served
/// once, given up after `POOL_DEADLINE_MS`.
fn pool_job(body: &str, header_id: &str) -> Option<String> {
    let mut job: serde_json::Value = serde_json::from_str(body).ok()?;
    let fields = job.as_object_mut()?;
    fields.insert("have_header_id".to_string(), header_id.into());
    fields.insert("deadline_ms".to_string(), POOL_DEADLINE_MS.into());
    fields.insert("max_serves".to_string(), 1.into());
    // 20 ms Invs only for the first 500 ms after the node has the header, then every 200 ms:
    // a third party's node logs every Inv it cannot use.
    fields.insert("resend_slow_after_ms".to_string(), 500.into());
    Some(job.to_string())
}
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
    let (outcome, _) = push(&tx_id, tx, DATAPOINT_TIMING, false);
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

/// Refresh jobs encoded when the tx was signed: (tx id, job datagram). 29 Nov 2026, block
/// 1 927 383: 24 ms passed between "prepared bytes stand" and the job at the service, most of
/// it reading the signed JSON back (3–7 ms) and encoding it (~1 ms) on two fresh threads, while
/// another operator's refresh reached our node 17 ms before ours. Signing is not in the race (L−2), so
/// the datagram is built there. A few entries: the guess, its earlier variant, a rebuild.
static REFRESH_JOBS: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
/// Tx ids already handed over, so a second caller for the same bytes does not push again.
/// 12: the first guess, up to 8 prepares again (`PREPARE_AGAIN_MAX`), a rebuild, a margin.
static REFRESH_PUSHED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
const REFRESH_KEEP: usize = 12;

/// Called by the signer right after a refresh is signed.
pub(crate) fn prepare_refresh_job(tx: &Transaction) {
    let Ok(bytes) = tx.sigma_serialize_bytes() else {
        return;
    };
    let tx_id = tx.id().to_string();
    note_shape(
        &tx_id,
        RefreshShape {
            inputs: tx.inputs.iter().map(|input| input.box_id.to_string()).collect(),
            size: bytes.len(),
        },
    );
    let body = job_json_with(&tx_id, &bytes, REFRESH_TIMING);
    if body.len() > 65_000 {
        return; // the late path reports it
    }
    let mut jobs = REFRESH_JOBS.lock().unwrap();
    jobs.retain(|(id, _)| *id != tx_id);
    jobs.push((tx_id, body));
    let extra = jobs.len().saturating_sub(REFRESH_KEEP);
    jobs.drain(..extra);
}

/// 30 Nov 2026. After a block without a refresh the same epoch is signed again at the next height.
/// Measured over ten hours: 30 such repeats, our node answered "Double spending attempt" to 29, none
/// won, and the two fastest pool nodes took none. The node keeps one of two double spends and
/// replaces it only by a strictly heavier one (fee × 1024 / size), and every refresh pays the same
/// fee. So a repeat that spends every box of our last sent refresh and is no smaller cannot displace
/// that one, nor any refresh our node holds against it: it goes to our node only
/// (`repeat_without_gain`). A repeat that is smaller, or lacks a box of the last one (a price
/// re-posted or too old for the script at the new height, so the older refreshes drop out of the
/// mempools), is a new race and goes out as before. So does every first refresh of an epoch: two of
/// them won although our node answered double spend (a pool node held no competing refresh).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RefreshShape {
    /// Box ids of the inputs, the pool box first.
    pub(crate) inputs: Vec<String>,
    /// Serialized size in bytes: the node's weight divides the fee by it.
    pub(crate) size: usize,
}

/// Shape of each recently signed refresh, by tx id.
static REFRESH_SHAPES: std::sync::Mutex<Vec<(String, RefreshShape)>> = std::sync::Mutex::new(Vec::new());
/// The last refresh that went beyond our node, and the tip it went at.
static LAST_SENT: std::sync::Mutex<Option<(u64, RefreshShape)>> = std::sync::Mutex::new(None);

fn note_shape(tx_id: &str, shape: RefreshShape) {
    let mut shapes = REFRESH_SHAPES.lock().unwrap();
    shapes.retain(|(id, _)| id != tx_id);
    shapes.push((tx_id.to_string(), shape));
    let extra = shapes.len().saturating_sub(REFRESH_KEEP);
    shapes.drain(..extra);
}

fn shape_of(tx_id: &str) -> Option<RefreshShape> {
    REFRESH_SHAPES
        .lock()
        .unwrap()
        .iter()
        .find(|(id, _)| id == tx_id)
        .map(|(_, shape)| shape.clone())
}

/// True when `new`, signed at `tip`, is a later repeat for the pool box of `last` that spends all
/// of its boxes and is no smaller.
pub(crate) fn is_repeat_without_gain(new: &RefreshShape, tip: u64, last: Option<&(u64, RefreshShape)>) -> bool {
    let Some((last_tip, last)) = last else {
        return false;
    };
    tip > *last_tip
        && !new.inputs.is_empty()
        && new.inputs.first() == last.inputs.first()
        && new.size >= last.size
        && last.inputs.iter().all(|b| new.inputs.contains(b))
}

/// `is_repeat_without_gain` for a signed tx id. Unknown shape or tip: false (sent as before).
pub(crate) fn repeat_without_gain(tx_id: &str, tip: Option<u64>) -> Option<u64> {
    let tip = tip?;
    let shape = shape_of(tx_id)?;
    let last = LAST_SENT.lock().unwrap();
    is_repeat_without_gain(&shape, tip, last.as_ref()).then(|| last.as_ref().map(|(t, _)| *t).unwrap_or(0))
}

/// Remember the refresh that now goes beyond our node.
pub(crate) fn note_sent(tx_id: &str, tip: Option<u64>) {
    if let (Some(tip), Some(shape)) = (tip, shape_of(tx_id)) {
        *LAST_SENT.lock().unwrap() = Some((tip, shape));
    }
}

fn first_push_of(tx_id: &str) -> bool {
    let mut pushed = REFRESH_PUSHED.lock().unwrap();
    if pushed.iter().any(|id| id == tx_id) {
        return false;
    }
    pushed.push(tx_id.to_string());
    let extra = pushed.len().saturating_sub(REFRESH_KEEP);
    pushed.drain(..extra);
    true
}

/// Hand a signed refresh to the service now. The datagram leaves on the caller's thread when it
/// was encoded at signing; only the wait for the answer and its log line run on a thread of
/// their own. Once per tx id; later callers return at once.
pub(crate) fn push_refresh_now(tx_id: &str, tx_json: &str) {
    if !std::path::Path::new(REFRESH_FLAG).exists() || !first_push_of(tx_id) {
        return;
    }
    let started = Instant::now();
    let ready = REFRESH_JOBS
        .lock()
        .unwrap()
        .iter()
        .find(|(id, _)| id == tx_id)
        .map(|(_, body)| body.clone());
    let Some(body) = ready else {
        push_refresh_json_thread(tx_id, tx_json);
        return;
    };
    let tx_id = tx_id.to_string();
    let socket = match send_job(&body) {
        Ok(socket) => socket,
        Err(why) => {
            log::info!("Refresh p2p: not handed over: tx={tx_id} {why}");
            return;
        }
    };
    let spawned = std::thread::Builder::new()
        .name("refresh-p2p".to_string())
        .spawn(move || {
            // Off the caller's thread: the REST post follows the caller at once.
            send_pool_copy(&tx_id, &body, started);
            let (outcome, reply) = wait_reply(&socket, REFRESH_TIMING.wait);
            log_refresh_outcome(&tx_id, started, outcome, &reply);
        });
    if let Err(err) = spawned {
        log::warn!("Refresh p2p: thread failed: {err}");
    }
}

fn log_refresh_outcome(tx_id: &str, started: Instant, outcome: PushOutcome, reply: &str) {
    let ms = started.elapsed().as_millis();
    match outcome {
        PushOutcome::Accepted => log::info!("Refresh p2p: accepted by our node in {ms} ms: tx={tx_id} {reply}"),
        PushOutcome::NotAccepted(why) => log::info!("Refresh p2p: not accepted in {ms} ms: tx={tx_id} {why}"),
        PushOutcome::Off => {}
    }
}

/// The same refresh to every pool service in `POOL_FLAG`, if switched on, as a `pool_job` (see
/// `CHECKED_HEADER`). Runs on a thread of its own; the caller only spawns it.
fn send_pool_copy(tx_id: &str, body: &str, started: Instant) {
    let controls = pool_controls();
    if controls.is_empty() {
        return;
    }
    let tx_id = tx_id.to_string();
    let body = body.to_string();
    let spawned = std::thread::Builder::new()
        .name("refresh-p2p-pool".to_string())
        .spawn(move || {
            let Some(header_id) = header_for_pool() else {
                log::info!("Refresh p2p pool: header of the tip unknown, not handed over: tx={tx_id}");
                return;
            };
            let Some(job) = pool_job(&body, &header_id) else {
                log::info!("Refresh p2p pool: job not built, not handed over: tx={tx_id}");
                return;
            };
            // All services get the job first, then the answers are read in turn.
            let mut sockets = Vec::new();
            for control in &controls {
                match send_job_to(&job, control) {
                    Ok(socket) => sockets.push((control, socket)),
                    Err(why) => log::info!("Refresh p2p pool {control}: not handed over: tx={tx_id} {why}"),
                }
            }
            let wait_until = started + Duration::from_millis(POOL_DEADLINE_MS + 1500);
            for (control, socket) in sockets {
                let left = wait_until.saturating_duration_since(Instant::now()).max(Duration::from_millis(50));
                let (outcome, reply) = wait_reply(&socket, left);
                let ms = started.elapsed().as_millis();
                match outcome {
                    PushOutcome::Accepted => log::info!("Refresh p2p pool {control}: accepted by the pool node in {ms} ms: tx={tx_id} {reply}"),
                    PushOutcome::NotAccepted(why) => log::info!("Refresh p2p pool {control}: not accepted in {ms} ms: tx={tx_id} {why}"),
                    PushOutcome::Off => {}
                }
            }
        });
    if let Err(err) = spawned {
        log::warn!("Refresh p2p pool: thread failed: {err}");
    }
}

/// Control sockets of the pool services, one `127.0.0.1:PORT` per line of `POOL_FLAG` (one
/// service per node). A file with no addresses at all means the first service only. Lines that
/// are not a loopback address are skipped.
fn pool_controls() -> Vec<String> {
    match std::fs::read_to_string(POOL_FLAG) {
        Ok(text) => parse_pool_controls(&text),
        Err(_) => Vec::new(),
    }
}

fn parse_pool_controls(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    if lines.is_empty() {
        return vec![POOL_CONTROL.to_string()];
    }
    let mut out: Vec<String> = Vec::new();
    for line in lines {
        if let Ok(addr) = line.parse::<std::net::SocketAddr>() {
            let addr = addr.to_string();
            if line.starts_with("127.") && !out.contains(&addr) {
                out.push(addr);
            }
        }
    }
    out
}

/// Kept for callers without a pre-encoded job: reads the JSON back on its own thread.
pub(crate) fn push_refresh_json_async(tx_id: &str, tx_json: &str) {
    push_refresh_now(tx_id, tx_json);
}

fn push_refresh_json_thread(tx_id: &str, tx_json: &str) {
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
            let (outcome, reply) = push(&tx_id, &tx, REFRESH_TIMING, true);
            log_refresh_outcome(&tx_id, started, outcome, &reply);
        });
    if let Err(err) = spawned {
        log::warn!("Refresh p2p: thread failed: {err}");
    }
}

/// The outcome and the last reply line of the service.
/// `to_pool`: refreshes only; a datapoint never goes to the pool service.
fn push(tx_id: &str, tx: &Transaction, timing: Timing, to_pool: bool) -> (PushOutcome, String) {
    let bytes = match tx.sigma_serialize_bytes() {
        Ok(b) => b,
        Err(err) => return (PushOutcome::NotAccepted(format!("serialize: {err}")), String::new()),
    };
    let body = job_json_with(tx_id, &bytes, timing);
    if body.len() > 65_000 {
        let why = format!("tx too large for one datagram: {} bytes", body.len());
        return (PushOutcome::NotAccepted(why), String::new());
    }
    let socket = match send_job(&body) {
        Ok(socket) => socket,
        Err(why) => return (PushOutcome::NotAccepted(why), String::new()),
    };
    if to_pool {
        send_pool_copy(tx_id, &body, Instant::now());
    }
    wait_reply(&socket, timing.wait)
}

/// One job datagram to the service; the socket stays open for its answers.
fn send_job(body: &str) -> Result<UdpSocket, String> {
    send_job_to(body, CONTROL)
}

fn send_job_to(body: &str, control: &str) -> Result<UdpSocket, String> {
    let socket = UdpSocket::bind("127.0.0.1:0").map_err(|err| format!("bind: {err}"))?;
    socket
        .send_to(body.as_bytes(), control)
        .map_err(|err| format!("send: {err}"))?;
    Ok(socket)
}

/// The outcome and the last reply line of the service, within `wait`.
fn wait_reply(socket: &UdpSocket, wait: Duration) -> (PushOutcome, String) {
    let deadline = Instant::now() + wait;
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

    #[test]
    fn pool_job_asks_for_the_header_and_serves_once() {
        let body = super::job_json_with(&"ab".repeat(32), &[1, 2, 3], super::REFRESH_TIMING);
        let job: serde_json::Value = serde_json::from_str(&super::pool_job(&body, &"cd".repeat(32)).unwrap()).unwrap();
        assert_eq!(job["have_header_id"], "cd".repeat(32));
        assert_eq!(job["max_serves"], 1);
        assert_eq!(job["deadline_ms"], super::POOL_DEADLINE_MS);
        assert_eq!(job["tx_bytes_hex"], "010203");
        assert_eq!(job["tx_id"], "ab".repeat(32));
        assert!(job.get("after_header_id").is_none());
        assert_eq!(job["resend_slow_after_ms"], 500);
    }

    fn shape(inputs: &[&str], size: usize) -> RefreshShape {
        RefreshShape { inputs: inputs.iter().map(|b| b.to_string()).collect(), size }
    }

    #[test]
    fn a_later_repeat_of_the_same_boxes_no_smaller_stays_with_our_node() {
        let last = (100, shape(&["pool", "refresh", "a", "b", "c"], 4655));
        // Same boxes, next height: the 30 Nov repeats.
        assert!(is_repeat_without_gain(&shape(&["pool", "refresh", "a", "b", "c"], 4655), 101, Some(&last)));
        // One price more: bigger, lighter, still nothing to gain.
        assert!(is_repeat_without_gain(&shape(&["pool", "refresh", "a", "b", "c", "d"], 4949), 102, Some(&last)));
        // A box of the last one is gone (price re-posted or too old): a new race.
        assert!(!is_repeat_without_gain(&shape(&["pool", "refresh", "a", "b", "d"], 4655), 101, Some(&last)));
        // Smaller: heavier, may displace a bigger competing refresh.
        assert!(!is_repeat_without_gain(&shape(&["pool", "refresh", "a", "b"], 4361), 101, Some(&last)));
        // Same height: another signature of the first refresh, not a repeat.
        assert!(!is_repeat_without_gain(&shape(&["pool", "refresh", "a", "b", "c"], 4655), 100, Some(&last)));
        // Another pool box: a new epoch.
        assert!(!is_repeat_without_gain(&shape(&["pool2", "refresh", "a", "b", "c"], 4655), 101, Some(&last)));
        // Nothing sent yet, or an empty shape.
        assert!(!is_repeat_without_gain(&shape(&["pool", "refresh"], 4655), 101, None));
        assert!(!is_repeat_without_gain(&shape(&[], 4655), 101, Some(&last)));
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(16))]
        #[test]
        fn signing_records_what_the_refresh_spends(tx in proptest::prelude::any::<Transaction>()) {
            let bytes = tx.sigma_serialize_bytes().unwrap();
            prepare_refresh_job(&tx);
            let id = tx.id().to_string();
            let got = shape_of(&id).unwrap();
            proptest::prop_assert_eq!(got.size, bytes.len());
            proptest::prop_assert_eq!(got.inputs.first().cloned(), Some(tx.inputs.first().box_id.to_string()));
            proptest::prop_assert_eq!(got.inputs.len(), tx.inputs.len());
            // Unknown tip or unknown tx: never held back.
            proptest::prop_assert_eq!(repeat_without_gain(&id, None), None);
            proptest::prop_assert_eq!(repeat_without_gain("unknown", Some(1)), None);
        }
    }

    #[test]
    fn pool_controls_from_the_flag_file() {
        use super::parse_pool_controls as p;
        assert_eq!(p(""), vec!["127.0.0.1:9078"]);
        assert_eq!(p("# none yet\n"), vec!["127.0.0.1:9078"]);
        assert_eq!(p("127.0.0.1:9078\n127.0.0.1:9079\n 127.0.0.1:9079 \n"), vec!["127.0.0.1:9078", "127.0.0.1:9079"]);
        assert!(p("10.0.0.1:9078\nnot an address\n").is_empty());
        assert_eq!(p("8.8.8.8:9078\n127.0.0.1:9080\n"), vec!["127.0.0.1:9080"]);
    }
}

