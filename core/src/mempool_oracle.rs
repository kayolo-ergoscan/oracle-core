//! Price (oracle) boxes waiting in the local node's mempool, read by the oracle token.
//! One small GET to `/transactions/unconfirmed/outputs/byTokenId/{oracle token}`: about 14 KB,
//! not the whole mempool.
//!
//! Two users (29 Nov 2026):
//! - the guess watch: while the tip is L−2, a price that reaches the mempool after the refresh
//!   was prepared makes the guess out of date. Block 1 927 359 brought such a price (it reached
//!   our mempool 2 min after the prepare); the refresh was rebuilt after the block, 87 ms, and
//!   lost by 6 ms in the node's queue. Now it is rebuilt before the block;
//! - after a restart the datapoint our previous run posted can still be in the mempool. The new
//!   run did not know it and built a second datapoint every pass (a double spend of our own tx)
//!   until the next block: 142 times on 29 Nov 13:12–13:21.

use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Duration;

use ergo_lib::ergotree_ir::chain::ergo_box::ErgoBox;
use reqwest::blocking::Client;

use crate::box_kind::OracleBoxWrapper;
use crate::box_kind::PostedOracleBox;
use crate::oracle_config::ORACLE_CONFIG;
use crate::pool_config::POOL_CONFIG;
use crate::spec_token::TokenIdKind;

pub(crate) struct MempoolPrice {
    /// The unconfirmed tx that creates this box.
    pub tx_id: String,
    pub posted: PostedOracleBox,
}

fn client() -> Option<&'static Client> {
    static CLIENT: OnceLock<Option<Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .connect_timeout(Duration::from_millis(300))
                .timeout(Duration::from_millis(800))
                .pool_idle_timeout(Duration::from_secs(20))
                .build()
                .ok()
        })
        .as_ref()
}

/// Posted price boxes of this pool in the local mempool. `None` when the node could not be
/// read (the caller keeps what it had); `Some(empty)` when none are waiting.
pub(crate) fn mempool_prices() -> Option<Vec<MempoolPrice>> {
    let token: String = POOL_CONFIG.token_ids.oracle_token_id.token_id().into();
    let url = format!(
        "{}/transactions/unconfirmed/outputs/byTokenId/{token}",
        ORACLE_CONFIG.node_url.as_str().trim_end_matches('/')
    );
    let resp = client()?.get(url).send().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let rows: Vec<serde_json::Value> = serde_json::from_str(&resp.text().ok()?).ok()?;
    Some(parse_rows(rows))
}

fn parse_rows(rows: Vec<serde_json::Value>) -> Vec<MempoolPrice> {
    let wrapper_inputs = &POOL_CONFIG.oracle_box_wrapper_inputs;
    let mut out = Vec::new();
    for row in rows {
        let Some(tx_id) = row["transactionId"].as_str().map(str::to_string) else {
            continue;
        };
        let Ok(ergo_box) = serde_json::from_value::<ErgoBox>(row) else {
            continue;
        };
        if let Ok(OracleBoxWrapper::Posted(posted)) = OracleBoxWrapper::new(ergo_box, wrapper_inputs)
        {
            out.push(MempoolPrice { tx_id, posted });
        }
    }
    out
}

/// The unconfirmed tx that posts a price for our own seat, if there is one. That tx spends our
/// current oracle box, so any datapoint built now would be a double spend of it.
pub(crate) fn own_price_waiting() -> Option<String> {
    let my_pk = ORACLE_CONFIG.oracle_address_p2pk().ok()?;
    mempool_prices()?
        .into_iter()
        .find(|p| p.posted.public_key() == *my_pk.h)
        .map(|p| p.tx_id)
}

/// How often the guess watch reads the mempool while the tip is L−2.
const GUESS_WATCH_EVERY: Duration = Duration::from_millis(300);

/// The mempool set that last made the guess out of date, per sign tip. A set the rebuild
/// could not take in (for example a box the build's own mempool read does not reach) must not
/// start a rebuild on every pass.
static LAST_FLAGGED: Mutex<Option<(u64, Vec<String>)>> = Mutex::new(None);

/// What the prepared guess is missing, given the price ids in the mempool now.
/// `new`: ids in the mempool the guess did not see; `gone`: mempool ids the guess took that
/// are no longer there.
pub(crate) fn guess_drift(
    seen: &[String],
    candidate_ids: &HashSet<String>,
    mempool_ids: &HashSet<String>,
) -> (usize, usize) {
    let seen_set: HashSet<&str> = seen.iter().map(String::as_str).collect();
    let new = seen.iter().filter(|id| !candidate_ids.contains(*id)).count();
    let gone = mempool_ids
        .iter()
        .filter(|id| !seen_set.contains(id.as_str()))
        .count();
    (new, gone)
}

pub(crate) fn spawn_guess_watch() {
    let spawned = std::thread::Builder::new()
        .name("guess-watch".to_string())
        .spawn(|| loop {
            std::thread::sleep(GUESS_WATCH_EVERY);
            guess_watch_once();
        });
    if let Err(err) = spawned {
        log::warn!("Refresh guess watch not started: {err}");
    }
}

fn guess_watch_once() {
    let Some(tip) = crate::height_watch::current_tip() else {
        return;
    };
    let Some(view) = crate::prepared_refresh::watch_view(tip) else {
        return;
    };
    let Some(prices) = mempool_prices() else {
        return;
    };
    let mut seen: Vec<String> = prices
        .iter()
        .filter(|p| {
            p.posted.epoch_counter() == view.epoch
                && p.posted.get_box().creation_height > view.min_start_height
        })
        .map(|p| p.posted.get_box().box_id().to_string())
        .collect();
    seen.sort();
    seen.dedup();
    let (new, gone) = guess_drift(&seen, &view.candidate_ids, &view.mempool_ids);
    if new == 0 && gone == 0 {
        return;
    }
    {
        let mut last = LAST_FLAGGED.lock().unwrap();
        if last
            .as_ref()
            .is_some_and(|(sign_at, ids)| *sign_at == view.sign_at && *ids == seen)
        {
            return;
        }
        *last = Some((view.sign_at, seen));
    }
    if crate::prepared_refresh::flag_stale(view.sign_at, tip) {
        log::info!(
            "Refresh guess out of date at tip {tip}: mempool has {new} new prices, {gone} gone; preparing again"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::guess_drift;
    use std::collections::HashSet;

    fn set(v: &[&str]) -> HashSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    fn vec(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_price_that_came_after_the_prepare_is_new() {
        // block 1927359: 9 mempool prices at the prepare, a 10th arrived 2 min later
        let (new, gone) = guess_drift(&vec(&["m1", "m2", "late"]), &set(&["c1", "m1", "m2"]), &set(&["m1", "m2"]));
        assert_eq!((new, gone), (1, 0));
    }

    #[test]
    fn a_price_that_left_the_mempool_is_gone() {
        let (new, gone) = guess_drift(&vec(&["m1"]), &set(&["c1", "m1", "m2"]), &set(&["m1", "m2"]));
        assert_eq!((new, gone), (0, 1));
    }

    #[test]
    fn nothing_to_do_when_the_guess_saw_everything() {
        let (new, gone) = guess_drift(&vec(&["m1", "m2"]), &set(&["c1", "m1", "m2"]), &set(&["m1", "m2"]));
        assert_eq!((new, gone), (0, 0));
    }

    #[test]
    fn a_confirmed_candidate_is_not_expected_in_the_mempool() {
        let (new, gone) = guess_drift(&vec(&[]), &set(&["c1", "c2"]), &set(&[]));
        assert_eq!((new, gone), (0, 0));
    }
}
