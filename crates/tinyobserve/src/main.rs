use std::path::Path;
use std::process::ExitCode;

use tinyobserve::config::{Config, Error};
use tinyobserve_telemetry::Ingest;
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

fn run(config: Config) -> Result<(), Error> {
    let store = SqliteLogStore::start(&config.storage.data_dir)?;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?;
    runtime.block_on(tinyobserve_telemetry_otlp::serve(
        config.ingest,
        Ingest::new(store),
    ))?;
    Ok(())
}

fn usage() -> ExitCode {
    eprintln!("usage: tinyobserve --config <path>");
    ExitCode::from(2)
}
