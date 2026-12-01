use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::{Error, PartitionStore, QueryError};

/// Usage of the disk that holds the data, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskUsage {
    /// Bytes in use.
    pub used_bytes: u64,
    /// Bytes an unprivileged writer can still use.
    pub available_bytes: u64,
}

impl DiskUsage {
    /// Exactly at the cap is not above. An empty total counts as above, so the gate fails closed.
    fn above(&self, cap_percent: u8) -> bool {
        let total = u128::from(self.used_bytes) + u128::from(self.available_bytes);
        total == 0 || u128::from(self.used_bytes) * 100 > u128::from(cap_percent) * total
    }

    /// The fraction `above` compares, as a percent. `None` when the total is empty.
    fn used_percent(&self) -> Option<f64> {
        let total = u128::from(self.used_bytes) + u128::from(self.available_bytes);
        (total != 0).then(|| (u128::from(self.used_bytes) * 100) as f64 / total as f64)
    }
}

/// Measures the disk that holds the stored telemetry.
pub trait DiskSpace: Send + Sync {
    /// Current usage; errors when it cannot be measured.
    fn usage(&self) -> impl Future<Output = Result<DiskUsage, Error>> + Send;
}

/// Bytes of stored telemetry per signal, in `Signal::ALL` order, sidecar files included.
pub trait StoredSize: Send + Sync {
    /// Current sizes; errors when they cannot be measured.
    fn stored_bytes(&self) -> impl Future<Output = Result<[u64; 3], QueryError>> + Send;
}

/// Tells ingest whether the disk is full. Starts closed until a measurement is under the cap.
#[derive(Clone, Debug)]
pub struct DiskGate(Arc<Gate>);

/// `used_percent` holds `f64::to_bits`, or `NO_PERCENT` before a successful measurement.
#[derive(Debug)]
struct Gate {
    full: AtomicBool,
    used_percent: AtomicU64,
}

const NO_PERCENT: u64 = u64::MAX;

impl Default for DiskGate {
    fn default() -> Self {
        Self(Arc::new(Gate {
            full: AtomicBool::new(true),
            used_percent: AtomicU64::new(NO_PERCENT),
        }))
    }
}

impl DiskGate {
    /// A gate that starts open, so tests need no measurement first.
    #[cfg(test)]
    #[must_use]
    pub fn open() -> Self {
        Self(Arc::new(Gate {
            full: AtomicBool::new(false),
            used_percent: AtomicU64::new(NO_PERCENT),
        }))
    }

    /// Whether ingest must refuse writes. `true` until a measurement is under the cap.
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.0.full.load(Ordering::SeqCst)
    }

    pub(crate) fn set_full(&self, full: bool) {
        self.0.full.store(full, Ordering::SeqCst);
    }

    /// Used percent of the last successful measurement; `None` before one or after a failure.
    #[must_use]
    pub fn used_percent(&self) -> Option<f64> {
        let bits = self.0.used_percent.load(Ordering::SeqCst);
        (bits != NO_PERCENT).then(|| f64::from_bits(bits))
    }

    pub(crate) fn set_used_percent(&self, percent: Option<f64>) {
        let bits = percent.map_or(NO_PERCENT, f64::to_bits);
        self.0.used_percent.store(bits, Ordering::SeqCst);
    }
}

/// Keeps disk usage under a cap by dropping the oldest days, and drives the `DiskGate`.
pub struct DiskCap<S, D> {
    store: S,
    space: D,
    cap_percent: u8,
    gate: DiskGate,
}

impl<S: PartitionStore, D: DiskSpace> DiskCap<S, D> {
    /// `cap_percent` is the share of used bytes over total bytes above which days are dropped.
    pub fn new(store: S, space: D, cap_percent: u8) -> Self {
        Self {
            store,
            space,
            cap_percent,
            gate: DiskGate::default(),
        }
    }

    /// Handle on the gate that `enforce` closes and opens.
    pub fn gate(&self) -> DiskGate {
        self.gate.clone()
    }

    async fn measure(&self) -> Result<DiskUsage, Error> {
        let usage = self.space.usage().await;
        self.gate
            .set_used_percent(usage.as_ref().ok().and_then(DiskUsage::used_percent));
        usage
    }

    /// Deletes the oldest days until usage is at or under the cap. The gate closes before the
    /// first deletion and opens only after a measurement at or under the cap.
    pub async fn enforce(&self, now_unix_nano: u64) -> Result<(), Error> {
        if !self.measure().await?.above(self.cap_percent) {
            self.gate.set_full(false);
            return Ok(());
        }
        self.gate.set_full(true);
        while self.store.drop_oldest_day(now_unix_nano).await? {
            if !self.measure().await?.above(self.cap_percent) {
                self.gate.set_full(false);
                return Ok(());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::task::{Context, Poll, Waker};

    use super::*;
    use crate::Signal;

    fn usage(used: u64, available: u64) -> Result<DiskUsage, Error> {
        Ok(DiskUsage {
            used_bytes: used,
            available_bytes: available,
        })
    }

    fn above(used: u64, available: u64, cap: u8) -> bool {
        DiskUsage {
            used_bytes: used,
            available_bytes: available,
        }
        .above(cap)
    }

    const OVER: (u64, u64) = (90, 10);
    const UNDER: (u64, u64) = (50, 50);

    struct Space(Mutex<VecDeque<Result<DiskUsage, Error>>>);

    impl DiskSpace for Space {
        fn usage(&self) -> impl Future<Output = Result<DiskUsage, Error>> + Send {
            std::future::ready(
                self.0
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected usage"),
            )
        }
    }

    #[derive(Default)]
    struct Store {
        drops: Mutex<VecDeque<Result<bool, Error>>>,
        calls: Mutex<usize>,
        gate: Mutex<Option<DiskGate>>,
    }

    impl PartitionStore for Store {
        fn drop_partitions_before(
            &self,
            _signal: Signal,
            _cutoff_unix_nano: u64,
            _now_unix_nano: u64,
        ) -> impl Future<Output = Result<(), Error>> + Send {
            std::future::ready(Ok(()))
        }

        fn drop_oldest_day(
            &self,
            _now_unix_nano: u64,
        ) -> impl Future<Output = Result<bool, Error>> + Send {
            *self.calls.lock().unwrap() += 1;
            let gate = self.gate.lock().unwrap();
            assert!(
                gate.as_ref().unwrap().is_full(),
                "gate open during deletion"
            );
            std::future::ready(
                self.drops
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected drop"),
            )
        }
    }

    fn cap(
        measures: Vec<Result<DiskUsage, Error>>,
        drops: Vec<Result<bool, Error>>,
    ) -> DiskCap<Store, Space> {
        let store = Store {
            drops: Mutex::new(drops.into()),
            ..Store::default()
        };
        let cap = DiskCap::new(store, Space(Mutex::new(measures.into())), 80);
        *cap.store.gate.lock().unwrap() = Some(cap.gate());
        cap
    }

    fn enforce(cap: &DiskCap<Store, Space>) -> Result<(), Error> {
        let mut future = std::pin::pin!(cap.enforce(0));
        let Poll::Ready(result) = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("enforce did not finish in one poll");
        };
        result
    }

    fn calls(cap: &DiskCap<Store, Space>) -> usize {
        *cap.store.calls.lock().unwrap()
    }

    #[test]
    fn gate_starts_closed() {
        assert!(DiskGate::default().is_full());
        assert!(!DiskGate::open().is_full());
        assert!(cap(vec![], vec![]).gate().is_full());
    }

    #[test]
    fn under_cap_opens_the_gate_and_drops_nothing() {
        let cap = cap(vec![usage(UNDER.0, UNDER.1)], vec![]);
        enforce(&cap).unwrap();
        assert!(!cap.gate().is_full());
        assert_eq!(calls(&cap), 0);
    }

    #[test]
    fn exactly_at_the_cap_is_not_above() {
        assert!(!above(80, 20, 80));
        assert!(above(81, 19, 80));
        let cap = cap(vec![usage(80, 20)], vec![]);
        enforce(&cap).unwrap();
        assert!(!cap.gate().is_full());
        assert_eq!(calls(&cap), 0);
    }

    #[test]
    fn above_then_under_after_one_drop() {
        let cap = cap(
            vec![usage(OVER.0, OVER.1), usage(UNDER.0, UNDER.1)],
            vec![Ok(true)],
        );
        enforce(&cap).unwrap();
        assert_eq!(calls(&cap), 1);
        assert!(!cap.gate().is_full());
    }

    #[test]
    fn keeps_dropping_while_above() {
        let cap = cap(
            vec![usage(90, 10), usage(85, 15), usage(50, 50)],
            vec![Ok(true), Ok(true)],
        );
        enforce(&cap).unwrap();
        assert_eq!(calls(&cap), 2);
        assert!(!cap.gate().is_full());
    }

    #[test]
    fn above_with_nothing_left_keeps_the_gate_closed() {
        let cap = cap(vec![usage(OVER.0, OVER.1)], vec![Ok(false)]);
        enforce(&cap).unwrap();
        assert!(cap.gate().is_full());
    }

    #[test]
    fn later_pass_under_cap_resumes() {
        let cap = cap(
            vec![usage(OVER.0, OVER.1), usage(UNDER.0, UNDER.1)],
            vec![Ok(false)],
        );
        enforce(&cap).unwrap();
        assert!(cap.gate().is_full());
        enforce(&cap).unwrap();
        assert!(!cap.gate().is_full());
    }

    #[test]
    fn usage_error_at_bootstrap_leaves_the_gate_closed() {
        let cap = cap(vec![Err(Error::StorageUnavailable)], vec![]);
        assert!(enforce(&cap).is_err());
        assert!(cap.gate().is_full());
    }

    #[test]
    fn usage_error_while_open_leaves_it_open() {
        let cap = cap(
            vec![usage(UNDER.0, UNDER.1), Err(Error::StorageUnavailable)],
            vec![],
        );
        enforce(&cap).unwrap();
        assert!(enforce(&cap).is_err());
        assert!(!cap.gate().is_full());
    }

    #[test]
    fn usage_error_after_a_drop_keeps_the_gate_closed() {
        let cap = cap(
            vec![usage(OVER.0, OVER.1), Err(Error::StorageUnavailable)],
            vec![Ok(true)],
        );
        assert!(enforce(&cap).is_err());
        assert!(cap.gate().is_full());
    }

    #[test]
    fn drop_error_closes_the_gate_and_is_returned() {
        let cap = cap(
            vec![usage(UNDER.0, UNDER.1), usage(OVER.0, OVER.1)],
            vec![Err(Error::WriteFailed("boom".into()))],
        );
        enforce(&cap).unwrap();
        assert!(!cap.gate().is_full());
        assert!(matches!(enforce(&cap), Err(Error::WriteFailed(_))));
        assert!(cap.gate().is_full());
    }

    #[test]
    fn zero_total_counts_as_above() {
        assert!(above(0, 0, 80));
        let cap = cap(vec![usage(0, 0)], vec![Ok(false)]);
        enforce(&cap).unwrap();
        assert!(cap.gate().is_full());
    }

    #[test]
    fn used_percent_is_the_fraction_above_compares() {
        let percent = |used, available| {
            DiskUsage {
                used_bytes: used,
                available_bytes: available,
            }
            .used_percent()
        };
        assert_eq!(percent(80, 20), Some(80.0));
        assert_eq!(percent(0, 0), None);
        assert!(percent(81, 19).unwrap() > 80.0 && above(81, 19, 80));
    }

    #[test]
    fn used_percent_is_none_before_a_measurement() {
        assert_eq!(cap(vec![], vec![]).gate().used_percent(), None);
        assert_eq!(DiskGate::open().used_percent(), None);
    }

    #[test]
    fn used_percent_follows_every_measurement_in_a_pass() {
        let cap = cap(
            vec![usage(90, 10), usage(85, 15), usage(50, 50)],
            vec![Ok(true), Ok(true)],
        );
        enforce(&cap).unwrap();
        assert_eq!(cap.gate().used_percent(), Some(50.0));
    }

    #[test]
    fn failed_measurement_after_a_deletion_leaves_no_percent() {
        let cap = cap(
            vec![usage(OVER.0, OVER.1), Err(Error::StorageUnavailable)],
            vec![Ok(true)],
        );
        assert!(enforce(&cap).is_err());
        assert_eq!(cap.gate().used_percent(), None);
        assert!(cap.gate().is_full());
    }

    #[test]
    fn failed_measurement_clears_the_percent_but_not_the_gate() {
        let cap = cap(
            vec![usage(UNDER.0, UNDER.1), Err(Error::StorageUnavailable)],
            vec![],
        );
        enforce(&cap).unwrap();
        assert_eq!(cap.gate().used_percent(), Some(50.0));
        assert!(enforce(&cap).is_err());
        assert_eq!(cap.gate().used_percent(), None);
        assert!(!cap.gate().is_full());
    }

    #[test]
    fn huge_values_do_not_overflow() {
        assert!(above(u64::MAX, 1, 99));
    }
}
