use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use hivedex_api::{build_router, AppState, WsEvent};
use hivedex_engine::{Engine, EngineConfig};
use hivedex_hive_rpc::HiveRpcClient;
use hivedex_protocol::constants::MAINNET_GENESIS_BLOCK;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};
use tracing::{error, info, warn};

#[derive(Parser, Debug)]
#[command(name = "hivedexd", about = "HiveDEX deterministic Hive L2 indexer & public RPC")]
struct Cli {
    /// Directory storing the redb state database.
    #[arg(long, env = "HIVEDEX_DATA_DIR", default_value = "./data")]
    data_dir: PathBuf,

    /// Hive L1 genesis block to start indexing from (default: mainnet genesis 112549930).
    /// DEV ONLY: 0 on a fresh DB initializes to the current Hive L1 LIB, which does NOT match mainnet state.
    #[arg(long, env = "HIVEDEX_GENESIS_BLOCK")]
    genesis_block: Option<u64>,

    /// HTTP listen address for the public API.
    #[arg(long, env = "HIVEDEX_BIND", default_value = "0.0.0.0:8080")]
    bind: String,

    /// Comma-separated Hive L1 JSON-RPC node URLs (defaults to built-in failover list).
    #[arg(long, env = "HIVEDEX_HIVE_RPC", value_delimiter = ',')]
    hive_rpc: Vec<String>,

    /// Number of Hive blocks to fetch per batch during catch-up (1..=1000).
    #[arg(long, env = "HIVEDEX_BATCH_SIZE", default_value_t = 50)]
    batch_size: u32,

    /// Live tail polling interval in milliseconds.
    #[arg(long, env = "HIVEDEX_POLL_MS", default_value_t = 2000)]
    poll_ms: u64,

    /// Days of non-consensus EVENTS, TX_RESULTS, and short candles to retain.
    /// Set to 0 for Full Archive Mode (keep all history & candles since genesis_block forever).
    #[arg(long, env = "HIVEDEX_HISTORY_DAYS", default_value_t = 7)]
    history_days: u64,
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "hivedexd=info,hivedex_api=info,hivedex_hive_rpc=info".into()),
        )
        .init();

    let cli = Cli::parse();
    let rpc = Arc::new(HiveRpcClient::new(cli.hive_rpc.clone()));

    let db_path = cli.data_dir.join("hivedex.redb");
    let genesis = match Engine::probe_genesis(&db_path)? {
        Some(existing) => {
            if let Some(g) = cli.genesis_block.filter(|g| *g != 0 && *g != existing) {
                anyhow::bail!(
                    "HIVEDEX_GENESIS_BLOCK={g} does not match existing database genesis_block={existing} \
                     (mainnet genesis is {MAINNET_GENESIS_BLOCK}; set HIVEDEX_GENESIS_BLOCK={existing} or 0 \
                     to keep this database, or wipe the data dir to resync from mainnet genesis)"
                );
            }
            if existing != MAINNET_GENESIS_BLOCK {
                warn!(
                    genesis_block = existing,
                    mainnet_genesis_block = MAINNET_GENESIS_BLOCK,
                    "existing database was NOT initialized from mainnet genesis; its state_root will not match mainnet nodes"
                );
            }
            existing
        }
        None => match cli.genesis_block.unwrap_or(MAINNET_GENESIS_BLOCK) {
            0 => {
                let dgp = rpc.get_dynamic_global_properties().await?;
                warn!(
                    lib = dgp.last_irreversible_block_num,
                    mainnet_genesis_block = MAINNET_GENESIS_BLOCK,
                    "DEV MODE: genesis_block=0 on uninitialized DB; initializing to current Hive L1 LIB. \
                     This node will NOT match mainnet state; use HIVEDEX_GENESIS_BLOCK={MAINNET_GENESIS_BLOCK} for mainnet"
                );
                dgp.last_irreversible_block_num
            }
            g => g,
        },
    };

    let engine = Arc::new(Engine::open_with_config(
        &db_path,
        genesis,
        EngineConfig {
            history_days: cli.history_days,
        },
    )?);
    let chain_lib = Arc::new(AtomicU64::new(engine.synced_block()?));

    let st_init = engine.status()?;
    info!(
        genesis_block = st_init.genesis_block,
        synced_block = st_init.synced_block,
        history_days = cli.history_days,
        archive_mode = cli.history_days == 0,
        state_root = %st_init.state_root,
        bind = %cli.bind,
        "starting hivedexd"
    );

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let (ws_tx, _) = broadcast::channel::<WsEvent>(256);

    // Background Hive L1 block sync loop
    let sync_engine = Arc::clone(&engine);
    let sync_rpc = Arc::clone(&rpc);
    let sync_lib = Arc::clone(&chain_lib);
    let sync_ws_tx = ws_tx.clone();
    let batch_size = cli.batch_size.clamp(1, 1000);
    let poll_dur = Duration::from_millis(cli.poll_ms.max(500));

    let sync_handle = tokio::spawn(async move {
        let mut logged_block: u64 = 0;
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            let dgp_res = tokio::select! {
                r = sync_rpc.get_dynamic_global_properties() => r,
                _ = shutdown_rx.changed() => { break; }
            };
            match dgp_res {
                Ok(dgp) => {
                    let lib = dgp.last_irreversible_block_num;
                    sync_lib.store(lib, Ordering::Relaxed);
                    let synced = match sync_engine.synced_block() {
                        Ok(b) => b,
                        Err(e) => {
                            error!(error = %e, "failed reading synced_block");
                            tokio::select! {
                                _ = tokio::time::sleep(poll_dur) => continue,
                                _ = shutdown_rx.changed() => break,
                            }
                        }
                    };
                    if synced < lib {
                        let start = synced + 1;
                        let remaining = (lib - synced).min(batch_size as u64) as u32;
                        let blocks_res = tokio::select! {
                            r = sync_rpc.get_block_range(start, remaining) => r,
                            _ = shutdown_rx.changed() => { break; }
                        };
                        match blocks_res {
                            Ok(blocks) => {
                                let engine_ref = Arc::clone(&sync_engine);
                                let res = tokio::task::spawn_blocking(move || {
                                    let mut summaries = Vec::with_capacity(blocks.len());
                                    for blk in &blocks {
                                        if blk.block_num > lib {
                                            break;
                                        }
                                        summaries.push(engine_ref.apply_block(blk)?);
                                    }
                                    Ok::<_, hivedex_engine::EngineError>(summaries)
                                })
                                .await;

                                match res {
                                    Ok(Ok(summaries)) if !summaries.is_empty() => {
                                        let last_idx = summaries.len() - 1;
                                        for (i, s) in summaries.iter().enumerate() {
                                            if i == last_idx || s.ops_applied > 0 || !s.tx_ids.is_empty() {
                                                let _ = sync_ws_tx.send(WsEvent::Block {
                                                    synced_block: s.block_num,
                                                    chain_lib: lib,
                                                    blocks_behind: lib.saturating_sub(s.block_num),
                                                    state_root: s.state_root.clone(),
                                                    ops_applied: s.ops_applied,
                                                    tx_ids: s.tx_ids.clone(),
                                                    event_kinds: s.event_kinds.clone(),
                                                    accounts: s.accounts.clone(),
                                                });
                                            }
                                        }
                                        let sum = &summaries[last_idx];
                                        if sum.ops_applied > 0
                                            || !sum.tx_ids.is_empty()
                                            || sum.block_num.saturating_sub(logged_block) >= 20
                                            || sum.block_num == lib
                                        {
                                            logged_block = sum.block_num;
                                            info!(
                                                block = sum.block_num,
                                                lib,
                                                ops = sum.ops_applied,
                                                txs = sum.tx_ids.len(),
                                                root = &sum.state_root[..16],
                                                "synced"
                                            );
                                        }
                                        // Keep catching up without sleeping if still behind
                                        if sum.block_num < lib && !*shutdown_rx.borrow() {
                                            continue;
                                        }
                                    }
                                    Ok(Ok(_)) => {}
                                    Ok(Err(e)) => {
                                        error!(error = %e, "engine apply_block error");
                                    }
                                    Err(e) => {
                                        error!(error = %e, "sync worker join error");
                                    }
                                }
                            }
                            Err(e) => {
                                warn!(start, remaining, error = %e, "get_block_range failed");
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!(error = %e, "get_dynamic_global_properties failed");
                }
            }

            tokio::select! {
                _ = tokio::time::sleep(poll_dur) => {}
                _ = shutdown_rx.changed() => { break; }
            }
        }
        info!("sync loop exited cleanly");
    });

    let app = build_router(AppState::new(
        Arc::clone(&engine),
        Arc::clone(&chain_lib),
        ws_tx,
    ));

    let listener = TcpListener::bind(&cli.bind).await?;
    info!(addr = %cli.bind, "HTTP RPC listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            wait_for_shutdown_signal().await;
            info!("shutdown signal received");
            let _ = shutdown_tx.send(true);
        })
        .await?;

    let _ = sync_handle.await;
    Ok(())
}
