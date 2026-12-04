#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

pub const TIMEOUT: Duration = Duration::from_mins(1);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// A test folder that is removed when dropped.
pub struct Tree(pub PathBuf);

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

/// The folder for `test`; the pid keeps concurrent runs apart.
pub fn tmp_path(test: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}-{}", std::process::id()))
}

/// An empty folder for `test`, removed when the guard drops.
pub fn tmp(test: &str) -> Tree {
    let dir = Tree(tmp_path(test));
    let _ = fs::remove_dir_all(&*dir);
    fs::create_dir_all(&*dir).unwrap();
    dir
}

/// Spawns `command` with stderr piped to a channel that outlives the receiver.
pub fn spawn(mut command: Command) -> (KillOnDrop, Receiver<String>) {
    let mut child = KillOnDrop(
        command
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let (sender, lines) = mpsc::channel();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    thread::spawn(move || {
        for line in stderr.lines().map_while(Result::ok) {
            let _ = sender.send(line);
        }
    });
    (child, lines)
}

/// Waits for the listen lines and returns the (ingest, api) addresses.
/// Kills the child and panics if they do not show up.
pub fn listening(
    child: &mut Child,
    lines: &Receiver<String>,
    api: bool,
) -> (SocketAddr, Option<SocketAddr>) {
    let end = Instant::now() + TIMEOUT;
    let (mut ingest, mut api_addr) = (None, None);
    let reason = loop {
        if let Some(ingest) = ingest
            && (api_addr.is_some() || !api)
        {
            return (ingest, api_addr);
        }
        let left = end.saturating_duration_since(Instant::now());
        match lines.recv_timeout(left) {
            Ok(line) => {
                let (slot, addr) = match line.strip_prefix("api listening on ") {
                    Some(addr) => (&mut api_addr, addr),
                    None => match line.strip_prefix("listening on ") {
                        Some(addr) => (&mut ingest, addr),
                        None => continue,
                    },
                };
                match addr.parse() {
                    Ok(addr) => *slot = Some(addr),
                    Err(error) => break format!("bad address {addr:?}: {error}"),
                }
            }
            Err(RecvTimeoutError::Timeout) => break "timed out".to_string(),
            Err(RecvTimeoutError::Disconnected) => break "server exited".to_string(),
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    panic!("server did not start: {reason}");
}

/// Returns the first line `pick` accepts, or `None` once `timeout` passes.
pub fn wait_for<T>(
    lines: &Receiver<String>,
    timeout: Duration,
    mut pick: impl FnMut(&str) -> Option<T>,
) -> Option<T> {
    let end = Instant::now() + timeout;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match lines.recv_timeout(left) {
            Ok(line) => {
                if let Some(found) = pick(&line) {
                    return Some(found);
                }
            }
            Err(RecvTimeoutError::Timeout) => return None,
            Err(RecvTimeoutError::Disconnected) => panic!("server exited"),
        }
    }
}

pub fn eventually<T>(mut attempt: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + TIMEOUT;
    loop {
        if let Some(found) = attempt() {
            return found;
        }
        assert!(Instant::now() < end, "condition never became true");
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn wait_for_exit(child: &mut Child) -> i32 {
    let end = Instant::now() + TIMEOUT;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().unwrap();
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("server did not exit");
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Stops the child with SIGTERM so it exits through main and writes its coverage profile,
/// then SIGKILL after `STOP_TIMEOUT`.
pub struct KillOnDrop(pub Child);

impl Deref for KillOnDrop {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.0
    }
}

impl DerefMut for KillOnDrop {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Ok(None) = self.0.try_wait() {
            let pid = self.0.id().to_string();
            let sent = Command::new("kill").args(["-TERM", &pid]).status();
            if sent.is_ok_and(|status| status.success()) {
                let end = Instant::now() + STOP_TIMEOUT;
                while Instant::now() < end {
                    if let Ok(Some(_)) = self.0.try_wait() {
                        return;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
