use crate::oracle_state::LiveEpochState;
use crate::oracle_state::LocalDatapointState::Collected;
use crate::oracle_state::LocalDatapointState::Posted;
use crate::oracle_types::BlockHeight;
use crate::oracle_types::EpochLength;
use crate::pool_commands::PoolCommand;

pub struct EpochState {
    epoch_start_height: u64,
}

/// Enum for the state that the oracle pool is currently in
#[derive(Debug, Clone)]
pub enum PoolState {
    NeedsBootstrap,
    LiveEpoch(LiveEpochState),
}

/// From the midpoint on, post on every tip until a box exists.
/// USD epoch 6 starts at delta 3. GOLD 30 at delta 15.
/// 29 Nov 2026: one block earlier than stock (`>` → `>=`). At delta 4 our price was often mined
/// two blocks later, i.e. in the refresh block itself (9 of 160 USD epochs missed). A box born at
/// pool + 3 stays valid up to inclusion pool + 9 (creation >= HEIGHT − 6); later refreshes are rare.
/// The loop, not this predicate, refuses exchanges on L−2 and L−1.
pub(crate) fn datapoint_due(blocks_since_pool_creation: u64, epoch_length: u64) -> bool {
    if epoch_length == 0 {
        return false;
    }
    blocks_since_pool_creation >= epoch_length / 2
}

fn epoch_len_u64(epoch_length: EpochLength) -> u64 {
    u64::try_from(epoch_length.0).unwrap_or(0)
}

fn blocks_since_pool(current_height: BlockHeight, pool_height: BlockHeight) -> u64 {
    u64::from(current_height.0.saturating_sub(pool_height.0))
}

/// First block whose HEIGHT may spend this pool box.
/// L = pool_creation + epoch_length + 1.
pub(crate) fn first_legal_refresh_height(pool_creation: u64, epoch_length: u64) -> Option<u64> {
    if epoch_length == 0 {
        return None;
    }
    pool_creation.checked_add(epoch_length)?.checked_add(1)
}

/// How long to wait before reading the height again.
/// One block before the first legal tip (`tip == L-2`) we poll every 200ms,
/// so the L−1 submit is not stuck behind a 1s sleep. Other ticks stay at 1s.
pub(crate) fn refresh_watch_pause_ms(pool_creation: u64, tip: u64, epoch_length: u64) -> u64 {
    let Some(first_legal) = first_legal_refresh_height(pool_creation, epoch_length) else {
        return 1_000;
    };
    if tip == first_legal.saturating_sub(2) {
        200
    } else {
        1_000
    }
}

/// Tip is the watch block (`L−2`) or any later tip.
/// A price tx already in the mempool must not be fetched from exchanges again here.
pub(crate) fn price_hold_window(pool_creation: u64, tip: u64, epoch_length: u64) -> bool {
    match first_legal_refresh_height(pool_creation, epoch_length) {
        Some(first_legal) => tip >= first_legal.saturating_sub(2),
        None => false,
    }
}

/// Fast poll only while the next block can still be the first legal one.
/// `tip == L−2` or `tip == L−1`. Later tips already missed that block.
pub(crate) fn price_hold_fast(pool_creation: u64, tip: u64, epoch_length: u64) -> bool {
    let Some(first_legal) = first_legal_refresh_height(pool_creation, epoch_length) else {
        return false;
    };
    tip == first_legal.saturating_sub(2) || tip == first_legal.saturating_sub(1)
}

/// The pool box has not moved two blocks after its first legal refresh height `L`: this epoch's
/// refresh race is over (a won or lost refresh would have moved the box) and the pool waits for
/// more prices: fewer than `min_data_points` of them agree.
pub(crate) fn pool_stands(pool_creation: u64, tip: u64, epoch_length: u64) -> bool {
    match first_legal_refresh_height(pool_creation, epoch_length) {
        Some(legal) => tip >= legal.saturating_add(2),
        None => false,
    }
}

/// A new price signed at `L−1` is born in block `L` and cannot be spent there.
/// Only that tip. A later tip already missed the refresh: the stale box has to
/// be posted again. `tip >= L−1` stays true for every block while the pool box
/// does not move, and that is what kept gold silent after 1897324.
pub(crate) fn price_post_too_late(pool_creation: u64, tip: u64, epoch_length: u64) -> bool {
    match first_legal_refresh_height(pool_creation, epoch_length) {
        Some(legal) => tip == legal.saturating_sub(1),
        None => false,
    }
}

/// Skip the exchange fetch when the price tx is still unconfirmed in the hold window.
/// Refresh itself is never skipped. A dropped mempool tx (`tx_in_mempool` false) publishes again.
pub(crate) fn skip_inflight_price(cmd: &PoolCommand, in_window: bool, tx_in_mempool: bool) -> bool {
    if !in_window || !tx_in_mempool {
        return false;
    }
    match cmd {
        PoolCommand::Refresh => false,
        PoolCommand::PublishFirstDataPoint => true,
        PoolCommand::PublishSubsequentDataPoint { .. } => true,
    }
}

/// Refresh command may be built at this tip.
/// Contract at inclusion height (tip + 1): pool_creation < HEIGHT - EL,
/// i.e. tip >= L - 1, and also every later tip.
/// Stock was `pool_creation < tip - EL` (tip >= L), which can never be mined into block L.
pub(crate) fn refresh_due_at_tip(pool_creation: u64, tip: u64, epoch_length: u64) -> bool {
    if epoch_length == 0 {
        return false;
    }
    let inclusion = match tip.checked_add(1) {
        Some(h) => h,
        None => return false,
    };
    match inclusion.checked_sub(epoch_length) {
        Some(threshold) => pool_creation < threshold,
        None => false,
    }
}

/// Own datapoint is still an input of a tx mined at `inclusion`.
/// Contract: creation >= HEIGHT - EL. Fail closed if we would be filtered out.
pub(crate) fn datapoint_valid_at_inclusion(
    datapoint_creation: u64,
    inclusion: u64,
    epoch_length: u64,
) -> bool {
    if epoch_length == 0 {
        return false;
    }
    match inclusion.checked_sub(epoch_length) {
        Some(threshold) => datapoint_creation >= threshold,
        None => false,
    }
}

pub fn process(
    pool_state: PoolState,
    epoch_length: EpochLength,
    current_height: BlockHeight,
) -> Option<PoolCommand> {
    let min_start_height = current_height - epoch_length;
    match pool_state {
        PoolState::NeedsBootstrap => {
            log::warn!(
                "No oracle pool found, needs bootstrap or wait for bootstrap txs to be on-chain"
            );
            None
        }
        PoolState::LiveEpoch(live_epoch) => {
            log::debug!("Height {current_height}. Live epoch state: {live_epoch:?}");
            let delta = blocks_since_pool(current_height, live_epoch.latest_pool_box_height);
            let el = epoch_len_u64(epoch_length);
            // Not a real pool. Do not divide and do not publish.
            if el == 0 {
                return None;
            }
            if let Some(local_datapoint_box_state) = live_epoch.local_datapoint_box_state {
                match local_datapoint_box_state {
                    Collected { height } => {
                        // 29 Nov 2026: a refresh writes our collected box and the new pool box at one
                        // height. Right at that block the pool box can still come from the block before
                        // (28.11 07:44, tip 1926463): delta from the old pool, a post at tip 0 that is
                        // dead by L, then a late republish. Skip that tick only; the next reads the new pool.
                        let collected = u64::from(height.0);
                        let pool_creation = u64::from(live_epoch.latest_pool_box_height.0);
                        let tip = u64::from(current_height.0);
                        if collected > pool_creation && tip <= collected.saturating_add(1) {
                            None
                        // From the midpoint, every block, until this oracle has a box.
                        } else if datapoint_due(delta, el) {
                            Some(PoolCommand::PublishSubsequentDataPoint { republish: false })
                        } else {
                            None
                        }
                    }
                    Posted { epoch_id, height } => {
                        // Equality stays valid at the current tip: creation >= HEIGHT - EL.
                        let stale = height < min_start_height;
                        let wrong_epoch = epoch_id != live_epoch.pool_box_epoch_id;
                        let pool_creation = u64::from(live_epoch.latest_pool_box_height.0);
                        let tip = u64::from(current_height.0);
                        let datapoint_creation = u64::from(height.0);
                        let inclusion = tip.saturating_add(1);
                        // Same epoch, and the next block may include the refresh.
                        let refresh_due =
                            !wrong_epoch && refresh_due_at_tip(pool_creation, tip, el);
                        let own_ok = datapoint_valid_at_inclusion(datapoint_creation, inclusion, el)
                            && !wrong_epoch;
                        if refresh_due && own_ok {
                            Some(PoolCommand::Refresh)
                        } else if wrong_epoch && !datapoint_due(delta, el) {
                            // 29 Nov 2026: left out of the last refresh. A box posted now is born at P or
                            // P+1: dead at L, or valid at L only, while 4 of 10 refreshes land at L+1 or
                            // later. Post at the midpoint like a normal post: born P+3, valid up to L+2.
                            None
                        } else if stale || wrong_epoch || (refresh_due && !own_ok) {
                            // Dead at the tip, or unusable in the block we are allowed to target.
                            // Do not wait for the datapoint slot.
                            Some(PoolCommand::PublishSubsequentDataPoint { republish: true })
                        } else {
                            None
                        }
                    }
                }
            } else {
                // no local datapoint found
                Some(PoolCommand::PublishFirstDataPoint)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oracle_state::LiveEpochState;
    use crate::oracle_state::LocalDatapointState::{Collected, Posted};
    use crate::oracle_types::EpochCounter;
    use crate::oracle_types::Rate;

    fn due_cases() -> Vec<(u64, u64, bool)> {
        vec![
            (2, 6, false),
            (3, 6, true),
            (4, 6, true),
            (5, 6, true),
            (6, 6, true),
            (7, 6, true),
            (10, 6, true),
            (14, 30, false),
            (15, 30, true),
            (16, 30, true),
            (17, 30, true),
            (29, 30, true),
            (31, 30, true),
            (46, 30, true),
            (4, 0, false),
        ]
    }

    #[test]
    fn datapoint_is_due_from_the_midpoint_on_every_block() {
        for (delta, el, publish) in due_cases() {
            assert_eq!(datapoint_due(delta, el), publish, "delta {delta} el {el}");
        }
    }

    fn live(pool_height: u32, state: crate::oracle_state::LocalDatapointState) -> PoolState {
        PoolState::LiveEpoch(LiveEpochState {
            pool_box_epoch_id: EpochCounter(1),
            local_datapoint_box_state: Some(state),
            latest_pool_datapoint: Rate::from(0),
            latest_pool_box_height: BlockHeight(pool_height),
        })
    }

    #[test]
    fn process_publishes_after_the_midpoint_and_refreshes_a_live_box() {
        let h = 1_000u32;
        let el = EpochLength(6);
        let publish = |height| {
            process(
                // A refresh writes the collected box at the pool box height.
                live(h, Collected { height: BlockHeight(h) }),
                el,
                BlockHeight(height),
            )
        };
        assert!(matches!(
            publish(h + 3),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: false })
        ));
        assert!(matches!(
            publish(h + 4),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: false })
        ));
        assert!(matches!(
            publish(h + 5),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: false })
        ));
        assert!(publish(h + 2).is_none());

        let posted = Posted {
            epoch_id: EpochCounter(1),
            height: BlockHeight(h + 4),
        };
        // tip C+7 is already past L-1 (L = C+7). Catch-up still refreshes a live box.
        assert!(matches!(
            process(live(h, posted.clone()), el, BlockHeight(h + 7)),
            Some(PoolCommand::Refresh)
        ));
        // Stale at the tip: republish now, do not wait for a phase.
        assert!(matches!(
            process(live(h, posted.clone()), el, BlockHeight(h + 11)),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: true })
        ));
        assert!(matches!(
            process(live(h, posted), el, BlockHeight(h + 16)),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: true })
        ));
    }

    fn posted_at(pool: u32, creation: u32, epoch: u32) -> PoolState {
        live(
            pool,
            Posted {
                epoch_id: EpochCounter(epoch),
                height: BlockHeight(creation),
            },
        )
    }

    fn run(pool: u32, creation: u32, epoch: u32, el: i32, tip: u32) -> Option<PoolCommand> {
        process(
            posted_at(pool, creation, epoch),
            EpochLength(el),
            BlockHeight(tip),
        )
    }

    #[test]
    fn refresh_submits_at_tip_before_the_first_legal_block() {
        let c = 1_000u64;
        let el = 6u64;
        let l = first_legal_refresh_height(c, el).unwrap();
        assert_eq!(l, c + el + 1);
        assert!(!refresh_due_at_tip(c, c + 5, el));
        assert!(refresh_due_at_tip(c, c + 6, el));
        // L = c+7, so the watch block is tip c+5. The submit tip c+6 is not slept through.
        assert_eq!(refresh_watch_pause_ms(c, c + 4, el), 1_000);
        assert_eq!(refresh_watch_pause_ms(c, c + 5, el), 200);
        assert_eq!(refresh_watch_pause_ms(c, c + 6, el), 1_000);
        assert_eq!(refresh_watch_pause_ms(c, c + 5, 0), 1_000);
        assert!(datapoint_valid_at_inclusion(c + 4, l, el));
        assert!(!datapoint_valid_at_inclusion(c, l, el));

        // Hold: tip L-2, box still valid, refresh not legal yet.
        assert!(run(c as u32, (c + 4) as u32, 1, 6, (c + 5) as u32).is_none());
        // First tip that can land in block L.
        assert!(matches!(
            run(c as u32, (c + 4) as u32, 1, 6, (c + 6) as u32),
            Some(PoolCommand::Refresh)
        ));
        // Missed L. Still refresh.
        assert!(matches!(
            run(c as u32, (c + 4) as u32, 1, 6, (c + 7) as u32),
            Some(PoolCommand::Refresh)
        ));
        // Own box would be filtered out of a tx mined at L.
        assert!(matches!(
            run(c as u32, c as u32, 1, 6, (c + 6) as u32),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: true })
        ));
        // Past the midpoint, but the box is still valid and refresh is not due. Hold it.
        assert!(run(c as u32, (c + 4) as u32, 1, 6, (c + 4) as u32).is_none());
        // Wrong epoch, from the midpoint.
        assert!(matches!(
            run(c as u32, (c + 4) as u32, 2, 6, (c + 3) as u32),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: true })
        ));
        // Left out of the last refresh: hold the republish until the midpoint (born P+3, valid to L+2).
        for tip in [c, c + 1, c + 2] {
            assert!(run(c as u32, (c - 3) as u32, 0, 6, tip as u32).is_none(), "tip {tip}");
        }
        assert!(matches!(
            run(c as u32, (c - 3) as u32, 0, 6, (c + 3) as u32),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: true })
        ));

        // GOLD. L = C+31, first true tip is C+30. A post after the midpoint stays inside the window.
        assert!(matches!(
            run(c as u32, (c + 16) as u32, 1, 30, (c + 30) as u32),
            Some(PoolCommand::Refresh)
        ));
        assert!(!matches!(
            run(c as u32, (c + 16) as u32, 1, 30, (c + 29) as u32),
            Some(PoolCommand::Refresh)
        ));

        // Flint block. L = 1886740. Submit at tip 1886739, not 1886738.
        let flint = 1_886_733u32;
        assert!(matches!(
            run(flint, 1_886_737, 1, 6, 1_886_739),
            Some(PoolCommand::Refresh)
        ));
        assert!(!matches!(
            run(flint, 1_886_737, 1, 6, 1_886_738),
            Some(PoolCommand::Refresh)
        ));

        // 1886766: refresh is due, own box is already below the next-block window. Republish now.
        assert!(matches!(
            run(1_886_758, 1_886_758, 1, 6, 1_886_764),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: true })
        ));
    }

    #[test]
    fn collected_posts_from_the_midpoint_and_zero_epoch_publishes_nothing() {
        let c = 2_000u32;
        let publish = |el: i32, tip: u32| {
            process(
                live(c, Collected { height: BlockHeight(c) }),
                EpochLength(el),
                BlockHeight(tip),
            )
        };
        assert!(matches!(
            publish(6, c + 3),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: false })
        ));
        assert!(matches!(
            publish(6, c + 5),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: false })
        ));
        assert!(publish(6, c + 2).is_none());
        assert!(matches!(
            publish(30, c + 15),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: false })
        ));
        assert!(matches!(
            publish(30, c + 17),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: false })
        ));
        assert!(publish(30, c + 14).is_none());
        assert!(publish(0, c + 4).is_none());
        // 28.11 07:44: pool box read from the block before the refresh, own box already collected.
        let raced = |tip: u32| {
            process(
                live(c, Collected { height: BlockHeight(c + 7) }),
                EpochLength(6),
                BlockHeight(tip),
            )
        };
        assert!(raced(c + 7).is_none());
        assert!(raced(c + 8).is_none());
        // Never silent for good: past that tick the stock rule decides again.
        assert!(matches!(
            raced(c + 9),
            Some(PoolCommand::PublishSubsequentDataPoint { republish: false })
        ));
        // Pool 1887479, L = 1887486. Hold the price at 1887484 and 1887485, not earlier.
        let pool = 1_887_479u64;
        assert!(!price_hold_window(pool, 1_887_483, 6));
        assert!(price_hold_window(pool, 1_887_484, 6));
        assert!(price_hold_window(pool, 1_887_485, 6));
        assert!(price_hold_fast(pool, 1_887_484, 6));
        assert!(price_hold_fast(pool, 1_887_485, 6));
        assert!(!price_hold_fast(pool, 1_887_486, 6));
        // L = 1887486. Refuse a price only on the submit tip 1887485.
        assert!(!price_post_too_late(pool, 1_887_484, 6));
        assert!(price_post_too_late(pool, 1_887_485, 6));
        assert!(!price_post_too_late(pool, 1_887_486, 6));
        assert!(!price_post_too_late(pool, 1_887_485, 0));
        // Gold pool box stuck at 1897324. L = 1897355. A day later the seat posts again.
        let gold = 1_897_324u64;
        assert_eq!(first_legal_refresh_height(gold, 30), Some(1_897_355));
        assert!(price_post_too_late(gold, 1_897_354, 30));
        assert!(!price_post_too_late(gold, 1_897_353, 30));
        assert!(!price_post_too_late(gold, 1_897_355, 30));
        assert!(!price_post_too_late(gold, 1_898_163, 30));
        // Pool box 1940632, epoch 6: L = 1940639. The race tips L and L+1 are not "standing".
        let short_epoch = 1_940_632u64;
        assert!(!pool_stands(short_epoch, 1_940_638, 6));
        assert!(!pool_stands(short_epoch, 1_940_639, 6));
        assert!(!pool_stands(short_epoch, 1_940_640, 6));
        assert!(pool_stands(short_epoch, 1_940_641, 6));
        assert!(pool_stands(short_epoch, 1_940_735, 6));
        assert!(!pool_stands(short_epoch, 1_940_735, 0));
        assert!(!price_hold_window(pool, 1_887_484, 0));
        let publish_cmd = PoolCommand::PublishSubsequentDataPoint { republish: false };
        assert!(skip_inflight_price(&publish_cmd, true, true));
        assert!(!skip_inflight_price(&publish_cmd, true, false));
        assert!(!skip_inflight_price(&publish_cmd, false, true));
        assert!(!skip_inflight_price(&PoolCommand::Refresh, true, true));
        assert!(skip_inflight_price(
            &PoolCommand::PublishFirstDataPoint,
            true,
            true
        ));
        assert!(run(c, c + 4, 1, 0, c + 10).is_none());
        assert!(process(
            PoolState::LiveEpoch(LiveEpochState {
                pool_box_epoch_id: EpochCounter(1),
                local_datapoint_box_state: None,
                latest_pool_datapoint: Rate::from(0),
                latest_pool_box_height: BlockHeight(c),
            }),
            EpochLength(0),
            BlockHeight(c + 4),
        )
        .is_none());
        assert!(matches!(
            process(
                PoolState::LiveEpoch(LiveEpochState {
                    pool_box_epoch_id: EpochCounter(1),
                    local_datapoint_box_state: None,
                    latest_pool_datapoint: Rate::from(0),
                    latest_pool_box_height: BlockHeight(c),
                }),
                EpochLength(6),
                BlockHeight(c + 1),
            ),
            Some(PoolCommand::PublishFirstDataPoint)
        ));
    }
}
