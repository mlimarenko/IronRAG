use std::fmt;
use std::ops::{Add, AddAssign, Sub, SubAssign};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use time::{
    OffsetDateTime, SignedDuration, UtcDateTime, UtcOffset, format_description::well_known::Rfc3339,
};

/// A UTC instant. PostgreSQL uses `timestamptz`; JSON uses an RFC 3339 string.
/// Leap seconds are rejected rather than conflated with the preceding nanosecond.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[cfg_attr(feature = "postgres", derive(sqlx::Type), sqlx(transparent))]
pub struct Timestamp(OffsetDateTime);

impl Timestamp {
    /// First instant of 1970 UTC.
    pub const UNIX_EPOCH: Self = Self(OffsetDateTime::UNIX_EPOCH);
    /// Earliest supported UTC instant.
    pub const MIN: Self = Self(UtcDateTime::MIN.to_offset(UtcOffset::UTC));
    /// Latest supported UTC instant.
    pub const MAX: Self = Self(UtcDateTime::MAX.to_offset(UtcOffset::UTC));

    /// Read the system clock.
    #[must_use]
    pub fn now() -> Self {
        Self(OffsetDateTime::now_utc())
    }

    /// Calendar components in UTC, independent of the host time zone.
    #[must_use]
    pub const fn as_utc(self) -> UtcDateTime {
        self.0.to_utc()
    }

    /// Microseconds since the epoch, rounded down even before 1970.
    #[must_use]
    pub const fn unix_micros(self) -> i64 {
        self.0.unix_timestamp() * 1_000_000 + self.0.microsecond() as i64
    }

    /// Floor to the precision of PostgreSQL timestamps.
    #[must_use]
    pub const fn truncate_to_micros(self) -> Self {
        Self(self.0.truncate_to_microsecond())
    }

    /// Signed elapsed milliseconds, discarding incomplete milliseconds.
    #[must_use]
    pub fn millis_since(self, earlier: Self) -> i64 {
        let delta = self - earlier;
        delta.whole_seconds() * 1_000 + i64::from(delta.subsec_milliseconds())
    }

    /// Return `None` when the deadline would be out of range.
    #[must_use]
    pub fn checked_add(self, duration: SignedDuration) -> Option<Self> {
        self.0.checked_add(duration).map(Self)
    }

    /// Return `None` when the cutoff would be out of range.
    #[must_use]
    pub fn checked_sub(self, duration: SignedDuration) -> Option<Self> {
        self.0.checked_sub(duration).map(Self)
    }

    /// Preserve the explicit UTC offset used by stored source text and webhook payloads.
    #[must_use]
    pub fn to_rfc3339(self) -> String {
        format!("{self:#}")
    }

    /// Render a UTC cursor with exactly six fractional digits.
    #[must_use]
    pub fn to_rfc3339_micros(self) -> String {
        format!("{self:.6}")
    }
}

impl Default for Timestamp {
    fn default() -> Self {
        Self::UNIX_EPOCH
    }
}

impl From<UtcDateTime> for Timestamp {
    fn from(value: UtcDateTime) -> Self {
        Self(value.into())
    }
}

impl FromStr for Timestamp {
    type Err = time::error::Parse;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        // `time` accepts any byte here. Document dates and cursors have a stricter grammar.
        if !matches!(raw.as_bytes().get(10), Some(b'T' | b't' | b' ')) {
            return Err(time::error::ParseFromDescription::InvalidComponent("separator").into());
        }
        if raw.as_bytes().get(17..19) == Some(b"60") {
            return Err(time::error::ParseFromDescription::InvalidComponent("leap second").into());
        }
        let value = OffsetDateTime::parse(raw, &Rfc3339)?;
        value
            .checked_to_offset(UtcOffset::UTC)
            .map(Self)
            .ok_or_else(|| time::error::ParseFromDescription::InvalidComponent("UTC year").into())
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (hour, minute, second, nanos) = self.0.to_hms_nano();
        write!(f, "{}T{hour:02}:{minute:02}:{second:02}", self.0.date())?;
        // Cursor equality and source fingerprints depend on whole SI groups.
        match (f.precision(), nanos) {
            (Some(6), _) => write!(f, ".{:06}", self.0.microsecond())?,
            (_, 0) => {}
            _ if nanos.is_multiple_of(1_000_000) => write!(f, ".{:03}", self.0.millisecond())?,
            _ if nanos.is_multiple_of(1_000) => write!(f, ".{:06}", self.0.microsecond())?,
            _ => write!(f, ".{nanos:09}")?,
        }
        f.write_str(if f.alternate() { "+00:00" } else { "Z" })
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TimestampVisitor;
        impl de::Visitor<'_> for TimestampVisitor {
            type Value = Timestamp;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an RFC 3339 timestamp")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Timestamp, E> {
                value.parse().map_err(E::custom)
            }
        }

        deserializer.deserialize_str(TimestampVisitor)
    }
}

impl Add<SignedDuration> for Timestamp {
    type Output = Self;
    fn add(self, rhs: SignedDuration) -> Self {
        Self(self.0 + rhs)
    }
}

impl Sub<SignedDuration> for Timestamp {
    type Output = Self;
    fn sub(self, rhs: SignedDuration) -> Self {
        Self(self.0 - rhs)
    }
}

impl Sub for Timestamp {
    type Output = SignedDuration;
    fn sub(self, rhs: Self) -> SignedDuration {
        self.0 - rhs.0
    }
}

impl AddAssign<SignedDuration> for Timestamp {
    fn add_assign(&mut self, rhs: SignedDuration) {
        self.0 += rhs;
    }
}

impl SubAssign<SignedDuration> for Timestamp {
    fn sub_assign(&mut self, rhs: SignedDuration) {
        self.0 -= rhs;
    }
}
