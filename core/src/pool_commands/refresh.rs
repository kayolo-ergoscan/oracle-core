use crate::action_report::RefreshActionReport;
use crate::actions::RefreshAction;
use crate::box_kind::make_collected_oracle_box_candidate;
use crate::box_kind::make_pool_box_candidate;
use crate::box_kind::make_refresh_box_candidate;
use crate::box_kind::OracleBoxWrapper;
use crate::box_kind::PoolBox;
use crate::box_kind::PoolBoxWrapper;
use crate::box_kind::PostedOracleBox;
use crate::box_kind::RefreshBox;
use crate::box_kind::RefreshBoxWrapper;
use crate::node_interface::node_api::NodeApiTrait;
use crate::oracle_config::REFRESH_FEE;
use crate::oracle_state::BuybackBoxSource;
use crate::oracle_state::DataSourceError;
use crate::oracle_state::PoolBoxSource;
use crate::oracle_state::PostedDatapointBoxesSource;
use crate::oracle_state::RefreshBoxSource;
use crate::oracle_types::BlockHeight;
use crate::oracle_types::EpochCounter;
use crate::oracle_types::MinDatapoints;
use crate::oracle_types::Rate;
use crate::spec_token::RewardTokenId;
use crate::spec_token::SpecToken;

use ergo_lib::chain::ergo_box::box_builder::ErgoBoxCandidateBuilderError;
use ergo_lib::ergo_chain_types::EcPoint;
use ergo_lib::ergotree_interpreter::sigma_protocol::prover::ContextExtension;
use ergo_lib::ergotree_ir::chain::address::{Address, NetworkAddress};
use ergo_lib::ergotree_ir::chain::ergo_box::ErgoBoxCandidate;
use ergo_lib::ergotree_ir::chain::token::TokenAmount;
use ergo_lib::wallet::box_selector::BoxSelection;
use ergo_lib::wallet::box_selector::BoxSelector;
use ergo_lib::wallet::box_selector::BoxSelectorError;
use ergo_lib::wallet::box_selector::SimpleBoxSelector;
use ergo_lib::wallet::tx_builder::TxBuilder;
use ergo_lib::wallet::tx_builder::TxBuilderError;
use thiserror::Error;

use crate::address_util::address_to_p2pk;
use ergo_lib::wallet::signing::{TransactionContext, TxSigningError};
use std::convert::TryInto;

// Which prices a refresh build may use (16 Nov 2026: the same rule as the other collectors).
// The main collectors of the USD and Gold pools never put a price that is still in the
// mempool into their refresh: 0 of 185 refreshes in 2 days. So by default we do not either.
// Only the L−2 prepare guesses with mempool prices (most of them land in block L−1); the
// guess is checked against block L−1 before anything is sent (`realign` in main.rs).
thread_local! {
    static ADD_MEMPOOL_PRICES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static FIXED_BOXES: std::cell::RefCell<Option<Vec<PostedOracleBox>>> =
        const { std::cell::RefCell::new(None) };
    static LAST_CANDIDATES: std::cell::RefCell<Option<(Vec<PostedOracleBox>, Vec<String>)>> =
        const { std::cell::RefCell::new(None) };
}

/// Run one build that also takes mempool prices (the L−2 guess). Returns the build result and
/// the candidate boxes it saw (before the deviation filter) with the ids taken from the mempool.
pub(crate) fn with_mempool_prices<T>(
    build: impl FnOnce() -> T,
) -> (T, Option<(Vec<PostedOracleBox>, Vec<String>)>) {
    ADD_MEMPOOL_PRICES.with(|c| c.set(true));
    LAST_CANDIDATES.with(|c| *c.borrow_mut() = None);
    let out = build();
    ADD_MEMPOOL_PRICES.with(|c| c.set(false));
    (out, LAST_CANDIDATES.with(|c| c.borrow_mut().take()))
}

/// Run one build from exactly these posted boxes: no box scan, no mempool prices.
pub(crate) fn with_fixed_boxes<T>(boxes: Vec<PostedOracleBox>, build: impl FnOnce() -> T) -> T {
    FIXED_BOXES.with(|c| *c.borrow_mut() = Some(boxes));
    let out = build();
    FIXED_BOXES.with(|c| *c.borrow_mut() = None);
    out
}

#[derive(Debug, Error)]
pub enum RefreshActionError {
    #[error("Refresh failed, not enough datapoints. The minimum number of datapoints within the deviation range: required minumum {expected}, found {found_num} from public keys {found_public_keys:?},")]
    FailedToReachConsensus {
        found_public_keys: Vec<EcPoint>,
        found_num: i32,
        expected: i32,
    },
    #[error("Not enough datapoints left during the removal of the outliers")]
    NotEnoughDatapoints,
    #[error("data source error: {0}")]
    DataSourceError(#[from] DataSourceError),
    #[error("box selector error: {0}")]
    BoxSelectorError(#[from] BoxSelectorError),
    #[error("tx builder error: {0}")]
    TxBuilderError(#[from] TxBuilderError),
    #[error("tx signing error: {0}")]
    TxSigningError(#[from] TxSigningError),
    #[error("box builder error: {0}")]
    ErgoBoxCandidateBuilderError(#[from] ErgoBoxCandidateBuilderError),
    #[error("failed to found my own oracle box in the filtered posted oracle boxes")]
    MyOracleBoxNoFound,
}

#[allow(clippy::too_many_arguments)]
/// Refresh outputs are born at L−1 instead of L (see `build_refresh_action`). `false` restores L.
pub(crate) const BORN_ONE_BELOW_INCLUSION: bool = true;

pub fn build_refresh_action(
    pool_box_source: &dyn PoolBoxSource,
    refresh_box_source: &dyn RefreshBoxSource,
    datapoint_src: &dyn PostedDatapointBoxesSource,
    max_deviation_percent: u32,
    min_data_points: MinDatapoints,
    node_api: &dyn NodeApiTrait,
    height: BlockHeight,
    oracle_address: NetworkAddress,
    change_address: Address,
    buyback_box_source: Option<&dyn BuybackBoxSource>,
) -> Result<(RefreshAction, RefreshActionReport), RefreshActionError> {
    let tx_fee = *REFRESH_FEE;
    let in_pool_box = pool_box_source.get_pool_box()?;
    let in_refresh_box = refresh_box_source.get_refresh_box()?;
    // Datapoint window stays on the observed tip: creation > tip - EL
    // is the same cut as creation >= (tip + 1) - EL, i.e. valid in the next block.
    let min_start_height = height - in_refresh_box.contract().epoch_length();
    // Outputs must be born at the next block. The node proves scripts at the
    // last header's height, so a refresh built at `height` is false until that
    // block is already in the chain (one block late).
    let inclusion = height + 1u32;
    // 29 Nov 2026: outputs are born one block below inclusion (L−1), as the leading collector does.
    // Before block L−1 is applied the node's API rejects creationHeight > fullHeight + 1 at once
    // ("Malformed … creationHeight"), so a refresh born at L lost its place in the node's queue on
    // the header line and came back ~40 ms after the block, behind another collector's tx born at L−1.
    // Scripts are still proved for `inclusion`; only the boxes' creationHeight changes.
    let born = if BORN_ONE_BELOW_INCLUSION { height } else { inclusion };
    let in_pool_box_epoch_id = in_pool_box.epoch_counter();
    let fixed = FIXED_BOXES.with(|c| c.borrow_mut().take());
    let from_fixed = fixed.is_some();
    let source_boxes = match fixed {
        Some(boxes) => boxes,
        None => datapoint_src.get_posted_datapoint_boxes()?,
    };
    let mut in_oracle_boxes: Vec<PostedOracleBox> = source_boxes
        .into_iter()
        .filter(|b| {
            b.get_box().creation_height > min_start_height.0
                && b.epoch_counter() == in_pool_box_epoch_id
        })
        .collect();
    let add_mempool = !from_fixed && ADD_MEMPOOL_PRICES.with(|c| c.get());
    // A fixed set is already checked against block L−1. Our own earlier refresh may sit in the
    // mempool spending these very boxes; the mempool drop would then empty the set.
    let mempool_ids = if from_fixed {
        Vec::new()
    } else {
        append_mempool_prices(
            node_api,
            &mut in_oracle_boxes,
            min_start_height.0,
            in_pool_box_epoch_id,
            add_mempool,
        )
    };
    if add_mempool {
        LAST_CANDIDATES
            .with(|c| *c.borrow_mut() = Some((in_oracle_boxes.clone(), mempool_ids.clone())));
    }
    let deviation_range = max_deviation_percent;
    in_oracle_boxes.sort_by_key(|b| b.rate());
    let valid_in_oracle_boxes_datapoints = filtered_oracle_boxes_by_rate(
        in_oracle_boxes.iter().map(|b| b.rate()).collect(),
        deviation_range,
    )?;
    let valid_in_oracle_boxes = in_oracle_boxes
        .into_iter()
        .filter(|b| valid_in_oracle_boxes_datapoints.contains(&b.rate()))
        .collect::<Vec<_>>();
    if (valid_in_oracle_boxes.len() as i32) < min_data_points.0 {
        return Err(RefreshActionError::FailedToReachConsensus {
            found_num: valid_in_oracle_boxes.len() as i32,
            expected: min_data_points.0,
            found_public_keys: valid_in_oracle_boxes
                .iter()
                .map(|b| b.public_key())
                .collect(),
        });
    }
    let my_oracle_pk = *address_to_p2pk(&oracle_address.address()).unwrap().h;
    // 16 Nov 2026, block 1917986: our L−2 guess carried 2 confirmed + 8 mempool prices; the
    // other collector's chain-only refresh had 8, the same fee and fewer bytes, so it pushed ours out.
    // The guess takes from the mempool only the prices still missing up to min_data_points
    // (our own price always stays). Confirmed in-deviation prices are never cut.
    // 25 Nov 2026: off (`TRIM_GUESS_TO_MIN_DATA_POINTS`). The trimmed prices usually arrive in
    // block L−1 and then were left out of our refresh; the guess now carries every mempool price.
    let valid_in_oracle_boxes = if TRIM_GUESS_TO_MIN_DATA_POINTS && add_mempool && !mempool_ids.is_empty() {
        let rows: Vec<(String, bool)> = valid_in_oracle_boxes
            .iter()
            .map(|b| (b.get_box().box_id().to_string(), b.public_key() == my_oracle_pk))
            .collect();
        let trim = mempool_ids_to_trim(&rows, &mempool_ids, min_data_points.0.max(0) as usize);
        if trim.is_empty() {
            valid_in_oracle_boxes
        } else {
            log::info!(
                "Refresh mempool prices: {} not needed for {} prices, left out of the guess",
                trim.len(),
                min_data_points.0
            );
            LAST_CANDIDATES.with(|c| {
                if let Some((cands, ids)) = c.borrow_mut().as_mut() {
                    cands.retain(|b| !trim.contains(&b.get_box().box_id().to_string()));
                    ids.retain(|id| !trim.contains(id));
                }
            });
            valid_in_oracle_boxes
                .into_iter()
                .filter(|b| !trim.contains(&b.get_box().box_id().to_string()))
                .collect()
        }
    } else {
        valid_in_oracle_boxes
    };
    // Every confirmed in-deviation datapoint of the epoch. Do not drop them to shrink the tx.
    let rate = calc_pool_rate(valid_in_oracle_boxes.iter().map(|b| b.rate()).collect());
    let reward_decrement = valid_in_oracle_boxes.len() as u64 * 2;
    let out_refresh_box = build_out_refresh_box(&in_refresh_box, born)?;
    let my_in_oracle = valid_in_oracle_boxes
        .iter()
        .find(|b| b.public_key() == my_oracle_pk)
        .ok_or(RefreshActionError::MyOracleBoxNoFound)?;
    let min_storage_rent = my_in_oracle.contract().parameters().min_storage_rent;
    let seat_plus_fee = min_storage_rent.checked_add(&tx_fee).unwrap();
    let pay_from_seat = my_in_oracle.get_box().value >= seat_plus_fee;
    let my_collected_value = if pay_from_seat {
        Some(my_in_oracle.get_box().value.checked_sub(&tx_fee).unwrap())
    } else {
        None
    };
    let mut out_oracle_boxes = build_out_oracle_boxes(
        &valid_in_oracle_boxes,
        born,
        &my_oracle_pk,
        my_collected_value,
    )?;

    let in_buyback_box_opt = buyback_box_source
        .map(|s| s.get_buyback_box())
        .transpose()?
        .flatten();

    let (mut wallet_boxes, change_boxes) = if pay_from_seat {
        log::info!(
            "Refresh fee paid from oracle seat surplus ({} -> {}), no wallet input",
            my_in_oracle.get_box().value.as_i64(),
            my_collected_value.unwrap().as_i64()
        );
        (Vec::new(), Vec::new())
    } else {
        let unspent_boxes =
            node_api.get_unspent_boxes_by_address(&oracle_address.to_base58(), tx_fee, vec![])?;
        let box_selector = SimpleBoxSelector::new();
        let selection = box_selector.select(unspent_boxes, tx_fee, &[])?;
        (
            selection.boxes.as_vec().clone(),
            selection.change_boxes,
        )
    };

    let mut input_boxes = vec![
        in_pool_box.get_box().clone(),
        in_refresh_box.get_box().clone(),
    ];
    let my_input_oracle_box_index: i32 = valid_in_oracle_boxes
        .iter()
        .position(|b| b.public_key() == my_oracle_pk)
        .ok_or(RefreshActionError::MyOracleBoxNoFound)?
        as i32;

    let mut valid_in_oracle_raw_boxes = valid_in_oracle_boxes
        .clone()
        .into_iter()
        .map(|ob| ob.get_box().clone())
        .collect();
    log::info!(
        "Refresh: Found {} valid oracle boxes, next pool rate is {rate}",
        valid_in_oracle_boxes.len()
    );

    let out_pool_box = build_out_pool_box(&in_pool_box, born, rate, reward_decrement, None)?;
    let mut output_candidates = vec![out_pool_box, out_refresh_box];
    if let Some(buyback_box) = in_buyback_box_opt {
        log::debug!("Found buyback box id {:?}", buyback_box.get_box().box_id());
        if let Some(buyback_reward_token) = buyback_box.reward_token() {
            log::debug!(
                "Found reward tokens in buyback box and including it in the tx. Amount: {:?}",
                buyback_reward_token.amount
            );
            input_boxes.push(buyback_box.get_box().clone());
            let out_pool_box_w_buyback_rewards = build_out_pool_box(
                &in_pool_box,
                born,
                rate,
                reward_decrement,
                Some(
                    (buyback_reward_token.amount.as_u64() - 1)
                        .try_into()
                        .unwrap(),
                ),
            )?;
            let out_buyback_box = buyback_box.new_with_one_reward_token(born);
            output_candidates.remove(0);
            output_candidates.insert(0, out_pool_box_w_buyback_rewards);
            // should be at index 2 (checked in the contract of the buyback input box)
            output_candidates.push(out_buyback_box);
        } else {
            log::debug!("No reward tokens in buyback box");
        }
    };
    input_boxes.append(&mut valid_in_oracle_raw_boxes);
    input_boxes.append(&mut wallet_boxes);
    output_candidates.append(&mut out_oracle_boxes);

    let box_selection = BoxSelection {
        boxes: input_boxes.clone().try_into().unwrap(),
        change_boxes,
    };
    let mut b = TxBuilder::new(
        box_selection,
        output_candidates,
        born.0,
        tx_fee,
        change_address,
    );
    let in_refresh_box_ctx_ext = ContextExtension {
        values: vec![(0, my_input_oracle_box_index.into())]
            .into_iter()
            .collect(),
    };
    b.set_context_extension(in_refresh_box.get_box().box_id(), in_refresh_box_ctx_ext);
    valid_in_oracle_boxes
        .iter()
        .enumerate()
        .for_each(|(idx, ob)| {
            let outindex = (idx as i32 + 2).into(); // first two output boxes are pool box and refresh box
            let ob_ctx_ext = ContextExtension {
                values: vec![(0, outindex)].into_iter().collect(),
            };
            b.set_context_extension(ob.get_box().box_id(), ob_ctx_ext);
        });
    let tx = b.clone().build()?;
    let report = RefreshActionReport {
        oracle_boxes_collected: valid_in_oracle_boxes
            .iter()
            .map(|b| b.public_key())
            .collect(),
    };
    let binding = b.box_selection();
    let ins = binding.boxes.as_vec().clone();
    let context = match TransactionContext::new(tx, ins, vec![]) {
        Ok(ctx) => ctx,
        Err(e) => return Err(RefreshActionError::TxSigningError(e)),
    };
    Ok((
        RefreshAction {
            transaction_context: context,
        },
        report,
    ))
}

/// A confirmed box spent by a mempool tx is always dropped, otherwise the refresh would
/// fight that tx. With `add`, prices that are still only in the mempool are also taken
/// (the L−2 guess only); their box ids are returned.
fn append_mempool_prices(
    node_api: &dyn NodeApiTrait,
    boxes: &mut Vec<PostedOracleBox>,
    min_start_height: u32,
    epoch_id: crate::oracle_types::EpochCounter,
    add: bool,
) -> Vec<String> {
    let mut added_ids = Vec::new();
    let (mempool_boxes, spent_ids) = node_api.mempool_boxes();
    if mempool_boxes.is_empty() && spent_ids.is_empty() {
        return added_ids;
    }
    let spent: std::collections::HashSet<String> = spent_ids.into_iter().collect();
    let before = boxes.len();
    boxes.retain(|b| !spent.contains(&b.get_box().box_id().to_string()));
    let dropped = before - boxes.len();
    let mut have: std::collections::HashSet<String> = boxes
        .iter()
        .map(|b| b.get_box().box_id().to_string())
        .collect();
    let wrapper_inputs = &crate::pool_config::POOL_CONFIG.oracle_box_wrapper_inputs;
    let mut added = 0u32;
    for ergo_box in mempool_boxes.into_iter().filter(|_| add) {
        let id = ergo_box.box_id().to_string();
        if !have.insert(id.clone()) {
            continue;
        }
        let Ok(wrapper) = OracleBoxWrapper::new(ergo_box, wrapper_inputs) else {
            continue;
        };
        let OracleBoxWrapper::Posted(posted) = wrapper else {
            continue;
        };
        if posted.get_box().creation_height <= min_start_height || posted.epoch_counter() != epoch_id
        {
            continue;
        }
        boxes.push(posted);
        added_ids.push(id);
        added += 1;
    }
    if added > 0 || dropped > 0 {
        log::info!(
            "Refresh mempool prices: added={added} dropped_spent_confirmed={dropped} total={}",
            boxes.len()
        );
    }
    added_ids
}

/// On 16 Nov 2026 we cut the L−2 guess down to `min_data_points` mempool prices to keep the
/// refresh small. 25 Nov 2026: off, so every honest price keeps its reward. The
/// guess carries every mempool price of the epoch; the check against block L−1 still drops the
/// ones the block did not confirm and adds the ones it brought.
const TRIM_GUESS_TO_MIN_DATA_POINTS: bool = false;

/// Mempool prices to leave out of the L−2 guess. `rows` are the in-deviation boxes
/// (id, is ours), `mempool_ids` the ids taken from the mempool in node order.
/// Keeps every confirmed box, our own box, and the first mempool boxes until `min` is reached.
fn mempool_ids_to_trim(
    rows: &[(String, bool)],
    mempool_ids: &[String],
    min: usize,
) -> std::collections::HashSet<String> {
    let from_mempool: std::collections::HashSet<&str> =
        mempool_ids.iter().map(String::as_str).collect();
    let confirmed = rows
        .iter()
        .filter(|(id, _)| !from_mempool.contains(id.as_str()))
        .count();
    let in_rows: std::collections::HashMap<&str, bool> =
        rows.iter().map(|(id, mine)| (id.as_str(), *mine)).collect();
    let mut kept = rows
        .iter()
        .filter(|(id, mine)| *mine && from_mempool.contains(id.as_str()))
        .count();
    let mut trim = std::collections::HashSet::new();
    for id in mempool_ids {
        match in_rows.get(id.as_str()) {
            None | Some(true) => continue,
            Some(false) => {}
        }
        if confirmed + kept < min {
            kept += 1;
        } else {
            trim.insert(id.clone());
        }
    }
    trim
}

fn filtered_oracle_boxes_by_rate<T>(
    oracle_boxes: Vec<T>,
    deviation_range: u32,
) -> Result<Vec<Rate>, RefreshActionError>
where
    T: Into<Rate>,
    T: Clone,
{
    let oracle_boxes = oracle_boxes
        .into_iter()
        .map(|b| b.into())
        .collect::<Vec<_>>();
    if oracle_boxes.is_empty() {
        return Ok(oracle_boxes);
    }
    let mut successful_boxes = oracle_boxes.clone();
    // The min oracle box's rate must be within deviation_range(5%) of that of the max
    while !deviation_check(deviation_range, successful_boxes.clone()) {
        // Removing largest deviation outlier
        successful_boxes = remove_largest_local_deviation_datapoint(successful_boxes)?;
    }
    // dbg!(&successful_boxes);
    Ok(successful_boxes)
}

fn deviation_check(max_deviation_range: u32, datapoint_boxes: Vec<Rate>) -> bool {
    let min_datapoint = datapoint_boxes.clone().into_iter().min().unwrap();
    let max_datapoint = datapoint_boxes.into_iter().max().unwrap();
    let deviation_delta = max_datapoint * (max_deviation_range as i64) / 100;
    max_datapoint - min_datapoint <= deviation_delta
}

/// Finds whether the max or the min value in a list of sorted Datapoint boxes
/// deviates more compared to their adjacted datapoint, and then removes
/// said datapoint which deviates further.
fn remove_largest_local_deviation_datapoint(
    datapoint_boxes: Vec<Rate>,
) -> Result<Vec<Rate>, RefreshActionError> {
    // Check if sufficient number of datapoint boxes to start removing
    if datapoint_boxes.len() <= 2 {
        Err(RefreshActionError::NotEnoughDatapoints)
    } else {
        let mean = datapoint_boxes.clone().into_iter().sum::<Rate>().as_f32()
            / datapoint_boxes.len() as f32;
        let min_datapoint = *datapoint_boxes.iter().min().unwrap();
        let max_datapoint = *datapoint_boxes.iter().max().unwrap();
        let front_deviation = max_datapoint.as_f32() - mean;
        let back_deviation = mean - min_datapoint.as_f32();
        if front_deviation >= back_deviation {
            // Remove largest datapoint if front deviation is greater
            Ok(datapoint_boxes
                .into_iter()
                .filter(|dp| *dp != max_datapoint)
                .collect())
        } else {
            // Remove smallest datapoint if back deviation is greater
            Ok(datapoint_boxes
                .into_iter()
                .filter(|dp| *dp != min_datapoint)
                .collect())
        }
    }
}

fn calc_pool_rate(oracle_boxes_rates: Vec<Rate>) -> Rate {
    let datapoints_sum: i64 = oracle_boxes_rates.clone().into_iter().map(i64::from).sum();
    (datapoints_sum / oracle_boxes_rates.len() as i64).into()
}

fn build_out_pool_box(
    in_pool_box: &PoolBoxWrapper,
    creation_height: BlockHeight,
    rate: Rate,
    reward_decrement: u64,
    buyback_reward: Option<TokenAmount>,
) -> Result<ErgoBoxCandidate, RefreshActionError> {
    let new_epoch_counter = EpochCounter(in_pool_box.epoch_counter().0 + 1);
    let reward_token = in_pool_box.reward_token();
    let decremented = reward_token
        .amount
        .checked_sub(&reward_decrement.try_into().unwrap())
        .unwrap();
    let new_reward_amount = if let Some(buyback_reward) = buyback_reward {
        decremented.checked_add(&buyback_reward).unwrap()
    } else {
        decremented
    };
    let new_reward_token: SpecToken<RewardTokenId> = SpecToken {
        token_id: reward_token.token_id,
        amount: new_reward_amount,
    };

    make_pool_box_candidate(
        in_pool_box.contract(),
        rate.into(),
        new_epoch_counter,
        in_pool_box.pool_nft_token().clone(),
        new_reward_token,
        in_pool_box.get_box().value,
        creation_height,
    )
    .map_err(Into::into)
}

fn build_out_refresh_box(
    in_refresh_box: &RefreshBoxWrapper,
    creation_height: BlockHeight,
) -> Result<ErgoBoxCandidate, RefreshActionError> {
    make_refresh_box_candidate(
        in_refresh_box.contract(),
        in_refresh_box.refresh_nft_token(),
        in_refresh_box.get_box().value,
        creation_height,
    )
    .map_err(Into::into)
}

/// Keep `min_n` boxes from the middle of a rate-sorted list, shifting the window so `my_pk` stays in.
fn build_out_oracle_boxes(
    valid_oracle_boxes: &Vec<PostedOracleBox>,
    creation_height: BlockHeight,
    my_public_key: &EcPoint,
    my_collected_value: Option<ergo_lib::ergotree_ir::chain::ergo_box::box_value::BoxValue>,
) -> Result<Vec<ErgoBoxCandidate>, RefreshActionError> {
    valid_oracle_boxes
        .iter()
        .map(|in_ob| {
            let mut reward_token_new = in_ob.reward_token();
            reward_token_new.amount = if &in_ob.public_key() == my_public_key {
                let increment: TokenAmount =
                // additional 1 reward token per collected oracle box goes to the collector
                    (1 + valid_oracle_boxes.len() as u64).try_into().unwrap();
                reward_token_new.amount.checked_add(&increment).unwrap()
            } else {
                reward_token_new
                    .amount
                    .checked_add(&1u64.try_into().unwrap())
                    .unwrap()
            };
            let value = if &in_ob.public_key() == my_public_key {
                my_collected_value.unwrap_or(in_ob.get_box().value)
            } else {
                in_ob.get_box().value
            };
            make_collected_oracle_box_candidate(
                in_ob.contract(),
                in_ob.public_key(),
                in_ob.oracle_token(),
                reward_token_new,
                value,
                creation_height,
            )
            .map_err(Into::into)
        })
        .collect::<Result<Vec<ErgoBoxCandidate>, RefreshActionError>>()
}

#[cfg(test)]
mod tests {
    #[test]
    fn guess_takes_only_the_missing_mempool_prices() {
        let r = |id: &str, mine: bool| (id.to_string(), mine);
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // 1917986: 2 confirmed + 8 mempool, need 8 -> keep 6 mempool, trim 2 (last in node order).
        let rows = vec![
            r("c1", false), r("c2", false), r("m1", false), r("m2", false), r("m3", false),
            r("m4", false), r("m5", false), r("m6", false), r("m7", false), r("m8", false),
        ];
        let mp = ids(&["m1", "m2", "m3", "m4", "m5", "m6", "m7", "m8"]);
        let t = super::mempool_ids_to_trim(&rows, &mp, 8);
        assert_eq!(t.len(), 2);
        assert!(t.contains("m7") && t.contains("m8"));
        // Our own mempool price always stays, even when the chain alone has enough.
        let rows = vec![r("c1", false), r("c2", false), r("c3", false), r("mine", true), r("m1", false)];
        let t = super::mempool_ids_to_trim(&rows, &ids(&["m1", "mine"]), 3);
        assert_eq!(t.into_iter().collect::<Vec<_>>(), vec!["m1".to_string()]);
        // Short by more than the mempool can give: nothing is trimmed.
        let rows = vec![r("c1", false), r("m1", false), r("m2", false)];
        assert!(super::mempool_ids_to_trim(&rows, &ids(&["m1", "m2"]), 8).is_empty());
        // Mempool ids outside the in-deviation set are ignored.
        let rows = vec![r("c1", false), r("m2", false)];
        assert!(super::mempool_ids_to_trim(&rows, &ids(&["gone", "m2"]), 2).is_empty());
    }

    use std::convert::TryFrom;
    use std::convert::TryInto;
    use std::vec;

    use ergo_lib::chain::ergo_state_context::ErgoStateContext;
    use ergo_lib::chain::transaction::TxId;
    use ergo_lib::ergo_chain_types::EcPoint;
    use ergo_lib::ergotree_interpreter::sigma_protocol::private_input::DlogProverInput;
    use ergo_lib::ergotree_ir::chain::address::{AddressEncoder, NetworkPrefix};
    use ergo_lib::ergotree_ir::chain::ergo_box::box_value::BoxValue;
    use ergo_lib::ergotree_ir::chain::ergo_box::ErgoBox;
    use ergo_lib::ergotree_ir::chain::ergo_box::NonMandatoryRegisters;
    use ergo_lib::ergotree_ir::chain::token::Token;
    use sigma_test_util::force_any_val;

    use crate::box_kind::BuybackBoxWrapper;
    use crate::box_kind::OracleBoxWrapperInputs;
    use crate::box_kind::PostedOracleBox;
    use crate::box_kind::RefreshBoxWrapper;
    use crate::box_kind::RefreshBoxWrapperInputs;
    use crate::contracts::oracle::OracleContractParameters;
    use crate::contracts::pool::PoolContractParameters;
    use crate::contracts::refresh::RefreshContract;
    use crate::contracts::refresh::RefreshContractInputs;
    use crate::contracts::refresh::RefreshContractParameters;
    use crate::node_interface::test_utils::{MockNodeApi, SubmitTxMock};
    use crate::oracle_config::BASE_FEE;
    use crate::oracle_state::DataSourceError;
    use crate::oracle_types::EpochLength;
    use crate::pool_commands::test_utils::generate_token_ids;
    use crate::pool_commands::test_utils::BuybackBoxSourceMock;
    use crate::pool_commands::test_utils::{
        make_datapoint_box, make_pool_box, make_wallet_unspent_box, PoolBoxMock,
    };
    use crate::pool_config::TokenIds;
    use crate::spec_token::TokenIdKind;

    use super::*;

    #[derive(Clone)]
    struct RefreshBoxMock {
        refresh_box: RefreshBoxWrapper,
    }

    impl RefreshBoxSource for RefreshBoxMock {
        fn get_refresh_box(&self) -> std::result::Result<RefreshBoxWrapper, DataSourceError> {
            Ok(self.refresh_box.clone())
        }
    }

    #[derive(Clone)]
    struct DatapointSourceMock {
        datapoints: Vec<PostedOracleBox>,
    }

    impl PostedDatapointBoxesSource for DatapointSourceMock {
        fn get_posted_datapoint_boxes(
            &self,
        ) -> std::result::Result<Vec<PostedOracleBox>, DataSourceError> {
            Ok(self.datapoints.clone())
        }
    }

    fn make_refresh_box(
        value: BoxValue,
        inputs: &RefreshBoxWrapperInputs,
        creation_height: BlockHeight,
    ) -> RefreshBoxWrapper {
        let tokens = vec![Token::from((
            inputs.refresh_nft_token_id.token_id(),
            1u64.try_into().unwrap(),
        ))]
        .try_into()
        .unwrap();
        RefreshBoxWrapper::new(
            ErgoBox::new(
                value,
                RefreshContract::checked_load(&inputs.contract_inputs)
                    .unwrap()
                    .ergo_tree(),
                Some(tokens),
                NonMandatoryRegisters::empty(),
                creation_height.0,
                force_any_val::<TxId>(),
                0,
            )
            .unwrap(),
            inputs,
        )
        .unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    fn make_datapoint_boxes(
        pub_keys: Vec<EcPoint>,
        datapoints: Vec<i64>,
        epoch_counter: EpochCounter,
        value: BoxValue,
        creation_height: BlockHeight,
        oracle_contract_parameters: &OracleContractParameters,
        token_ids: &TokenIds,
    ) -> Vec<PostedOracleBox> {
        let oracle_box_wrapper_inputs =
            OracleBoxWrapperInputs::try_from((oracle_contract_parameters.clone(), token_ids))
                .unwrap();
        datapoints
            .into_iter()
            .zip(pub_keys)
            .map(|(datapoint, pub_key)| {
                PostedOracleBox::new(
                    make_datapoint_box(
                        pub_key.clone(),
                        datapoint,
                        epoch_counter,
                        token_ids,
                        value,
                        creation_height,
                        100,
                    ),
                    &oracle_box_wrapper_inputs,
                )
                .unwrap()
            })
            .collect()
    }

    #[test]
    fn test_refresh_pool() {
        let mut ctx = force_any_val::<ErgoStateContext>();
        let height = BlockHeight(ctx.pre_header.height);
        // Production signs against the next block. The mock must do the same.
        ctx.pre_header.height = height.0 + 1;
        let pool_contract_parameters = PoolContractParameters::default();
        let oracle_contract_parameters = OracleContractParameters::default();
        let refresh_contract_parameters = RefreshContractParameters::default();
        let token_ids = generate_token_ids();
        dbg!(&token_ids);

        let refresh_contract_inputs = RefreshContractInputs::build_with(
            refresh_contract_parameters,
            token_ids.oracle_token_id.clone(),
            token_ids.pool_nft_token_id.clone(),
        )
        .unwrap();

        let inputs = RefreshBoxWrapperInputs {
            refresh_nft_token_id: token_ids.refresh_nft_token_id.clone(),
            contract_inputs: refresh_contract_inputs,
        };
        let pool_box_epoch_id = EpochCounter(1);
        let in_refresh_box = make_refresh_box(*BASE_FEE, &inputs, height - EpochLength(32));
        let in_pool_box = make_pool_box(
            200,
            pool_box_epoch_id,
            *BASE_FEE,
            height - EpochLength(32), // from previous epoch
            &pool_contract_parameters,
            &token_ids,
        );
        let secret = force_any_val::<DlogProverInput>();
        let oracle_address = NetworkAddress::new(
            NetworkPrefix::Mainnet,
            &Address::P2Pk(secret.public_image().clone()),
        );
        let oracle_pub_key = secret.public_image().h;

        let oracle_pub_keys = vec![
            *oracle_pub_key.clone(),
            force_any_val::<EcPoint>(),
            force_any_val::<EcPoint>(),
            force_any_val::<EcPoint>(),
            force_any_val::<EcPoint>(),
            force_any_val::<EcPoint>(),
        ];

        let in_oracle_boxes = make_datapoint_boxes(
            oracle_pub_keys.clone(),
            vec![199, 70, 196, 197, 198, 200],
            pool_box_epoch_id,
            BASE_FEE.checked_mul_u32(100).unwrap(),
            height - EpochLength(9),
            &oracle_contract_parameters,
            &token_ids,
        );

        let pool_box_mock = PoolBoxMock {
            pool_box: in_pool_box,
        };
        let refresh_box_mock = RefreshBoxMock {
            refresh_box: in_refresh_box,
        };

        let change_address = AddressEncoder::unchecked_parse_network_address_from_str(
            "9iHyKxXs2ZNLMp9N9gbUT9V8gTbsV7HED1C1VhttMfBUMPDyF7r",
        )
        .unwrap();
        let wallet_unspent_box = make_wallet_unspent_box(
            secret.public_image(),
            BASE_FEE.checked_mul_u32(10000).unwrap(),
            None,
        );
        let mock_node_api = &MockNodeApi {
            unspent_boxes: vec![wallet_unspent_box],
            ctx: ctx.clone(),
            secrets: vec![secret.clone().into()],
            submitted_txs: &SubmitTxMock::default().transactions,
            chain_submit_tx: None,
        };

        let (action, report) = build_refresh_action(
            &pool_box_mock,
            &refresh_box_mock,
            &(DatapointSourceMock {
                datapoints: in_oracle_boxes.clone(),
            }),
            5,
            MinDatapoints(4),
            mock_node_api,
            height,
            oracle_address.clone(),
            change_address.address(),
            None,
        )
        .unwrap();

        assert!(
            report.oracle_boxes_collected.len() > 4,
            "in-deviation boxes stay in the refresh, they are not cut to min_data_points"
        );
        assert!(report
            .oracle_boxes_collected
            .iter()
            .any(|pk| pk == oracle_pub_key.as_ref()));
        assert_eq!(
            action.transaction_context.spending_tx.inputs.len(),
            2 + report.oracle_boxes_collected.len(),
            "seat surplus pays the refresh fee, so the wallet is not an input"
        );
        // Outputs are born at L−1 (the observed tip); scripts are proved for L (pre-header below).
        let want_born = if BORN_ONE_BELOW_INCLUSION { height.0 } else { height.0 + 1 };
        assert!(
            action
                .transaction_context
                .spending_tx
                .output_candidates
                .iter()
                .all(|b| b.creation_height == want_born),
            "every refresh output is born at {want_born}"
        );

        let _signed_tx = mock_node_api
            .sign_transaction(action.transaction_context)
            .unwrap();

        let wrong_epoch_id_datapoints_mock = DatapointSourceMock {
            datapoints: make_datapoint_boxes(
                oracle_pub_keys.clone(),
                vec![199, 70, 196, 197, 198, 200],
                EpochCounter(pool_box_epoch_id.0 + 1),
                BASE_FEE.checked_mul_u32(100).unwrap(),
                height - EpochLength(9),
                &oracle_contract_parameters,
                &token_ids,
            ),
        };
        let wrong_epoch_res = build_refresh_action(
            &pool_box_mock,
            &refresh_box_mock,
            &wrong_epoch_id_datapoints_mock,
            5,
            MinDatapoints(4),
            mock_node_api,
            height,
            oracle_address.clone(),
            change_address.address(),
            None,
        );
        dbg!(&wrong_epoch_res);
        assert!(matches!(
            wrong_epoch_res.unwrap_err(),
            RefreshActionError::FailedToReachConsensus {
                found_public_keys: _,
                found_num: _,
                expected: _,
            }
        ));

        let buyback_token_id = force_any_val();

        let buyback_box = make_wallet_unspent_box(
            secret.public_image(),
            *BASE_FEE,
            Some(
                vec![
                    Token {
                        token_id: buyback_token_id,
                        amount: 1u64.try_into().unwrap(),
                    },
                    Token {
                        token_id: token_ids.reward_token_id.token_id(),
                        amount: 100u64.try_into().unwrap(),
                    },
                ]
                .try_into()
                .unwrap(),
            ),
        );

        let buyback_source = BuybackBoxSourceMock {
            buyback_box: BuybackBoxWrapper::new(buyback_box, token_ids.reward_token_id.clone()),
        };

        let (action_with_buyback, _) = build_refresh_action(
            &pool_box_mock,
            &refresh_box_mock,
            &(DatapointSourceMock {
                datapoints: in_oracle_boxes.clone(),
            }),
            5,
            MinDatapoints(4),
            mock_node_api,
            height,
            oracle_address,
            change_address.address(),
            Some(&buyback_source),
        )
        .unwrap();

        assert_eq!(
            action_with_buyback
                .transaction_context
                .spending_tx
                .output_candidates
                .get(2)
                .unwrap()
                .tokens
                .as_ref()
                .unwrap()
                .len(),
            2,
            "only two tokens should be in output buyback box"
        );
        assert_eq!(
            action_with_buyback
                .transaction_context
                .spending_tx
                .output_candidates
                .get(2)
                .unwrap()
                .tokens
                .as_ref()
                .unwrap()
                .get(0)
                .unwrap()
                .token_id,
            buyback_token_id,
            "buyback nft should be in output buyback box"
        );
        assert_eq!(
            action_with_buyback
                .transaction_context
                .spending_tx
                .output_candidates
                .get(2)
                .unwrap()
                .tokens
                .as_ref()
                .unwrap()
                .get(1)
                .unwrap()
                .amount
                .as_u64(),
            &1,
            "one reward token should be in output buyback box"
        );

        assert_eq!(
            action_with_buyback
                .transaction_context
                .spending_tx
                .output_candidates
                .get(0)
                .unwrap()
                .tokens
                .as_ref()
                .unwrap()
                .get(1)
                .unwrap()
                .amount
                .as_u64(),
            &189,
            "pool reward is 200 minus 2 per in-deviation oracle and 1 for buyback"
        )
    }

    #[test]
    fn test_oracle_deviation_check() {
        assert_eq!(
            filtered_oracle_boxes_by_rate(vec![95, 96, 97, 98, 99, 200], 5).unwrap(),
            vec![95, 96, 97, 98, 99]
        );
        assert_eq!(
            filtered_oracle_boxes_by_rate(vec![70, 95, 96, 97, 98, 99, 200], 5).unwrap(),
            vec![95, 96, 97, 98, 99]
        );
        assert_eq!(
            filtered_oracle_boxes_by_rate(vec![70, 95, 96, 97, 98, 99], 5).unwrap(),
            vec![95, 96, 97, 98, 99]
        );
        assert_eq!(
            filtered_oracle_boxes_by_rate(vec![70, 70, 95, 96, 97, 98, 99], 5).unwrap(),
            vec![95, 96, 97, 98, 99]
        );
        assert_eq!(
            filtered_oracle_boxes_by_rate(vec![95, 96, 97, 98, 99, 200, 200], 5).unwrap(),
            vec![95, 96, 97, 98, 99]
        );
    }
}
