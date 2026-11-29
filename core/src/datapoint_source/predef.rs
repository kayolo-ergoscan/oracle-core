use std::sync::Mutex;
use std::time::Duration;

use crate::oracle_types::Rate;

use super::ada_usd::usd_lovelace_sources;
use super::aggregator::fetch_aggregated;
use super::erg_btc::nanoerg_btc_sources;
use super::erg_usd::nanoerg_usd_sources;
use super::erg_xau::nanoerg_kgau_sources;
use super::DataPointSourceError;
use super::PredefinedDataPointSource;

/// Fresh exchange reads must finish inside this, or the last good price is used.
const PRICE_BUDGET: Duration = Duration::from_secs(2);

static LAST_PRICE: Mutex<Option<i64>> = Mutex::new(None);

/// A fresh read wins. A failed or slow read keeps the post moving with the last good price.
pub(crate) fn resolve_price(fresh: Result<i64, ()>, last: Option<i64>) -> Result<i64, ()> {
    match fresh {
        Ok(rate) => Ok(rate),
        Err(()) => last.ok_or(()),
    }
}

fn remember_price(rate: i64) {
    *LAST_PRICE.lock().unwrap() = Some(rate);
}

fn last_price() -> Option<i64> {
    *LAST_PRICE.lock().unwrap()
}

pub fn sync_fetch_predef_source_aggregated(
    predef_datasource: &PredefinedDataPointSource,
) -> Result<Rate, DataPointSourceError> {
    if let Some(rate) = last_price() {
        log::info!("Datapoint using last price: {rate}");
        return Ok(rate.into());
    }
    let Some(rate) = read_exchanges(predef_datasource) else {
        return Err(DataPointSourceError::NoDataPoints);
    };
    remember_price(rate);
    Ok(rate.into())
}

/// One exchange read for the next slot. Does not post a transaction.
pub fn warm_price_cache(predef_datasource: &PredefinedDataPointSource) {
    let Some(rate) = read_exchanges(predef_datasource) else {
        return;
    };
    if last_price() != Some(rate) {
        log::info!("Datapoint price refreshed: {rate}");
    }
    remember_price(rate);
}

fn read_exchanges(predef_datasource: &PredefinedDataPointSource) -> Option<i64> {
    let tokio_runtime = tokio::runtime::Runtime::new().unwrap();
    tokio_runtime.block_on(async {
        match tokio::time::timeout(
            PRICE_BUDGET,
            fetch_predef_source_aggregated(predef_datasource),
        )
        .await
        {
            Ok(Ok(rate)) => Some(rate),
            Ok(Err(_)) | Err(_) => None,
        }
    })
}

async fn fetch_predef_source_aggregated(
    predef_datasource: &PredefinedDataPointSource,
) -> Result<i64, DataPointSourceError> {
    let rate_float = match predef_datasource {
        PredefinedDataPointSource::NanoErgUsd => {
            fetch_aggregated(nanoerg_usd_sources()).await?.rate
        }
        PredefinedDataPointSource::NanoErgXau => {
            fetch_aggregated(nanoerg_kgau_sources()).await?.rate
        }
        PredefinedDataPointSource::NanoAdaUsd => {
            fetch_aggregated(usd_lovelace_sources()).await?.rate
        }
        PredefinedDataPointSource::NanoErgBTC => {
            fetch_aggregated(nanoerg_btc_sources()).await?.rate
        }
    };
    Ok(rate_float as i64)
}

#[cfg(test)]
mod tests {
    use super::resolve_price;

    #[test]
    fn fresh_price_is_kept() {
        assert_eq!(resolve_price(Ok(10), Some(4)), Ok(10));
    }

    #[test]
    fn slow_or_failed_read_uses_the_last_price() {
        assert_eq!(resolve_price(Err(()), Some(4)), Ok(4));
    }

    #[test]
    fn no_price_at_all_stays_an_error() {
        assert_eq!(resolve_price(Err(()), None), Err(()));
    }
}
