use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{
    AnyValue, DiskGate, Error, KeyValue, MetricStore, Number, Point, PointValue, Temporality,
};

const SERVICE: &str = "tinyobserve";
const REFUSED_NAME: &str = "tinyobserve.ingest.refused";
const REFUSED_UNIT: &str = "{batch}";
const REFUSED_REASONS: [&str; 4] = [
    "disk_full",
    "storage_unavailable",
    "write_failed",
    "timestamp_out_of_range",
];

const SET_ASIDE_NAME: &str = "tinyobserve.ingest.set_aside";
const SET_ASIDE_UNIT: &str = "{record}";
const SET_ASIDE_REASONS: [&str; 2] = ["unsupported_point_kind", "invalid_span_id"];

/// Why a record was set aside; the discriminant indexes `SET_ASIDE_REASONS`.
#[derive(Debug, Clone, Copy)]
pub(crate) enum SetAside {
    UnsupportedPointKind,
    InvalidSpanId,
}

/// Counts of what ingest refused or set aside since the process started, shared with [`SelfMetrics`].
#[derive(Debug, Default)]
pub struct IngestCounts {
    refused: [AtomicU64; REFUSED_REASONS.len()],
    set_aside: [AtomicU64; SET_ASIDE_REASONS.len()],
}

impl IngestCounts {
    pub(crate) fn set_aside(&self, reason: SetAside, records: u64) {
        self.set_aside[reason as usize].fetch_add(records, Ordering::Relaxed);
    }

    pub(crate) fn refused(&self, err: &Error) {
        let reason = match err {
            Error::DiskFull => 0,
            Error::StorageUnavailable => 1,
            Error::WriteFailed(_) => 2,
            Error::TimestampOutOfRange => 3,
        };
        self.refused[reason].fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn points(&self, start_unix_nano: u64, now_unix_nano: u64) -> Vec<Point> {
        let mut points = sum_points(
            REFUSED_NAME,
            REFUSED_UNIT,
            &REFUSED_REASONS,
            &self.refused,
            start_unix_nano,
            now_unix_nano,
        );
        points.extend(sum_points(
            SET_ASIDE_NAME,
            SET_ASIDE_UNIT,
            &SET_ASIDE_REASONS,
            &self.set_aside,
            start_unix_nano,
            now_unix_nano,
        ));
        points
    }
}

fn text(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue::String(value.into())),
    }
}

/// One cumulative monotonic sum point per reason, zeros included.
fn sum_points(
    name: &str,
    unit: &str,
    reasons: &[&str],
    counters: &[AtomicU64],
    start_unix_nano: u64,
    now_unix_nano: u64,
) -> Vec<Point> {
    let name: Arc<str> = name.into();
    let unit: Arc<str> = unit.into();
    let resource: Arc<[KeyValue]> = Arc::from(vec![text("service.name", SERVICE)]);
    reasons
        .iter()
        .zip(counters)
        .map(|(reason, counter)| Point {
            name: Arc::clone(&name),
            unit: Arc::clone(&unit),
            resource_attributes: Arc::clone(&resource),
            attributes: vec![text("reason", reason)],
            start_time_unix_nano: start_unix_nano,
            time_unix_nano: now_unix_nano,
            flags: 0,
            value: PointValue::Sum {
                value: Number::Int(
                    i64::try_from(counter.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
                ),
                monotonic: true,
                temporality: Temporality::Cumulative,
            },
        })
        .collect()
}

/// Writes tinyobserve's own metrics straight to the metric store, bypassing ingest, so they are never refused or counted.
pub struct SelfMetrics<S> {
    store: S,
    counts: Arc<IngestCounts>,
    gate: DiskGate,
    start_unix_nano: u64,
}

impl<S> SelfMetrics<S> {
    /// `start_unix_nano` is the process start, used as the start time of every cumulative sum.
    pub fn new(store: S, counts: Arc<IngestCounts>, gate: DiskGate, start_unix_nano: u64) -> Self {
        Self {
            store,
            counts,
            gate,
            start_unix_nano,
        }
    }
}

impl<S: MetricStore> SelfMetrics<S> {
    /// Appends the current counts. Writes nothing while the disk gate is full; the cumulative
    /// values catch up on the next flush.
    pub async fn flush(&self, now_unix_nano: u64) -> Result<(), Error> {
        if self.gate.is_full() {
            return Ok(());
        }
        self.store
            .append(self.counts.points(self.start_unix_nano, now_unix_nano))
            .await
    }
}

/// The value of the point named `name` with label `reason`, if present.
#[cfg(test)]
pub(crate) fn count_of(points: &[Point], name: &str, reason: &str) -> Option<i64> {
    points
        .iter()
        .find(|p| {
            &*p.name == name
                && p.attributes
                    .iter()
                    .any(|a| a.key == "reason" && a.value == Some(AnyValue::String(reason.into())))
        })
        .and_then(|p| match p.value {
            PointValue::Sum {
                value: Number::Int(v),
                ..
            } => Some(v),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::task::{Context, Poll, Waker};

    use super::*;
    use crate::{MetricName, MetricQuery, MetricResult, QueryError};

    #[derive(Default)]
    struct Recorder(Mutex<Vec<Point>>);

    #[derive(Default)]
    struct Failing(Mutex<usize>);

    macro_rules! unused_reads {
        () => {
            fn aggregate(
                &self,
                _: MetricQuery,
            ) -> impl Future<Output = Result<MetricResult, QueryError>> + Send {
                std::future::ready(Err(QueryError::StorageUnavailable))
            }

            fn names(
                &self,
                _: u64,
                _: u64,
                _: usize,
            ) -> impl Future<Output = Result<Vec<MetricName>, QueryError>> + Send {
                std::future::ready(Err(QueryError::StorageUnavailable))
            }
        };
    }

    impl MetricStore for Recorder {
        fn append(&self, points: Vec<Point>) -> impl Future<Output = Result<(), Error>> + Send {
            self.0.lock().unwrap().extend(points);
            std::future::ready(Ok(()))
        }
        unused_reads!();
    }

    impl MetricStore for Failing {
        fn append(&self, _: Vec<Point>) -> impl Future<Output = Result<(), Error>> + Send {
            *self.0.lock().unwrap() += 1;
            std::future::ready(Err(Error::StorageUnavailable))
        }
        unused_reads!();
    }

    fn poll_ready<T>(future: impl Future<Output = T>) -> T {
        let mut future = std::pin::pin!(future);
        let Poll::Ready(result) = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("future did not finish in one poll");
        };
        result
    }

    fn assert_all_zero(points: &[Point]) {
        for (name, reasons) in [
            (REFUSED_NAME, &REFUSED_REASONS[..]),
            (SET_ASIDE_NAME, &SET_ASIDE_REASONS[..]),
        ] {
            for reason in reasons {
                assert_eq!(count_of(points, name, reason), Some(0), "{reason}");
            }
        }
    }

    #[test]
    fn fresh_counts_flush_every_refused_reason_at_zero() {
        let counts = Arc::new(IngestCounts::default());
        let metrics = SelfMetrics::new(Recorder::default(), counts, DiskGate::open(), 10);
        poll_ready(metrics.flush(20)).unwrap();
        let points = metrics.store.0.lock().unwrap();
        assert_eq!(
            points.len(),
            REFUSED_REASONS.len() + SET_ASIDE_REASONS.len()
        );
        assert_all_zero(&points);
        for point in points.iter() {
            let unit = if &*point.name == REFUSED_NAME {
                REFUSED_UNIT
            } else {
                SET_ASIDE_UNIT
            };
            assert_eq!(&*point.unit, unit);
            assert_eq!(point.start_time_unix_nano, 10);
            assert_eq!(point.time_unix_nano, 20);
            assert_eq!(
                *point.resource_attributes,
                [text("service.name", "tinyobserve")]
            );
            assert_eq!(
                point.value,
                PointValue::Sum {
                    value: Number::Int(0),
                    monotonic: true,
                    temporality: Temporality::Cumulative,
                }
            );
        }
    }

    #[test]
    fn flushing_never_counts_its_own_points() {
        let counts = Arc::new(IngestCounts::default());
        let recorder = SelfMetrics::new(
            Recorder::default(),
            Arc::clone(&counts),
            DiskGate::open(),
            0,
        );
        poll_ready(recorder.flush(1)).unwrap();
        poll_ready(recorder.flush(2)).unwrap();
        let failing =
            SelfMetrics::new(Failing::default(), Arc::clone(&counts), DiskGate::open(), 0);
        assert!(poll_ready(failing.flush(3)).is_err());
        assert_eq!(*failing.store.0.lock().unwrap(), 1);
        assert_all_zero(&counts.points(0, 4));
    }

    #[test]
    fn closed_gate_skips_the_flush() {
        let metrics = SelfMetrics::new(Recorder::default(), Arc::default(), DiskGate::default(), 0);
        poll_ready(metrics.flush(1)).unwrap();
        assert!(metrics.store.0.lock().unwrap().is_empty());
    }
}
