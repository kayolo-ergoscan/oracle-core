//! After one refresh signature, POST the tx JSON to the local node.
//! Peers get the same bytes on another thread. A peer that is still one
//! block behind is tried again until its height catches up.

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::time::Duration;
use std::time::Instant;

use reqwest::blocking::Client;
use serde_json::Value;

/// Local node first, then peer `restApiUrl`s. Exact duplicates collapse.
/// Only `http` and `https` URLs are kept.
pub fn refresh_submit_urls<I, S>(local: &str, peer_rest: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |raw: &str| {
        let url = normalize_base(raw);
        if !is_http(&url) {
            return;
        }
        if seen.insert(url.clone()) {
            out.push(url);
        }
    };
    push(local);
    for peer in peer_rest {
        push(peer.as_ref());
    }
    out
}

fn normalize_base(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

fn is_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// `restApiUrl` fields from `GET /peers/connected`. Null and blanks are skipped.
pub fn parse_peer_rest_urls(body: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let Some(list) = value.as_array() else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|peer| peer.get("restApiUrl").and_then(|v| v.as_str()))
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitOutcome {
    pub url: String,
    pub ok: bool,
    pub status: Option<u16>,
    pub detail: String,
}

/// Call `post` once per URL with the same body. An error does not stop the loop.
pub fn submit_same_body<F>(urls: &[String], body: &str, mut post: F) -> Vec<SubmitOutcome>
where
    F: FnMut(&str, &str) -> Result<u16, (Option<u16>, String)>,
{
    urls.iter()
        .map(|url| match post(url, body) {
            Ok(status) => SubmitOutcome {
                url: url.clone(),
                ok: true,
                status: Some(status),
                detail: "accepted".to_string(),
            },
            Err((status, detail)) => SubmitOutcome {
                url: url.clone(),
                ok: false,
                status,
                detail: clip(&detail),
            },
        })
        .collect()
}

/// The tx is signed for the next block. The node is still on the previous
/// height and rejects it. That answer is worth another try. A double-spend is not.
pub(crate) fn output_height_ahead(detail: &str) -> bool {
    detail.contains("creationHeight")
}

/// 29 Nov 2026: outputs are born at L−1 now, so a node still on state L−2 no longer answers
/// "creationHeight". There the refresh script itself fails (the epoch is not over on that state).
/// Same wait as `output_height_ahead`, but a real script failure reads the same, so callers retry
/// it only `SCRIPT_RETRIES` times.
pub(crate) fn scripts_fail_on_old_state(detail: &str) -> bool {
    detail.contains("Scripts of all transaction inputs should pass verification")
}

/// Posts of one tx to one node while its scripts fail. About 0.4 s plus round trips at `PEER_PAUSE`.
pub(crate) const SCRIPT_RETRIES: u32 = 16;

/// 29 Nov 2026: the prepared path posts the same signed bytes on every loop until they land.
/// Each post opened a new peer wave (09:32:20–22: 28 local posts, 21 waves to 7 peers). Peers
/// retry on their own threads, so one wave per signed tx is enough; later posts go local only.
static FANNED_OUT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn first_wave_for(tx_id: &str) -> bool {
    let mut last = FANNED_OUT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if tx_id.is_empty() || last.as_deref() == Some(tx_id) {
        return tx_id.is_empty();
    }
    *last = Some(tx_id.to_string());
    true
}

/// This exact tx is already in the node's mempool. A peer may have delivered it
/// while the local POST was still queued. That is an accept, not a new signature.
pub(crate) fn tx_already_pooled(detail: &str) -> bool {
    let detail = detail.to_ascii_lowercase();
    detail.contains("already in the mempool") || detail.contains("already in mempool")
}

/// Inputs exist, the node has not shown them to the mempool check yet.
/// Both phrases are the same wait. A new signature spends the same boxes.
pub(crate) fn inputs_still_missing(detail: &str) -> bool {
    detail.contains("not all utxos") || detail.contains("should be in UTXO")
}

/// The local node is still checking the refresh. Another POST of the same
/// inputs comes back as a double-spend. Wait for a real answer instead.
pub(crate) fn submit_in_flight(detail: &str) -> bool {
    let detail = detail.to_ascii_lowercase();
    detail.contains("timed out")
        || detail.contains("timeout")
        || detail.contains("still in flight")
}

/// ARM validates a refresh longer than the old 800ms client wait.
const LOCAL_SUBMIT_TIMEOUT: Duration = Duration::from_secs(8);

pub(crate) const HEIGHT_RETRIES: u32 = 16;

/// 29 Nov 2026: a peer one block behind gets the same bytes every 25 ms (was 80 ms), so a peer
/// that has just applied the block takes ours about 12 ms after it instead of about 40 ms.
/// About 1 s in all, as before. The local retry loop keeps `HEIGHT_RETRIES`.
pub(crate) const PEER_PAUSE: Duration = Duration::from_millis(25);
pub(crate) const PEER_RETRIES: u32 = 40;

/// 29 Nov 2026: the wave no longer asks the busy local node for
/// `/peers/connected` in the race, and posts over warm connections (no TCP/TLS handshake then).
/// A background thread refreshes the list and probes each peer every `PEER_WARM_EVERY`; a URL
/// that failed its last `PEER_DEAD_AFTER` probes stays out of the wave until it answers again.
/// 10:08 that day the wave went to 7 URLs and 4 of them never answered (DNS, switched off, timeouts).
const PEER_WARM_EVERY: Duration = Duration::from_secs(30);
const PEER_DEAD_AFTER: u32 = 2;

struct PeerBook {
    urls: Vec<String>,
    fails: BTreeMap<String, u32>,
    refreshed: Option<Instant>,
}

static PEER_BOOK: std::sync::Mutex<PeerBook> = std::sync::Mutex::new(PeerBook {
    urls: Vec::new(),
    fails: BTreeMap::new(),
    refreshed: None,
});
static PEER_CLIENT: std::sync::OnceLock<Option<Client>> = std::sync::OnceLock::new();
static PEER_WARM: std::sync::Once = std::sync::Once::new();

fn peer_book() -> std::sync::MutexGuard<'static, PeerBook> {
    PEER_BOOK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One client for every peer post and probe, so its pooled connections stay warm.
fn peer_client() -> Option<&'static Client> {
    PEER_CLIENT
        .get_or_init(|| {
            Client::builder()
                .connect_timeout(Duration::from_millis(500))
                .timeout(Duration::from_millis(1200))
                .pool_idle_timeout(Duration::from_secs(90))
                .tcp_nodelay(true)
                .build()
                .ok()
        })
        .as_ref()
}

/// URLs whose last probes did not all fail.
fn alive_urls(urls: &[String], fails: &BTreeMap<String, u32>) -> Vec<String> {
    urls.iter()
        .filter(|url| fails.get(*url).copied().unwrap_or(0) < PEER_DEAD_AFTER)
        .cloned()
        .collect()
}

fn refresh_peer_book(local: &str) {
    match peer_rest_urls(local) {
        Ok(peers) => {
            let urls = refresh_submit_urls(local, peers);
            let (_local, peer_urls) = local_then_peer_urls(&urls, local);
            let mut book = peer_book();
            book.fails.retain(|url, _| peer_urls.contains(url));
            book.urls = peer_urls;
            book.refreshed = Some(Instant::now());
        }
        Err(err) => log::warn!("Refresh peer list failed: {err}"),
    }
}

fn warm_peers_forever(local: String) {
    loop {
        refresh_peer_book(&local);
        let urls = peer_book().urls.clone();
        if let Some(client) = peer_client() {
            for url in urls {
                // Any HTTP answer means the peer is there; reading the body keeps the connection pooled.
                let alive = client
                    .get(format!("{url}/info"))
                    .send()
                    .and_then(|response| response.text())
                    .is_ok();
                let mut book = peer_book();
                let fails = book.fails.entry(url).or_insert(0);
                *fails = if alive { 0 } else { fails.saturating_add(1) };
            }
        }
        std::thread::sleep(PEER_WARM_EVERY);
    }
}

/// Peer URLs for a wave, without a node request in the race once the book is filled.
/// Returns the URLs to post and how many were left out as dead.
fn wave_peer_urls(local_node: &str) -> (Vec<String>, usize) {
    let local = normalize_base(local_node);
    PEER_WARM.call_once(|| {
        let local = local.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("peer-warm".to_string())
            .spawn(move || warm_peers_forever(local))
        {
            log::warn!("Refresh peer warm thread failed: {err}");
        }
    });
    if peer_book().refreshed.is_none() {
        // First wave after start: fetch the list now, as before.
        refresh_peer_book(&local);
    }
    let book = peer_book();
    let alive = alive_urls(&book.urls, &book.fails);
    let skipped = book.urls.len().saturating_sub(alive.len());
    (alive, skipped)
}

fn clip(detail: &str) -> String {
    let one_line: String = detail.chars().filter(|c| *c != '\n' && *c != '\r').take(160).collect();
    one_line
}

fn peer_rest_urls(local_node: &str) -> Result<Vec<String>, String> {
    let client = Client::builder()
        .connect_timeout(Duration::from_millis(400))
        .timeout(Duration::from_millis(800))
        .build()
        .map_err(|e| e.to_string())?;
    let url = format!("{}/peers/connected", normalize_base(local_node));
    let text = client
        .get(url)
        .send()
        .map_err(|e| e.to_string())?
        .text()
        .map_err(|e| e.to_string())?;
    Ok(parse_peer_rest_urls(&text))
}

/// After the local node has accepted a datapoint tx, POST the same JSON to
/// peers. Failures are logged and do not affect the local accept.
/// The refresh path does not call this.
pub fn fanout_datapoint_to_peers(local_node: &str, tx_json: &str) {
    let (peer_urls, skipped) = wave_peer_urls(local_node);
    if peer_urls.is_empty() {
        log::info!("Datapoint peers: ok=0 fail=0 skipped_dead={skipped}");
        return;
    }
    let Some(client) = peer_client() else {
        log::warn!("Datapoint peer client failed");
        return;
    };
    let outcomes = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(peer_urls.len());
        for url in &peer_urls {
            let client = client.clone();
            let body = tx_json.to_string();
            let url = url.clone();
            handles.push(scope.spawn(move || {
                let result = post_tx(&client, &url, &body);
                (url, result)
            }));
        }
        handles
            .into_iter()
            .map(|handle| match handle.join() {
                Ok((url, result)) => outcome_of(&url, result),
                Err(_) => SubmitOutcome {
                    url: "peer".to_string(),
                    ok: false,
                    status: None,
                    detail: "submit thread panicked".to_string(),
                },
            })
            .collect::<Vec<_>>()
    });
    let ok = outcomes.iter().filter(|row| row.ok).count();
    for outcome in &outcomes {
        log::info!(
            "Datapoint peer: url={} status={} ok={} detail={}",
            outcome.url,
            outcome
                .status
                .map(|code| code.to_string())
                .unwrap_or_else(|| "-".to_string()),
            outcome.ok,
            outcome.detail
        );
    }
    log::info!(
        "Datapoint peers: ok={} fail={} skipped_dead={skipped}",
        ok,
        outcomes.len().saturating_sub(ok)
    );
}

fn post_tx(client: &Client, base: &str, body: &str) -> Result<u16, (Option<u16>, String)> {
    let url = format!("{}/transactions", normalize_base(base));
    let response = client
        .post(url)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send();
    match response {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let text = resp.text().unwrap_or_default();
            if (200..300).contains(&status) || tx_already_pooled(&text) {
                Ok(status)
            } else {
                Err((Some(status), clip(&text)))
            }
        }
        Err(err) => Err((None, err.to_string())),
    }
}

/// Local node, then everyone else. The local URL is not repeated in the peer list.
pub fn local_then_peer_urls(urls: &[String], local: &str) -> (String, Vec<String>) {
    let local = normalize_base(local);
    let peers = urls
        .iter()
        .filter(|url| url.as_str() != local)
        .cloned()
        .collect();
    (local, peers)
}

/// Post `body` to `local` before any peer. A peer error does not skip the rest.
pub fn submit_local_then_peers<F>(
    local: &str,
    peers: &[String],
    body: &str,
    mut post: F,
) -> Vec<SubmitOutcome>
where
    F: FnMut(&str, &str) -> Result<u16, (Option<u16>, String)>,
{
    let mut out = Vec::with_capacity(1 + peers.len());
    out.push(outcome_of(local, post(local, body)));
    out.extend(submit_same_body(peers, body, |url, bytes| post(url, bytes)));
    out
}

fn outcome_of(url: &str, result: Result<u16, (Option<u16>, String)>) -> SubmitOutcome {
    match result {
        Ok(status) => SubmitOutcome {
            url: url.to_string(),
            ok: true,
            status: Some(status),
            detail: "accepted".to_string(),
        },
        Err((status, detail)) => SubmitOutcome {
            url: url.to_string(),
            ok: false,
            status,
            detail: clip(&detail),
        },
    }
}

fn log_outcome(outcome: &SubmitOutcome) {
    log::info!(
        "Refresh submit node: url={} status={} ok={} detail={}",
        outcome.url,
        outcome
            .status
            .map(|code| code.to_string())
            .unwrap_or_else(|| "-".to_string()),
        outcome.ok,
        outcome.detail
    );
}

/// Sign is the caller's job. The local node is posted and this function returns
/// with that result. The same bytes go to peers on another thread at the same
/// time, including when the local node answers double-spend. Peer replies do
/// not delay the local post, and a local 400 is not posted again.
///
/// 30 Nov 2026: a repeat for the same epoch that cannot gain anything (`p2p_push::repeat_without_gain`)
/// asks our node first and goes no further when it answers double spend.
pub fn broadcast_refresh_json(local_node: &str, tx_id: &str, tx_json: &str) -> Vec<SubmitOutcome> {
    let first_wave = first_wave_for(tx_id);
    let tip = crate::height_watch::current_tip();
    let client = local_client();
    let repeat_of = if first_wave && client.is_some() {
        crate::p2p_push::repeat_without_gain(tx_id, tip)
    } else {
        None
    };
    if first_wave && repeat_of.is_none() {
        crate::p2p_push::note_sent(tx_id, tip);
        // P2P (flag file): our node gets the same bytes by P2P too, first: 29 Nov 2026 a client
        // build before it held the hand-off back by ~24 ms. Usually already handed over by the
        // caller; the datagram was encoded at signing (`push_refresh_now`, once per tx id).
        crate::p2p_push::push_refresh_now(tx_id, tx_json);
    }
    let Some(client) = client else {
        return vec![SubmitOutcome {
            url: local_node.to_string(),
            ok: false,
            status: None,
            detail: "http client could not be built".to_string(),
        }];
    };
    let local = normalize_base(local_node);
    if first_wave && repeat_of.is_none() {
        let body = tx_json.to_string();
        let local_for_peers = local.clone();
        std::thread::spawn(move || fanout_refresh_to_peers(&local_for_peers, &body));
    }
    let outcome = submit_local_refresh(client, &local, tx_json);
    if let Some(last_tip) = repeat_of {
        if outcome.detail.contains("Double spending attempt") {
            log::info!(
                "Refresh repeat kept at our node: double spend there, and it spends every box of our refresh sent at tip {last_tip} and is no smaller, so it cannot displace anything (no P2P, pool nodes or peers): tx={tx_id}"
            );
        } else {
            log::info!("Refresh repeat: our node did not answer double spend, sending as usual: tx={tx_id}");
            crate::p2p_push::note_sent(tx_id, tip);
            crate::p2p_push::push_refresh_now(tx_id, tx_json);
            let body = tx_json.to_string();
            let local_for_peers = local.clone();
            std::thread::spawn(move || fanout_refresh_to_peers(&local_for_peers, &body));
        }
    }
    vec![outcome]
}

/// One client for every refresh POST to the local node, built once (a build costs 10-30 ms).
pub(crate) fn local_client() -> Option<&'static Client> {
    static LOCAL_CLIENT: std::sync::OnceLock<Option<Client>> = std::sync::OnceLock::new();
    LOCAL_CLIENT
        .get_or_init(|| {
            // Races are ~12 min apart: drop idle connections well before the node would, so a
            // race never meets a socket the node already closed (a local connect is ~0.1 ms).
            Client::builder()
                .connect_timeout(Duration::from_secs(1))
                .timeout(LOCAL_SUBMIT_TIMEOUT)
                .pool_idle_timeout(Duration::from_secs(20))
                .build()
                .ok()
        })
        .as_ref()
}

/// One POST to the local node. No peer fanout. The early-refresh retry uses
/// this so a creationHeight rejection does not open another peer wave.
pub(crate) fn submit_local_refresh(client: &Client, local: &str, tx_json: &str) -> SubmitOutcome {
    let local = normalize_base(local);
    let outcome = outcome_of(&local, post_tx(client, &local, tx_json));
    log_outcome(&outcome);
    outcome
}

/// First post goes out immediately. Peers that are still one block behind
/// get the same bytes again, until they catch up or the short wait ends.
/// Each peer retries on its own thread: until 16 Nov 2026 a retry waited for the
/// whole wave, so a dead peer (connect/read timeout up to 1.2 s) held back the
/// next try to a live peer that was one block behind — in the second that decides the race.
fn post_peers_until_height(client: &Client, urls: &[String], tx_json: &str) -> Vec<SubmitOutcome> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = urls
            .iter()
            .map(|url| {
                let client = client.clone();
                let url = url.clone();
                scope.spawn(move || {
                    post_peer_until_height(&url, |base| post_tx(&client, base, tx_json))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle.join().unwrap_or_else(|_| SubmitOutcome {
                    url: "peer".to_string(),
                    ok: false,
                    status: None,
                    detail: "submit thread panicked".to_string(),
                })
            })
            .collect()
    })
}

/// One peer: post, and while the answer is "output height ahead" (peer one block
/// behind) post again after `PEER_PAUSE`, at most `PEER_RETRIES` posts.
fn post_peer_until_height<F>(url: &str, mut post: F) -> SubmitOutcome
where
    F: FnMut(&str) -> Result<u16, (Option<u16>, String)>,
{
    let mut attempt = 0u32;
    let mut script_tries = 0u32;
    loop {
        if attempt > 0 {
            std::thread::sleep(PEER_PAUSE);
        }
        let outcome = outcome_of(url, post(url));
        attempt += 1;
        let script = scripts_fail_on_old_state(&outcome.detail);
        if script {
            script_tries += 1;
        }
        let again = output_height_ahead(&outcome.detail) || (script && script_tries < SCRIPT_RETRIES);
        if outcome.ok || !again || attempt >= PEER_RETRIES {
            return outcome;
        }
    }
}

/// Peer REST posts of the refresh bytes. Runs beside the local post.
/// A peer error does not change the local result. Double-spend is not retried.
fn fanout_refresh_to_peers(local_node: &str, tx_json: &str) {
    let (peer_urls, skipped) = wave_peer_urls(local_node);
    if peer_urls.is_empty() {
        log::info!("Refresh peers: ok=0 fail=0 skipped_dead={skipped}");
        return;
    }
    let Some(client) = peer_client() else {
        log::warn!("Refresh peer client failed");
        return;
    };
    let outcomes = post_peers_until_height(client, &peer_urls, tx_json);
    let ok = outcomes.iter().filter(|row| row.ok).count();
    for outcome in &outcomes {
        log::info!(
            "Refresh peer: url={} status={} ok={} detail={}",
            outcome.url,
            outcome
                .status
                .map(|code| code.to_string())
                .unwrap_or_else(|| "-".to_string()),
            outcome.ok,
            outcome.detail
        );
    }
    log::info!(
        "Refresh peers: ok={} fail={} skipped_dead={skipped}",
        ok,
        outcomes.len().saturating_sub(ok)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_is_still_in_flight_and_a_real_reject_is_not() {
        assert!(submit_in_flight(
            "error sending request for url (http://10.0.0.3:9053/transactions): operation timed out"
        ));
        assert!(submit_in_flight("submit still in flight, not posting again"));
        assert!(!submit_in_flight(
            "Malformed transaction: Transaction outputs should have creationHeight not exceeding block height"
        ));
        assert!(!submit_in_flight("Double spending attempt"));
        assert!(tx_already_pooled(
            "Pool can not accept transaction abc, it is already in the mempool"
        ));
        assert!(tx_already_pooled("already in mempool"));
        assert!(!tx_already_pooled("Double spending attempt"));
        assert!(!tx_already_pooled("the mempool is full"));
        assert!(inputs_still_missing("not all utxos in place yet"));
        assert!(inputs_still_missing(
            "Every input of the transaction should be in UTXO. abc"
        ));
        assert!(!inputs_still_missing("Double spending attempt"));
    }

    #[test]
    fn one_body_is_posted_to_every_url_when_one_node_fails() {
        let urls = refresh_submit_urls(
            "http://127.0.0.1:9053",
            [
                "https://node-a.example.org",
                "https://node-a.example.org/",
                "http://node-c.example.org:9053",
                "not-a-url",
            ],
        );
        assert_eq!(
            urls,
            vec![
                "http://127.0.0.1:9053".to_string(),
                "https://node-a.example.org".to_string(),
                "http://node-c.example.org:9053".to_string(),
            ]
        );
        let body = r#"{"inputs":[],"dataInputs":[],"outputs":[]}"#;
        let mut posts = Vec::new();
        let outcomes = submit_same_body(&urls, body, |url, bytes| {
            assert_eq!(bytes, body);
            posts.push(url.to_string());
            if url.contains("node-a") {
                Err((Some(500), "down".to_string()))
            } else {
                Ok(200)
            }
        });
        assert_eq!(posts, urls);
        assert_eq!(outcomes.len(), 3);
        assert_eq!(outcomes.iter().filter(|row| row.ok).count(), 2);
        assert!(!outcomes[1].ok);
        assert_eq!(outcomes[1].status, Some(500));
    }

    #[test]
    fn a_peer_one_block_behind_is_retried_and_a_double_spend_is_not() {
        assert!(output_height_ahead(
            "Transaction outputs should have creationHeight not exceeding block height"
        ));
        assert!(!output_height_ahead("Double spending attempt"));
        assert!(!output_height_ahead("accepted"));
        // 29 Nov 2026, block 1927225: what a node on state L−2 answers to an L−1 born refresh.
        assert!(scripts_fail_on_old_state(
            "Malformed transaction: Scripts of all transaction inputs should pass verification. ed41"
        ));
        assert!(!scripts_fail_on_old_state("Double spending attempt"));
    }

    #[test]
    fn dead_peers_stay_out_of_the_wave_until_they_answer() {
        let urls = vec!["https://a".to_string(), "https://b".to_string(), "https://c".to_string()];
        let mut fails = BTreeMap::new();
        fails.insert("https://a".to_string(), 1);
        fails.insert("https://b".to_string(), PEER_DEAD_AFTER);
        assert_eq!(alive_urls(&urls, &fails), vec!["https://a".to_string(), "https://c".to_string()]);
        fails.insert("https://b".to_string(), 0);
        assert_eq!(alive_urls(&urls, &fails).len(), 3);
    }

    #[test]
    fn one_peer_wave_per_signed_tx() {
        assert!(first_wave_for("tx-a"));
        assert!(!first_wave_for("tx-a"), "same bytes again: local only");
        assert!(first_wave_for("tx-b"));
        assert!(first_wave_for("tx-a"), "new bytes after another tx open a wave again");
        assert!(first_wave_for(""), "no id: keep the old behaviour");
    }

    #[test]
    fn peer_rest_urls_skip_null_and_keep_advertised_hosts() {
        let body = r#"[
            {"address":"/1.2.3.4:9030","name":"a","restApiUrl":null},
            {"address":"/5.6.7.8:9030","name":"b","restApiUrl":"https://node-a.example.org"},
            {"address":"/9.9.9.9:9030","name":"c","restApiUrl":"https://node-b.example.org"}
        ]"#;
        let urls = parse_peer_rest_urls(body);
        assert_eq!(
            urls,
            vec![
                "https://node-a.example.org".to_string(),
                "https://node-b.example.org".to_string(),
            ]
        );
        let targets = refresh_submit_urls("http://127.0.0.1:9053/", urls);
        assert_eq!(targets[0], "http://127.0.0.1:9053");
        assert_eq!(targets.len(), 3);
    }

    #[test]
    fn local_node_is_posted_before_any_peer() {
        let urls = refresh_submit_urls(
            "http://127.0.0.1:9053",
            ["https://node-a.example.org", "https://node-b.example.org"],
        );
        let (local, peers) = local_then_peer_urls(&urls, "http://127.0.0.1:9053/");
        assert_eq!(local, "http://127.0.0.1:9053");
        assert_eq!(peers.len(), 2);
        assert!(!peers.iter().any(|url| url == &local));
        let body = r#"{"inputs":[]}"#;
        let mut order = Vec::new();
        let outcomes = submit_local_then_peers(&local, &peers, body, |url, bytes| {
            assert_eq!(bytes, body);
            order.push(url.to_string());
            if url.contains("node-a") {
                Err((Some(500), "down".to_string()))
            } else {
                Ok(200)
            }
        });
        assert_eq!(order[0], local);
        assert_eq!(order.len(), 3);
        assert!(outcomes[0].ok);
        assert_eq!(outcomes.iter().filter(|row| !row.ok).count(), 1);
    }

    #[test]
    fn peer_retries_on_its_own_until_height_catches_up() {
        let mut calls = 0;
        let outcome = post_peer_until_height("http://peer", |_| {
            calls += 1;
            if calls < 3 {
                Err((Some(400), "bad creationHeight".to_string()))
            } else {
                Ok(200)
            }
        });
        assert!(outcome.ok);
        assert_eq!(calls, 3);
    }

    #[test]
    fn peer_double_spend_is_not_retried() {
        let mut calls = 0;
        let outcome = post_peer_until_height("http://peer", |_| {
            calls += 1;
            Err((Some(400), "Double spending attempt".to_string()))
        });
        assert!(!outcome.ok);
        assert_eq!(calls, 1);
    }

    #[test]
    fn peer_script_failure_is_retried_a_few_times_only() {
        let mut calls = 0;
        let outcome = post_peer_until_height("http://peer", |_| {
            calls += 1;
            Err((Some(400), "Malformed transaction: Scripts of all transaction inputs should pass verification".to_string()))
        });
        assert!(!outcome.ok);
        assert_eq!(calls, SCRIPT_RETRIES);
        let mut calls = 0;
        let outcome = post_peer_until_height("http://peer", |_| {
            calls += 1;
            if calls < 3 {
                Err((Some(400), "Scripts of all transaction inputs should pass verification".to_string()))
            } else {
                Ok(200)
            }
        });
        assert!(outcome.ok);
        assert_eq!(calls, 3);
    }

    #[test]
    fn peer_height_retries_stop_at_the_limit() {
        let mut calls = 0;
        let outcome = post_peer_until_height("http://peer", |_| {
            calls += 1;
            Err((Some(400), "bad creationHeight".to_string()))
        });
        assert!(!outcome.ok);
        assert_eq!(calls, PEER_RETRIES);
    }
}
