//! Unsigned refresh built on the block before it can be submitted.
//! The loop that sees L−1 only signs and posts this tx.

use std::collections::HashSet;
use std::sync::Mutex;

use crate::actions::RefreshAction;
use crate::box_kind::PostedOracleBox;
use crate::oracle_types::EpochCounter;

struct Prepared {
    pool_creation: u64,
    /// Tip at which this tx may be signed. Inclusion is this tip + 1.
    sign_at_tip: u64,
    action: RefreshAction,
    /// Every posted box the build saw (before the deviation filter) and which of them were
    /// still only in the mempool on L−2. Block L−1 decides which of those are real.
    candidates: Vec<PostedOracleBox>,
    mempool_ids: Vec<String>,
    /// Set once the set was checked against block `sign_at_tip`.
    aligned: bool,
    /// Signed on L−2 for inclusion L, before that header exists.
    early_json: Option<(String, String)>,
    /// Signed bytes for `sign_at_tip`. Reused until the tip changes.
    signed_json: Option<(String, String)>,
    /// The pool epoch and the oldest creation height a price may have (exclusive): what the
    /// guess watch needs to tell this epoch's prices in the mempool.
    epoch: EpochCounter,
    min_start_height: u32,
    /// Set by the guess watch: the mempool has prices this guess did not see.
    stale: bool,
    /// The first signed guess for this sign tip, kept when the guess watch prepared again.
    alt: Option<Variant>,
    /// 3 Dec 2026: prepared after the first wave of this epoch, for the block after one that came
    /// without a refresh. Sent only after the block check (`main::realign_prepared`), never
    /// before it, and only with what the chain holds (no variant B).
    next_wave: bool,
}

/// 29 Nov 2026: the guess watch twice added a price that reached the mempool late, block L−1
/// did not carry it (1 927 371, 1 927 389), and the refresh was rebuilt after the block (~85 ms)
/// and lost. The earlier guess would have matched. Both stay signed; the block picks.
struct Variant {
    action: RefreshAction,
    candidates: Vec<PostedOracleBox>,
    mempool_ids: Vec<String>,
    early_json: (String, String),
}

/// What the guess watch compares with the mempool.
pub(crate) struct WatchView {
    pub sign_at: u64,
    pub epoch: EpochCounter,
    pub min_start_height: u32,
    pub candidate_ids: HashSet<String>,
    pub mempool_ids: HashSet<String>,
}

static PREPARED: Mutex<Option<Prepared>> = Mutex::new(None);

pub(crate) fn store(
    pool_creation: u64,
    sign_at_tip: u64,
    action: RefreshAction,
    candidates: Vec<PostedOracleBox>,
    mempool_ids: Vec<String>,
    epoch: EpochCounter,
    min_start_height: u32,
    next_wave: bool,
) {
    let inputs = action.transaction_context.spending_tx.inputs.len();
    log::info!(
        "Refresh prepared: pool={pool_creation} sign_at_tip={sign_at_tip} inclusion={} inputs={inputs} mempool_prices={}{}",
        sign_at_tip.saturating_add(1),
        mempool_ids.len(),
        if next_wave { " wave=next" } else { "" }
    );
    let mut slot = PREPARED.lock().unwrap();
    // A guess prepared again for the same tip keeps the first signed one as its variant.
    let alt = match slot.take() {
        Some(old)
            if old.pool_creation == pool_creation
                && old.sign_at_tip == sign_at_tip
                && !old.aligned =>
        {
            match (old.alt, old.early_json) {
                (Some(first), _) => Some(first),
                (None, Some(early_json)) => Some(Variant {
                    action: old.action,
                    candidates: old.candidates,
                    mempool_ids: old.mempool_ids,
                    early_json,
                }),
                (None, None) => None,
            }
        }
        _ => None,
    };
    *slot = Some(Prepared {
        pool_creation,
        sign_at_tip,
        action,
        candidates,
        mempool_ids,
        aligned: false,
        early_json: None,
        signed_json: None::<(String, String)>,
        epoch,
        min_start_height,
        stale: false,
        alt,
        next_wave,
    });
}

/// True when the guess for `sign_at` is a next-wave one (see `Prepared::next_wave`).
pub(crate) fn next_wave(sign_at: u64) -> bool {
    PREPARED
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|p| p.sign_at_tip == sign_at && p.next_wave)
}

/// Inputs of the guess for `sign_at` (and of its earlier variant) that are not prices: the pool
/// box, the refresh box, a wallet box. If a block spent one of them, the guess can never be valid.
pub(crate) fn non_price_inputs(sign_at: u64) -> Vec<String> {
    let slot = PREPARED.lock().unwrap();
    let Some(prepared) = slot.as_ref() else {
        return Vec::new();
    };
    if prepared.sign_at_tip != sign_at {
        return Vec::new();
    }
    let mut out = inputs_not_prices(&prepared.action, &prepared.candidates);
    if let Some(alt) = prepared.alt.as_ref() {
        for id in inputs_not_prices(&alt.action, &alt.candidates) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

fn inputs_not_prices(action: &RefreshAction, candidates: &[PostedOracleBox]) -> Vec<String> {
    let inputs: Vec<String> = action
        .transaction_context
        .spending_tx
        .inputs
        .iter()
        .map(|input| input.box_id.to_string())
        .collect();
    let prices: Vec<String> = candidates
        .iter()
        .map(|b| b.get_box().box_id().to_string())
        .collect();
    ids_not_in(&inputs, &prices)
}

/// `ids` without the ones in `prices`, order kept.
pub(crate) fn ids_not_in(ids: &[String], prices: &[String]) -> Vec<String> {
    let prices: HashSet<&str> = prices.iter().map(String::as_str).collect();
    ids.iter()
        .filter(|id| !prices.contains(id.as_str()))
        .cloned()
        .collect()
}

/// The first of `fixed` that `spent` (inputs of a block) contains.
pub(crate) fn first_spent<'a>(fixed: &'a [String], spent: &[String]) -> Option<&'a String> {
    let spent: HashSet<&str> = spent.iter().map(String::as_str).collect();
    fixed.iter().find(|id| spent.contains(id.as_str()))
}

/// Candidates and mempool ids of the earlier variant, while the guess is not yet checked.
pub(crate) fn alt_view(sign_at: u64) -> Option<(Vec<PostedOracleBox>, Vec<String>)> {
    let slot = PREPARED.lock().unwrap();
    let prepared = slot.as_ref()?;
    if prepared.sign_at_tip != sign_at || prepared.aligned {
        return None;
    }
    let alt = prepared.alt.as_ref()?;
    Some((alt.candidates.clone(), alt.mempool_ids.clone()))
}

/// Block L−1 matches the earlier variant: it becomes the checked guess. Returns its signed
/// bytes `(tx id, json)`.
pub(crate) fn promote_alt(sign_at: u64) -> Option<(String, String)> {
    let mut slot = PREPARED.lock().unwrap();
    let prepared = slot.as_mut()?;
    if prepared.sign_at_tip != sign_at || prepared.aligned {
        return None;
    }
    let alt = prepared.alt.take()?;
    prepared.action = alt.action;
    prepared.candidates = alt.candidates;
    prepared.mempool_ids = alt.mempool_ids;
    prepared.aligned = true;
    prepared.early_json = Some(alt.early_json.clone());
    prepared.signed_json = None;
    Some(alt.early_json)
}

/// The guess while the tip is still L−2 (`tip` + 1 is its sign tip) and not yet checked
/// against a block or already marked out of date.
pub(crate) fn watch_view(tip: u64) -> Option<WatchView> {
    let slot = PREPARED.lock().unwrap();
    let prepared = slot.as_ref()?;
    if prepared.sign_at_tip != tip.saturating_add(1) || prepared.aligned || prepared.stale {
        return None;
    }
    Some(WatchView {
        sign_at: prepared.sign_at_tip,
        epoch: prepared.epoch,
        min_start_height: prepared.min_start_height,
        candidate_ids: prepared
            .candidates
            .iter()
            .map(|b| b.get_box().box_id().to_string())
            .collect(),
        mempool_ids: prepared.mempool_ids.iter().cloned().collect(),
    })
}

/// Mark the guess for `sign_at` out of date, only while the tip is still L−2. Checked under
/// the same lock the block check takes, so a guess already checked against block L−1 is never
/// touched. True when the mark was set.
pub(crate) fn flag_stale(sign_at: u64, tip: u64) -> bool {
    let mut slot = PREPARED.lock().unwrap();
    let Some(prepared) = slot.as_mut() else {
        return false;
    };
    let still_l2 = crate::height_watch::current_tip() == Some(tip);
    if prepared.sign_at_tip != sign_at || prepared.aligned || !still_l2 {
        return false;
    }
    prepared.stale = true;
    true
}

/// Take the out-of-date mark of the guess waiting at L−2. True once per mark.
pub(crate) fn take_stale(tip: u64) -> bool {
    let mut slot = PREPARED.lock().unwrap();
    let Some(prepared) = slot.as_mut() else {
        return false;
    };
    if prepared.sign_at_tip != tip.saturating_add(1) || prepared.aligned || !prepared.stale {
        return false;
    }
    prepared.stale = false;
    true
}

/// Candidates and mempool ids for the block check, once per prepared tx.
pub(crate) fn unaligned(sign_at: u64) -> Option<(Vec<PostedOracleBox>, Vec<String>)> {
    let slot = PREPARED.lock().unwrap();
    let prepared = slot.as_ref()?;
    if prepared.sign_at_tip != sign_at || prepared.aligned {
        return None;
    }
    Some((prepared.candidates.clone(), prepared.mempool_ids.clone()))
}

/// The block agreed with the prepared set: keep the signed bytes.
pub(crate) fn mark_aligned(sign_at: u64) {
    let mut slot = PREPARED.lock().unwrap();
    if let Some(prepared) = slot.as_mut() {
        if prepared.sign_at_tip == sign_at {
            prepared.aligned = true;
        }
    }
}

/// The block disagreed: the rebuilt tx and its signed bytes replace the guess.
/// Later tries at this tip post these same bytes (a new signature would be a new id).
pub(crate) fn replace_aligned(sign_at: u64, action: RefreshAction, tx_id: String, json: String) {
    let mut slot = PREPARED.lock().unwrap();
    if let Some(prepared) = slot.as_mut() {
        if prepared.sign_at_tip == sign_at {
            prepared.action = action;
            prepared.mempool_ids.clear();
            prepared.aligned = true;
            prepared.early_json = Some((tx_id, json));
            prepared.signed_json = None;
        }
    }
}

pub(crate) fn ready(pool_creation: u64) -> bool {
    PREPARED
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|p| p.pool_creation == pool_creation)
}

/// Drop a tx built for a pool box that is no longer current.
pub(crate) fn clear_other_pool(pool_creation: u64) {
    let mut slot = PREPARED.lock().unwrap();
    if slot
        .as_ref()
        .is_some_and(|p| p.pool_creation != pool_creation)
    {
        *slot = None;
    }
}

/// True while the chain is still the block before `sign_at_tip`.
pub(crate) fn waiting(tip: u64) -> bool {
    PREPARED
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|p| p.sign_at_tip == tip.saturating_add(1))
}

pub(crate) fn awaiting_sign(tip: u64) -> bool {
    PREPARED
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|p| p.sign_at_tip == tip)
}

pub(crate) fn cloned_for_sign(tip: u64) -> Option<RefreshAction> {
    let slot = PREPARED.lock().unwrap();
    let prepared = slot.as_ref()?;
    if prepared.sign_at_tip != tip {
        return None;
    }
    Some(RefreshAction {
        transaction_context: prepared.action.transaction_context.clone(),
    })
}

pub(crate) fn clear() {
    *PREPARED.lock().unwrap() = None;
}

pub(crate) fn has_signed(tip: u64) -> bool {
    PREPARED.lock().unwrap().as_ref().is_some_and(|p| {
        p.sign_at_tip == tip && p.signed_json.is_some()
    })
}

/// `(tx id, json)` for this tip, if this header was already signed.
pub(crate) fn signed_json(tip: u64) -> Option<(String, String)> {
    let slot = PREPARED.lock().unwrap();
    let prepared = slot.as_ref()?;
    if prepared.sign_at_tip != tip {
        return None;
    }
    prepared.signed_json.clone()
}

/// Unsigned tx while the tip is still L−2 and the early signature is missing.
pub(crate) fn unsigned_for_early(tip: u64) -> Option<(u64, RefreshAction)> {
    let slot = PREPARED.lock().unwrap();
    let prepared = slot.as_ref()?;
    if prepared.sign_at_tip != tip.saturating_add(1) || prepared.early_json.is_some() {
        return None;
    }
    Some((
        prepared.sign_at_tip,
        RefreshAction {
            transaction_context: prepared.action.transaction_context.clone(),
        },
    ))
}

pub(crate) fn early_json(sign_at: u64) -> Option<(String, String)> {
    let slot = PREPARED.lock().unwrap();
    let prepared = slot.as_ref()?;
    if prepared.sign_at_tip != sign_at {
        return None;
    }
    prepared.early_json.clone()
}

pub(crate) fn remember_early(sign_at: u64, tx_id: String, json: String) {
    let mut slot = PREPARED.lock().unwrap();
    let Some(prepared) = slot.as_mut() else {
        return;
    };
    if prepared.sign_at_tip == sign_at {
        prepared.early_json = Some((tx_id, json));
    }
}

pub(crate) fn clear_early(sign_at: u64) {
    let mut slot = PREPARED.lock().unwrap();
    let Some(prepared) = slot.as_mut() else {
        return;
    };
    if prepared.sign_at_tip == sign_at {
        prepared.early_json = None;
    }
}

pub(crate) fn remember_signed(tip: u64, tx_id: String, json: String) {
    let mut slot = PREPARED.lock().unwrap();
    let Some(prepared) = slot.as_mut() else {
        return;
    };
    if prepared.sign_at_tip == tip {
        prepared.signed_json = Some((tx_id, json));
    }
}

/// What a collector who builds after block L−1 sees, given what we guessed on L−2.
/// - a confirmed candidate stays unless block L−1 spent it;
/// - a candidate that was only in the mempool stays only if block L−1 created it;
/// - a price box created by block L−1 that we did not have is added (`output_usable`:
///   it is a posted box of this pool, this epoch, young enough).
/// Returns indices into `candidate_ids` to keep and into `output_ids` to add.
pub(crate) fn plan_alignment(
    candidate_ids: &[String],
    mempool_ids: &[String],
    output_ids: &[String],
    output_usable: &[bool],
    spent_ids: &[String],
) -> (Vec<usize>, Vec<usize>) {
    use std::collections::HashSet;
    let outputs: HashSet<&str> = output_ids.iter().map(String::as_str).collect();
    let spent: HashSet<&str> = spent_ids.iter().map(String::as_str).collect();
    let mempool: HashSet<&str> = mempool_ids.iter().map(String::as_str).collect();
    let keep: Vec<usize> = candidate_ids
        .iter()
        .enumerate()
        .filter(|(_, id)| {
            let id = id.as_str();
            !spent.contains(id) && (!mempool.contains(id) || outputs.contains(id))
        })
        .map(|(i, _)| i)
        .collect();
    let have: HashSet<&str> = candidate_ids.iter().map(String::as_str).collect();
    let add: Vec<usize> = output_ids
        .iter()
        .enumerate()
        .filter(|(i, id)| {
            output_usable.get(*i).copied().unwrap_or(false)
                && !have.contains(id.as_str())
                && !spent.contains(id.as_str())
        })
        .map(|(i, _)| i)
        .collect();
    (keep, add)
}

#[cfg(test)]
mod tests {
    use super::{first_spent, ids_not_in, plan_alignment};

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn non_price_inputs_are_the_pool_refresh_and_wallet_boxes() {
        let fixed = ids_not_in(&s(&["pool", "refresh", "p1", "p2", "wallet"]), &s(&["p1", "p2", "p3"]));
        assert_eq!(fixed, s(&["pool", "refresh", "wallet"]));
    }

    #[test]
    fn a_block_that_spent_the_pool_box_is_seen() {
        let fixed = s(&["pool", "refresh"]);
        assert_eq!(first_spent(&fixed, &s(&["x", "pool", "p1"])), Some(&"pool".to_string()));
        assert_eq!(first_spent(&fixed, &s(&["p1", "p2"])), None);
        assert_eq!(first_spent(&fixed, &s(&[])), None);
    }

    #[test]
    fn mempool_price_that_missed_the_block_is_dropped() {
        // a, b confirmed before; m1 made it into L−1, m2 did not.
        let (keep, add) = plan_alignment(
            &s(&["a", "b", "m1", "m2"]),
            &s(&["m1", "m2"]),
            &s(&["m1", "x"]),
            &[true, false],
            &s(&[]),
        );
        assert_eq!(keep, vec![0, 1, 2]);
        assert!(add.is_empty());
    }

    #[test]
    fn price_confirmed_in_the_block_but_unseen_on_l2_is_added() {
        let (keep, add) = plan_alignment(
            &s(&["a", "b"]),
            &s(&[]),
            &s(&["n1", "junk", "n2"]),
            &[true, false, true],
            &s(&[]),
        );
        assert_eq!(keep, vec![0, 1]);
        assert_eq!(add, vec![0, 2]);
    }

    #[test]
    fn confirmed_price_spent_in_the_block_is_dropped_and_its_repost_added() {
        let (keep, add) = plan_alignment(
            &s(&["a", "b"]),
            &s(&[]),
            &s(&["b2"]),
            &[true],
            &s(&["b"]),
        );
        assert_eq!(keep, vec![0]);
        assert_eq!(add, vec![0]);
    }

    #[test]
    fn nothing_changes_when_every_guess_landed() {
        let (keep, add) = plan_alignment(
            &s(&["a", "m1"]),
            &s(&["m1"]),
            &s(&["m1"]),
            &[true],
            &s(&[]),
        );
        assert_eq!(keep, vec![0, 1]);
        assert!(add.is_empty());
    }
}
