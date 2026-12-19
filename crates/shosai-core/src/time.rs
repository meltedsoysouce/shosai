//! Injected current time (`Now`), RFC 3339 date/datetime validation, and duration specs.

use std::fmt;

use jiff::SignedDuration;
use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors related to timestamps, dates, and duration specifications.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TimeError {
    /// Invalid RFC 3339 datetime string.
    #[error("invalid RFC 3339 datetime {input:?}: {reason}")]
    InvalidDatetime {
        /// Original input string.
        input: String,
        /// Underlying parse error description.
        reason: String,
    },

    /// Invalid `YYYY-MM-DD` date string.
    #[error("invalid YYYY-MM-DD date {input:?}: {reason}")]
    InvalidDate {
        /// Original input string.
        input: String,
        /// Underlying parse error description.
        reason: String,
    },

    /// Invalid duration spec string (expected `<non-negative int><d|h|m|s>`).
    #[error("invalid duration {input:?}: expected <non-negative integer><d|h|m|s>")]
    InvalidDuration {
        /// Original input string.
        input: String,
    },

    /// Arithmetic overflow when computing duration or adding to timestamp.
    #[error("timestamp arithmetic overflow for duration {input:?}")]
    Overflow {
        /// Original duration string.
        input: String,
    },
}

/// Injected current time at UTC second precision.
///
/// Pure domain crates never read the system clock directly; callers construct `Now`
/// at the CLI boundary and pass it down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Now(Timestamp);

impl Now {
    /// Creates `Now` from a [`Timestamp`], truncating subsecond precision to whole seconds.
    #[must_use]
    pub fn from_timestamp(ts: Timestamp) -> Self {
        let secs = ts.as_second();
        // `Timestamp::from_second` cannot fail for an existing `Timestamp`'s second value.
        let truncated = Timestamp::from_second(secs).unwrap_or(ts);
        Self(truncated)
    }

    /// Parses an RFC 3339 timestamp with explicit offset (e.g. `Z` or `+09:00`)
    /// into UTC second precision.
    ///
    /// # Errors
    /// Returns [`TimeError::InvalidDatetime`] if `input` is not a valid RFC 3339 datetime.
    pub fn parse_rfc3339(input: &str) -> Result<Self, TimeError> {
        let ts = parse_rfc3339_timestamp(input)?;
        Ok(Self::from_timestamp(ts))
    }

    /// Returns the underlying UTC [`Timestamp`].
    #[must_use]
    pub const fn as_timestamp(self) -> Timestamp {
        self.0
    }

    /// Formats this timestamp as UTC RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`).
    #[must_use]
    pub fn format_rfc3339_utc(self) -> String {
        format_utc_seconds(self.0)
    }

    /// Formats the UTC calendar date as `YYYY-MM-DD`.
    #[must_use]
    pub fn format_utc_date(self) -> String {
        self.0.strftime("%Y-%m-%d").to_string()
    }

    /// Adds a [`DurationSpec`] to this timestamp.
    ///
    /// # Errors
    /// Returns [`TimeError::Overflow`] if the resulting timestamp exceeds `Timestamp` bounds.
    pub fn add_duration(self, duration: &DurationSpec) -> Result<Timestamp, TimeError> {
        let secs = i64::try_from(duration.as_seconds()).map_err(|_| TimeError::Overflow {
            input: duration.as_str().to_owned(),
        })?;
        self.0
            .checked_add(SignedDuration::from_secs(secs))
            .map_err(|_| TimeError::Overflow {
                input: duration.as_str().to_owned(),
            })
    }
}

/// Parses an RFC 3339 timestamp with timezone offset (`Z` or `±HH:MM`) and rejects bare dates.
///
/// # Errors
/// Returns [`TimeError::InvalidDatetime`] if `input` is not a valid RFC 3339 datetime with offset.
pub fn parse_rfc3339_timestamp(input: &str) -> Result<Timestamp, TimeError> {
    if !input.contains('T') && !input.contains('t') {
        return Err(TimeError::InvalidDatetime {
            input: input.to_owned(),
            reason: "missing time component (expected RFC 3339 with offset)".to_owned(),
        });
    }
    input
        .parse::<Timestamp>()
        .map_err(|err| TimeError::InvalidDatetime {
            input: input.to_owned(),
            reason: err.to_string(),
        })
}

/// Formats a [`Timestamp`] as UTC RFC 3339 with second precision (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn format_utc_seconds(ts: Timestamp) -> String {
    let secs = ts.as_second();
    let truncated = Timestamp::from_second(secs).unwrap_or(ts);
    truncated.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Parses a strict `YYYY-MM-DD` calendar date string.
///
/// # Errors
/// Returns [`TimeError::InvalidDate`] if `input` is not a valid 10-char `YYYY-MM-DD` real calendar date.
pub fn parse_strict_date(input: &str) -> Result<Date, TimeError> {
    let bytes = input.as_bytes();
    let looks_like_ymd = bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[8..10].iter().all(u8::is_ascii_digit);
    if !looks_like_ymd {
        return Err(TimeError::InvalidDate {
            input: input.to_owned(),
            reason: "expected strict YYYY-MM-DD format".to_owned(),
        });
    }
    input.parse::<Date>().map_err(|err| TimeError::InvalidDate {
        input: input.to_owned(),
        reason: err.to_string(),
    })
}

/// Freshness duration specification (`<non-negative integer><d|h|m|s>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DurationSpec {
    raw: String,
    seconds: u64,
}

impl DurationSpec {
    /// Parses a duration string such as `"30d"`, `"12h"`, `"15m"`, `"0s"`, or `"0d"`.
    ///
    /// # Errors
    /// Returns [`TimeError::InvalidDuration`] or [`TimeError::Overflow`] if invalid.
    pub fn parse(input: &str) -> Result<Self, TimeError> {
        if input.len() < 2 {
            return Err(TimeError::InvalidDuration {
                input: input.to_owned(),
            });
        }

        let (num_part, unit_part) = input.split_at(input.len() - 1);
        if num_part.is_empty() || !num_part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(TimeError::InvalidDuration {
                input: input.to_owned(),
            });
        }

        let multiplier: u64 = match unit_part {
            "d" => 86_400,
            "h" => 3_600,
            "m" => 60,
            "s" => 1,
            _ => {
                return Err(TimeError::InvalidDuration {
                    input: input.to_owned(),
                });
            }
        };

        let magnitude = num_part.parse::<u64>().map_err(|_| TimeError::Overflow {
            input: input.to_owned(),
        })?;
        let seconds = magnitude
            .checked_mul(multiplier)
            .ok_or_else(|| TimeError::Overflow {
                input: input.to_owned(),
            })?;

        Ok(Self {
            raw: input.to_owned(),
            seconds,
        })
    }

    /// Returns the original duration string (e.g. `"30d"`).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Returns the total duration in seconds.
    #[must_use]
    pub const fn as_seconds(&self) -> u64 {
        self.seconds
    }

    /// Internal constructor for statically verified built-in durations.
    #[must_use]
    pub(crate) fn from_known(raw: &'static str, seconds: u64) -> Self {
        Self {
            raw: raw.to_owned(),
            seconds,
        }
    }
}

impl fmt::Display for DurationSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl TryFrom<String> for DurationSpec {
    type Error = TimeError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<DurationSpec> for String {
    fn from(value: DurationSpec) -> Self {
        value.raw
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations() {
        assert_eq!(
            DurationSpec::parse("30d").unwrap().as_seconds(),
            30 * 86_400
        );
        assert_eq!(DurationSpec::parse("0d").unwrap().as_seconds(), 0);
        assert_eq!(DurationSpec::parse("12h").unwrap().as_seconds(), 12 * 3_600);
        assert_eq!(DurationSpec::parse("15m").unwrap().as_seconds(), 900);
        assert_eq!(DurationSpec::parse("45s").unwrap().as_seconds(), 45);
    }

    #[test]
    fn rejects_invalid_durations() {
        for bad in ["", "30", "d", "-1d", "30w", "1.5d", " 30d", "30d "] {
            assert!(
                DurationSpec::parse(bad).is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn parses_rfc3339_and_normalizes_to_utc_seconds() {
        let now = Now::parse_rfc3339("2026-12-19T15:30:45+09:00").unwrap();
        assert_eq!(now.format_rfc3339_utc(), "2026-12-19T06:30:45Z");
        assert_eq!(now.format_utc_date(), "2026-12-19");

        let plus_30d = now
            .add_duration(&DurationSpec::parse("30d").unwrap())
            .unwrap();
        assert_eq!(format_utc_seconds(plus_30d), "2027-01-18T06:30:45Z");
    }

    #[test]
    fn rejects_date_only_as_datetime_and_validates_strict_date() {
        assert!(parse_rfc3339_timestamp("2026-12-19").is_err());
        assert!(parse_strict_date("2026-12-19").is_ok());
        assert!(parse_strict_date("2026-02-29").is_err());
        assert!(parse_strict_date("2026-1-9").is_err());
    }
}
