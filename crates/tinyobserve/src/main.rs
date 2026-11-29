use std::path::Path;
use std::process::ExitCode;

use tinyobserve::config::Config;
use tinyobserve::server;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let [_, flag, path] = args.as_slice() else {
        return usage();
    };
    if flag != "--config" {
        return usage();
    }
    match Config::load(Path::new(path)).and_then(server::run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: tinyobserve --config <path>");
    ExitCode::from(2)
}
