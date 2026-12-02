//! Latest accepted subscription observations for the GUI-owned integration.
use crate::tcp_client::Measurement;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct CurrentMeasurement {
    pub measurement: Arc<Measurement>,
    /// Local time of acceptance by the store, distinct from server completion.
    pub received_at: Instant,
    pub connection: u64,
    pub sequence: u64,
}

impl CurrentMeasurement {
    /// Time since local acceptance. This excludes any time spent in the queue.
    pub fn age(&self) -> Duration {
        self.age_at(Instant::now())
    }

    pub fn age_at(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.received_at)
    }
}

#[derive(Default)]
pub struct MeasurementStore {
    entries: BTreeMap<String, CurrentMeasurement>,
    last_sequence: u64,
}

impl MeasurementStore {
    pub fn get(&self, key: &str) -> Option<&CurrentMeasurement> {
        self.entries.get(key)
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &CurrentMeasurement)> {
        self.entries
            .iter()
            .map(|(key, entry)| (key.as_str(), entry))
    }

    pub fn remove(&mut self, key: &str) -> Option<CurrentMeasurement> {
        self.entries.remove(key)
    }

    /// Discard observations while preserving the store's sequence counter.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Integration checks the stream and subscription before accepting a reading.
    pub(crate) fn accept(
        &mut self,
        connection: u64,
        measurement: Arc<Measurement>,
    ) -> Result<(), &'static str> {
        let sequence = self
            .last_sequence
            .checked_add(1)
            .ok_or("Measurement sequence exhausted")?;
        self.entries.insert(
            measurement.key.clone(),
            CurrentMeasurement {
                measurement,
                received_at: Instant::now(),
                connection,
                sequence,
            },
        );
        self.last_sequence = sequence;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tcp_client::{Reading, ScalarValue};

    fn sample(key: &str, timestamp: u64, reading: Reading) -> Arc<Measurement> {
        Arc::new(Measurement {
            key: key.into(),
            completed_at_unix_ms: timestamp,
            reading,
        })
    }

    #[test]
    fn keeps_only_the_latest_exact_reading_for_each_key() {
        let mut store = MeasurementStore::default();
        assert_eq!(store.iter().len(), 0);
        assert!(store.get("Integer").is_none());
        for (key, value, unit, timestamp) in [
            (
                "Integer",
                ScalarValue::Integer(9_007_199_254_740_993),
                "Hz",
                1000,
            ),
            ("Float", ScalarValue::Float(22.5), "degC", 1001),
            ("Boolean", ScalarValue::Boolean(true), "", 1002),
        ] {
            let at_start = Instant::now();
            let reading = Reading::Value {
                value,
                unit: unit.into(),
            };
            let observation = sample(key, timestamp, reading.clone());
            store.accept(4, Arc::clone(&observation)).unwrap();
            let entry = store.get(key).unwrap();
            assert!(Arc::ptr_eq(&entry.measurement, &observation));
            assert_eq!(entry.connection, 4);
            assert_eq!(entry.measurement.reading, reading);
            assert_eq!(entry.measurement.completed_at_unix_ms, timestamp);
            assert!(entry.received_at >= at_start);
            assert!(entry.age() <= at_start.elapsed());
        }
        let failed = sample("Float", 1001, Reading::Error("read failed".into()));
        store.accept(4, failed.clone()).unwrap();
        assert_eq!(store.get("Float").unwrap().sequence, 4);
        assert_eq!(
            store.get("Float").unwrap().measurement.reading,
            failed.reading
        );
        let recovered = sample(
            "Float",
            500,
            Reading::Value {
                value: ScalarValue::Float(24.0),
                unit: "degC".into(),
            },
        );
        store.accept(4, recovered.clone()).unwrap();
        assert!(Arc::ptr_eq(
            &store.get("Float").unwrap().measurement,
            &recovered
        ));
        assert_eq!(store.get("Float").unwrap().sequence, 5);
        assert_eq!(store.get("Integer").unwrap().sequence, 1);
        assert_eq!(store.get("Boolean").unwrap().sequence, 3);

        assert_eq!(store.remove("Integer").unwrap().sequence, 1);
        assert!(store.get("Integer").is_none());
        assert_eq!(
            store.iter().map(|(key, _)| key).collect::<Vec<_>>(),
            ["Boolean", "Float"]
        );
        store.clear();
        assert_eq!(store.iter().len(), 0);
        store.accept(5, recovered).unwrap();
        assert_eq!(store.get("Float").unwrap().connection, 5);
        assert_eq!(store.get("Float").unwrap().sequence, 6);
    }

    #[test]
    fn sequence_exhaustion_rejects_further_acceptance_even_after_clear() {
        let mut store = MeasurementStore {
            last_sequence: u64::MAX - 1,
            ..Default::default()
        };
        let reading = sample("a", 0, Reading::Error("read failed".into()));
        store.accept(1, reading.clone()).unwrap();
        assert_eq!(store.get("a").unwrap().sequence, u64::MAX);
        assert!(store.accept(1, reading.clone()).is_err());
        assert_eq!(store.get("a").unwrap().sequence, u64::MAX);
        store.clear();
        assert!(store.accept(2, reading).is_err());
        assert_eq!(store.iter().len(), 0);
    }
}
