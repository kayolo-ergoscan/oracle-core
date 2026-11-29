//! One-shot wallet hygiene: pure ERG outputs in front, tokens kept on their own boxes.
//! Oracle-seat NFTs (pool / refresh / update / oracle token) are refused.

use std::collections::HashMap;

use anyhow::bail;
use ergo_lib::chain::ergo_box::box_builder::ErgoBoxCandidateBuilder;
use ergo_lib::ergotree_ir::chain::ergo_box::box_value::BoxValue;
use ergo_lib::ergotree_ir::chain::ergo_box::ErgoBox;
use ergo_lib::ergotree_ir::chain::ergo_box::ErgoBoxCandidate;
use ergo_lib::ergotree_ir::chain::token::{Token, TokenAmount, TokenId};
use ergo_lib::wallet::box_selector::BoxSelection;
use ergo_lib::wallet::signing::TransactionContext;

use crate::node_interface::node_api::NodeApi;
use crate::oracle_config::ORACLE_CONFIG;
use crate::oracle_types::BlockHeight;
use crate::pool_config::{PredefinedDataPointSource, POOL_CONFIG};
use crate::spec_token::TokenIdKind;

const FEE_NANO: u64 = 1_100_000;
const TOKEN_BOX_NANO: u64 = 2_000_000;

pub fn split_wallet(node_api: &NodeApi, height: BlockHeight) -> Result<(), anyhow::Error> {
    let network_address = ORACLE_CONFIG.get_oracle_address();
    let address = network_address.to_base58();
    let inputs = node_api
        .node
        .unspent_boxes_by_address(&address, 0, 100)
        .map_err(|e| anyhow::anyhow!("unspent boxes: {e}"))?;
    if inputs.is_empty() {
        bail!("no unspent boxes");
    }

    let forbidden = forbidden_ids();
    let mut totals: HashMap<TokenId, u64> = HashMap::new();
    let mut erg_in: u64 = 0;
    println!("inputs {}", inputs.len());
    for b in &inputs {
        let toks = token_pairs(b);
        for (id, amt) in &toks {
            if forbidden.iter().any(|f| f == id) {
                bail!("refusing box {} — it holds an oracle seat token", b.box_id());
            }
            *totals.entry(id.clone()).or_insert(0) += *amt;
        }
        erg_in += *b.value.as_u64();
        println!(
            "  in {} value {} tokens {}",
            b.box_id(),
            b.value.as_u64(),
            toks.len()
        );
    }

    let reward_id = POOL_CONFIG.token_ids.reward_token_id.token_id();
    let mut reward_amt = totals.remove(&reward_id).unwrap_or(0);
    let other: Vec<(TokenId, u64)> = totals.into_iter().collect();

    let (n_small, small) = match POOL_CONFIG.data_point_source {
        // 4M covers a 10M→11.5M seat top-up plus the 1.1M datapoint fee (needs 2.6M).
        Some(PredefinedDataPointSource::NanoErgXau) => (1u64, 4_000_000u64),
        _ => (3u64, 4_000_000u64),
    };
    let mut token_groups: Vec<Vec<(TokenId, u64)>> = Vec::new();
    if reward_amt > 0 {
        token_groups.push(vec![(reward_id, reward_amt)]);
    }
    if !other.is_empty() {
        token_groups.push(other);
    }
    let token_nano = token_groups.len() as u64 * TOKEN_BOX_NANO;
    let small_nano = n_small * small;
    let need = FEE_NANO + token_nano + small_nano;
    if erg_in < need + 1_000_000 {
        bail!(
            "not enough ERG: have {erg_in}, need at least {} for pure boxes, token boxes and fee",
            need + 1_000_000
        );
    }
    let reserve = erg_in - need;

    let tree = network_address.address().script()?;
    let mut outputs: Vec<ErgoBoxCandidate> = Vec::new();
    // Lowest output index is what the datapoint selector spends first.
    for _ in 0..n_small {
        outputs.push(plain_box(&tree, small, height)?);
        println!("  out pure {small}");
    }
    outputs.push(plain_box(&tree, reserve, height)?);
    println!("  out pure reserve {reserve}");
    for group in &token_groups {
        outputs.push(token_box(&tree, TOKEN_BOX_NANO, group, height)?);
        println!(
            "  out tokens {} ids {}",
            TOKEN_BOX_NANO,
            group.len()
        );
    }
    // silence unused if reward was moved
    let _ = &mut reward_amt;

    let fee = BoxValue::try_from(FEE_NANO).unwrap();
    let selection = BoxSelection {
        boxes: inputs.clone().try_into().unwrap(),
        change_boxes: vec![],
    };
    let unsigned = ergo_lib::wallet::tx_builder::TxBuilder::new(
        selection,
        outputs,
        height.0,
        fee,
        network_address.address(),
    )
    .build()?;
    let ctx = TransactionContext::new(unsigned, inputs, vec![])?;
    let tx_id = node_api.sign_and_submit_transaction(ctx)?;
    println!("submitted {tx_id}");
    Ok(())
}

fn forbidden_ids() -> Vec<TokenId> {
    vec![
        POOL_CONFIG.token_ids.oracle_token_id.token_id(),
        POOL_CONFIG.token_ids.pool_nft_token_id.token_id(),
        POOL_CONFIG.token_ids.refresh_nft_token_id.token_id(),
        POOL_CONFIG.token_ids.update_nft_token_id.token_id(),
    ]
}

fn token_pairs(box_: &ErgoBox) -> Vec<(TokenId, u64)> {
    match box_.tokens.as_ref() {
        Some(tokens) => tokens
            .iter()
            .map(|t| (t.token_id.clone(), *t.amount.as_u64()))
            .collect(),
        None => Vec::new(),
    }
}

fn plain_box(
    tree: &ergo_lib::ergotree_ir::ergo_tree::ErgoTree,
    nano: u64,
    height: BlockHeight,
) -> Result<ErgoBoxCandidate, anyhow::Error> {
    let value = BoxValue::try_from(nano)?;
    Ok(ErgoBoxCandidateBuilder::new(value, tree.clone(), height.0).build()?)
}

fn token_box(
    tree: &ergo_lib::ergotree_ir::ergo_tree::ErgoTree,
    nano: u64,
    tokens: &[(TokenId, u64)],
    height: BlockHeight,
) -> Result<ErgoBoxCandidate, anyhow::Error> {
    let value = BoxValue::try_from(nano)?;
    let mut builder = ErgoBoxCandidateBuilder::new(value, tree.clone(), height.0);
    for (id, amt) in tokens {
        builder.add_token(Token {
            token_id: id.clone(),
            amount: TokenAmount::try_from(*amt)?,
        });
    }
    Ok(builder.build()?)
}
