use std::fs;
use std::net::TcpListener;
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

fn write_config(dir: &Path, ingest_listen: &str, data_dir: &Path, extra: &str) -> PathBuf {
    let config = dir.join("config.toml");
    fs::write(
        &config,
        format!(
            "[ingest]\nlisten = {ingest_listen:?}\ntokens = [\"secret\"]\n[storage]\ndata_dir = {:?}\n{extra}",
            data_dir.display().to_string()
        ),
    )
    .unwrap();
    config
}

#[test]
fn unusable_data_dir_names_the_setting() {
    let dir = tmp("config_bad_data_dir");
    let file = dir.join("file");
    fs::write(&file, "").unwrap();
    let config = write_config(&dir, "127.0.0.1:0", &file.join("data"), "");
    let out = run(&config);
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.contains("storage.data_dir"), "{}", out.stderr);
}

#[test]
fn busy_ingest_address_names_the_setting() {
    let dir = tmp("config_busy_ingest");
    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = write_config(
        &dir,
        &held.local_addr().unwrap().to_string(),
        &dir.join("data"),
        "",
    );
    let out = run(&config);
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.contains("ingest.listen"), "{}", out.stderr);
}

#[test]
fn busy_api_address_names_the_setting() {
    let dir = tmp("config_busy_api");
    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    let api = format!(
        "[api]\nlisten = {:?}\ntokens = [\"reader\"]\n",
        held.local_addr().unwrap().to_string()
    );
    let config = write_config(&dir, "127.0.0.1:0", &dir.join("data"), &api);
    let out = run(&config);
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.contains("api.listen"), "{}", out.stderr);
}

#[test]
fn example_config_is_refused_as_shipped() {
    let example = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/config.example.toml"
    );
    let out = run(Path::new(example));
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.contains("ingest.tokens[0]"), "{}", out.stderr);
}
