use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

struct Outcome {
    code: Option<i32>,
    stderr: String,
}

fn tmp(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(config: &Path) -> Outcome {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tinyobserve"))
        .arg("--config")
        .arg(config)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("binary did not exit on a bad config");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    Outcome {
        code: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

#[test]
fn missing_file_stops_startup() {
    let dir = tmp("config_missing_file");
    let out = run(&dir.join("absent.toml"));
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr.starts_with("error: cannot read"),
        "{}",
        out.stderr
    );
}

#[test]
fn empty_token_list_stops_startup() {
    let dir = tmp("config_empty_tokens");
    let config = dir.join("config.toml");
    fs::write(
        &config,
        format!(
            "[ingest]\ntokens = []\n[storage]\ndata_dir = {:?}\n",
            dir.join("data").display().to_string()
        ),
    )
    .unwrap();
    let out = run(&config);
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr
            .contains("ingest.tokens must list at least one token"),
        "{}",
        out.stderr
    );
}

#[test]
fn invalid_toml_stops_startup() {
    let dir = tmp("config_invalid_toml");
    let config = dir.join("config.toml");
    fs::write(&config, "this is = = not toml [").unwrap();
    let out = run(&config);
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.starts_with("error: "), "{}", out.stderr);
}
