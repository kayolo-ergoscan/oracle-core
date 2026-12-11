use crate::oracle_config::ORACLE_CONFIG;
use ergo_lib::chain::ergo_state_context::ErgoStateContext;
use ergo_lib::ergo_chain_types::Header;
use ergo_lib::ergo_chain_types::PreHeader;
use ergo_lib::chain::transaction::unsigned::UnsignedTransaction;
use ergo_lib::chain::transaction::{Transaction, TxId};
use ergo_lib::ergotree_ir::chain::ergo_box::box_value::BoxValue;
use ergo_lib::ergotree_ir::chain::ergo_box::ErgoBox;
use ergo_lib::ergotree_ir::chain::token::{Token, TokenId};
use ergo_lib::wallet::box_selector::{
    BoxSelection, BoxSelector, BoxSelectorError, ErgoBoxAssets, SimpleBoxSelector,
};
use ergo_lib::wallet::signing::TransactionContext;
use ergo_lib::wallet::{Wallet, WalletError};
use ergo_node_interface::scanning::NodeError;
use ergo_node_interface::{NodeInterface, P2PKAddressString};
use reqwest::Url;
use thiserror::Error;

pub trait NodeApiTrait {
    fn get_unspent_boxes_by_address_with_token_filter_option(
        &self,
        address: &P2PKAddressString,
        target_balance: BoxValue,
        target_tokens: Vec<Token>,
        filter_boxes_token_ids: Vec<TokenId>,
    ) -> Result<Vec<ErgoBox>, BoxSelectorError>;

    fn get_unspent_boxes_by_address(
        &self,
        address: &P2PKAddressString,
        target_balance: BoxValue,
        target_tokens: Vec<Token>,
    ) -> Result<Vec<ErgoBox>, BoxSelectorError>;

    /// Every unspent box at `address`, in node order. No selection.
    fn list_unspent_boxes(
        &self,
        address: &P2PKAddressString,
    ) -> Result<Vec<ErgoBox>, BoxSelectorError>;

    fn get_unspent_boxes_by_token_id(
        &self,
        token_id: &TokenId,
    ) -> Result<Vec<ErgoBox>, NodeApiError>;

    /// Outputs sitting in the mempool, and the box ids those txs spend.
    /// Empty when the node cannot be read. Confirmed-only callers stay unchanged.
    fn mempool_boxes(&self) -> (Vec<ErgoBox>, Vec<String>) {
        (Vec::new(), Vec::new())
    }

    fn get_state_context(&self) -> Result<ErgoStateContext, NodeApiError>;

    fn get_wallet(&self) -> Result<Wallet, NodeApiError>;

    fn sign_transaction(
        &self,
        transaction_context: TransactionContext<UnsignedTransaction>,
    ) -> Result<Transaction, NodeApiError>;

    fn submit_transaction(&self, tx: &Transaction) -> Result<TxId, NodeApiError>;

    fn sign_and_submit_transaction(
        &self,
        transaction_context: TransactionContext<UnsignedTransaction>,
    ) -> Result<TxId, NodeApiError>;
}

impl NodeApiTrait for NodeApi {
    fn get_unspent_boxes_by_address_with_token_filter_option(
        &self,
        address: &P2PKAddressString,
        target_balance: BoxValue,
        target_tokens: Vec<Token>,
        filter_boxes_token_ids: Vec<TokenId>,
    ) -> Result<Vec<ErgoBox>, BoxSelectorError> {
        self.get_unspent_boxes_by_address_with_token_filter_option(
            address,
            target_balance,
            target_tokens,
            filter_boxes_token_ids,
        )
    }

    fn get_unspent_boxes_by_address(
        &self,
        address: &P2PKAddressString,
        target_balance: BoxValue,
        target_tokens: Vec<Token>,
    ) -> Result<Vec<ErgoBox>, BoxSelectorError> {
        self.get_unspent_boxes_by_address(address, target_balance, target_tokens)
    }

    fn list_unspent_boxes(
        &self,
        address: &P2PKAddressString,
    ) -> Result<Vec<ErgoBox>, BoxSelectorError> {
        self.list_unspent_boxes(address)
    }

    fn get_unspent_boxes_by_token_id(
        &self,
        token_id: &TokenId,
    ) -> Result<Vec<ErgoBox>, NodeApiError> {
        self.get_all_unspent_boxes_by_token_id(token_id)
    }

    fn mempool_boxes(&self) -> (Vec<ErgoBox>, Vec<String>) {
        // 29 Nov 2026: without `limit` the node returns only the first 50 txs of its mempool, so
        // at busy times the L−2 guess could miss prices and the spent check could miss spends.
        // One request for the whole pool: one snapshot, no tx lost or doubled between pages.
        let json = match self.node.parse_response_to_json(
            self.node
                .send_get_req(&format!("/transactions/unconfirmed?limit={MEMPOOL_READ_LIMIT}")),
        ) {
            Ok(json) => json,
            Err(_) => return (Vec::new(), Vec::new()),
        };
        use crate::spec_token::TokenIdKind;
        let pool_nft: String = crate::pool_config::POOL_CONFIG
            .token_ids
            .pool_nft_token_id
            .token_id()
            .into();
        let mut spent = Vec::new();
        let mut outputs = Vec::new();
        for i in 0.. {
            let tx = &json[i];
            if tx.is_null() {
                break;
            }
            let refresh = carries_token(tx, &pool_nft);
            for j in 0.. {
                let inp = &tx["inputs"][j];
                if inp.is_null() {
                    break;
                }
                // 29 Nov 2026: a pending refresh of this pool (ours or another operator's) is not
                // a reason to leave a price out. It spends every price box of its round; after a
                // block without a refresh we dropped them all, found 0 prices and sent nothing,
                // while the other operator sent a rebuilt one (43 races in 4 days). Competing
                // refreshes are settled by the node (double spend: the heavier stays, at equal
                // weight the first). A new datapoint tx of the box's owner still drops its box.
                if refresh {
                    break;
                }
                if let Some(id) = inp["boxId"].as_str() {
                    spent.push(id.to_string());
                }
            }
            for j in 0.. {
                let out = &tx["outputs"][j];
                if out.is_null() {
                    break;
                }
                if let Ok(ergo_box) = serde_json::from_str::<ErgoBox>(&out.dump()) {
                    outputs.push(ergo_box);
                }
            }
        }
        (outputs, spent)
    }

    fn get_state_context(&self) -> Result<ErgoStateContext, NodeApiError> {
        self.get_state_context()
    }

    fn get_wallet(&self) -> Result<Wallet, NodeApiError> {
        self.get_wallet()
    }

    fn sign_transaction(
        &self,
        transaction_context: TransactionContext<UnsignedTransaction>,
    ) -> Result<Transaction, NodeApiError> {
        self.sign_transaction(transaction_context)
    }

    fn submit_transaction(&self, tx: &Transaction) -> Result<TxId, NodeApiError> {
        self.submit_transaction(tx)
    }

    fn sign_and_submit_transaction(
        &self,
        transaction_context: TransactionContext<UnsignedTransaction>,
    ) -> Result<TxId, NodeApiError> {
        self.sign_and_submit_transaction(transaction_context)
    }
}

/// More than a node's mempool holds (the reference node keeps 1000 by default).
const MEMPOOL_READ_LIMIT: u32 = 5000;

/// Does any output of this mempool tx (node JSON) carry `token_id`? For the pool NFT that means
/// the tx is a refresh of this pool.
fn carries_token(tx: &json::JsonValue, token_id: &str) -> bool {
    for j in 0.. {
        let out = &tx["outputs"][j];
        if out.is_null() {
            return false;
        }
        for k in 0.. {
            let asset = &out["assets"][k];
            if asset.is_null() {
                break;
            }
            if asset["tokenId"].as_str() == Some(token_id) {
                return true;
            }
        }
    }
    false
}

pub struct NodeApi {
    pub node: NodeInterface,
}

impl NodeApi {
    pub fn new(node_url: &Url) -> Self {
        let node = NodeInterface::from_url("", node_url.clone());
        Self { node }
    }

    /// Get unspent boxes by address with token filter option
    /// Output boxes and spent box ids of the one block the node has at `height`.
    /// `None` when there is no single block there or the answer is unreadable: the caller
    /// then keeps what it had. Two plain GETs to the local node, no index involved.
    pub fn block_boxes_at(&self, height: u64) -> Option<(Vec<ErgoBox>, Vec<String>)> {
        let ids = self
            .node
            .parse_response_to_json(self.node.send_get_req(format!("/blocks/at/{height}").as_str()))
            .ok()?;
        let header_id = if ids.len() == 1 {
            let id = ids[0].as_str()?.to_string();
            crate::p2p_push::note_checked_header(height, &id);
            id
        } else {
            // Two headers at this height (a short fork): take the one on the best chain.
            let best = self
                .node
                .parse_response_to_json(self.node.send_get_req("/blocks/lastHeaders/1"))
                .ok()?;
            let best = &best[0];
            if best["height"].as_u64()? != height {
                return None;
            }
            best["id"].as_str()?.to_string()
        };
        let json = self
            .node
            .parse_response_to_json(
                self.node
                    .send_get_req(format!("/blocks/{header_id}/transactions").as_str()),
            )
            .ok()?;
        let txs = &json["transactions"];
        if txs.is_null() {
            return None;
        }
        let mut spent = Vec::new();
        let mut outputs = Vec::new();
        for i in 0.. {
            let tx = &txs[i];
            if tx.is_null() {
                break;
            }
            for j in 0.. {
                let inp = &tx["inputs"][j];
                if inp.is_null() {
                    break;
                }
                if let Some(id) = inp["boxId"].as_str() {
                    spent.push(id.to_string());
                }
            }
            for j in 0.. {
                let out = &tx["outputs"][j];
                if out.is_null() {
                    break;
                }
                if let Ok(ergo_box) = serde_json::from_str::<ErgoBox>(&out.dump()) {
                    outputs.push(ergo_box);
                }
            }
        }
        Some((outputs, spent))
    }

    /// Whether the local node holds `box_id` in its UTXO set now (`GET /utxo/byId`, no index):
    /// `Some(true)` on 200, `Some(false)` on 404, `None` on anything else.
    pub fn box_in_utxo(&self, box_id: &str) -> Option<bool> {
        let resp = self
            .node
            .send_get_req(format!("/utxo/byId/{box_id}").as_str())
            .ok()?;
        match resp.status().as_u16() {
            200 => Some(true),
            404 => Some(false),
            _ => None,
        }
    }

    pub fn get_unspent_boxes_by_address_with_token_filter_option(
        &self,
        address: &P2PKAddressString,
        target_balance: BoxValue,
        target_tokens: Vec<Token>,
        filter_boxes_token_ids: Vec<TokenId>,
    ) -> Result<Vec<ErgoBox>, BoxSelectorError> {
        let default_limit = 100;
        let box_selector = SimpleBoxSelector::new();
        let mut unspent_boxes: Vec<ErgoBox> = vec![];
        let mut offset = 0;
        let mut selection: Option<Result<BoxSelection<ErgoBox>, BoxSelectorError>> = None;
        loop {
            let boxes = self
                .node
                .unspent_boxes_by_address(address, offset, default_limit);
            if boxes.is_ok() {
                let boxes_clone = boxes.unwrap().clone();
                if boxes_clone.is_empty() {
                    break;
                }
                for box_ in boxes_clone.iter() {
                    let tokens = box_.tokens().clone();
                    if tokens.is_none() {
                        unspent_boxes.push(box_.clone());
                    } else {
                        let tokens = tokens.unwrap().to_vec();
                        if tokens
                            .iter()
                            .any(|token| filter_boxes_token_ids.contains(&token.token_id))
                        {
                            continue;
                        }
                        unspent_boxes.push(box_.clone());
                    }
                }
                let local_selection = box_selector.select(
                    unspent_boxes.clone(),
                    target_balance,
                    target_tokens.as_slice(),
                );
                selection = Some(local_selection.clone());
                if local_selection.is_ok() {
                    break;
                }
                offset += default_limit;
            } else {
                break;
            }
        }
        log::trace!("get_unspent_boxes_by_address_with_token_filter_option for address: {:#?} and found {:#?} boxes", address, unspent_boxes.len());
        // No page at all: the node answered with an error or an empty list (e.g. right after a
        // block, before its index has the new boxes). Stock code unwrapped None here and the
        // whole process exited. An error skips this turn; the loop asks again on the next tick.
        match selection {
            Some(selection) => Ok(selection?.boxes.to_vec()),
            None => {
                log::warn!("No unspent boxes from the node for {address}, skipping this turn");
                Err(BoxSelectorError::NotEnoughCoins(*target_balance.as_u64()))
            }
        }
    }

    /// Get unspent boxes by address
    pub fn get_unspent_boxes_by_address(
        &self,
        address: &P2PKAddressString,
        target_balance: BoxValue,
        target_tokens: Vec<Token>,
    ) -> Result<Vec<ErgoBox>, BoxSelectorError> {
        let default_limit = 100;
        let box_selector = SimpleBoxSelector::new();
        let mut unspent_boxes: Vec<ErgoBox> = vec![];
        let mut offset = 0;
        let mut selection: Option<Result<BoxSelection<ErgoBox>, BoxSelectorError>> = None;
        loop {
            let boxes = self
                .node
                .unspent_boxes_by_address(address, offset, default_limit);
            if boxes.is_ok() {
                let mut boxes_clone = boxes.unwrap().clone();
                if boxes_clone.is_empty() {
                    break;
                }
                unspent_boxes.append(&mut boxes_clone);
                let local_selection = box_selector.select(
                    unspent_boxes.clone(),
                    target_balance,
                    target_tokens.as_slice(),
                );
                selection = Some(local_selection.clone());
                if local_selection.is_ok() {
                    break;
                }
                offset += default_limit;
            } else {
                break;
            }
        }
        log::trace!(
            "get_unspent_boxes_by_address for address: {:#?} and found {:#?} boxes",
            address,
            unspent_boxes.len()
        );
        // No page at all: the node answered with an error or an empty list (e.g. right after a
        // block, before its index has the new boxes). Stock code unwrapped None here and the
        // whole process exited. An error skips this turn; the loop asks again on the next tick.
        match selection {
            Some(selection) => Ok(selection?.boxes.to_vec()),
            None => {
                log::warn!("No unspent boxes from the node for {address}, skipping this turn");
                Err(BoxSelectorError::NotEnoughCoins(*target_balance.as_u64()))
            }
        }
    }

    fn list_unspent_boxes(
        &self,
        address: &P2PKAddressString,
    ) -> Result<Vec<ErgoBox>, BoxSelectorError> {
        let page = 100u64;
        let mut all = Vec::new();
        let mut offset = 0u64;
        loop {
            let batch = match self.node.unspent_boxes_by_address(address, offset, page) {
                Ok(batch) => batch,
                Err(_) => break,
            };
            if batch.is_empty() {
                break;
            }
            let n = batch.len() as u64;
            all.extend(batch);
            if n < page {
                break;
            }
            offset += n;
        }
        Ok(all)
    }

    /// Get unspent boxes by token id
    pub fn get_all_unspent_boxes_by_token_id(
        &self,
        token_id: &TokenId,
    ) -> Result<Vec<ErgoBox>, NodeApiError> {
        let default_limit = 100;
        let mut unspent_boxes: Vec<ErgoBox> = vec![];
        let mut offset = 0;
        loop {
            let boxes = self
                .node
                .unspent_boxes_by_token_id(token_id, offset, default_limit);
            if boxes.is_ok() {
                let mut boxes_clone = boxes.unwrap().clone();
                if boxes_clone.is_empty() {
                    break;
                }
                unspent_boxes.append(&mut boxes_clone);
                offset += default_limit;
            } else {
                // 16 Nov 2026: this error used to vanish into a short list. One refresh build
                // saw no confirmed prices while three were in the chain; say so in the log.
                if let Err(err) = &boxes {
                    let id: String = (*token_id).into();
                    log::warn!(
                        "Index read failed for token {}… at offset {offset}, {} boxes so far: {err}",
                        id.get(..8).unwrap_or(&id),
                        unspent_boxes.len()
                    );
                }
                break;
            }
        }
        log::trace!(
            "get_unspent_boxes_by_token_id for token: {:#?} and found {:#?} boxes",
            token_id,
            unspent_boxes.len()
        );
        Ok(unspent_boxes)
    }

    /// Get the current state context of the Ergo blockchain.
    pub fn get_state_context(&self) -> Result<ErgoStateContext, NodeApiError> {
        Ok(self.node.get_state_context()?)
    }

    /// Get the wallet instance from the oracle secrets.
    pub fn get_wallet(&self) -> Result<Wallet, NodeApiError> {
        let secret = ORACLE_CONFIG.get_oracle_secret_key();
        Ok(Wallet::from_secrets(vec![secret]))
    }

    /// Sign an `UnsignedTransaction` and return the signed `Transaction`.
    pub fn sign_transaction(
        &self,
        transaction_context: TransactionContext<UnsignedTransaction>,
    ) -> Result<Transaction, NodeApiError> {
        log::trace!(
            "Signing transaction: {}",
            serde_json::to_string_pretty(&transaction_context.spending_tx).unwrap()
        );
        let wallet = self.get_wallet()?;
        let signed_tx =
            wallet.sign_transaction(transaction_context, &self.node.get_state_context()?, None);
        match signed_tx {
            Ok(tx) => {
                log::trace!(
                    "Signed transaction: {}",
                    serde_json::to_string_pretty(&tx).unwrap()
                );
                Ok(tx)
            }
            Err(wallet_err) => {
                log::error!("Sign Transaction Failed: {}", wallet_err);
                Err(NodeApiError::WalletError(wallet_err))
            }
        }
    }

    /// Submit a signed `Transaction` to the mempool.
    pub fn submit_transaction(&self, tx: &Transaction) -> Result<TxId, NodeApiError> {
        Ok(self.node.submit_transaction(tx)?)
    }

    /// Sign an `UnsignedTransaction` and submit the signed `Transaction` to the mempool.
    pub fn sign_and_submit_transaction(
        &self,
        transaction_context: TransactionContext<UnsignedTransaction>,
    ) -> Result<TxId, NodeApiError> {
        let tx = self.sign_transaction(transaction_context)?;
        self.submit_transaction(&tx)
    }

    /// Datapoint only. Local node first. Peers get the same bytes afterwards
    /// and a peer error does not undo the local accept. Refresh does not use this.
    pub fn sign_submit_datapoint(
        &self,
        transaction_context: TransactionContext<UnsignedTransaction>,
    ) -> Result<TxId, NodeApiError> {
        let tx = self.sign_transaction(transaction_context)?;
        // 29 Nov 2026, P2P: our node gets the bytes by P2P first (flag file on). REST as
        // before right after; when P2P already delivered, the node answers "already in the mempool".
        let p2p = crate::p2p_push::push_datapoint(&tx);
        match self.submit_transaction(&tx) {
            Ok(_) => {}
            Err(err)
                if p2p == crate::p2p_push::PushOutcome::Accepted
                    && crate::node_interface::refresh_broadcast::tx_already_pooled(&format!(
                        "{err:?}"
                    )) => {}
            Err(err) => return Err(err),
        }
        let tx_json = serde_json::to_string(&tx).unwrap_or_default();
        if !tx_json.is_empty() {
            crate::node_interface::refresh_broadcast::fanout_datapoint_to_peers(
                ORACLE_CONFIG.node_url.as_str(),
                &tx_json,
            );
        }
        Ok(tx.id())
    }

    /// Sign a refresh as the next block will. `get_state_context` copies the last
    /// header's height, so a script that is legal only at tip+1 reduces to false.
    /// The mempool checks that same tx against tip+1. Datapoint publishes stay
    /// on the unbumped context.
    /// Headers cached for this tip, otherwise one request to the node.
    fn context_for_sign(&self) -> Result<ErgoStateContext, NodeApiError> {
        if let Some(tip) = crate::height_watch::current_tip() {
            if let Some(body) = crate::height_watch::headers_body(tip) {
                if let Some(ctx) = context_from_last_headers(&body) {
                    if u64::from(ctx.pre_header.height) == tip {
                        log::info!("Refresh sign from cached headers: tip={tip}");
                        return Ok(ctx);
                    }
                }
            }
        }
        self.get_state_context()
    }

    /// Sign for an exact inclusion height. Used on L−2 so the bytes are ready
    /// for the legal block before that block's header exists.
    pub fn sign_refresh_for_inclusion(
        &self,
        transaction_context: TransactionContext<UnsignedTransaction>,
        inclusion: u32,
    ) -> Result<(TxId, String), NodeApiError> {
        self.sign_refresh(transaction_context, Some(inclusion))
    }

    /// Sign once for the next block. Does not talk to the mempool.
    pub fn sign_refresh_for_next_block(
        &self,
        transaction_context: TransactionContext<UnsignedTransaction>,
    ) -> Result<(TxId, String), NodeApiError> {
        self.sign_refresh(transaction_context, None)
    }

    fn sign_refresh(
        &self,
        transaction_context: TransactionContext<UnsignedTransaction>,
        inclusion: Option<u32>,
    ) -> Result<(TxId, String), NodeApiError> {
        let mut ctx = self.context_for_sign()?;
        ctx.pre_header.height = inclusion.unwrap_or(ctx.pre_header.height.saturating_add(1));
        let wallet = self.get_wallet()?;
        let signed_tx = wallet
            .sign_transaction(transaction_context, &ctx, None)
            .map_err(|wallet_err| {
                log::error!("Sign Transaction Failed: {}", wallet_err);
                NodeApiError::WalletError(wallet_err)
            })?;
        let tx_json = serde_json::to_string(&signed_tx).map_err(|_| {
            NodeApiError::Broadcast("failed to encode the signed refresh".to_string())
        })?;
        let tx_id = signed_tx.id();
        // The P2P datagram is built here, off the race (see `p2p_push::REFRESH_JOBS`).
        crate::p2p_push::prepare_refresh_job(&signed_tx);
        log::info!(
            "Refresh tx shape: inputs={} json={}",
            signed_tx.inputs.len(),
            tx_json.len()
        );
        Ok((tx_id, tx_json))
    }

    /// POST bytes that were already signed for this header.
    pub fn post_refresh_json(&self, tx_id: &str, tx_json: &str) -> Result<(), NodeApiError> {
        if refresh_post_held(tx_id) {
            if refresh_seen_in_mempool(tx_id) {
                refresh_post_clear(tx_id);
                if let Some(tip) = crate::height_watch::current_tip() {
                    crate::note_refresh_sent(tip);
                }
                return Ok(());
            }
            return Err(NodeApiError::Broadcast(
                "submit still in flight, not posting again".to_string(),
            ));
        }
        let local = ORACLE_CONFIG.node_url.as_str();
        let outcomes = crate::node_interface::refresh_broadcast::broadcast_refresh_json(
            local,
            tx_id,
            tx_json,
        );
        self.finish_refresh_post(tx_id, outcomes)
    }

    /// Same result as `post_refresh_json` after the HTTP call has already returned.
    /// Used when that call ran on another thread.
    pub fn finish_refresh_post(
        &self,
        tx_id: &str,
        outcomes: Vec<crate::node_interface::refresh_broadcast::SubmitOutcome>,
    ) -> Result<(), NodeApiError> {
        let ok = outcomes.iter().filter(|row| row.ok).count();
        log::info!(
            "Refresh broadcast: tx={} ok={} fail={}",
            tx_id,
            ok,
            outcomes.len().saturating_sub(ok)
        );
        if ok == 0 {
            let detail = outcomes
                .first()
                .map(|row| row.detail.clone())
                .unwrap_or_else(|| "no submit target".to_string());
            if crate::node_interface::refresh_broadcast::tx_already_pooled(&detail) {
                log::info!("Refresh already in mempool: tx={tx_id}");
                refresh_post_clear(tx_id);
                if let Some(tip) = crate::height_watch::current_tip() {
                    crate::note_refresh_sent(tip);
                }
                return Ok(());
            }
            if crate::node_interface::refresh_broadcast::submit_in_flight(&detail) {
                refresh_post_hold(tx_id);
            }
            return Err(NodeApiError::Broadcast(detail));
        }
        refresh_post_clear(tx_id);
        if let Some(tip) = crate::height_watch::current_tip() {
            crate::note_refresh_sent(tip);
        }
        Ok(())
    }

    /// Same bytes, local node only. Used while creationHeight is still ahead.
    pub fn post_refresh_local(&self, tx_id: &str, tx_json: &str) -> Result<(), NodeApiError> {
        if refresh_post_held(tx_id) {
            if refresh_seen_in_mempool(tx_id) {
                refresh_post_clear(tx_id);
                if let Some(tip) = crate::height_watch::current_tip() {
                    crate::note_refresh_sent(tip);
                }
                return Ok(());
            }
            return Err(NodeApiError::Broadcast(
                "submit still in flight, not posting again".to_string(),
            ));
        }
        let client = crate::node_interface::refresh_broadcast::local_client().ok_or_else(|| {
            NodeApiError::Broadcast("http client could not be built".to_string())
        })?;
        let outcome = crate::node_interface::refresh_broadcast::submit_local_refresh(
            client,
            ORACLE_CONFIG.node_url.as_str(),
            tx_json,
        );
        if outcome.ok
            || crate::node_interface::refresh_broadcast::tx_already_pooled(&outcome.detail)
        {
            if !outcome.ok {
                log::info!("Refresh already in mempool: tx={tx_id}");
            }
            refresh_post_clear(tx_id);
            if let Some(tip) = crate::height_watch::current_tip() {
                crate::note_refresh_sent(tip);
            }
            return Ok(());
        }
        if crate::node_interface::refresh_broadcast::submit_in_flight(&outcome.detail) {
            refresh_post_hold(tx_id);
        }
        Err(NodeApiError::Broadcast(outcome.detail))
    }

    pub fn sign_and_submit_for_next_block(
        &self,
        transaction_context: TransactionContext<UnsignedTransaction>,
    ) -> Result<TxId, NodeApiError> {
        let (tx_id, tx_json) = self.sign_refresh_for_next_block(transaction_context)?;
        self.post_refresh_json(&tx_id.to_string(), &tx_json)?;
        Ok(tx_id)
    }

    /// Waits for the indexer to sync. This function will block until the indexer is fully synced.
    pub fn wait_for_indexer_sync(&self) -> Result<(), NodeApiError> {
        let indexer_status = self.node.indexer_status()?;
        if indexer_status.is_sync {
            log::debug!("Your indexer is already synced.");
            return Ok(());
        }
        Ok(loop {
            if indexer_status.is_sync {
                log::debug!("Your indexer synced successfully.");
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        })
    }
}

fn context_from_last_headers(body: &str) -> Option<ErgoStateContext> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let arr = value.as_array()?;
    let mut headers = Vec::with_capacity(arr.len());
    for item in arr {
        let header: Header = serde_json::from_str(&item.to_string()).ok()?;
        headers.push(header);
    }
    if headers.len() != 10 {
        return None;
    }
    // `/blocks/lastHeaders` comes back oldest-first. The state context wants
    // the newest header in front. Same order as `NodeInterface::get_state_context`.
    headers.reverse();
    let ten: [Header; 10] = headers.try_into().ok()?;
    let pre_header = PreHeader::from(ten[0].clone());
    Some(ErgoStateContext::new(pre_header, ten))
}

const REFRESH_HOLD: std::time::Duration = std::time::Duration::from_secs(8);

struct RefreshHold {
    tx_id: String,
    since: std::time::Instant,
}

static REFRESH_POST_HOLD: std::sync::Mutex<Option<RefreshHold>> = std::sync::Mutex::new(None);

fn refresh_post_hold(tx_id: &str) {
    *REFRESH_POST_HOLD.lock().unwrap() = Some(RefreshHold {
        tx_id: tx_id.to_string(),
        since: std::time::Instant::now(),
    });
}

fn refresh_post_clear(tx_id: &str) {
    let mut hold = REFRESH_POST_HOLD.lock().unwrap();
    if hold.as_ref().is_some_and(|row| row.tx_id == tx_id) {
        *hold = None;
    }
}

/// True while a timed-out submit of this tx must not be posted again.
fn refresh_post_held(tx_id: &str) -> bool {
    let hold = REFRESH_POST_HOLD.lock().unwrap();
    hold.as_ref()
        .is_some_and(|row| row.tx_id == tx_id && row.since.elapsed() < REFRESH_HOLD)
}

fn refresh_seen_in_mempool(tx_id: &str) -> bool {
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
    else {
        return false;
    };
    let url = format!(
        "{}/transactions/unconfirmed/byTransactionId/{tx_id}",
        ORACLE_CONFIG.node_url.as_str().trim_end_matches('/')
    );
    match client.get(url).send() {
        Ok(resp) => resp.status().is_success(),
        Err(_) => false,
    }
}

#[derive(Debug, Error)]
pub enum NodeApiError {
    #[error("Node error: {0}")]
    NodeInterfaceError(#[from] NodeError),
    #[error("Wallet error: {0}")]
    WalletError(#[from] WalletError),
    #[error("Refresh broadcast failed: {0}")]
    Broadcast(String),
}

#[cfg(test)]
mod carries_token_tests {
    use super::carries_token;

    #[test]
    fn a_refresh_is_told_by_the_pool_nft_in_its_outputs() {
        let refresh = json::parse(
            r#"{"inputs":[{"boxId":"pool"},{"boxId":"p1"}],
                "outputs":[{"assets":[{"tokenId":"POOLNFT","amount":1},{"tokenId":"rt","amount":5}]},{"assets":[]}]}"#,
        )
        .unwrap();
        let datapoint = json::parse(
            r#"{"inputs":[{"boxId":"p1"}],"outputs":[{"assets":[{"tokenId":"ORACLE","amount":1}]},{"assets":[]}]}"#,
        )
        .unwrap();
        assert!(carries_token(&refresh, "POOLNFT"));
        assert!(!carries_token(&datapoint, "POOLNFT"));
        assert!(!carries_token(&json::parse(r#"{"inputs":[],"outputs":[]}"#).unwrap(), "POOLNFT"));
    }
}
