use std::{
    rc::Rc,
    time::{Duration, Instant},
};

use lab_plot::{
    integration::{ControlSender, SubscriptionPeriod},
    measurements::CurrentMeasurement,
    tcp_client::{Reading, ScalarValue},
};
use steel::RootedSteelVal;

pub(super) struct Latest {
    pub(super) key: String,
    pub(super) predicate: Rc<RootedSteelVal>,
    period: SubscriptionPeriod,
    max_age: Duration,
    pub(super) deadline: Instant,
    limit: Limit,
    pub(super) last_checked: Option<u64>,
    pub(super) outcome: Option<Outcome>,
}

pub(super) type Outcome = Result<(u64, ScalarValue), String>;

enum Limit {
    Timed,
    Immediate(Option<u64>),
}

pub(super) enum Observation {
    Pending,
    Error(String),
    Test { sequence: u64, value: ScalarValue },
}

impl Latest {
    pub(super) fn register(
        source: &ControlSender,
        key: String,
        predicate: RootedSteelVal,
        max_age: Duration,
        timeout: Duration,
    ) -> Result<Self, String> {
        let snapshot = source
            .measurement_snapshot(&key, None)
            .map_err(|error| format!("Waiting for {key:?}: {error}"))?;
        let now = Instant::now();
        let deadline = now
            .checked_add(timeout)
            .ok_or_else(|| format!("Waiting for {key:?}: timeout deadline overflow"))?;
        let limit = if timeout.is_zero() {
            Limit::Immediate(
                snapshot
                    .current
                    .filter(|m| now.saturating_duration_since(m.received_at) <= max_age)
                    .map(|m| m.sequence),
            )
        } else {
            Limit::Timed
        };
        Ok(Self {
            key,
            predicate: Rc::new(predicate),
            period: snapshot.period,
            max_age,
            deadline,
            limit,
            last_checked: None,
            outcome: None,
        })
    }

    fn error(&self, reason: &str) -> String {
        format!("Waiting for {:?}: {reason}", self.key)
    }

    fn current(
        &self,
        source: &ControlSender,
        now: Instant,
    ) -> Result<Option<CurrentMeasurement>, String> {
        let snapshot = source
            .measurement_snapshot(&self.key, Some(self.period))
            .map_err(|reason| self.error(&reason))?;
        // Take time after acquiring the snapshot, including time queued for the bridge.
        let now = now.max(Instant::now());
        if matches!(self.limit, Limit::Timed) && now >= self.deadline {
            return Err(self.error("timeout"));
        }
        Ok(snapshot.current.filter(|m| {
            now.saturating_duration_since(m.received_at) <= self.max_age
                && match self.limit {
                    Limit::Timed => true,
                    Limit::Immediate(sequence) => sequence == Some(m.sequence),
                }
        }))
    }

    pub(super) fn inspect(&self, source: &ControlSender, now: Instant) -> Observation {
        match self.current(source, now) {
            Err(error) => Observation::Error(error),
            Ok(Some(m)) if self.last_checked != Some(m.sequence) => match &m.measurement.reading {
                Reading::Value { value, .. } => Observation::Test {
                    sequence: m.sequence,
                    value: *value,
                },
                Reading::Error(error) => {
                    Observation::Error(self.error(&format!("read error: {error}")))
                }
            },
            Ok(_) if matches!(self.limit, Limit::Immediate(_)) => {
                Observation::Error(self.error("timeout"))
            }
            Ok(_) => Observation::Pending,
        }
    }

    pub(super) fn confirm(
        &self,
        source: &ControlSender,
        sequence: u64,
        value: ScalarValue,
        result: Result<bool, String>,
        now: Instant,
    ) -> Option<Outcome> {
        let current = match self.current(source, now) {
            Err(error) => return Some(Err(error)),
            Ok(current) => current,
        };
        match result {
            Err(error) => Some(Err(self.error(&error))),
            Ok(true) if current.is_some_and(|m| m.sequence == sequence) => {
                Some(Ok((sequence, value)))
            }
            Ok(_) if matches!(self.limit, Limit::Immediate(_)) => Some(Err(self.error("timeout"))),
            Ok(_) => None,
        }
    }
}
