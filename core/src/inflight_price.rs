//! Remember the datapoint tx we just submitted.
//! While that tx is still unconfirmed, do not build another and do not raise the fee.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::Duration;

use ergo_lib::ergotree_ir::chain::ergo_box::box_value::BoxValue;
use reqwest::blocking::Client;

use crate::oracle_config::DATAPOINT_FEE;
use crate::oracle_config::ORACLE_CONFIG;

struct InflightPrice {
    pool_creation: u64,
    tx_id: String,
    submitted_at_tip: u64,
}

static FEE_BUMP: AtomicU64 = AtomicU64::new(0);
static RETRY_TIP: AtomicU64 = AtomicU64::new(0);

static INFLIGHT: Mutex<Option<InflightPrice>> = Mutex::new(None);
static LAST_SIGNED: Mutex<Option<String>> = Mutex::new(None);
static HOLD_LOGGED: Mutex<Option<String>> = Mutex::new(None);

/// Called after the node accepts a datapoint tx. Bound to the pool on the next line of the loop.
pub(crate) fn note_signed_datapoint(tx_id: String) {
    *LAST_SIGNED.lock().unwrap() = Some(tx_id);
}

/// A datapoint tx for our seat found in the mempool, not posted by this run (29 Nov 2026: after
/// a restart). Held like our own: no second datapoint and no fee bump while it is there.
pub(crate) fn adopt_waiting_datapoint(pool_creation: u64, tip: u64, tx_id: String) {
    log::info!(
        "Datapoint: tx {tx_id} for our seat is already in the mempool (posted before this run), not building another"
    );
    *INFLIGHT.lock().unwrap() = Some(InflightPrice {
        pool_creation,
        tx_id,
        submitted_at_tip: tip,
    });
}

pub(crate) fn bind_signed_datapoint(pool_creation: u64, tip: u64) {
    let Some(tx_id) = LAST_SIGNED.lock().unwrap().take() else {
        return;
    };
    *INFLIGHT.lock().unwrap() = Some(InflightPrice {
        pool_creation,
        tx_id,
        submitted_at_tip: tip,
    });
}

/// One new price attempt per tip. The 50ms loop must not mint another tx each pass.
pub(crate) fn claim_price_retry(tip: u64) -> bool {
    RETRY_TIP.swap(tip, Ordering::Relaxed) != tip
}

pub(crate) fn datapoint_tx_fee() -> BoxValue {
    let extra = FEE_BUMP.load(Ordering::Relaxed);
    if extra == 0 {
        return *DATAPOINT_FEE;
    }
    let Ok(add) = BoxValue::try_from(extra) else {
        return *DATAPOINT_FEE;
    };
    DATAPOINT_FEE.checked_add(&add).unwrap_or(*DATAPOINT_FEE)
}

pub(crate) fn reset_price_retry_fee() {
    FEE_BUMP.store(0, Ordering::Relaxed);
}

pub(crate) fn inflight_tx_id(pool_creation: u64) -> Option<String> {
    INFLIGHT.lock().unwrap().as_ref().and_then(|row| {
        if row.pool_creation == pool_creation {
            Some(row.tx_id.clone())
        } else {
            None
        }
    })
}

/// One info line per tip. The 200ms poll must not flood the log.
pub(crate) fn log_refresh_watch_once(tip: u64) {
    static LAST: Mutex<u64> = Mutex::new(0);
    let mut last = LAST.lock().unwrap();
    if *last == tip {
        return;
    }
    *last = tip;
    log::info!("Refresh watch, exchanges paused: tip={tip}");
}

/// One info line per tx id. The 200ms poll must not flood the log.
pub(crate) fn log_price_hold_once(tip: u64, tx_id: &str) {
    let mut logged = HOLD_LOGGED.lock().unwrap();
    if logged.as_deref() == Some(tx_id) {
        return;
    }
    log::info!("Datapoint already in mempool, not rebuilding: tip={tip} tx={tx_id}");
    *logged = Some(tx_id.to_string());
}

/// `GET /transactions/unconfirmed/byTransactionId` on the local node. No api key.
/// 2xx: still in the mempool. 404: gone, publish again.
/// A transport error counts as still there so one blip does not start an exchange fetch.
pub(crate) fn unconfirmed_tx_present(tx_id: &str) -> bool {
    let client = match Client::builder().timeout(Duration::from_millis(400)).build() {
        Ok(client) => client,
        Err(_) => return true,
    };
    let url = format!(
        "{}/transactions/unconfirmed/byTransactionId/{tx_id}",
        ORACLE_CONFIG.node_url.as_str().trim_end_matches('/')
    );
    match client.get(url).send() {
        Ok(resp) => resp.status().is_success(),
        Err(_) => true,
    }
}
