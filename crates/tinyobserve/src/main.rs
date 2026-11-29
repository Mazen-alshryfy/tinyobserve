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
    let store = SqliteLogStore::start(&config.storage.data_dir)?;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?;
    let ingest = tinyobserve_telemetry_otlp::serve(config.ingest, Ingest::new(store.clone()));
    match config.api {
        Some(api) => {
            let search = tinyobserve_telemetry_api::serve(api, Search::new(store), assets());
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
