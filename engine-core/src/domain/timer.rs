use serde::{Deserialize, Serialize};
use std::time::Duration;

/// UTC-Zeitpunkt mit dem bisherigen RFC-3339-Format der Engine.
/// Sekundenbruchteile werden mit 0, 3, 6 oder 9 Stellen gespeichert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorkflowTimestamp(jiff::Timestamp);

impl WorkflowTimestamp {
    pub fn now() -> Self {
        Self(jiff::Timestamp::now())
    }

    pub fn from_timestamp(seconds: i64, nanos: u32) -> Option<Self> {
        if nanos >= 1_000_000_000 {
            return None;
        }
        jiff::Timestamp::new(seconds, nanos as i32).ok().map(Self)
    }

    pub fn checked_add(self, duration: Duration) -> Option<Self> {
        self.0.checked_add(duration).ok().map(Self)
    }

    pub fn to_rfc3339(self) -> String {
        format!("{}+00:00", self.to_string().trim_end_matches('Z'))
    }

    pub fn to_rfc3339_millis(self) -> String {
        format!("{:.3}", self.0)
    }
}

impl std::fmt::Display for WorkflowTimestamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let nanos = self.0.subsec_nanosecond();
        let precision = if nanos == 0 {
            0
        } else if nanos % 1_000_000 == 0 {
            3
        } else if nanos % 1_000 == 0 {
            6
        } else {
            9
        };
        write!(f, "{:.*}", precision, self.0)
    }
}

impl std::str::FromStr for WorkflowTimestamp {
    type Err = &'static str;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        // Jiff würde Schaltsekunden still auf Sekunde 59 abbilden.
        // Für gespeicherte Fristen ist eine explizite Ablehnung sicherer.
        let invalid = "Ungültiger RFC-3339-Zeitpunkt";
        if raw.get(4..5) != Some("-")
            || raw.get(17..19) == Some("60")
            || !matches!(raw.as_bytes().get(10), Some(b'T' | b't' | b' '))
            || raw.get(13..14) != Some(":")
            || raw.get(16..17) != Some(":")
            || raw.contains('[')
        {
            return Err(invalid);
        }
        raw.parse().map(Self).map_err(|_| invalid)
    }
}

impl Serialize for WorkflowTimestamp {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for WorkflowTimestamp {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = std::borrow::Cow::<'de, str>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

impl std::ops::Sub for WorkflowTimestamp {
    type Output = jiff::SignedDuration;

    fn sub(self, rhs: Self) -> Self::Output {
        self.0 - rhs.0
    }
}

impl std::ops::Add<jiff::SignedDuration> for WorkflowTimestamp {
    type Output = Self;

    fn add(self, rhs: jiff::SignedDuration) -> Self {
        Self(self.0 + rhs)
    }
}

impl std::ops::Sub<jiff::SignedDuration> for WorkflowTimestamp {
    type Output = Self;

    fn sub(self, rhs: jiff::SignedDuration) -> Self {
        Self(self.0 - rhs)
    }
}

/// Represents a BPMN 2.0 timer definition.
///
/// Supports all three BPMN timer types:
/// - `timeDuration` → Duration variant
/// - `timeDate` → AbsoluteDate variant  
/// - `timeCycle` → CronCycle or RepeatingInterval variant
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TimerDefinition {
    /// ISO 8601 Duration (e.g. PT30S, P1DT2H, P1M).
    /// Converted to std::time::Duration at parse time.
    Duration(Duration),

    /// ISO 8601 absolute date-time (e.g. 2026-04-06T14:30:00Z).
    AbsoluteDate(WorkflowTimestamp),

    /// Cron expression for recurring execution (e.g. "0 9 * * MON-FRI").
    CronCycle {
        expression: String,
        /// Optional maximum number of repetitions (None = infinite).
        max_repetitions: Option<u32>,
    },

    /// ISO 8601 repeating interval (e.g. R3/PT10M = repeat 3x every 10min).
    RepeatingInterval {
        /// Number of repetitions (None = infinite for R/...).
        repetitions: Option<u32>,
        /// Interval duration per cycle.
        interval: Duration,
    },
}

impl TimerDefinition {
    /// Calculates the next expiry DateTime from `now`.
    ///
    /// - Duration: now + duration
    /// - AbsoluteDate: the fixed date itself
    /// - CronCycle: next occurrence from cron schedule
    /// - RepeatingInterval: now + interval
    pub fn next_expiry(&self, now: WorkflowTimestamp) -> Option<WorkflowTimestamp> {
        match self {
            TimerDefinition::Duration(dur) => now.checked_add(*dur),
            TimerDefinition::AbsoluteDate(dt) => {
                if *dt > now {
                    Some(*dt)
                } else {
                    None
                }
            }
            TimerDefinition::CronCycle { expression, .. } => {
                // Uses croner for next occurrence
                let cron = expression.parse::<croner::Cron>().ok()?;
                let utc = now.0.to_zoned_datetime(jiff::tz::TimeZone::UTC);
                cron.find_next_occurrence(&utc, false)
                    .ok()
                    .map(|next| WorkflowTimestamp(next.timestamp()))
            }
            TimerDefinition::RepeatingInterval { interval, .. } => now.checked_add(*interval),
        }
    }

    /// Returns true if this timer can fire more than once.
    pub fn is_recurring(&self) -> bool {
        matches!(
            self,
            TimerDefinition::CronCycle { .. } | TimerDefinition::RepeatingInterval { .. }
        )
    }

    /// Remaining repetitions when this timer is first scheduled (`None` = infinite / not repeating).
    pub fn initial_remaining_repetitions(&self) -> Option<u32> {
        match self {
            TimerDefinition::RepeatingInterval { repetitions, .. } => *repetitions,
            TimerDefinition::CronCycle {
                max_repetitions, ..
            } => *max_repetitions,
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_preserves_utc_precision_and_negative_epoch() {
        for text in [
            "2024-02-29T00:00:00Z",
            "1969-12-31T23:59:59.120Z",
            "2024-02-29T12:00:00.123400Z",
            "2024-02-29T12:00:00.123456780Z",
        ] {
            let time = text.parse::<WorkflowTimestamp>().unwrap();
            assert_eq!(serde_json::to_value(time).unwrap(), text);
        }
        let epoch = WorkflowTimestamp::from_timestamp(0, 0).unwrap();
        let past = WorkflowTimestamp::from_timestamp(-1, 120_000_000).unwrap();
        assert_eq!(past.to_string(), "1969-12-31T23:59:59.120Z");
        assert_eq!(past - epoch, jiff::SignedDuration::from_millis(-880));
        assert_eq!(epoch.to_rfc3339_millis(), "1970-01-01T00:00:00.000Z");
        assert_eq!(epoch.checked_add(Duration::MAX), None);
        assert!(WorkflowTimestamp::from_timestamp(i64::MAX, 0).is_none());
    }

    #[test]
    fn cron_uses_next_utc_occurrence_across_leap_day() {
        let timer = TimerDefinition::CronCycle {
            expression: "0 0 * * *".into(),
            max_repetitions: None,
        };
        let now = "2024-02-29T02:00:00+02:00"
            .parse::<WorkflowTimestamp>()
            .unwrap();
        assert_eq!(now.to_string(), "2024-02-29T00:00:00Z");
        assert_eq!(
            timer.next_expiry(now).unwrap().to_string(),
            "2024-03-01T00:00:00Z"
        );
        for invalid in [
            "2023-02-29T00:00:00Z",
            "2024-02-29T00:00:00",
            "2016-12-31T23:59:60Z",
            "+10000-01-01T00:00:00Z",
        ] {
            assert!(invalid.parse::<WorkflowTimestamp>().is_err(), "{invalid}");
        }
    }

    #[test]
    fn next_expiry_duration_adds_to_now() {
        let now = WorkflowTimestamp::now();
        let td = TimerDefinition::Duration(Duration::from_secs(60));
        let expiry = td.next_expiry(now).unwrap();
        // Must be now + 60s, not now - 60s (catches replace + with -)
        assert!(expiry > now);
        assert!((expiry - now).as_secs() == 60);
    }

    #[test]
    fn next_expiry_absolute_date_future_returns_some() {
        let now = WorkflowTimestamp::now();
        let future = now + crate::SignedDuration::from_hours(1);
        let td = TimerDefinition::AbsoluteDate(future);
        assert_eq!(td.next_expiry(now), Some(future));
    }

    #[test]
    fn next_expiry_absolute_date_past_returns_none() {
        let now = WorkflowTimestamp::now();
        let past = now - crate::SignedDuration::from_hours(1);
        let td = TimerDefinition::AbsoluteDate(past);
        // Past dates must return None (catches replace > with <, >=, ==)
        assert_eq!(td.next_expiry(now), None);
    }

    #[test]
    fn next_expiry_absolute_date_exact_now_returns_none() {
        let now = "2026-01-01T00:00:00Z".parse::<WorkflowTimestamp>().unwrap();
        let td = TimerDefinition::AbsoluteDate(now);
        // dt == now → *dt > now is false → None (catches > with >=)
        assert_eq!(td.next_expiry(now), None);
    }

    #[test]
    fn next_expiry_repeating_interval() {
        let now = WorkflowTimestamp::now();
        let td = TimerDefinition::RepeatingInterval {
            repetitions: Some(3),
            interval: Duration::from_secs(300),
        };
        let expiry = td.next_expiry(now).unwrap();
        assert!(expiry > now);
        assert!((expiry - now).as_secs() == 300);
    }

    #[test]
    fn is_recurring_duration_false() {
        let td = TimerDefinition::Duration(Duration::from_secs(10));
        assert!(!td.is_recurring());
    }

    #[test]
    fn is_recurring_absolute_false() {
        let td = TimerDefinition::AbsoluteDate(WorkflowTimestamp::now());
        assert!(!td.is_recurring());
    }

    #[test]
    fn is_recurring_cron_true() {
        let td = TimerDefinition::CronCycle {
            expression: "0 9 * * *".into(),
            max_repetitions: None,
        };
        // Catches: replace is_recurring -> bool with false
        assert!(td.is_recurring());
    }

    #[test]
    fn is_recurring_repeating_interval_true() {
        let td = TimerDefinition::RepeatingInterval {
            repetitions: Some(5),
            interval: Duration::from_secs(60),
        };
        assert!(td.is_recurring());
    }

    #[test]
    fn initial_remaining_repeating_interval_some() {
        let td = TimerDefinition::RepeatingInterval {
            repetitions: Some(3),
            interval: Duration::from_secs(1),
        };
        assert_eq!(td.initial_remaining_repetitions(), Some(3));
    }

    #[test]
    fn initial_remaining_repeating_interval_infinite() {
        let td = TimerDefinition::RepeatingInterval {
            repetitions: None,
            interval: Duration::from_secs(1),
        };
        assert_eq!(td.initial_remaining_repetitions(), None);
    }

    #[test]
    fn initial_remaining_cron_max() {
        let td = TimerDefinition::CronCycle {
            expression: "0 9 * * *".into(),
            max_repetitions: Some(5),
        };
        assert_eq!(td.initial_remaining_repetitions(), Some(5));
    }

    #[test]
    fn initial_remaining_cron_infinite() {
        let td = TimerDefinition::CronCycle {
            expression: "0 9 * * *".into(),
            max_repetitions: None,
        };
        assert_eq!(td.initial_remaining_repetitions(), None);
    }

    #[test]
    fn initial_remaining_duration_none() {
        let td = TimerDefinition::Duration(Duration::from_secs(10));
        assert_eq!(td.initial_remaining_repetitions(), None);
    }

    #[test]
    fn initial_remaining_absolute_date_none() {
        let td = TimerDefinition::AbsoluteDate(WorkflowTimestamp::now());
        assert_eq!(td.initial_remaining_repetitions(), None);
    }
}
