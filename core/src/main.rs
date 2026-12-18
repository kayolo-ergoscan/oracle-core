// Coding conventions
#![allow(dead_code)]
#![allow(clippy::redundant_clone)]
#![allow(clippy::ptr_arg)]
#![allow(clippy::unit_arg)]
#![forbid(unsafe_code)]
#![deny(non_upper_case_globals)]
#![deny(non_camel_case_types)]
#![deny(non_snake_case)]
#![deny(unused_mut)]
#![deny(unused_imports)]
#![deny(clippy::wildcard_enum_match_arm)]
#![deny(clippy::todo)]
#![deny(clippy::unimplemented)]
// #![allow(clippy::correctness)]
// #![allow(clippy::almost_swapped)]

#[macro_use]
extern crate lazy_static;

mod action_report;
mod actions;
mod address_util;
mod api;
mod box_kind;
mod cli_commands;
mod contracts;
mod datapoint_source;
mod inflight_price;
mod mempool_oracle;
mod default_parameters;
mod explorer_api;
mod get_boxes;
mod height_watch;
mod logging;
mod metrics;
mod migrate;
mod monitor;
mod node_interface;
mod oracle_config;
mod oracle_state;
mod oracle_types;
mod p2p_push;
mod pool_commands;
mod prepared_refresh;
mod pool_config;
mod serde;
mod spec_token;
mod state;
mod util;

#[cfg(test)]
mod tests;

use crate::actions::execute_action;
use crate::address_util::pks_to_network_addresses;
use crate::api::start_rest_server;
use crate::box_kind::BallotBox;
use crate::contracts::ballot::BallotContract;
use crate::default_parameters::print_contract_hashes;
use crate::get_boxes::TokenFetchRegistry;
use crate::migrate::check_migration_to_split_config;
use crate::oracle_config::OracleConfig;
use crate::oracle_config::DEFAULT_ORACLE_CONFIG_FILE_NAME;
use crate::oracle_config::ORACLE_CONFIG_FILE_PATH;
use crate::oracle_config::ORACLE_CONFIG_OPT;
use crate::pool_config::POOL_CONFIG_FILE_PATH;
use action_report::ActionReportStorage;
use action_report::PoolActionReport;
use actions::PoolAction;
use anyhow::Context;
use clap::{Parser, Subcommand};
use crossbeam::channel::bounded;
use datapoint_source::RuntimeDataPointSource;
use ergo_lib::ergo_chain_types::Digest32;
use ergo_lib::ergotree_ir::chain::address::NetworkAddress;
use ergo_lib::ergotree_ir::chain::address::NetworkPrefix;
use ergo_lib::ergotree_ir::chain::token::TokenAmount;
use ergo_lib::ergotree_ir::chain::token::TokenId;
use log::error;
use log::LevelFilter;
use metrics::start_metrics_server;
use metrics::update_metrics;
use node_interface::node_api::NodeApi;
use oracle_config::ORACLE_CONFIG;
use oracle_state::OraclePool;
use oracle_types::BlockHeight;
use oracle_types::EpochLength;
use pool_commands::build_action;
use pool_commands::PoolCommand;
use pool_commands::publish_datapoint::PublishDatapointActionError;
use pool_commands::refresh::RefreshActionError;
use pool_commands::PoolCommandError;
use pool_config::DEFAULT_POOL_CONFIG_FILE_NAME;
use pool_config::POOL_CONFIG;
use spec_token::RewardTokenId;
use spec_token::SpecToken;
use spec_token::TokenIdKind;
use inflight_price::bind_signed_datapoint;
use inflight_price::claim_price_retry;
use inflight_price::inflight_tx_id;
use inflight_price::log_price_hold_once;
use inflight_price::log_refresh_watch_once;
use inflight_price::reset_price_retry_fee;
use inflight_price::unconfirmed_tx_present;
use state::first_legal_refresh_height;
use state::price_hold_fast;
use state::price_post_too_late;
use state::pool_stands;
use state::process;
use state::refresh_watch_pause_ms;
use state::PoolState;
use std::convert::TryFrom;
use std::env;
use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::RwLock;
use std::time::Duration;

const APP_VERSION: &str = concat!(
    "v",
    env!("CARGO_PKG_VERSION"),
    "+",
    env!("GIT_COMMIT_HASH"),
    " ",
    env!("GIT_COMMIT_DATE")
);

#[derive(Debug, Parser)]
#[clap(author, version = APP_VERSION, about, long_about = None)]
struct Args {
    #[clap(subcommand)]
    command: Command,
    /// Increase the logging verbosity
    #[clap(short, long)]
    verbose: bool,
    /// Set path of oracle configuration file to use. Default is ./oracle_config.yaml
    #[clap(long)]
    oracle_config_file: Option<String>,
    /// Set path of pool configuration file to use. Default is ./pool_config.yaml
    #[clap(long)]
    pool_config_file: Option<String>,
    /// Set folder path for the data files (logs). Default is the current folder.
    #[clap(short, long)]
    data_dir: Option<String>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Generate oracle_config.yaml with default settings.
    GenerateOracleConfig,
    /// Bootstrap a new oracle-pool or generate a bootstrap config template file using default
    /// contract scripts and parameters.
    Bootstrap {
        /// The name of the bootstrap config file.
        yaml_config_name: String,
        #[clap(short, long)]
        /// Set this flag to output a bootstrap config template file to the given filename. If
        /// filename already exists, return error.
        generate_config_template: bool,
    },

    /// Run the oracle-pool
    Run {
        /// Run in read-only mode
        #[clap(long)]
        read_only: bool,
        #[clap(long)]
        /// Set this flag to enable the REST API. NOTE: SSL is not used!
        enable_rest_api: bool,
    },

    /// Send reward tokens accumulated in the oracle box to a chosen address
    ExtractRewardTokens {
        /// Base58 encoded address to send reward tokens to
        rewards_address: String,
    },

    /// Print the number of reward tokens earned by the oracle (in the last posted/collected oracle box)
    PrintRewardTokens,

    /// Transfer an oracle token to a chosen address.
    TransferOracleToken {
        /// Base58 encoded address to send oracle token to
        oracle_token_address: String,
    },

    /// Vote to update the oracle pool
    VoteUpdatePool {
        /// The base16-encoded blake2b hash of the serialized pool box contract for the new pool box.
        new_pool_box_address_hash_str: String,
        /// The creation height of the existing update box.
        update_box_creation_height: u32,
        /// The base16-encoded reward token id of the new pool box (if minted)
        reward_token_id_str: Option<String>,
        /// The reward token amount in the pool box at the time of update transaction is committed (if minted).
        reward_token_amount: Option<u64>,
    },
    /// Initiate the Update Pool transaction.
    /// Updated config file `pool_config_updated.yaml` is expected to be in the current directory
    /// and must be created using --prepare-update command first
    UpdatePool {
        /// New reward token id (only if minted)
        reward_token_id: Option<String>,
        /// New reward token amount (only if minted)
        reward_token_amount: Option<u64>,
    },
    /// Prepare updating oracle pool with new contracts/parameters.
    /// Creates new refresh box and pool box if needed (e.g. if new reward tokens are minted)
    PrepareUpdate {
        /// Name of the parameters file (.yaml) with new contract parameters
        update_file: String,
    },

    /// Print base 64 encodings of the blake2b hash of ergo-tree bytes of each contract
    PrintContractHashes,

    /// Split wallet UTXOs into pure ERG boxes and token boxes. Does not touch oracle seats.
    SplitWallet,

    ImportPoolUpdate {
        /// Name of the pool config file (.yaml) with new contract parameters
        pool_config_file: String,
    },
}

fn main() {
    let args = Args::parse();

    ORACLE_CONFIG_FILE_PATH
        .set(
            PathBuf::from_str(
                &args
                    .oracle_config_file
                    .unwrap_or_else(|| DEFAULT_ORACLE_CONFIG_FILE_NAME.to_string()),
            )
            .unwrap(),
        )
        .unwrap();
    POOL_CONFIG_FILE_PATH
        .set(
            PathBuf::from_str(
                &args
                    .pool_config_file
                    .unwrap_or_else(|| DEFAULT_POOL_CONFIG_FILE_NAME.to_string()),
            )
            .unwrap(),
        )
        .unwrap();

    let pool_config_path = POOL_CONFIG_FILE_PATH.get().unwrap();
    let oracle_config_path = ORACLE_CONFIG_FILE_PATH.get().unwrap();

    if !pool_config_path.exists() && oracle_config_path.exists() {
        if let Err(e) = check_migration_to_split_config(oracle_config_path, pool_config_path) {
            eprintln!("Failed to migrate to split config: {}", e);
        }
    }

    if !oracle_config_path.exists() {
        OracleConfig::write_default_config_file(oracle_config_path);
        println!(
            "{} not found. Default config file is generated.",
            oracle_config_path.display()
        );
        println!(
            "Please, set the required parameters(node credentials, oracle_address) and run again"
        );
        return;
    }

    let cmdline_log_level = if args.verbose {
        Some(LevelFilter::Debug)
    } else {
        None
    };
    let data_dir_path = if let Some(ref data_dir) = args.data_dir {
        Path::new(&data_dir).to_path_buf()
    } else {
        env::current_dir().unwrap()
    };

    let config_log_level = ORACLE_CONFIG_OPT
        .as_ref()
        .map(|c| c.log_level)
        .ok()
        .flatten();
    logging::setup_log(cmdline_log_level, config_log_level, &data_dir_path);

    let action_report_storage: Arc<RwLock<ActionReportStorage>> =
        Arc::new(RwLock::new(ActionReportStorage::new()));

    log_on_launch();
    let node_api = NodeApi::new(&ORACLE_CONFIG.node_url);

    let _ = node_api.get_wallet();
    if !node_api.node.indexer_status().unwrap().is_active {
        error!("Blockchain indexer is not active on the node");
        std::process::exit(exitcode::SOFTWARE);
    }
    let _ = node_api.wait_for_indexer_sync();

    let change_address = ORACLE_CONFIG.get_change_address().clone();
    let network_prefix = ORACLE_CONFIG.get_network_prefix();

    #[allow(clippy::wildcard_enum_match_arm)]
    match args.command {
        Command::GenerateOracleConfig => {
            if !oracle_config_path.exists() {
                OracleConfig::write_default_config_file(oracle_config_path);
                println!("Default oracle_config.yaml file is generated.");
                println!("Please, set the required parameters (node credentials, oracle_address)");
            } else {
                println!("oracle_config.yaml file already exists. Please, remove it and run again");
            }
        }
        Command::Bootstrap {
            yaml_config_name,
            generate_config_template,
        } => {
            if let Err(e) = (|| -> Result<(), anyhow::Error> {
                if generate_config_template {
                    cli_commands::bootstrap::generate_bootstrap_config_template(yaml_config_name)?;
                } else {
                    cli_commands::bootstrap::bootstrap(yaml_config_name, &node_api)?;
                }
                Ok(())
            })() {
                {
                    error!("Fatal advanced-bootstrap error: {:?}", e);
                    std::process::exit(exitcode::SOFTWARE);
                }
            };
        }
        Command::PrintContractHashes => {
            print_contract_hashes();
        }
        Command::Run {
            read_only,
            enable_rest_api,
        } => {
            let tokio_runtime = tokio::runtime::Runtime::new().unwrap();
            let (_, repost_receiver) = bounded::<bool>(1);

            let token_fetch_registry = TokenFetchRegistry::load().unwrap();
            let oracle_pool = Arc::new(OraclePool::new(&token_fetch_registry).unwrap());
            let datapoint_source = RuntimeDataPointSource::new(
                POOL_CONFIG.data_point_source,
                ORACLE_CONFIG.data_point_source_custom_script.clone(),
            )
            .unwrap();

            // Start Oracle Core GET API Server
            if enable_rest_api {
                let op_clone = oracle_pool.clone();
                tokio_runtime.spawn(async {
                    if let Err(e) =
                        start_rest_server(repost_receiver, op_clone, ORACLE_CONFIG.core_api_port)
                            .await
                    {
                        error!("An error occurred while starting the REST server: {}", e);
                        std::process::exit(exitcode::SOFTWARE);
                    }
                });
            }
            if let Some(metrics_port) = ORACLE_CONFIG.metrics_port {
                tokio_runtime.spawn(async move {
                    if let Err(e) = start_metrics_server(metrics_port).await {
                        error!("An error occurred while starting the metrics server: {}", e);
                        std::process::exit(exitcode::SOFTWARE);
                    }
                });
            }
            height_watch::spawn(ORACLE_CONFIG.node_url.to_string());
            mempool_oracle::spawn_guess_watch();
            // Build the local refresh client now, not in the first race.
            let _ = crate::node_interface::refresh_broadcast::local_client();
            loop {
                let pause = match main_loop_iteration(
                    oracle_pool.clone(),
                    read_only,
                    &datapoint_source,
                    &node_api,
                    action_report_storage.clone(),
                    &change_address,
                ) {
                    Ok(pause) => pause,
                    Err(e) => {
                        error!("error: {:?}", e);
                        Duration::from_secs(1)
                    }
                };
                crate::height_watch::wait_for(pause);
            }
        }
        oracle_command => handle_pool_command(oracle_command, &node_api, network_prefix),
    }
}

/// Handle all other commands
fn handle_pool_command(command: Command, node_api: &NodeApi, network_prefix: NetworkPrefix) {
    let height = BlockHeight(node_api.node.current_block_height().unwrap() as u32);
    let token_fetch_registry = TokenFetchRegistry::load().unwrap();
    let op = OraclePool::new(&token_fetch_registry).unwrap();
    match command {
        Command::ExtractRewardTokens { rewards_address } => {
            if let Err(e) = cli_commands::extract_reward_tokens::extract_reward_tokens(
                node_api,
                op.get_local_datapoint_box_source(),
                rewards_address,
                height,
            ) {
                error!("Fatal extract-rewards-token error: {:?}", e);
                std::process::exit(exitcode::SOFTWARE);
            }
        }

        Command::PrintRewardTokens => {
            if let Err(e) = cli_commands::print_reward_tokens::print_reward_tokens(
                op.get_local_datapoint_box_source(),
            ) {
                error!("Fatal print-rewards-token error: {:?}", e);
                std::process::exit(exitcode::SOFTWARE);
            }
        }

        Command::TransferOracleToken {
            oracle_token_address,
        } => {
            if let Err(e) = cli_commands::transfer_oracle_token::transfer_oracle_token(
                node_api,
                op.get_local_datapoint_box_source(),
                oracle_token_address,
                height,
            ) {
                error!("Fatal transfer-oracle-token error: {:?}", e);
                std::process::exit(exitcode::SOFTWARE);
            }
        }

        Command::VoteUpdatePool {
            new_pool_box_address_hash_str,
            reward_token_id_str,
            reward_token_amount,
            update_box_creation_height,
        } => {
            let reward_token_opt = check_reward_token_opt(reward_token_id_str, reward_token_amount);
            log::debug!(
                "found ballot boxes: {:?}",
                op.get_ballot_boxes_source()
                    .get_ballot_boxes()
                    .unwrap()
                    .into_iter()
                    .map(|b| (
                        b.get_box().box_id(),
                        b.ballot_token_owner_address(network_prefix).to_base58()
                    ))
                    .collect::<Vec<_>>()
            );
            let ballot_contract = BallotContract::checked_load(
                &POOL_CONFIG.ballot_box_wrapper_inputs.contract_inputs,
            )
            .unwrap();
            if let Err(e) = cli_commands::vote_update_pool::vote_update_pool(
                node_api,
                op.get_local_ballot_box_source(),
                new_pool_box_address_hash_str,
                reward_token_opt,
                BlockHeight(update_box_creation_height),
                height,
                &ballot_contract,
            ) {
                error!("Fatal vote-update-pool error: {:?}", e);
                std::process::exit(exitcode::SOFTWARE);
            }
        }
        Command::UpdatePool {
            reward_token_id,
            reward_token_amount,
        } => {
            let reward_token_opt = check_reward_token_opt(reward_token_id, reward_token_amount);
            if let Err(e) =
                cli_commands::update_pool::update_pool(&op, node_api, reward_token_opt, height)
            {
                error!("Fatal update-pool error: {:?}", e);
                std::process::exit(exitcode::SOFTWARE);
            }
        }
        Command::PrepareUpdate { update_file } => {
            if let Err(e) =
                cli_commands::prepare_update::prepare_update(update_file, node_api, height)
            {
                error!("Fatal update error : {:?}", e);
                std::process::exit(exitcode::SOFTWARE);
            }
        }
        Command::SplitWallet => {
            if let Err(e) = cli_commands::split_wallet::split_wallet(node_api, height) {
                error!("Fatal split-wallet error: {:?}", e);
                std::process::exit(exitcode::SOFTWARE);
            }
        }
        Command::ImportPoolUpdate { pool_config_file } => {
            if op.get_pool_box_source().get_pool_box().is_ok() {
                error!("Seems like update-pool command is missing (pool box is found).");
                std::process::exit(exitcode::SOFTWARE);
            }
            if let Err(e) = cli_commands::import_pool_update::import_pool_update(
                pool_config_file,
                &POOL_CONFIG.token_ids.oracle_token_id,
                &POOL_CONFIG.token_ids.reward_token_id,
                POOL_CONFIG_FILE_PATH.get().unwrap(),
                op.get_local_datapoint_box_source(),
            ) {
                error!("Fatal import pool update error : {:?}", e);
                std::process::exit(exitcode::SOFTWARE);
            } else {
                log::info!("pool config update imported successfully. Please, restart the oracle");
                std::process::exit(exitcode::OK);
            }
        }
        Command::Bootstrap { .. }
        | Command::PrintContractHashes
        | Command::GenerateOracleConfig
        | Command::Run { .. } => unreachable!(),
    }
}

fn main_loop_iteration(
    oracle_pool: Arc<OraclePool>,
    read_only: bool,
    datapoint_source: &RuntimeDataPointSource,
    node_api: &NodeApi,
    report_storage: Arc<RwLock<ActionReportStorage>>,
    change_address: &NetworkAddress,
) -> std::result::Result<std::time::Duration, anyhow::Error> {
    let height = BlockHeight(match height_watch::current_tip() {
        Some(h) => h as u32,
        None => node_api
            .node
            .current_block_height()
            .context("Failed to get the current height")? as u32,
    });
    let refresh_tip = u64::from(height.0);
    if !refresh_lost_at(refresh_tip)
        && submit_prepared_refresh(
            refresh_tip,
            read_only,
            node_api,
            &oracle_pool,
            change_address,
            datapoint_source,
        )
    {
        return Ok(Duration::from_millis(50));
    }
    if prepared_refresh::waiting(refresh_tip) {
        if prepared_refresh::take_stale(refresh_tip) {
            prepare_refresh_again(
                &oracle_pool,
                height,
                node_api,
                change_address,
                datapoint_source,
            );
        }
        sign_prepared_early(refresh_tip, node_api);
        return Ok(Duration::from_millis(50));
    }
    let pool_state = match oracle_pool.get_live_epoch_state() {
        Ok(live_epoch_state) => PoolState::LiveEpoch(live_epoch_state),
        Err(error) => {
            log::error!("error getting live epoch state: {:?}", error);
            PoolState::NeedsBootstrap
        }
    };
    let epoch_length = POOL_CONFIG
        .refresh_box_wrapper_inputs
        .contract_inputs
        .contract_parameters()
        .epoch_length();
    if let Some(cmd) = process(pool_state.clone(), epoch_length, height) {
        let held_price = hold_inflight_price(&cmd, &pool_state, epoch_length, height);
        let skip_lost_refresh =
            matches!(cmd, PoolCommand::Refresh) && refresh_lost_at(refresh_tip);
        let skip_sent_refresh =
            matches!(cmd, PoolCommand::Refresh) && refresh_sent_at(refresh_tip);
        let skip_short_refresh =
            matches!(cmd, PoolCommand::Refresh) && refresh_short_recently(refresh_tip);
        let is_refresh = matches!(cmd, PoolCommand::Refresh);
        if !held_price && !skip_lost_refresh && !skip_sent_refresh && !skip_short_refresh {
            if let PoolCommand::Refresh = cmd {
                if let PoolState::LiveEpoch(ref live) = pool_state {
                    let el = u64::try_from(epoch_length.0).unwrap_or(0);
                    let pool_creation = u64::from(live.latest_pool_box_height.0);
                    let first_legal = first_legal_refresh_height(pool_creation, el)
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "none".to_string());
                    log::info!(
                        "Refresh submit: tip={refresh_tip} first_legal_L={first_legal} inclusion={}",
                        refresh_tip.saturating_add(1)
                    );
                }
            }
            log::debug!("Height {height}. Building action for command: {:?}", cmd);
            let build_action_tuple_res = build_action(
                cmd,
                &oracle_pool,
                node_api,
                height,
                change_address.address(),
                datapoint_source,
            );
            if is_refresh
                && matches!(
                    build_action_tuple_res,
                    Err(PoolCommandError::RefreshActionError(
                        RefreshActionError::FailedToReachConsensus { .. }
                    ))
                )
            {
                note_refresh_short(refresh_tip);
            }
            if !is_refresh && oracle_box_not_visible_yet(&build_action_tuple_res) {
                return Ok(Duration::from_secs(1));
            }
            if let Some((action, report)) =
                log_and_continue_if_non_fatal(change_address.network(), build_action_tuple_res)?
            {
                if !read_only {
                    match execute_action(action, node_api) {
                        Ok(()) => {
                            if let PoolState::LiveEpoch(ref live) = pool_state {
                                bind_signed_datapoint(
                                    u64::from(live.latest_pool_box_height.0),
                                    refresh_tip,
                                );
                            }
                            report_storage.write().unwrap().add(report);
                        }
                        Err(err) if is_refresh && refresh_double_spend(&err) => {
                            note_refresh_lost(refresh_tip);
                        }
                        Err(err) => return Err(err),
                    }
                }
            };
        }
        // While the pool stands (fewer than `min_data_points` prices agree), `process` answers
        // Refresh on every pass, so the `else` below never ran and the cached price could stay hours
        // old. Once this block's refresh try came out short and the race tips are past, one exchange
        // read per block keeps the next post fresh. It runs after the try, so it never delays a
        // refresh.
        if is_refresh
            && refresh_short_recently(refresh_tip)
            && pool_stands_now(&pool_state, epoch_length, height)
        {
            warm_price_once_per_block(&pool_state, epoch_length, height, datapoint_source);
        }
    } else {
        warm_price_once_per_block(&pool_state, epoch_length, height, datapoint_source);
    }
    maybe_prepare_refresh(
        &pool_state,
        epoch_length,
        height,
        &oracle_pool,
        node_api,
        change_address,
        datapoint_source,
    );
    let quiet = price_hold_is_fast(&pool_state, epoch_length, height);
    if !quiet {
        update_metrics(oracle_pool, node_api)?;
    }
    if quiet {
        return Ok(Duration::from_millis(200));
    }
    Ok(pause_after(&pool_state, epoch_length, height))
}

/// Right after the block that confirms our datapoint, one pass can still see the old epoch
/// state and try to post again; our new oracle box is not in the node's view yet, so the box
/// selector answers "Not enough tokens". Since 22 Nov 2026 that was an ERROR line 30–50 times a
/// day, each time once, gone a second later. Now one INFO line and the same 1 s pause. The
/// same answer for longer than this is a real problem and is logged as an error again.
const ORACLE_BOX_LAG_MAX: Duration = Duration::from_secs(30);

fn oracle_box_not_visible_yet(
    res: &Result<(PoolAction, PoolActionReport), PoolCommandError>,
) -> bool {
    use ergo_lib::wallet::box_selector::BoxSelectorError;
    static EPISODE: std::sync::Mutex<Option<(std::time::Instant, std::time::Instant)>> =
        std::sync::Mutex::new(None);
    let missing_tokens = matches!(
        res,
        Err(PoolCommandError::PublishDatapointActionError(
            PublishDatapointActionError::BoxSelector(BoxSelectorError::NotEnoughTokens(_))
        ))
    );
    if !missing_tokens {
        return false;
    }
    let now = std::time::Instant::now();
    let mut episode = EPISODE.lock().unwrap();
    let first = match *episode {
        // A pause of more than 10 s since the last one starts a new episode.
        Some((first, last)) if now.duration_since(last) < Duration::from_secs(10) => first,
        _ => {
            log::info!(
                "Datapoint: our oracle box is not in the node's view yet (right after a block), next pass in 1 s"
            );
            now
        }
    };
    *episode = Some((first, now));
    now.duration_since(first) < ORACLE_BOX_LAG_MAX
}

fn refresh_double_spend(err: &anyhow::Error) -> bool {
    format!("{err:#}").contains("Double spending attempt")
}

fn refresh_lost_at(tip: u64) -> bool {
    REFRESH_LOST_TIP.lock().unwrap().is_some_and(|lost| lost == tip)
}

fn note_refresh_lost(tip: u64) {
    let mut lost = REFRESH_LOST_TIP.lock().unwrap();
    if *lost == Some(tip) {
        return;
    }
    *lost = Some(tip);
    log::info!("Refresh already lost at this height, waiting for the next block: tip={tip}");
}

fn refresh_sent_at(tip: u64) -> bool {
    REFRESH_SENT_TIP.lock().unwrap().is_some_and(|sent| sent == tip)
}

pub(crate) fn note_refresh_sent(tip: u64) {
    let mut sent = REFRESH_SENT_TIP.lock().unwrap();
    if *sent == Some(tip) {
        return;
    }
    *sent = Some(tip);
    log::info!("Refresh already accepted at this height, not rebuilding: tip={tip}");
}

/// 16 Nov 2026: with a refresh (ours or another operator's) waiting in the mempool, every confirmed price
/// is spent there, the chain-only build finds 0 and the loop rebuilt it every ~0.7 s, an ERROR
/// line and a round of node reads each time. At one tip the chain does not change, so a short
/// build is tried again only after `REFRESH_SHORT_PAUSE` (the mempool may drop that refresh).
const REFRESH_SHORT_PAUSE: std::time::Duration = std::time::Duration::from_secs(20);
static REFRESH_SHORT: std::sync::Mutex<Option<(u64, std::time::Instant)>> =
    std::sync::Mutex::new(None);

static NEXT_WAVE_FAILED: std::sync::Mutex<Option<(u64, std::time::Instant)>> =
    std::sync::Mutex::new(None);

fn next_wave_failed_recently(tip: u64) -> bool {
    NEXT_WAVE_FAILED
        .lock()
        .unwrap()
        .is_some_and(|(t, at)| t == tip && at.elapsed() < REFRESH_SHORT_PAUSE)
}

fn note_next_wave_failed(tip: u64) {
    *NEXT_WAVE_FAILED.lock().unwrap() = Some((tip, std::time::Instant::now()));
}

fn refresh_short_recently(tip: u64) -> bool {
    REFRESH_SHORT
        .lock()
        .unwrap()
        .is_some_and(|(t, at)| t == tip && at.elapsed() < REFRESH_SHORT_PAUSE)
}

fn note_refresh_short(tip: u64) {
    *REFRESH_SHORT.lock().unwrap() = Some((tip, std::time::Instant::now()));
}

static REFRESH_LOST_TIP: std::sync::Mutex<Option<u64>> = std::sync::Mutex::new(None);
static REFRESH_SENT_TIP: std::sync::Mutex<Option<u64>> = std::sync::Mutex::new(None);

/// Same block, or a later block while the tx is still unconfirmed: do not build another.
/// A replacement raised the posted fee and the first tx was mined anyway.
/// Only `tip == L−1` refuses a new price. Later tips republish a stale box.
fn hold_inflight_price(
    cmd: &PoolCommand,
    pool_state: &PoolState,
    epoch_length: EpochLength,
    height: BlockHeight,
) -> bool {
    let PoolState::LiveEpoch(live) = pool_state else {
        return false;
    };
    let el = u64::try_from(epoch_length.0).unwrap_or(0);
    let pool_creation = u64::from(live.latest_pool_box_height.0);
    let tip = u64::from(height.0);
    let price_cmd = matches!(
        cmd,
        PoolCommand::PublishFirstDataPoint | PoolCommand::PublishSubsequentDataPoint { .. }
    );
    if !price_cmd {
        return false;
    }
    let too_late = price_post_too_late(pool_creation, tip, el);
    if let Some(tx_id) = inflight_tx_id(pool_creation) {
        if !unconfirmed_tx_present(&tx_id) {
            reset_price_retry_fee();
        } else {
            log_price_hold_once(tip, &tx_id);
            return true;
        }
    } else {
        reset_price_retry_fee();
    }
    if too_late {
        log_refresh_watch_once(tip);
        return true;
    }
    // L−2 and the tx is gone: one new price this block, then wait.
    if price_hold_fast(pool_creation, tip, el) && !claim_price_retry(tip) {
        log_refresh_watch_once(tip);
        return true;
    }
    // A new datapoint is about to be built. 29 Nov 2026: after a restart our earlier one was
    // still in the mempool; the new run built another every pass (a double spend of it) until
    // the next block. One small mempool read here, only right before a build.
    if inflight_tx_id(pool_creation).is_none() {
        if let Some(tx_id) = mempool_oracle::own_price_waiting() {
            inflight_price::adopt_waiting_datapoint(pool_creation, tip, tx_id.clone());
            log_price_hold_once(tip, &tx_id);
            return true;
        }
    }
    false
}

fn warm_price_once_per_block(
    pool_state: &PoolState,
    epoch_length: EpochLength,
    height: BlockHeight,
    datapoint_source: &RuntimeDataPointSource,
) {
    if price_hold_is_fast(pool_state, epoch_length, height) {
        return;
    }
    static WARMED: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
    let tip = u64::from(height.0);
    let mut warmed = WARMED.lock().unwrap();
    if *warmed == tip {
        return;
    }
    *warmed = tip;
    drop(warmed);
    datapoint_source.warm_price_cache();
}

fn pool_stands_now(pool_state: &PoolState, epoch_length: EpochLength, height: BlockHeight) -> bool {
    let PoolState::LiveEpoch(live) = pool_state else {
        return false;
    };
    pool_stands(
        u64::from(live.latest_pool_box_height.0),
        u64::from(height.0),
        u64::try_from(epoch_length.0).unwrap_or(0),
    )
}

fn price_hold_is_fast(
    pool_state: &PoolState,
    epoch_length: EpochLength,
    height: BlockHeight,
) -> bool {
    let PoolState::LiveEpoch(live) = pool_state else {
        return false;
    };
    price_hold_fast(
        u64::from(live.latest_pool_box_height.0),
        u64::from(height.0),
        u64::try_from(epoch_length.0).unwrap_or(0),
    )
}

enum Realign {
    /// Block L−1 agrees with the prepared set: send the bytes we have.
    Keep,
    /// Rebuilt and signed from the block's view: send these instead.
    Send(String, String),
    /// From the block's view there is no refresh for us at this height
    /// (our own price is not in the chain yet, or the rebuild failed).
    Skip,
    /// From the block's view fewer than `min_data_points` prices agree: no operator who builds
    /// from the chain can collect at this height either. See `SEND_GUESS_WHEN_CHAIN_SHORT`.
    Short,
    /// The body of block L−1 is not readable yet: send nothing, the next loop checks again.
    Wait,
}

/// How long the check waits for the body of block L−1 before the loop comes back to it.
const REALIGN_BODY_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

/// 3 Dec 2026: after a block without a refresh the next wave was built from scratch at the new
/// tip: ~0.55 s from the header to our node (USD 30.11–2.12: 15 races lost this way, Gold 4;
/// another collector's new refresh at ~0.09 s).
/// true: from L−1 on, while the epoch is still open, the refresh for the NEXT block is prepared
/// and signed in advance, like the L−2 guess. It leaves only after the body of that block was
/// read and checked: no input of it except prices spent there or gone from our node's UTXO set,
/// and the price set equal to what the chain holds (variant B never applies to it). What it
/// sends is what the old path would have built; only the time differs.
const PRESIGN_NEXT_WAVE: bool = true;

/// Which sign tip to prepare at `tip`, and whether it is a next-wave guess. `first_sign_at` is
/// L−1 of the epoch: the first guess is prepared on L−2; from L−1 on (no refresh confirmed yet,
/// the pool box unchanged) each tip prepares for the block after it.
fn prepare_target(tip: u64, first_sign_at: u64, next_wave: bool) -> Option<(u64, bool)> {
    if tip.saturating_add(1) == first_sign_at {
        return Some((first_sign_at, false));
    }
    if next_wave && first_sign_at > 0 && tip >= first_sign_at {
        return Some((tip.saturating_add(1), true));
    }
    None
}

/// Chosen 16 Nov 2026, variants A/B:
/// false (A) — nothing leaves before the check; when the chain has fewer than 8 prices, nothing at all;
/// true  (B) — same, but when the chain has fewer than 8 prices (no chain-only collector can refresh
/// here), the L−2 guess with its mempool price still goes out.
const SEND_GUESS_WHEN_CHAIN_SHORT: bool = true;

/// 24 Nov 2026: when block L−1 drops nothing from the
/// prepared set and only brings new prices of this epoch, the prepared bytes are still a valid
/// refresh with at least `min_data_points` prices. Rebuilding to add the new prices took ~160 ms
/// and made our refresh larger than the other collector's (USD since 21 Nov: 25 won / 141 lost on this
/// path); with equal fees the smaller refresh wins in the mempool. true: keep the prepared bytes
/// (the new prices are not rewarded by our refresh this epoch); false: rebuild as before.
/// 25 Nov 2026: false again: an operator who posted an honest price must get its reward. The
/// USD pool group complained: since 24 Nov our refreshes left out 145 valid prices of block L−1 (78 % of
/// valid prices included, 92 % before). Every valid price of the epoch goes into our refresh.
const KEEP_PREPARED_WHEN_BLOCK_ONLY_ADDS: bool = false;

/// Whether the check keeps the prepared bytes for this outcome of `plan_alignment`.
fn keep_prepared_bytes(dropped: usize, added: usize, keep_when_only_adds: bool) -> bool {
    dropped == 0 && (added == 0 || keep_when_only_adds)
}

/// 25 Nov 2026: the L−2 guess carries only the mempool prices seen when it was
/// prepared. USD 1924472 and 1924485 (both ours): 4 valid prices each reached our mempool
/// 20 s – 2 min before the guess went out, landed in the same block and got no reward. When the
/// chain alone is short, the guess is rebuilt with every valid price of the epoch known now.
/// Returns, as indices: the guess boxes still usable, the chain boxes the guess lacks, and the
/// mempool boxes neither has. A guess box taken from the mempool stays only while it is still
/// in the mempool or in block L−1.
#[allow(clippy::too_many_arguments)]
fn fresh_guess_plan(
    candidate_ids: &[String],
    guess_mempool_ids: &[String],
    chain_ids: &[String],
    block_output_ids: &[String],
    block_spent: &[String],
    mempool_ids_now: &[String],
    mempool_spent: &[String],
) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
    use std::collections::HashSet;
    let blocked: HashSet<&str> = block_spent
        .iter()
        .chain(mempool_spent.iter())
        .map(String::as_str)
        .collect();
    let from_mempool: HashSet<&str> = guess_mempool_ids.iter().map(String::as_str).collect();
    let in_block: HashSet<&str> = block_output_ids.iter().map(String::as_str).collect();
    let in_mempool: HashSet<&str> = mempool_ids_now.iter().map(String::as_str).collect();
    let mut have: HashSet<&str> = HashSet::new();
    let mut keep = Vec::new();
    for (i, id) in candidate_ids.iter().enumerate() {
        let id = id.as_str();
        let gone = from_mempool.contains(id) && !in_mempool.contains(id) && !in_block.contains(id);
        if blocked.contains(id) || gone || !have.insert(id) {
            continue;
        }
        keep.push(i);
    }
    let mut chain_new = Vec::new();
    for (i, id) in chain_ids.iter().enumerate() {
        if !blocked.contains(id.as_str()) && have.insert(id.as_str()) {
            chain_new.push(i);
        }
    }
    let mut mempool_new = Vec::new();
    for (i, id) in mempool_ids_now.iter().enumerate() {
        if !blocked.contains(id.as_str()) && have.insert(id.as_str()) {
            mempool_new.push(i);
        }
    }
    (keep, chain_new, mempool_new)
}

/// The other collectors' rule (16 Nov 2026): a refresh carries exactly the prices that are in the
/// chain once block L−1 is applied, no price that is still in the mempool. The L−2 guess is
/// checked against block L−1 (two GETs to the local node, no index); if it differs, the
/// refresh is rebuilt from that view and signed again. Runs once per prepared tx.
fn realign_prepared(
    tip: u64,
    node_api: &NodeApi,
    oracle_pool: &OraclePool,
    change_address: &NetworkAddress,
    datapoint_source: &RuntimeDataPointSource,
) -> Realign {
    let Some((candidates, mempool_ids)) = prepared_refresh::unaligned(tip) else {
        return Realign::Keep;
    };
    if candidates.is_empty() {
        if prepared_refresh::next_wave(tip) {
            // A next-wave guess leaves only after the full check below; without prices it can't.
            return Realign::Skip;
        }
        // Nothing to compare with; a rebuild from the block alone would be a different refresh.
        prepared_refresh::mark_aligned(tip);
        return Realign::Keep;
    }
    // 16 Nov 2026: the check needs only the body of block L−1, not our state. The body
    // is usually stored a few ms after the header, while the node spends 200–550 ms applying it;
    // checking here lets checked bytes leave as early as the unchecked guess did.
    let started = std::time::Instant::now();
    let mut tries = 0u32;
    let (outputs, spent) = loop {
        tries += 1;
        if let Some(body) = node_api.block_boxes_at(tip) {
            log::info!(
                "Refresh block check: body of block {tip} read in {} ms ({tries} tries)",
                started.elapsed().as_millis()
            );
            break body;
        }
        if started.elapsed() >= REALIGN_BODY_WAIT {
            // Not marked: the next loop at this tip checks again.
            log::info!(
                "Refresh block check: body of block {tip} not readable after {} ms, waiting",
                started.elapsed().as_millis()
            );
            return Realign::Wait;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let next_wave = prepared_refresh::next_wave(tip);
    if next_wave {
        // A refresh in this block (ours or another operator's) spent the pool box: the epoch is over and
        // the guess can never be valid. Earlier blocks: our node's UTXO set (one GET per box).
        let fixed = prepared_refresh::non_price_inputs(tip);
        if let Some(id) = prepared_refresh::first_spent(&fixed, &spent) {
            log::info!(
                "Refresh next wave: block {tip} spends {id} of the guess (a refresh landed there), nothing sent"
            );
            return Realign::Skip;
        }
        if let Some(id) = fixed
            .iter()
            .find(|id| node_api.box_in_utxo(id.as_str()) == Some(false))
        {
            log::info!(
                "Refresh next wave: {id} of the guess is no longer unspent at our node, nothing sent"
            );
            return Realign::Skip;
        }
    }
    let el = u64::try_from(
        POOL_CONFIG
            .refresh_box_wrapper_inputs
            .contract_inputs
            .contract_parameters()
            .epoch_length()
            .0,
    )
    .unwrap_or(0);
    let min_start = tip.saturating_sub(el);
    let epoch = candidates.first().map(|b| b.epoch_counter());
    let wrapper_inputs = &POOL_CONFIG.oracle_box_wrapper_inputs;
    let wrapped: Vec<Option<crate::box_kind::PostedOracleBox>> = outputs
        .iter()
        .map(|b| match crate::box_kind::OracleBoxWrapper::new(b.clone(), wrapper_inputs) {
            Ok(crate::box_kind::OracleBoxWrapper::Posted(p))
                if u64::from(p.get_box().creation_height) > min_start
                    && epoch.as_ref().map_or(true, |e| p.epoch_counter() == *e) =>
            {
                Some(p)
            }
            _ => None,
        })
        .collect();
    let candidate_ids: Vec<String> = candidates
        .iter()
        .map(|b| b.get_box().box_id().to_string())
        .collect();
    let output_ids: Vec<String> = outputs.iter().map(|b| b.box_id().to_string()).collect();
    let usable: Vec<bool> = wrapped.iter().map(Option::is_some).collect();
    let (keep, add) =
        prepared_refresh::plan_alignment(&candidate_ids, &mempool_ids, &output_ids, &usable, &spent);
    let dropped = candidates.len() - keep.len();
    if !keep_prepared_bytes(dropped, add.len(), KEEP_PREPARED_WHEN_BLOCK_ONLY_ADDS) {
        // The earlier signed guess (see `prepared_refresh::Variant`) may match where this one
        // does not: the same rule, its bytes are sent as they are.
        if let Some((alt_candidates, alt_mempool)) = prepared_refresh::alt_view(tip) {
            let alt_ids: Vec<String> = alt_candidates
                .iter()
                .map(|b| b.get_box().box_id().to_string())
                .collect();
            let (alt_keep, alt_add) = prepared_refresh::plan_alignment(
                &alt_ids,
                &alt_mempool,
                &output_ids,
                &usable,
                &spent,
            );
            let alt_dropped = alt_candidates.len() - alt_keep.len();
            if keep_prepared_bytes(alt_dropped, alt_add.len(), KEEP_PREPARED_WHEN_BLOCK_ONLY_ADDS) {
                if let Some((alt_id, alt_json)) = prepared_refresh::promote_alt(tip) {
                    log::info!(
                        "Refresh block check: block {tip} matches the earlier guess ({} prices), its bytes stand: tx={alt_id}",
                        alt_candidates.len()
                    );
                    return Realign::Send(alt_id, alt_json);
                }
            }
        }
    }
    if keep_prepared_bytes(dropped, add.len(), KEEP_PREPARED_WHEN_BLOCK_ONLY_ADDS) {
        prepared_refresh::mark_aligned(tip);
        if !add.is_empty() {
            log::info!(
                "Refresh block check: block {tip} only adds {} new prices, nothing dropped: prepared bytes stand ({} prices)",
                add.len(),
                candidates.len()
            );
        } else if !mempool_ids.is_empty() {
            log::info!(
                "Refresh block check: all {} mempool prices are in block {tip}, prepared bytes stand",
                mempool_ids.len()
            );
        }
        return Realign::Keep;
    }
    let mut set: Vec<crate::box_kind::PostedOracleBox> =
        keep.iter().map(|&i| candidates[i].clone()).collect();
    let mut added = add.len();
    let mut wrapped = wrapped;
    for i in add {
        if let Some(p) = wrapped[i].take() {
            set.push(p);
        }
    }
    let build_from = |set: Vec<crate::box_kind::PostedOracleBox>| {
        crate::pool_commands::refresh::with_fixed_boxes(set, || {
            build_action(
                PoolCommand::Refresh,
                oracle_pool,
                node_api,
                BlockHeight(tip as u32),
                change_address.address(),
                datapoint_source,
            )
        })
    };
    let mut built = build_from(set.clone());
    if matches!(
        built,
        Err(PoolCommandError::RefreshActionError(
            RefreshActionError::FailedToReachConsensus { .. }
        ))
    ) {
        // 16 Nov 2026, block 1917915: the L−2 build saw no confirmed price while three were in
        // the chain, so the check counted 7 and sent nothing; another operator collected with 10.
        // Before giving up, read the confirmed prices again and add the ones still unspent.
        let have: std::collections::HashSet<String> = set
            .iter()
            .map(|b| b.get_box().box_id().to_string())
            .collect();
        let spent_set: std::collections::HashSet<&str> = spent.iter().map(String::as_str).collect();
        let mempool_set: std::collections::HashSet<&str> =
            mempool_ids.iter().map(String::as_str).collect();
        let extra: Vec<crate::box_kind::PostedOracleBox> = oracle_pool
            .get_posted_datapoint_boxes_source()
            .get_posted_datapoint_boxes()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| {
                let id = p.get_box().box_id().to_string();
                u64::from(p.get_box().creation_height) > min_start
                    && epoch.as_ref().map_or(true, |e| p.epoch_counter() == *e)
                    && !have.contains(&id)
                    && !spent_set.contains(id.as_str())
                    && !mempool_set.contains(id.as_str())
            })
            .collect();
        if !extra.is_empty() {
            log::info!(
                "Refresh block check: the index adds {} confirmed prices the L−2 build missed",
                extra.len()
            );
            added += extra.len();
            set.extend(extra);
            built = build_from(set.clone());
        }
    }
    let chain_set = set;
    // See `fresh_guess_plan`: only when the chain alone is short and variant B sends the guess.
    let fresh_guess = || -> Option<Realign> {
        use crate::node_interface::node_api::NodeApiTrait;
        if !SEND_GUESS_WHEN_CHAIN_SHORT {
            return None;
        }
        let (mempool_boxes, mempool_spent) = node_api.mempool_boxes();
        let usable_now: Vec<crate::box_kind::PostedOracleBox> = mempool_boxes
            .into_iter()
            .filter_map(|b| match crate::box_kind::OracleBoxWrapper::new(b, wrapper_inputs) {
                Ok(crate::box_kind::OracleBoxWrapper::Posted(p))
                    if u64::from(p.get_box().creation_height) > min_start
                        && epoch.as_ref().map_or(true, |e| p.epoch_counter() == *e) =>
                {
                    Some(p)
                }
                _ => None,
            })
            .collect();
        let ids_of = |v: &[crate::box_kind::PostedOracleBox]| -> Vec<String> {
            v.iter().map(|b| b.get_box().box_id().to_string()).collect()
        };
        let (keep_i, chain_i, mempool_i) = fresh_guess_plan(
            &candidate_ids,
            &mempool_ids,
            &ids_of(&chain_set),
            &output_ids,
            &spent,
            &ids_of(&usable_now),
            &mempool_spent,
        );
        if chain_i.is_empty() && mempool_i.is_empty() {
            return None;
        }
        let mut fresh: Vec<crate::box_kind::PostedOracleBox> =
            keep_i.iter().map(|&i| candidates[i].clone()).collect();
        fresh.extend(chain_i.iter().map(|&i| chain_set[i].clone()));
        fresh.extend(mempool_i.iter().map(|&i| usable_now[i].clone()));
        let total = fresh.len();
        match build_from(fresh) {
            Ok((PoolAction::Refresh(action), _)) => {
                match node_api.sign_refresh_for_next_block(action.transaction_context.clone()) {
                    Ok((tx_id, json)) => {
                        let id = tx_id.to_string();
                        log::info!(
                            "Refresh block check: the chain alone is short at block {tip}, guess rebuilt with {} newer mempool and {} block prices ({total} prices) tx={id}",
                            mempool_i.len(),
                            chain_i.len()
                        );
                        prepared_refresh::replace_aligned(tip, action, id.clone(), json.clone());
                        Some(Realign::Send(id, json))
                    }
                    Err(err) => {
                        log::warn!("Refresh block check: fresh guess at block {tip} not signed ({err:?}), sending the L−2 guess");
                        None
                    }
                }
            }
            Ok(_) => None,
            Err(err) => {
                log::info!("Refresh block check: fresh guess at block {tip} not built ({err}), sending the L−2 guess");
                None
            }
        }
    };
    match built {
        Ok((PoolAction::Refresh(action), _)) => {
            let context = action.transaction_context.clone();
            match node_api.sign_refresh_for_next_block(context) {
                Ok((tx_id, json)) => {
                    let id = tx_id.to_string();
                    log::info!(
                        "Refresh realigned to block {tip}: dropped={dropped} added={added} tx={id}"
                    );
                    prepared_refresh::replace_aligned(tip, action, id.clone(), json.clone());
                    Realign::Send(id, json)
                }
                Err(err) => {
                    log::error!("Refresh realign to block {tip}: not signed: {err:?}");
                    prepared_refresh::mark_aligned(tip);
                    Realign::Skip
                }
            }
        }
        Ok(_) => Realign::Skip,
        Err(PoolCommandError::RefreshActionError(RefreshActionError::FailedToReachConsensus {
            found_num,
            expected,
            ..
        })) => {
            log::info!(
                "Refresh realigned to block {tip}: dropped={dropped} added={added}, in deviation {found_num}, need {expected}: nothing to send at this height"
            );
            if next_wave {
                // Chain only, as the old next-wave path: no mempool prices (variant B is L−1 only).
                return Realign::Skip;
            }
            fresh_guess().unwrap_or(Realign::Short)
        }
        Err(PoolCommandError::RefreshActionError(RefreshActionError::MyOracleBoxNoFound)) => {
            // 17 Nov 2026, USD 1918298 … 1918775 (6 races in 24 h, all collected by one operator from the
            // mempool): our own price was still in the mempool, not in block L−1, so the check
            // dropped it and block L−1 alone has no refresh for us. That is a short chain for us:
            // under variant B the L−2 guess, which carries our price, goes out (it used to be Skip).
            log::info!(
                "Refresh realigned to block {tip}: dropped={dropped} added={added}, my own price is not in block {tip} yet: short for us"
            );
            if next_wave {
                return Realign::Skip;
            }
            fresh_guess().unwrap_or(Realign::Short)
        }
        Err(err) => {
            log::info!(
                "Refresh realigned to block {tip}: dropped={dropped} added={added}, {err}: nothing to send at this height"
            );
            Realign::Skip
        }
    }
}

/// `Realign::Short`: send the L−2 guess anyway (variant B) or nothing (variant A).
/// Marks the check done so later tries at this tip do not run it again.
fn send_guess_when_short(tip: u64) -> bool {
    if !SEND_GUESS_WHEN_CHAIN_SHORT {
        return false;
    }
    prepared_refresh::mark_aligned(tip);
    log::info!(
        "Refresh block check: the chain alone is short at block {tip}, sending the L−2 guess with its mempool prices"
    );
    true
}

fn post_realigned(node_api: &NodeApi, tx_id: &str, json: &str) -> EarlyPost {
    // A next-wave repeat that cannot displace our last sent refresh goes to our node first and
    // no further (`broadcast_refresh_json`); the first refresh of an epoch is never such a repeat.
    if crate::p2p_push::repeat_without_gain(tx_id, crate::height_watch::current_tip()).is_none() {
        crate::p2p_push::push_refresh_now(tx_id, json);
    }
    let url = crate::oracle_config::ORACLE_CONFIG
        .node_url
        .as_str()
        .to_string();
    let outcomes =
        crate::node_interface::refresh_broadcast::broadcast_refresh_json(&url, tx_id, json);
    let first = node_api.finish_refresh_post(tx_id, outcomes);
    if let Some(done) = terminal_early(&first) {
        return done;
    }
    local_retry_loop(node_api, tx_id, json, Some(first))
}

/// What a post of checked bytes leaves behind: the guess is done unless the post is held.
fn finish_realigned_post(tip: u64, post: EarlyPost) -> bool {
    match post {
        EarlyPost::Accepted => {
            prepared_refresh::clear();
            true
        }
        EarlyPost::Lost => {
            note_refresh_lost(tip);
            prepared_refresh::clear();
            true
        }
        EarlyPost::Held => true,
        EarlyPost::Skip | EarlyPost::Rejected => {
            prepared_refresh::clear();
            true
        }
    }
}

/// Sign once when the tip first reaches L−1. Later tries on that same header
/// only POST the bytes already signed. A box scan never runs on this path.
fn submit_prepared_refresh(
    tip: u64,
    read_only: bool,
    node_api: &NodeApi,
    oracle_pool: &OraclePool,
    change_address: &NetworkAddress,
    datapoint_source: &RuntimeDataPointSource,
) -> bool {
    if !prepared_refresh::has_signed(tip) && !prepared_refresh::awaiting_sign(tip) {
        return false;
    }
    if read_only {
        return true;
    }
    if let Some((tx_id, json)) = prepared_refresh::signed_json(tip) {
        return finish_prepared_post(tip, node_api.post_refresh_json(&tx_id, &json));
    }
    let realign = || realign_prepared(tip, node_api, oracle_pool, change_address, datapoint_source);
    // A next-wave guess never goes out before the block check: most often the block it waits
    // for carries a refresh and the guess is void.
    let next_wave = prepared_refresh::next_wave(tip);
    if let Some((tx_id, json)) = prepared_refresh::early_json(tip).filter(|_| !next_wave) {
        log::info!(
            "Refresh submit early: tip={tip} inclusion={}",
            tip.saturating_add(1)
        );
        match post_early_until_ready(node_api, &tx_id, &json, tip, &realign) {
            EarlyPost::Accepted => {
                prepared_refresh::clear();
                return true;
            }
            EarlyPost::Lost => {
                note_refresh_lost(tip);
                prepared_refresh::clear();
                return true;
            }
            EarlyPost::Held => return true,
            EarlyPost::Skip => {
                prepared_refresh::clear();
                return true;
            }
            EarlyPost::Rejected => {
                log::warn!("Refresh early bytes rejected, signing for this header");
                prepared_refresh::clear_early(tip);
            }
        }
    }
    match realign() {
        Realign::Keep => {
            if next_wave {
                if let Some((tx_id, json)) = prepared_refresh::early_json(tip) {
                    log::info!(
                        "Refresh next wave: block {tip} came without a refresh and matches the guess, prepared bytes go out: tx={tx_id}"
                    );
                    return finish_realigned_post(tip, post_realigned(node_api, &tx_id, &json));
                }
            }
        }
        Realign::Send(tx_id, json) => {
            return finish_realigned_post(tip, post_realigned(node_api, &tx_id, &json));
        }
        Realign::Skip => {
            prepared_refresh::clear();
            return true;
        }
        Realign::Wait => return true,
        Realign::Short => {
            if !send_guess_when_short(tip) {
                prepared_refresh::clear();
                return true;
            }
        }
    }
    let Some(action) = prepared_refresh::cloned_for_sign(tip) else {
        return false;
    };
    log::info!(
        "Refresh submit prepared: tip={tip} inclusion={}",
        tip.saturating_add(1)
    );
    match node_api.sign_refresh_for_next_block(action.transaction_context) {
        Ok((tx_id, json)) => {
            let id = tx_id.to_string();
            prepared_refresh::remember_signed(tip, id.clone(), json.clone());
            finish_prepared_post(tip, node_api.post_refresh_json(&id, &json))
        }
        Err(err) => {
            log::error!("prepared refresh was not signed: {err:?}");
            true
        }
    }
}

enum EarlyPost {
    Accepted,
    Lost,
    Rejected,
    /// The node has not answered yet. Keep the signed bytes.
    Held,
    /// Block L−1 says there is no refresh for us at this height (see `Realign::Skip`).
    Skip,
}

/// The journal writes the new height before `/info` does. The first POST goes
/// out on that line, on another thread, and also reaches peers. This thread
/// posts the same bytes again once `fullHeight` catches that tip, without
/// waiting for the slow `creationHeight` answer. A second POST while the first
/// is still inside the node can look like a double-spend. That answer is not
/// a loss until the first request has returned.
/// Once the state has block L−1, `realign` checks the guessed price set against that block;
/// if the block disagrees, the rebuilt bytes go out instead of these (or nothing at all).
fn post_early_until_ready(
    node_api: &NodeApi,
    tx_id: &str,
    json: &str,
    tip: u64,
    realign: &dyn Fn() -> Realign,
) -> EarlyPost {
    // 16 Nov 2026: no byte leaves before the check against block L−1. Until then the
    // unchecked L−2 guess went to peers on the header line and peers took it (block 1917901).
    match realign() {
        Realign::Keep => {}
        Realign::Send(id, body) => return post_realigned(node_api, &id, &body),
        Realign::Skip => return EarlyPost::Skip,
        Realign::Wait => return EarlyPost::Held,
        Realign::Short => {
            if !send_guess_when_short(tip) {
                return EarlyPost::Skip;
            }
        }
    }
    // The checked bytes go to the P2P service first, from this thread (pre-encoded at signing).
    crate::p2p_push::push_refresh_now(tx_id, json);
    let state_behind = crate::height_watch::full_height()
        .map(|height| height < tip)
        .unwrap_or(true);

    let url = crate::oracle_config::ORACLE_CONFIG
        .node_url
        .as_str()
        .to_string();
    let bg_id = tx_id.to_string();
    let bg_body = json.to_string();
    let background = std::thread::spawn(move || {
        crate::node_interface::refresh_broadcast::broadcast_refresh_json(&url, &bg_id, &bg_body)
    });

    if !state_behind {
        return settle_first(node_api, tx_id, json, tip, background, realign);
    }

    let started = std::time::Instant::now();
    loop {
        if background.is_finished() {
            return settle_first(node_api, tx_id, json, tip, background, realign);
        }
        let caught_up = crate::height_watch::full_height().is_some_and(|height| height >= tip);
        if caught_up || started.elapsed() >= std::time::Duration::from_secs(2) {
            if caught_up {
                // Already checked above; this only runs if that check was not marked.
                match realign() {
                    Realign::Keep | Realign::Wait => {}
                    Realign::Send(id, body) => return post_realigned(node_api, &id, &body),
                    Realign::Skip => return EarlyPost::Skip,
                    Realign::Short => {
                        if !send_guess_when_short(tip) {
                            return EarlyPost::Skip;
                        }
                    }
                }
            }
            log::info!("Refresh submit on state height: tip={tip} tx={tx_id}");
            return follow_while_first_runs(node_api, tx_id, json, background);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn settle_first(
    node_api: &NodeApi,
    tx_id: &str,
    json: &str,
    tip: u64,
    background: std::thread::JoinHandle<Vec<crate::node_interface::refresh_broadcast::SubmitOutcome>>,
    realign: &dyn Fn() -> Realign,
) -> EarlyPost {
    let first = node_api.finish_refresh_post(tx_id, join_refresh_post(background));
    if let Some(done) = terminal_early(&first) {
        return done;
    }
    let text = match &first {
        Ok(()) => return EarlyPost::Accepted,
        Err(err) => format!("{err:#}"),
    };
    // 29 Nov 2026: with outputs born at L−1 the old-state answer is a script failure, not
    // "creationHeight" (1927225: re-signed 18 ms later instead of posting the same bytes again).
    let ahead = crate::node_interface::refresh_broadcast::output_height_ahead(&text)
        || crate::node_interface::refresh_broadcast::scripts_fail_on_old_state(&text);
    let missing = crate::node_interface::refresh_broadcast::inputs_still_missing(&text);
    if ahead || missing {
        // The guess was refused before or while block L−1 was applied. Normally it was already
        // checked against that block before it left; this only runs if that check was not marked.
        match realign() {
            Realign::Keep | Realign::Wait => {}
            Realign::Send(id, body) => return post_realigned(node_api, &id, &body),
            Realign::Skip => return EarlyPost::Skip,
            Realign::Short => {
                if !send_guess_when_short(tip) {
                    return EarlyPost::Skip;
                }
            }
        }
    }
    if ahead {
        wait_for_state_height(tip);
        return local_retry_loop(node_api, tx_id, json, None);
    }
    if missing {
        return local_retry_loop(node_api, tx_id, json, Some(first));
    }
    match &first {
        Err(err) => log::warn!("Refresh early post was not accepted: {err:?}"),
        Ok(()) => {}
    }
    EarlyPost::Rejected
}

fn follow_while_first_runs(
    node_api: &NodeApi,
    tx_id: &str,
    json: &str,
    background: std::thread::JoinHandle<Vec<crate::node_interface::refresh_broadcast::SubmitOutcome>>,
) -> EarlyPost {
    let posted = node_api.post_refresh_local(tx_id, json);
    if posted.is_ok() {
        let _ = join_refresh_post(background);
        return EarlyPost::Accepted;
    }
    let first = node_api.finish_refresh_post(tx_id, join_refresh_post(background));
    if first.is_ok() {
        return EarlyPost::Accepted;
    }
    if let Some(EarlyPost::Lost) = terminal_early(&posted) {
        return match terminal_early(&first) {
            // The node was still checking our first POST. Its double-spend is not final.
            None => local_retry_loop(node_api, tx_id, json, None),
            Some(EarlyPost::Held) => EarlyPost::Held,
            Some(EarlyPost::Accepted) => EarlyPost::Accepted,
            Some(EarlyPost::Lost) | Some(EarlyPost::Rejected) | Some(EarlyPost::Skip) => {
                EarlyPost::Lost
            }
        };
    }
    if let Some(done) = terminal_early(&posted).or_else(|| terminal_early(&first)) {
        return done;
    }
    local_retry_loop(node_api, tx_id, json, Some(posted))
}

fn join_refresh_post(
    background: std::thread::JoinHandle<Vec<crate::node_interface::refresh_broadcast::SubmitOutcome>>,
) -> Vec<crate::node_interface::refresh_broadcast::SubmitOutcome> {
    background.join().unwrap_or_else(|_| {
        vec![crate::node_interface::refresh_broadcast::SubmitOutcome {
            url: "local".to_string(),
            ok: false,
            status: None,
            detail: "submit thread panicked".to_string(),
        }]
    })
}

fn terminal_early(result: &Result<(), crate::node_interface::node_api::NodeApiError>) -> Option<EarlyPost> {
    match result {
        Ok(()) => Some(EarlyPost::Accepted),
        Err(err) => {
            let text = format!("{err:#}");
            if text.contains("Double spending attempt") {
                Some(EarlyPost::Lost)
            } else if crate::node_interface::refresh_broadcast::submit_in_flight(&text) {
                Some(EarlyPost::Held)
            } else {
                None
            }
        }
    }
}

fn wait_for_state_height(tip: u64) {
    let started = std::time::Instant::now();
    while crate::height_watch::full_height()
        .map(|height| height < tip)
        .unwrap_or(true)
        && started.elapsed() < std::time::Duration::from_secs(2)
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn local_retry_loop(
    node_api: &NodeApi,
    tx_id: &str,
    json: &str,
    mut pending: Option<Result<(), crate::node_interface::node_api::NodeApiError>>,
) -> EarlyPost {
    let mut height_tries = 0u32;
    let mut utxo_tries = 0u32;
    let mut script_tries = 0u32;
    loop {
        let posted = match pending.take() {
            Some(result) => result,
            None => node_api.post_refresh_local(tx_id, json),
        };
        match posted {
            Ok(()) => return EarlyPost::Accepted,
            Err(err) if format!("{err:#}").contains("Double spending attempt") => {
                return EarlyPost::Lost;
            }
            Err(err)
                if crate::node_interface::refresh_broadcast::output_height_ahead(&format!(
                    "{err:#}"
                )) =>
            {
                height_tries += 1;
                if height_tries == 1 {
                    log::info!("Refresh early post waiting for block height: tx={tx_id}");
                }
                if height_tries >= crate::node_interface::refresh_broadcast::HEIGHT_RETRIES {
                    log::warn!("Refresh early post still ahead of block height: tx={tx_id}");
                    return EarlyPost::Rejected;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(err)
                if crate::node_interface::refresh_broadcast::scripts_fail_on_old_state(&format!(
                    "{err:#}"
                )) =>
            {
                // We only get here once our node is at L−1. Its validation can still read the old
                // state for a few ms; a script that fails after that is a real failure.
                script_tries += 1;
                if script_tries >= 3 {
                    log::warn!("Refresh early post: scripts still fail on state L−1: tx={tx_id}");
                    return EarlyPost::Rejected;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(err)
                if crate::node_interface::refresh_broadcast::inputs_still_missing(&format!(
                    "{err:#}"
                )) =>
            {
                if utxo_tries == 0 {
                    log::info!("Refresh early post waiting for boxes");
                }
                utxo_tries += 1;
                if utxo_tries >= 8 {
                    log::warn!("Refresh early post was not accepted: {err:?}");
                    return EarlyPost::Rejected;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(err)
                if crate::node_interface::refresh_broadcast::submit_in_flight(&format!(
                    "{err:#}"
                )) =>
            {
                log::info!("Refresh submit still in flight, not posting again: tx={tx_id}");
                return EarlyPost::Held;
            }
            Err(err) => {
                log::warn!("Refresh early post was not accepted: {err:?}");
                return EarlyPost::Rejected;
            }
        }
    }
}

fn sign_prepared_early(tip: u64, node_api: &NodeApi) {
    let Some((sign_at, action)) = prepared_refresh::unsigned_for_early(tip) else {
        return;
    };
    let inclusion = u32::try_from(sign_at.saturating_add(1)).unwrap_or(u32::MAX);
    match node_api.sign_refresh_for_inclusion(action.transaction_context, inclusion) {
        Ok((tx_id, json)) => {
            prepared_refresh::remember_early(sign_at, tx_id.to_string(), json);
            log::info!("Refresh signed early: sign_at={sign_at} inclusion={inclusion}");
        }
        Err(err) => {
            static LAST: std::sync::Mutex<u64> = std::sync::Mutex::new(u64::MAX);
            let mut last = LAST.lock().unwrap();
            if *last != sign_at {
                *last = sign_at;
                log::warn!("Refresh early sign failed: {err:?}");
            }
        }
    }
}

/// Signed refresh bytes whose inputs the node does not have. A short node lag after a new
/// block clears within a few posts. 20 Nov 2026: block 1920593 took 5 min and the same bytes
/// went out 4048 times (to the node and 10 peers) until the next block. After this many posts
/// at one height the inputs are spent elsewhere and these bytes can never be accepted.
const PREPARED_UTXO_TRIES: u32 = 20;
static PREPARED_UTXO_MISS: std::sync::Mutex<(u64, u32)> = std::sync::Mutex::new((0, 0));

fn prepared_utxo_give_up(tip: u64) -> bool {
    let mut miss = PREPARED_UTXO_MISS.lock().unwrap();
    if miss.0 != tip {
        *miss = (tip, 0);
    }
    miss.1 = miss.1.saturating_add(1);
    miss.1 >= PREPARED_UTXO_TRIES
}

#[cfg(test)]
mod prepared_utxo_tests {
    use super::*;

    #[test]
    fn gives_up_after_the_limit_and_resets_on_a_new_height() {
        let tip = 9_000_001;
        for _ in 1..PREPARED_UTXO_TRIES {
            assert!(!prepared_utxo_give_up(tip));
        }
        assert!(prepared_utxo_give_up(tip));
        assert!(!prepared_utxo_give_up(tip + 1), "a new height starts a new count");
        assert!(crate::node_interface::refresh_broadcast::inputs_still_missing(
            "Malformed transaction: Every input of the transaction should be in UTXO. 9dbd"
        ));
    }

    #[test]
    fn next_wave_is_prepared_for_the_block_after_the_tip() {
        // Pool box at 100, epoch 6: L = 106, L−1 = 105, L−2 = 104.
        let first_sign_at = 105;
        assert_eq!(prepare_target(103, first_sign_at, true), None, "too early");
        assert_eq!(prepare_target(104, first_sign_at, true), Some((105, false)), "the L−2 guess");
        assert_eq!(prepare_target(105, first_sign_at, true), Some((106, true)), "after the first wave");
        assert_eq!(prepare_target(108, first_sign_at, true), Some((109, true)), "later waves");
        // Switched off: only the L−2 guess, as before 3 Dec 2026.
        assert_eq!(prepare_target(104, first_sign_at, false), Some((105, false)));
        assert_eq!(prepare_target(105, first_sign_at, false), None);
        assert_eq!(prepare_target(0, 0, true), None, "no epoch length");
    }

    #[test]
    fn a_failed_next_wave_build_waits_at_that_tip_only() {
        let tip = 9_100_001;
        assert!(!next_wave_failed_recently(tip));
        note_next_wave_failed(tip);
        assert!(next_wave_failed_recently(tip), "no new build every loop pass");
        assert!(!next_wave_failed_recently(tip + 1), "a new block builds again");
    }

    #[test]
    fn prepared_bytes_stand_when_block_only_adds_prices() {
        // 24 Nov 2026, variant B: nothing dropped → keep, whatever block L−1 adds.
        assert!(keep_prepared_bytes(0, 0, true));
        assert!(keep_prepared_bytes(0, 5, true));
        // A dropped price always means a rebuild: the prepared tx may spend a box that is gone.
        assert!(!keep_prepared_bytes(1, 0, true));
        assert!(!keep_prepared_bytes(1, 4, true));
        // Old behaviour with the switch off.
        assert!(keep_prepared_bytes(0, 0, false));
        assert!(!keep_prepared_bytes(0, 5, false));
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn fresh_guess_takes_prices_that_reached_the_mempool_after_prepare() {
        // USD 1924485 shape: the guess had c1 (confirmed) and m1, m2 (mempool); block L−1
        // confirmed m1 and brought b1; m3, m4 reached the mempool after prepare.
        let (keep, chain, mempool) = fresh_guess_plan(
            &ids(&["c1", "m1", "m2"]),
            &ids(&["m1", "m2"]),
            &ids(&["c1", "m1", "b1"]),
            &ids(&["m1", "b1", "pool"]),
            &ids(&["old-pool"]),
            &ids(&["m2", "m3", "m4"]),
            &ids(&[]),
        );
        assert_eq!(keep, vec![0, 1, 2], "every guess box still usable stays");
        assert_eq!(chain, vec![2], "b1 from block L−1");
        assert_eq!(mempool, vec![1, 2], "m3 and m4, not m2 again");
    }

    #[test]
    fn fresh_guess_drops_what_is_gone_or_spent() {
        let (keep, chain, mempool) = fresh_guess_plan(
            &ids(&["c1", "c2", "m1", "m2"]),
            &ids(&["m1", "m2"]),
            &ids(&["c1"]),
            &ids(&[]),
            &ids(&["c2"]),             // spent in block L−1
            &ids(&["m2", "m5", "m6"]), // m1 left the mempool and is not in the block
            &ids(&["m6"]),             // m6 is spent by another mempool tx
        );
        assert_eq!(keep, vec![0, 3], "c1 and m2: c2 is spent, m1 is gone");
        assert!(chain.is_empty(), "c1 is already in the guess");
        assert_eq!(mempool, vec![1], "m5 only");
        // Nothing new anywhere: no rebuild.
        let (_, chain, mempool) = fresh_guess_plan(
            &ids(&["c1", "m1"]),
            &ids(&["m1"]),
            &ids(&["c1"]),
            &ids(&["m1"]),
            &ids(&[]),
            &ids(&["m1"]),
            &ids(&[]),
        );
        assert!(chain.is_empty() && mempool.is_empty());
    }
}

fn finish_prepared_post(
    tip: u64,
    result: Result<(), crate::node_interface::node_api::NodeApiError>,
) -> bool {
    match result {
        Ok(()) => prepared_refresh::clear(),
        Err(err) if format!("{err:#}").contains("Double spending attempt") => {
            note_refresh_lost(tip);
            prepared_refresh::clear();
        }
        Err(err) if crate::node_interface::refresh_broadcast::submit_in_flight(&format!("{err:#}")) => {
        }
        Err(err)
            if crate::node_interface::refresh_broadcast::inputs_still_missing(&format!(
                "{err:#}"
            )) =>
        {
            if prepared_utxo_give_up(tip) {
                log::warn!(
                    "Prepared refresh inputs still not in UTXO after {PREPARED_UTXO_TRIES} posts: spent elsewhere, not posting again: tip={tip}"
                );
                note_refresh_lost(tip);
                prepared_refresh::clear();
            } else {
                log::error!("prepared refresh was not accepted: {err:?}");
            }
        }
        Err(err) => log::error!("prepared refresh was not accepted: {err:?}"),
    }
    true
}

/// On L−2, build the unsigned refresh once from confirmed boxes and mempool prices.
/// Later iterations only wait for the height, then sign that tx.
/// With `PRESIGN_NEXT_WAVE`, the same from L−1 on for the block after the tip (`prepare_target`).
fn maybe_prepare_refresh(
    pool_state: &PoolState,
    epoch_length: EpochLength,
    height: BlockHeight,
    oracle_pool: &OraclePool,
    node_api: &NodeApi,
    change_address: &NetworkAddress,
    datapoint_source: &RuntimeDataPointSource,
) {
    let PoolState::LiveEpoch(live) = pool_state else {
        return;
    };
    let el = u64::try_from(epoch_length.0).unwrap_or(0);
    let pool_creation = u64::from(live.latest_pool_box_height.0);
    prepared_refresh::clear_other_pool(pool_creation);
    let Some(first_legal) = first_legal_refresh_height(pool_creation, el) else {
        return;
    };
    let tip = u64::from(height.0);
    let Some((sign_at, next_wave)) =
        prepare_target(tip, first_legal.saturating_sub(1), PRESIGN_NEXT_WAVE)
    else {
        return;
    };
    if next_wave && next_wave_failed_recently(tip) {
        return;
    }
    // The only build that may take mempool prices: a guess at block L−1 (or, next wave, at the
    // block after the tip), checked against that block before sending (`realign_prepared`).
    let (built, seen) = crate::pool_commands::refresh::with_mempool_prices(|| {
        build_action(
            PoolCommand::Refresh,
            oracle_pool,
            node_api,
            BlockHeight(sign_at as u32),
            change_address.address(),
            datapoint_source,
        )
    });
    if next_wave && !matches!(built, Ok((PoolAction::Refresh(_), _))) {
        // Not again at this tip for a while: each try is a full build with node reads, and the
        // loop comes back every 0.2 s (the 16 Nov spin). The old path still runs meanwhile.
        note_next_wave_failed(tip);
    }
    match built {
        Ok((PoolAction::Refresh(action), _)) => {
            let (candidates, mempool_ids) = seen.unwrap_or_default();
            let min_start_height = u32::try_from(sign_at.saturating_sub(el)).unwrap_or(0);
            prepared_refresh::store(
                pool_creation,
                sign_at,
                action,
                candidates,
                mempool_ids,
                live.pool_box_epoch_id,
                min_start_height,
                next_wave,
            );
            sign_prepared_early(tip, node_api);
        }
        Ok((PoolAction::PublishDatapoint(_), _)) => {}
        Err(PoolCommandError::RefreshActionError(RefreshActionError::FailedToReachConsensus {
            found_num,
            expected,
            ..
        })) => {
            log_prepare_once(
                tip,
                &format!("Refresh prepare waiting: in deviation {found_num}, need {expected}"),
            );
        }
        Err(err) => log_prepare_once(tip, &format!("Refresh prepare failed: {err}")),
    }
}

/// At most this many extra prepares per sign tip. Each one is a full build and an early
/// signature (~50–90 ms), on the main loop while the tip is L−2.
const PREPARE_AGAIN_MAX: u32 = 8;

/// The guess watch saw prices in the mempool that the prepared guess lacks: build it again
/// while the tip is still L−2, so block L−1 more often confirms it as it is.
fn prepare_refresh_again(
    oracle_pool: &OraclePool,
    height: BlockHeight,
    node_api: &NodeApi,
    change_address: &NetworkAddress,
    datapoint_source: &RuntimeDataPointSource,
) {
    static COUNT: std::sync::Mutex<(u64, u32)> = std::sync::Mutex::new((0, 0));
    let tip = u64::from(height.0);
    {
        let mut count = COUNT.lock().unwrap();
        if count.0 != tip {
            *count = (tip, 0);
        }
        if count.1 >= PREPARE_AGAIN_MAX {
            return;
        }
        count.1 += 1;
    }
    let pool_state = match oracle_pool.get_live_epoch_state() {
        Ok(live) => PoolState::LiveEpoch(live),
        Err(err) => {
            log::warn!("Refresh prepare again: no epoch state ({err:?}), keeping the guess");
            return;
        }
    };
    let epoch_length = POOL_CONFIG
        .refresh_box_wrapper_inputs
        .contract_inputs
        .contract_parameters()
        .epoch_length();
    let started = std::time::Instant::now();
    maybe_prepare_refresh(
        &pool_state,
        epoch_length,
        height,
        oracle_pool,
        node_api,
        change_address,
        datapoint_source,
    );
    log::info!(
        "Refresh prepare again took {} ms",
        started.elapsed().as_millis()
    );
}

fn log_prepare_once(tip: u64, message: &str) {
    static LAST: std::sync::Mutex<u64> = std::sync::Mutex::new(u64::MAX);
    let mut last = LAST.lock().unwrap();
    if *last == tip {
        return;
    }
    *last = tip;
    log::info!("{message}");
}

fn pause_after(pool_state: &PoolState, epoch_length: EpochLength, height: BlockHeight) -> Duration {
    let PoolState::LiveEpoch(live) = pool_state else {
        return Duration::from_secs(1);
    };
    let el = u64::try_from(epoch_length.0).unwrap_or(0);
    Duration::from_millis(refresh_watch_pause_ms(
        u64::from(live.latest_pool_box_height.0),
        u64::from(height.0),
        el,
    ))
}

fn log_and_continue_if_non_fatal(
    network_prefix: NetworkPrefix,
    res: Result<(PoolAction, PoolActionReport), PoolCommandError>,
) -> Result<Option<(PoolAction, PoolActionReport)>, anyhow::Error> {
    match res {
        Ok(tuple) => Ok(Some(tuple)),
        Err(PoolCommandError::RefreshActionError(RefreshActionError::FailedToReachConsensus {
            expected,
            found_public_keys,
            found_num,
        })) => {
            let found_oracle_addresses: String =
                pks_to_network_addresses(found_public_keys, network_prefix)
                    .into_iter()
                    .map(|net_addr| net_addr.to_base58())
                    .collect::<Vec<String>>()
                    .join(", ");
            log::error!("Refresh failed, not enough datapoints. The minimum number of datapoints within the deviation range: required minumum {expected}, found {found_num} from addresses {found_oracle_addresses},");
            Ok(None)
        }
        Err(PoolCommandError::PublishDatapointActionError(
            PublishDatapointActionError::DataPointSource(e),
        )) => {
            log::error!("Failed to get datapoint with error: {}", e);
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

fn log_on_launch() {
    log::info!("{}", APP_VERSION);
}

fn check_reward_token_opt(
    reward_token_id_str: Option<String>,
    reward_token_amount: Option<u64>,
) -> Option<SpecToken<RewardTokenId>> {
    match (reward_token_id_str, reward_token_amount) {
        (None, None) => None,
        (None, Some(_)) => {
            panic!("reward_token_amount is set, but reward_token_id is not set")
        }
        (Some(_), None) => {
            panic!("reward_token_id is set, but reward_token_amount is not set")
        }
        (Some(reward_token_id_str), Some(reward_token_amount)) => Some({
            let reward_token_id: TokenId = Digest32::try_from(reward_token_id_str).unwrap().into();
            SpecToken {
                token_id: RewardTokenId::from_token_id_unchecked(reward_token_id),
                amount: TokenAmount::try_from(reward_token_amount).unwrap(),
            }
        }),
    }
}
