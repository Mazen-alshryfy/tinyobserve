mod config;

use std::path::Path;
use std::process::ExitCode;

use crate::config::Config;
use tinyobserve_telemetry::{Ingest, Search};
use tinyobserve_telemetry_sqlite::SqliteLogStore;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let [_, flag, path] = args.as_slice() else {
        return usage();
    };
    if flag != "--config" {
        return usage();
    }
    match Config::load(Path::new(path)).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(config: Config) -> anyhow::Result<()> {
    let data_dir = &config.storage.data_dir;
    let store = SqliteLogStore::start(data_dir).map_err(|err| {
        anyhow::anyhow!("cannot use storage.data_dir {}: {err}", data_dir.display())
    })?;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?;
    let ingest_addr = config.ingest.listen;
    let ingest_service = Ingest::new(store.clone());
    let ingest = async move {
        tinyobserve_telemetry_otlp::serve(config.ingest, ingest_service)
            .await
            .map_err(|err| anyhow::anyhow!("cannot listen on ingest.listen {ingest_addr}: {err}"))
    };
    match config.api {
        Some(api) => {
            let api_addr = api.listen;
            let search = async move {
                tinyobserve_telemetry_api::serve(api, Search::new(store), assets())
                    .await
                    .map_err(|err| anyhow::anyhow!("cannot listen on api.listen {api_addr}: {err}"))
            };
            runtime.block_on(async { tokio::try_join!(ingest, search) })?;
        }
        None => runtime.block_on(ingest)?,
    }
    Ok(())
}

#[cfg(feature = "ui")]
fn assets() -> Option<tinyobserve_telemetry_api::Assets> {
    Some(tinyobserve_telemetry_ui::asset)
}

#[cfg(not(feature = "ui"))]
fn assets() -> Option<tinyobserve_telemetry_api::Assets> {
    None
}

fn usage() -> ExitCode {
    eprintln!("usage: tinyobserve --config <path>");
    ExitCode::from(2)
}
