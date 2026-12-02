use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use rusqlite::Connection;
use tokio::sync::oneshot;

#[cfg(all(feature = "fault-injection", debug_assertions))]
use crate::FAKE_DISK_USAGE;
use crate::days::{day_index, day_name};
use crate::schema::{BATCHES_SCHEMA, METRICS_SCHEMA, SCHEMA, TRACES_SCHEMA};
use crate::{
    Dropped, DroppedOldest, Error, Job, NANOS_PER_DAY, Read, STATEMENT_DEADLINE, SqliteLogStore,
    SqliteStore,
};
use tinyobserve_telemetry::{self as telemetry, Signal};

pub(crate) const MAIN_EXT: &str = "sqlite";
pub(crate) const SIDECAR_EXTS: [&str; 3] = ["sqlite-wal", "sqlite-shm", "sqlite-journal"];

impl telemetry::PartitionStore for SqliteLogStore {
    async fn drop_partitions_before(
        &self,
        signal: Signal,
        cutoff_unix_nano: u64,
        now_unix_nano: u64,
    ) -> Result<(), telemetry::Error> {
        let (reply, done) = oneshot::channel();
        self.jobs
            .send(Job::Drop(signal, cutoff_unix_nano, now_unix_nano, reply))
            .await
            .map_err(|_| telemetry::Error::StorageUnavailable)?;
        match done.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(telemetry::Error::WriteFailed(err.into())),
            Err(_) => Err(telemetry::Error::WriteFailed("writer stopped".into())),
        }
    }

    async fn drop_oldest_day(&self, now_unix_nano: u64) -> Result<bool, telemetry::Error> {
        let (reply, done) = oneshot::channel();
        self.jobs
            .send(Job::DropOldest(now_unix_nano, reply))
            .await
            .map_err(|_| telemetry::Error::StorageUnavailable)?;
        match done.await {
            Ok(Ok(dropped)) => Ok(dropped),
            Ok(Err(err)) => Err(telemetry::Error::WriteFailed(err.into())),
            Err(_) => Err(telemetry::Error::WriteFailed("writer stopped".into())),
        }
    }
}

impl telemetry::StoredSize for SqliteLogStore {
    async fn stored_bytes(&self) -> Result<[u64; 3], telemetry::QueryError> {
        self.ask(Read::StoredBytes).await?
    }
}

/// Day index and extension of a file this store owns, `None` for anything else.
fn owned_file(name: &str) -> Option<(u64, &'static str)> {
    let (stem, ext) = name.split_once('.')?;
    let ext = std::iter::once(MAIN_EXT)
        .chain(SIDECAR_EXTS)
        .find(|known| *known == ext)?;
    Some((day_index(stem)?, ext))
}

/// Owned days up to `today`, mapped to the extensions of their owned files.
pub(crate) fn owned_days(
    dir: &Path,
    today: u64,
) -> Result<BTreeMap<u64, Vec<&'static str>>, Error> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => return Err(err.into()),
    };
    let mut days: BTreeMap<u64, Vec<&'static str>> = BTreeMap::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some((index, ext)) = owned_file(&name) else {
            continue;
        };
        if index <= today {
            days.entry(index).or_default().push(ext);
        }
    }
    Ok(days)
}

/// Removes the main file first, then the sidecars.
fn remove_day(dir: &Path, index: u64, owned: &[&str]) -> Result<(), Error> {
    let stem = day_name(index);
    let in_delete_order = std::iter::once(MAIN_EXT).chain(SIDECAR_EXTS);
    for ext in in_delete_order.filter(|ext| owned.contains(ext)) {
        match fs::remove_file(dir.join(format!("{stem}.{ext}"))) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            other => other?,
        }
    }
    Ok(())
}

impl telemetry::DiskSpace for SqliteLogStore {
    async fn usage(&self) -> Result<telemetry::DiskUsage, telemetry::Error> {
        #[cfg(all(feature = "fault-injection", debug_assertions))]
        if let Ok(fake) = fs::read_to_string(self.data_dir.join(FAKE_DISK_USAGE)) {
            return parse_fake_usage(&fake);
        }
        statvfs_usage(&self.data_dir)
    }
}

#[cfg(all(feature = "fault-injection", debug_assertions))]
fn parse_fake_usage(text: &str) -> Result<telemetry::DiskUsage, telemetry::Error> {
    let mut numbers = text.split_whitespace().map(str::parse::<u64>);
    match (numbers.next(), numbers.next(), numbers.next()) {
        (Some(Ok(used_bytes)), Some(Ok(available_bytes)), None) => Ok(telemetry::DiskUsage {
            used_bytes,
            available_bytes,
        }),
        _ => Err(telemetry::Error::StorageUnavailable),
    }
}

#[allow(clippy::useless_conversion)] // statvfs field widths differ between platforms
#[allow(unsafe_code)] // libc::statvfs has no safe wrapper
pub(crate) fn statvfs_usage(path: &Path) -> Result<telemetry::DiskUsage, telemetry::Error> {
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| telemetry::Error::StorageUnavailable)?;
    let mut raw = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: c_path is a valid NUL-terminated string and raw is a writable statvfs.
    let status = unsafe { libc::statvfs(c_path.as_ptr(), raw.as_mut_ptr()) };
    if status != 0 {
        eprintln!(
            "disk usage failed for {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
        return Err(telemetry::Error::StorageUnavailable);
    }
    // SAFETY: statvfs returned 0, so it filled the struct.
    let raw = unsafe { raw.assume_init() };
    usage_from_counters(
        u64::from(raw.f_blocks),
        u64::from(raw.f_bfree),
        u64::from(raw.f_bavail),
        u64::from(raw.f_frsize),
    )
}

/// df semantics: used is blocks minus free, available is what an unprivileged writer can use.
/// Counters that cannot describe a real filesystem are an error, never a benign result.
pub(crate) fn usage_from_counters(
    blocks: u64,
    bfree: u64,
    bavail: u64,
    frsize: u64,
) -> Result<telemetry::DiskUsage, telemetry::Error> {
    if frsize == 0 || blocks == 0 || bfree > blocks {
        return Err(telemetry::Error::StorageUnavailable);
    }
    let used_bytes = (blocks - bfree)
        .checked_mul(frsize)
        .ok_or(telemetry::Error::StorageUnavailable)?;
    let available_bytes = bavail
        .checked_mul(frsize)
        .ok_or(telemetry::Error::StorageUnavailable)?;
    Ok(telemetry::DiskUsage {
        used_bytes,
        available_bytes,
    })
}

pub(crate) fn lock(files: &Mutex<()>) -> std::sync::MutexGuard<'_, ()> {
    files.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SqliteStore {
    pub fn open(data_dir: &Path) -> Result<Self, Error> {
        let root = data_dir.to_owned();
        fs::create_dir_all(root.join(Signal::Logs.as_str()))?;
        fs::create_dir_all(root.join(Signal::Metrics.as_str()))?;
        fs::create_dir_all(root.join(Signal::Traces.as_str()))?;
        Ok(Self {
            root,
            files: Arc::default(),
            statement_deadline: STATEMENT_DEADLINE,
            connections: HashMap::new(),
        })
    }

    pub(crate) fn reader(&self) -> Self {
        Self {
            root: self.root.clone(),
            files: Arc::clone(&self.files),
            statement_deadline: self.statement_deadline,
            connections: HashMap::new(),
        }
    }

    pub(crate) fn path(&self, signal: Signal, day: &str) -> PathBuf {
        self.root
            .join(signal.as_str())
            .join(format!("{day}.{MAIN_EXT}"))
    }

    /// Bytes of owned day files per signal, in `Signal::ALL` order. Future-dated days count.
    pub(crate) fn stored_bytes(&self) -> Result<[u64; 3], Error> {
        let _guard = lock(&self.files);
        let mut bytes = [0; 3];
        for (total, signal) in bytes.iter_mut().zip(Signal::ALL) {
            let entries = match fs::read_dir(self.root.join(signal.as_str())) {
                Ok(entries) => entries,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };
            for entry in entries {
                let entry = entry?;
                let owned = entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| owned_file(name).is_some());
                if !owned || !entry.file_type()?.is_file() {
                    continue;
                }
                match entry.metadata() {
                    Ok(meta) => *total += meta.len(),
                    Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                        return Err(err.into());
                    }
                    _ => {}
                }
            }
        }
        Ok(bytes)
    }

    /// Deletes whole days of `signal` older than the cutoff. Compares day indices only, and
    /// refuses when that would leave no day file, which points at a wrong clock.
    pub fn drop_before(
        &mut self,
        signal: Signal,
        cutoff_unix_nano: u64,
        now_unix_nano: u64,
    ) -> Result<Dropped, Error> {
        let files = Arc::clone(&self.files);
        let _guard = lock(&files);
        let dir = self.root.join(signal.as_str());
        let today = now_unix_nano / NANOS_PER_DAY;
        let cut = cutoff_unix_nano / NANOS_PER_DAY;
        let days = owned_days(&dir, today)?;

        let expired: Vec<u64> = days.keys().copied().filter(|index| *index < cut).collect();
        if expired.is_empty() {
            return Ok(Dropped::Days(0));
        }
        let mut eligible = days.iter().filter(|(_, owned)| owned.contains(&MAIN_EXT));
        if eligible.clone().next().is_some() && eligible.all(|(index, _)| *index < cut) {
            return Ok(Dropped::Refused);
        }

        self.connections.clear();
        for index in &expired {
            remove_day(&dir, *index, &days[index])?;
        }
        Ok(Dropped::Days(expired.len()))
    }

    /// Deletes the oldest day before today across all signals, from every signal that has it.
    /// Refuses when that day is the newest stored day and more than 1 day behind today, which
    /// points at a wrong clock.
    pub fn drop_oldest(&mut self, now_unix_nano: u64) -> Result<DroppedOldest, Error> {
        let files = Arc::clone(&self.files);
        let _guard = lock(&files);
        let today = now_unix_nano / NANOS_PER_DAY;
        let mut inventories = Vec::new();
        for signal in Signal::ALL {
            let dir = self.root.join(signal.as_str());
            let days = owned_days(&dir, today)?;
            inventories.push((dir, days));
        }
        let Some(oldest) = inventories
            .iter()
            .filter_map(|(_, days)| days.keys().next().copied())
            .filter(|index| *index < today)
            .min()
        else {
            return Ok(DroppedOldest::Nothing);
        };
        let newest = inventories
            .iter()
            .flat_map(|(_, days)| days.iter())
            .filter(|(_, owned)| owned.contains(&MAIN_EXT))
            .map(|(index, _)| *index)
            .max();
        if newest == Some(oldest) && today - oldest > 1 {
            return Ok(DroppedOldest::Refused(oldest));
        }

        self.connections.clear();
        for (dir, days) in &inventories {
            if let Some(owned) = days.get(&oldest) {
                remove_day(dir, oldest, owned)?;
            }
        }
        Ok(DroppedOldest::Day(oldest))
    }

    // Sidecars left by a deleted day would be replayed into a fresh file of the same name.
    fn clear_stale_sidecars(main: &Path) -> Result<(), Error> {
        match fs::symlink_metadata(main) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Ok(()),
        }
        for ext in SIDECAR_EXTS {
            let sidecar = main.with_extension(ext);
            match fs::symlink_metadata(&sidecar) {
                Ok(meta) if meta.is_file() => match fs::remove_file(&sidecar) {
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    other => other?,
                },
                Ok(_) => {
                    return Err(std::io::Error::other(format!(
                        "{} is not a regular file",
                        sidecar.display()
                    ))
                    .into());
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    }

    pub(crate) fn ensure_open(&mut self, signal: Signal, day: &str) -> Result<(), Error> {
        let key = (signal, day.to_owned());
        if self.connections.contains_key(&key) {
            return Ok(());
        }
        let schema = match signal {
            Signal::Logs => SCHEMA,
            Signal::Metrics => METRICS_SCHEMA,
            Signal::Traces => TRACES_SCHEMA,
        };
        let files = Arc::clone(&self.files);
        let _guard = lock(&files);
        let path = self.path(signal, day);
        Self::clear_stale_sidecars(&path)?;
        let conn = Connection::open(path)?;
        conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0))?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(schema)?;
        conn.execute_batch(BATCHES_SCHEMA)?;
        self.connections.insert(key, conn);
        Ok(())
    }
}
