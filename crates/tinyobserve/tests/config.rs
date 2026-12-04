use std::ffi::OsStr;
use std::fs;
use std::net::TcpListener;
use std::ops::Deref;
#[cfg(target_os = "linux")]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

mod common;

struct Outcome {
    code: Option<i32>,
    stderr: String,
}

struct Tree(PathBuf);

impl Deref for Tree {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn tmp(test: &str) -> Tree {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
    let _ = fs::remove_dir_all(&path);
    let dir = Tree(path);
    fs::create_dir_all(&*dir).unwrap();
    dir
}

fn exec(args: &[&OsStr]) -> Outcome {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tinyobserve"))
        .args(args)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + common::TIMEOUT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("binary did not exit");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    Outcome {
        code: output.status.code(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn run(config: &Path) -> Outcome {
    exec(&["--config".as_ref(), config.as_os_str()])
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

#[test]
fn malformed_line_does_not_echo_the_token() {
    let dir = tmp("config_malformed_token");
    let config = dir.join("config.toml");
    fs::write(&config, "[ingest]\ntokens = [\"secret-abc\" \"x\"]\n").unwrap();
    let out = run(&config);
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.contains("line 2"), "{}", out.stderr);
    assert!(!out.stderr.contains("secret-abc"), "{}", out.stderr);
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

const NTFY_ENTRY: &str =
    "[[alerting.connectors]]\nname = \"c\"\nserver = \"https://ntfy.sh\"\ntopic = \"t\"\n";

#[test]
fn an_unknown_connector_key_or_type_stops_startup() {
    for (name, extra) in [("key", "extra = 1"), ("type", "type = \"slack\"")] {
        let dir = tmp(&format!("config_bad_connector_{name}"));
        let alerting = format!("{NTFY_ENTRY}{extra}\n");
        let config = write_config(&dir, "127.0.0.1:0", &dir.join("data"), &alerting);
        let out = run(&config);
        assert_eq!(out.code, Some(1));
        assert!(
            out.stderr.contains("alerting.connectors[0]"),
            "{name}: {}",
            out.stderr
        );
    }
}

#[test]
fn an_invalid_log_monitor_stops_startup() {
    let dir = tmp("config_bad_log_monitor");
    let alerting = "[[alerting.monitors]]\nname = \"m\"\ninterval_secs = 60\ncondition = { comparison = \">\", threshold = 1 }\nquery = { signal = \"logs\", aggregation = \"max\", step_secs = 60 }\n";
    let config = write_config(&dir, "127.0.0.1:0", &dir.join("data"), alerting);
    let out = run(&config);
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr.contains("alerting.monitors[0]"),
        "{}",
        out.stderr
    );
}

#[test]
fn a_bad_monitor_quantile_stops_startup() {
    // The Monitor path goes through JSON, which has no NaN, so nan is a wrong type.
    let cases = [
        ("1.2345", "quantile must be from 0 to 1"),
        ("nan", "wrong type"),
    ];
    for (i, (quantile, reason)) in cases.into_iter().enumerate() {
        let dir = tmp(&format!("config_bad_monitor_quantile_{i}"));
        let alerting = format!(
            "[[alerting.monitors]]\nname = \"m\"\ninterval_secs = 60\ncondition = {{ comparison = \">\", threshold = 1 }}\nquery = {{ metric = \"m\", aggregation = {{ quantile = {quantile} }}, step_secs = 60 }}\n"
        );
        let config = write_config(&dir, "127.0.0.1:0", &dir.join("data"), &alerting);
        let out = run(&config);
        assert_eq!(out.code, Some(1), "{}", out.stderr);
        assert!(
            out.stderr.contains("alerting.monitors[0]"),
            "{}",
            out.stderr
        );
        assert!(out.stderr.contains(reason), "{}", out.stderr);
        assert!(!out.stderr.contains("1.2345"), "{}", out.stderr);
    }
}

#[test]
fn an_invalid_dashboard_stops_startup() {
    let dir = tmp("config_bad_dashboard");
    let dashboards = "[[dashboards]]\nname = \"a\"\ntitle = \"A\"\nrange = \"1h\"\n[[dashboards.panels]]\nkind = \"timeseries\"\n[dashboards.panels.query]\nmetric = \"m\"\naggregation = \"median\"\n";
    let config = write_config(&dir, "127.0.0.1:0", &dir.join("data"), dashboards);
    let out = run(&config);
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr.contains("dashboards[0].panels[0]"),
        "{}",
        out.stderr
    );
}

#[test]
fn each_dashboard_mistake_names_the_panel_and_hides_values() {
    let panel = |query: &str| {
        format!(
            "[[dashboards]]\nname = \"a\"\ntitle = \"A\"\nrange = \"1h\"\n[[dashboards.panels]]\nkind = \"timeseries\"\n[dashboards.panels.query]\n{query}[dashboards.panels.query.attributes]\nk = \"SECRETVAL\"\n"
        )
    };
    let cases = [
        (
            "metric = \"m\"\naggregation = \"sum\"\nbogus = 1\n",
            "unknown setting",
        ),
        (
            "metric = \"m\"\naggregation = \"median\"\n",
            "unknown value",
        ),
        ("aggregation = \"sum\"\n", "missing setting `metric`"),
        (
            "metric = \"m\"\naggregation = { quantile = 1.2345 }\n",
            "quantile must be from 0 to 1",
        ),
        (
            "metric = \"m\"\naggregation = { quantile = nan }\n",
            "quantile must be from 0 to 1",
        ),
    ];
    for (i, (query, reason)) in cases.into_iter().enumerate() {
        let dir = tmp(&format!("config_dashboard_mistake_{i}"));
        let config = write_config(&dir, "127.0.0.1:0", &dir.join("data"), &panel(query));
        let out = run(&config);
        assert_eq!(out.code, Some(1), "{}", out.stderr);
        assert!(
            out.stderr.contains("dashboards[0].panels[0]"),
            "{}",
            out.stderr
        );
        assert!(out.stderr.contains(reason), "{}", out.stderr);
        assert!(!out.stderr.contains("SECRETVAL"), "{}", out.stderr);
        assert!(!out.stderr.contains("1.2345"), "{}", out.stderr);
    }
}

#[test]
fn no_data_on_a_log_monitor_stops_startup() {
    let dir = tmp("config_log_monitor_no_data");
    let alerting = "[[alerting.monitors]]\nname = \"m\"\ninterval_secs = 60\nno_data = false\ncondition = { comparison = \">\", threshold = 1 }\nquery = { signal = \"logs\", step_secs = 60 }\n";
    let config = write_config(&dir, "127.0.0.1:0", &dir.join("data"), alerting);
    let out = run(&config);
    assert_eq!(out.code, Some(1));
    assert!(
        out.stderr
            .contains("no_data does not apply to log Monitors"),
        "{}",
        out.stderr
    );
}

const WEBHOOK_ENTRY: &str = "[[alerting.connectors]]\ntype = \"webhook\"\nname = \"h\"\n";

#[test]
fn a_bad_webhook_connector_stops_startup_without_echoing_the_url() {
    let cases = [
        (
            "url",
            "url = \"ftp://hook.example/secret-path\"",
            "alerting.connectors[0].url",
        ),
        (
            "key",
            "url = \"https://hook.example\"\nextra = 1",
            "alerting.connectors[0]",
        ),
        ("missing", "", "alerting.connectors[0]"),
    ];
    for (name, body, setting) in cases {
        let dir = tmp(&format!("config_bad_webhook_{name}"));
        let alerting = format!("{WEBHOOK_ENTRY}{body}\n");
        let config = write_config(&dir, "127.0.0.1:0", &dir.join("data"), &alerting);
        let out = run(&config);
        assert_eq!(out.code, Some(1));
        assert!(out.stderr.contains(setting), "{name}: {}", out.stderr);
        assert!(
            !out.stderr.contains("secret-path"),
            "{name}: {}",
            out.stderr
        );
    }
}

#[test]
fn container_config_is_refused_as_shipped() {
    let container = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/config.container.toml"
    );
    let out = run(Path::new(container));
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.contains("ingest.tokens[0]"), "{}", out.stderr);
}

fn next_line_containing(lines: &mpsc::Receiver<String>, needle: &str) -> String {
    common::wait_for(lines, common::TIMEOUT, |line| {
        line.contains(needle).then(|| line.to_string())
    })
    .unwrap_or_else(|| panic!("no stderr line containing {needle:?}"))
}

#[test]
fn the_quantile_shortcuts_still_load_and_start() {
    let dir = tmp("config_quantile_shortcuts");
    let panel = |name: &str| {
        format!(
            "[[dashboards.panels]]\nkind = \"timeseries\"\n[dashboards.panels.query]\nmetric = \"m\"\naggregation = \"{name}\"\n"
        )
    };
    let extra = format!(
        "[[dashboards]]\nname = \"a\"\ntitle = \"A\"\nrange = \"1h\"\n{}{}{}[[alerting.monitors]]\nname = \"m\"\ninterval_secs = 60\ncondition = {{ comparison = \">\", threshold = 1 }}\nquery = {{ metric = \"x\", aggregation = \"p95\", step_secs = 60 }}\n",
        panel("p50"),
        panel("p95"),
        panel("p99")
    );
    let config = write_config(&dir, "127.0.0.1:0", &dir.join("data"), &extra);
    let mut command = Command::new(env!("CARGO_BIN_EXE_tinyobserve"));
    command.arg("--config").arg(&config);
    let (child, lines) = common::spawn(command);
    let _child = common::KillOnDrop(child);
    next_line_containing(&lines, "listening on");
}

#[test]
fn sighup_reloads_alerting_and_keeps_it_on_error() {
    let dir = tmp("config_sighup_reload");
    let config = dir.join("config.toml");
    let base = format!(
        "[ingest]\nlisten = \"127.0.0.1:0\"\ntokens = [\"a\"]\n[storage]\ndata_dir = {:?}\n",
        dir.join("data").display().to_string()
    );
    let connector = |token_env: &str| {
        format!(
            "[[alerting.connectors]]\nname = \"c\"\nserver = \"https://ntfy.sh\"\ntopic = \"t\"\n{token_env}\n"
        )
    };
    let monitor = |name: &str, connector: &str| {
        format!(
            "[[alerting.monitors]]\nname = \"{name}\"\ninterval_secs = 60\nconnectors = [\"{connector}\"]\ncondition = {{ comparison = \">\", threshold = 1 }}\nquery = {{ metric = \"x\", aggregation = \"max\", step_secs = 60 }}\n"
        )
    };
    let write = |alerting: String| fs::write(&config, format!("{base}{alerting}")).unwrap();
    write(connector("") + &monitor("m", "c"));

    let mut command = Command::new(env!("CARGO_BIN_EXE_tinyobserve"));
    command
        .arg("--config")
        .arg(&config)
        .env("TINYOBSERVE_TEST_TOKEN", "t")
        .env_remove("TINYOBSERVE_TEST_UNSET");
    let (child, lines) = common::spawn(command);
    let mut child = common::KillOnDrop(child);
    next_line_containing(&lines, "listening on");
    let pid = child.id().to_string();
    let hangup = || {
        let status = Command::new("kill").args(["-HUP", &pid]).status().unwrap();
        assert!(status.success());
    };

    write(monitor("m", "nope"));
    hangup();
    let line = next_line_containing(&lines, "config reload failed");
    assert!(line.contains("keeping monitors: 1"), "{line}");
    assert!(
        line.contains("alerting.monitors[0].connectors[0]"),
        "{line}"
    );

    write(connector("token_env = \"TINYOBSERVE_TEST_UNSET\"") + &monitor("m", "c"));
    hangup();
    let line = next_line_containing(&lines, "config reload failed");
    assert!(line.contains("keeping monitors: 1"), "{line}");
    assert!(line.contains("alerting.connectors[0].token_env"), "{line}");

    write(
        connector("token_env = \"TINYOBSERVE_TEST_TOKEN\"")
            + &monitor("m", "c")
            + &monitor("n", "c"),
    );
    hangup();
    next_line_containing(
        &lines,
        "config reloaded (monitors: 2, connectors: 1, dashboards: 0)",
    );

    for bad in ["extra = 1", "type = \"slack\""] {
        write(connector(bad) + &monitor("m", "c"));
        hangup();
        let line = next_line_containing(&lines, "config reload failed");
        assert!(
            line.contains("keeping monitors: 2, connectors: 1"),
            "{line}"
        );
        assert!(line.contains("`alerting.connectors[0]`"), "{line}");
        assert!(!line.contains("slack"), "{line}");
    }

    for bad in [
        "type = \"webhook\"\nurl = \"ftp://hook.example\"",
        "type = \"webhook\"\nurl = \"https://hook.example\"\nextra = 1",
    ] {
        let webhook = format!("[[alerting.connectors]]\nname = \"c\"\n{bad}\n");
        write(webhook + &monitor("m", "c"));
        hangup();
        let line = next_line_containing(&lines, "config reload failed");
        assert!(
            line.contains("keeping monitors: 2, connectors: 1"),
            "{line}"
        );
        assert!(line.contains("alerting.connectors[0]"), "{line}");
    }

    write(monitor("m", "nope"));
    hangup();
    let line = next_line_containing(&lines, "config reload failed");
    assert!(
        line.contains("keeping monitors: 2, connectors: 1"),
        "{line}"
    );
    assert!(
        line.contains("alerting.monitors[0].connectors[0]"),
        "{line}"
    );

    let log_monitor = "[[alerting.monitors]]\nname = \"l\"\ninterval_secs = 60\ncondition = { comparison = \">\", threshold = 1 }\nquery = { signal = \"logs\", aggregation = \"max\", step_secs = 60 }\n";
    write(
        connector("token_env = \"TINYOBSERVE_TEST_TOKEN\"")
            + &monitor("m", "c")
            + &monitor("n", "c")
            + log_monitor,
    );
    hangup();
    let line = next_line_containing(&lines, "config reload failed");
    assert!(
        line.contains("keeping monitors: 2, connectors: 1"),
        "{line}"
    );
    assert!(line.contains("alerting.monitors[2]"), "{line}");

    let valid = connector("token_env = \"TINYOBSERVE_TEST_TOKEN\"")
        + &monitor("m", "c")
        + &monitor("n", "c");
    fs::write(
        &config,
        format!("{base}[telemetry]\nlogs_retention_days = 0\n{valid}"),
    )
    .unwrap();
    hangup();
    let line = next_line_containing(&lines, "config reload failed");
    assert!(
        line.contains("keeping monitors: 2, connectors: 1"),
        "{line}"
    );
    assert!(line.contains("telemetry.logs_retention_days"), "{line}");

    fs::write(&config, format!("bogus = 1\n{base}{valid}")).unwrap();
    hangup();
    let line = next_line_containing(&lines, "config reload failed");
    assert!(line.contains("`bogus`"), "{line}");

    let no_data_log = "[[alerting.monitors]]\nname = \"l\"\ninterval_secs = 60\nno_data = false\ncondition = { comparison = \">\", threshold = 1 }\nquery = { signal = \"logs\", step_secs = 60 }\n";
    write(
        connector("token_env = \"TINYOBSERVE_TEST_TOKEN\"")
            + &monitor("m", "c")
            + &monitor("n", "c")
            + no_data_log,
    );
    hangup();
    let line = next_line_containing(&lines, "config reload failed");
    assert!(
        line.contains("keeping monitors: 2, connectors: 1"),
        "{line}"
    );
    if !line.contains("no_data does not apply to log Monitors") {
        next_line_containing(&lines, "no_data does not apply to log Monitors");
    }

    let alive = child.try_wait().unwrap().is_none();
    assert!(alive, "the process died on SIGHUP");
}

#[cfg(unix)]
#[test]
fn check_reports_an_unreadable_dashboard_and_passes() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = tmp("config_check_unreadable");
    let data = dir.join("data");
    let config = write_config(&dir, "127.0.0.1:0", &data, "");
    let dashboards = dir.join("dashboards");
    let locked = dashboards.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(
        locked.join("x.toml"),
        "title = \"A\"\nrange = \"1h\"\n[[panels]]\nkind = \"timeseries\"\n[panels.query]\nmetric = \"m\"\naggregation = \"sum\"\n",
    )
    .unwrap();
    let gone = dashboards.join("gone.toml");
    symlink(dashboards.join("missing"), &gone).unwrap();
    let link = dashboards.join("locked.toml");
    symlink(locked.join("x.toml"), &link).unwrap();
    #[cfg(target_os = "linux")]
    let odd = dashboards.join(OsStr::from_bytes(b"\xfe.toml"));
    #[cfg(target_os = "linux")]
    symlink(dashboards.join("missing"), &odd).unwrap();
    #[cfg(target_os = "linux")]
    let odd_err = fs::File::open(&odd).unwrap_err();
    let gone_err = fs::read_to_string(&gone).unwrap_err();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let denied = fs::read(&link).err();

    let out = std::panic::catch_unwind(|| {
        exec(&["--check".as_ref(), "--config".as_ref(), config.as_os_str()])
    });
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let out = out.unwrap_or_else(|e| std::panic::resume_unwind(e));
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let has = |p: &Path, err: &dyn std::fmt::Display| {
        let want = format!(
            "error: cannot read dashboard {}, skipping it: {err}",
            p.display()
        );
        assert!(out.stderr.lines().any(|l| l == want), "{}", out.stderr);
    };
    has(&gone, &gone_err);
    if let Some(err) = denied {
        has(&link, &err);
    }
    #[cfg(target_os = "linux")]
    has(&odd, &odd_err);
    assert!(out.stderr.contains("config ok ("), "{}", out.stderr);
}

#[test]
fn check_rejects_what_a_reload_rejects() {
    let dir = tmp("config_check");
    let data = dir.join("data");
    let config = write_config(&dir, "127.0.0.1:0", &data, "");
    let check =
        |config: &Path| exec(&["--check".as_ref(), "--config".as_ref(), config.as_os_str()]);

    let out = check(&config);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    assert!(
        out.stderr
            .contains("config ok (monitors: 0, connectors: 0, dashboards: 0)"),
        "{}",
        out.stderr
    );
    assert!(!data.exists());

    let dashboards = dir.join("dashboards");
    fs::create_dir(&dashboards).unwrap();
    let bad = dashboards.join("bad.toml");
    fs::write(&bad, "title = 1\n").unwrap();
    let out = check(&config);
    assert_eq!(out.code, Some(1), "{}", out.stderr);
    assert!(out.stderr.starts_with("error: "), "{}", out.stderr);
    assert!(out.stderr.contains("bad.toml"), "{}", out.stderr);
    fs::remove_file(&bad).unwrap();
    fs::write(dashboards.join("a.toml"), "title = \"A\"\nrange = \"1h\"\n").unwrap();
    let out = check(&config);
    assert!(
        out.stderr
            .contains("config ok (monitors: 0, connectors: 0, dashboards: 1)"),
        "{}",
        out.stderr
    );

    let monitor = "[[alerting.monitors]]\nname = \"m\"\ninterval_secs = 60\nconnectors = [\"nope\"]\ncondition = { comparison = \">\", threshold = 1 }\nquery = { metric = \"x\", aggregation = \"max\", step_secs = 60 }\n";
    let config = write_config(&dir, "127.0.0.1:0", &data, monitor);
    let out = check(&config);
    assert_eq!(out.code, Some(1), "{}", out.stderr);
    assert!(
        out.stderr.contains("alerting.monitors[0].connectors[0]"),
        "{}",
        out.stderr
    );

    let flag = OsStr::new("--check");
    assert_eq!(exec(&[flag]).code, Some(2));
    let out = exec(&["--config".as_ref(), config.as_os_str(), flag]);
    assert_eq!(out.code, Some(2));
}

#[cfg(unix)]
#[test]
fn bad_config_arguments_print_the_usage_and_exit_2() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let bad_utf8 = OsString::from_vec(vec![0xff, 0xfe]);
    let cases: [Vec<&OsStr>; 4] = [
        vec!["--config".as_ref(), bad_utf8.as_os_str()],
        vec![
            "--check".as_ref(),
            "--config".as_ref(),
            bad_utf8.as_os_str(),
        ],
        vec!["--config".as_ref(), "--check".as_ref()],
        vec!["--check".as_ref(), "--config".as_ref(), "--check".as_ref()],
    ];
    for args in &cases {
        let out = exec(args);
        assert_eq!(out.code, Some(2), "{args:?}: {}", out.stderr);
        assert!(
            out.stderr
                .contains("usage: tinyobserve [--check] --config <path>"),
            "{args:?}: {}",
            out.stderr
        );
    }
}
