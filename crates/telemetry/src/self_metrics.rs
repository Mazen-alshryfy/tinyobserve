use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{
    AnyValue, DiskGate, Error, KeyValue, MetricStore, Number, Point, PointValue, Signal,
    StoredSize, Temporality,
};

const SERVICE: &str = "tinyobserve";
const REFUSED_NAME: &str = "tinyobserve.ingest.refused";
const REFUSED_UNIT: &str = "{batch}";
const REFUSED_REASONS: [&str; 3] = ["disk_full", "storage_unavailable", "write_failed"];

const SET_ASIDE_NAME: &str = "tinyobserve.ingest.set_aside";
const SET_ASIDE_UNIT: &str = "{record}";
const SET_ASIDE_REASONS: [&str; 3] = ["unsupported_point_kind", "invalid_span_id", "out_of_window"];

const DISK_NAME: &str = "tinyobserve.disk.used";
const DISK_UNIT: &str = "%";

const SIZE_NAME: &str = "tinyobserve.storage.size";
const SIZE_UNIT: &str = "By";

/// Why a record was set aside; the discriminant indexes `SET_ASIDE_REASONS`.
#[derive(Debug, Clone, Copy)]
pub(crate) enum SetAside {
    UnsupportedPointKind,
    InvalidSpanId,
    OutOfWindow,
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

fn resource() -> Arc<[KeyValue]> {
    Arc::from(vec![text("service.name", SERVICE)])
}

fn gauge(
    name: &str,
    unit: &str,
    attributes: Vec<KeyValue>,
    value: Number,
    now_unix_nano: u64,
) -> Point {
    Point {
        name: name.into(),
        unit: unit.into(),
        resource_attributes: resource(),
        attributes,
        start_time_unix_nano: 0,
        time_unix_nano: now_unix_nano,
        flags: 0,
        value: PointValue::Gauge(value),
    }
}

fn disk_point(percent: f64, now_unix_nano: u64) -> Point {
    gauge(
        DISK_NAME,
        DISK_UNIT,
        Vec::new(),
        Number::Double(percent),
        now_unix_nano,
    )
}

/// One gauge per signal, in `Signal::ALL` order.
fn size_points(bytes: [u64; 3], now_unix_nano: u64) -> Vec<Point> {
    Signal::ALL
        .into_iter()
        .zip(bytes)
        .map(|(signal, bytes)| {
            gauge(
                SIZE_NAME,
                SIZE_UNIT,
                vec![text("signal", signal.as_str())],
                Number::Int(i64::try_from(bytes).unwrap_or(i64::MAX)),
                now_unix_nano,
            )
        })
        .collect()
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
    let resource = resource();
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

impl<S: MetricStore + StoredSize> SelfMetrics<S> {
    /// Appends the current counts, the last measured disk use and the stored size per signal.
    /// Writes nothing while the disk gate is full; the cumulative values catch up on the next
    /// flush. A missing measurement or a failed size read leaves out only its own points.
    pub async fn flush(&self, now_unix_nano: u64) -> Result<(), Error> {
        if self.gate.is_full() {
            return Ok(());
        }
        let mut points = self.counts.points(self.start_unix_nano, now_unix_nano);
        points.extend(
            self.gate
                .used_percent()
                .map(|percent| disk_point(percent, now_unix_nano)),
        );
        if let Ok(bytes) = self.store.stored_bytes().await {
            points.extend(size_points(bytes, now_unix_nano));
        }
        // The cap may have closed the gate during the size read.
        if self.gate.is_full() {
            return Ok(());
        }
        self.store.append(points).await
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
    use crate::{MetricName, MetricQuery, MetricResult, MetricTags, QueryError};

    /// `sizes` is what the stored size port reports; `None` makes the read fail.
    #[derive(Default)]
    struct Recorder {
        points: Mutex<Vec<Point>>,
        sizes: Mutex<Option<[u64; 3]>>,
        size_reads: Mutex<usize>,
    }

    #[derive(Default)]
    struct Failing(Mutex<usize>);

    impl StoredSize for Recorder {
        fn stored_bytes(&self) -> impl Future<Output = Result<[u64; 3], QueryError>> + Send {
            *self.size_reads.lock().unwrap() += 1;
            std::future::ready((*self.sizes.lock().unwrap()).ok_or(QueryError::StorageUnavailable))
        }
    }

    impl StoredSize for Failing {
        fn stored_bytes(&self) -> impl Future<Output = Result<[u64; 3], QueryError>> + Send {
            std::future::ready(Ok([0; 3]))
        }
    }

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

            fn tags(
                &self,
                _: String,
                _: u64,
                _: u64,
            ) -> impl Future<Output = Result<MetricTags, QueryError>> + Send {
                std::future::ready(Err(QueryError::StorageUnavailable))
            }
        };
    }

    impl MetricStore for Recorder {
        fn append(&self, points: Vec<Point>) -> impl Future<Output = Result<(), Error>> + Send {
            self.points.lock().unwrap().extend(points);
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
        let points = metrics.store.points.lock().unwrap();
        assert_eq!(
            points.len(),
            REFUSED_REASONS.len() + SET_ASIDE_REASONS.len()
        );
        assert!(
            points
                .iter()
                .all(|p| p.name.starts_with("tinyobserve.ingest."))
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
        assert!(metrics.store.points.lock().unwrap().is_empty());
        assert_eq!(*metrics.store.size_reads.lock().unwrap(), 0);
    }

    fn named<'a>(points: &'a [Point], name: &str) -> Vec<&'a Point> {
        points.iter().filter(|p| &*p.name == name).collect()
    }

    fn sized_metrics(sizes: Option<[u64; 3]>, percent: Option<f64>) -> SelfMetrics<Recorder> {
        let gate = DiskGate::open();
        gate.set_used_percent(percent);
        let store = Recorder::default();
        *store.sizes.lock().unwrap() = sizes;
        SelfMetrics::new(store, Arc::default(), gate, 10)
    }

    fn size_values(points: &[Point]) -> Vec<(String, PointValue)> {
        named(points, SIZE_NAME)
            .iter()
            .map(|p| {
                let Some(AnyValue::String(signal)) = p.attributes[0].value.clone() else {
                    panic!("missing signal label");
                };
                (signal, p.value.clone())
            })
            .collect()
    }

    fn expected_sizes(bytes: [i64; 3]) -> Vec<(String, PointValue)> {
        ["logs", "metrics", "traces"]
            .iter()
            .zip(bytes)
            .map(|(signal, bytes)| ((*signal).to_owned(), PointValue::Gauge(Number::Int(bytes))))
            .collect()
    }

    #[test]
    fn flush_writes_disk_percent_and_size_per_signal() {
        let metrics = sized_metrics(Some([10, 20, 30]), Some(42.5));
        poll_ready(metrics.flush(20)).unwrap();
        let points = metrics.store.points.lock().unwrap();

        let disk = named(&points, DISK_NAME);
        assert_eq!(disk.len(), 1);
        assert_eq!(disk[0].value, PointValue::Gauge(Number::Double(42.5)));
        assert_eq!(&*disk[0].unit, "%");
        assert!(disk[0].attributes.is_empty());

        let sizes = named(&points, SIZE_NAME);
        assert_eq!(sizes.len(), 3);
        assert_eq!(size_values(&points), expected_sizes([10, 20, 30]));
        for point in disk.iter().chain(&sizes) {
            assert_eq!(point.start_time_unix_nano, 0);
            assert_eq!(point.time_unix_nano, 20);
            assert_eq!(point.flags, 0);
            assert_eq!(
                *point.resource_attributes,
                [text("service.name", "tinyobserve")]
            );
        }
        assert!(sizes.iter().all(|p| &*p.unit == "By"));
    }

    #[test]
    fn next_flush_follows_new_sizes_and_percent() {
        let metrics = sized_metrics(Some([10, 20, 30]), Some(42.5));
        poll_ready(metrics.flush(20)).unwrap();
        metrics.store.points.lock().unwrap().clear();
        *metrics.store.sizes.lock().unwrap() = Some([50, 20, 0]);
        metrics.gate.set_used_percent(Some(61.0));
        poll_ready(metrics.flush(30)).unwrap();
        let points = metrics.store.points.lock().unwrap();
        assert_eq!(
            named(&points, DISK_NAME)[0].value,
            PointValue::Gauge(Number::Double(61.0))
        );
        assert_eq!(size_values(&points), expected_sizes([50, 20, 0]));
    }

    struct ClosingGate(DiskGate);

    impl StoredSize for ClosingGate {
        fn stored_bytes(&self) -> impl Future<Output = Result<[u64; 3], QueryError>> + Send {
            self.0.set_full(true);
            std::future::ready(Ok([1, 2, 3]))
        }
    }

    impl MetricStore for ClosingGate {
        fn append(&self, _: Vec<Point>) -> impl Future<Output = Result<(), Error>> + Send {
            panic!("appended after the gate closed");
            #[allow(unreachable_code)]
            std::future::ready(Ok(()))
        }
        unused_reads!();
    }

    #[test]
    fn gate_closed_during_the_size_read_skips_the_append() {
        let gate = DiskGate::open();
        let metrics = SelfMetrics::new(ClosingGate(gate.clone()), Arc::default(), gate, 0);
        poll_ready(metrics.flush(1)).unwrap();
    }

    #[test]
    fn no_measurement_writes_no_disk_point() {
        let metrics = sized_metrics(Some([1, 2, 3]), None);
        poll_ready(metrics.flush(20)).unwrap();
        let points = metrics.store.points.lock().unwrap();
        assert!(named(&points, DISK_NAME).is_empty());
        assert_eq!(named(&points, SIZE_NAME).len(), 3);
    }

    #[test]
    fn failed_size_read_keeps_the_other_points() {
        let metrics = sized_metrics(None, Some(42.5));
        poll_ready(metrics.flush(20)).unwrap();
        let points = metrics.store.points.lock().unwrap();
        assert!(named(&points, SIZE_NAME).is_empty());
        assert_eq!(named(&points, DISK_NAME).len(), 1);
        assert_eq!(
            points.len(),
            REFUSED_REASONS.len() + SET_ASIDE_REASONS.len() + 1
        );
    }
}
