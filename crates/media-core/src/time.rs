//! Rational numbers, time bases, and media timestamps.

use std::fmt;
use std::time::Duration;

use crate::error::{MediaError, Result};

/// A non-negative rational number `num / den`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rational {
    /// Numerator.
    pub num: u32,
    /// Denominator (must be non-zero).
    pub den: u32,
}

impl Rational {
    /// Creates a new `Rational`, returning an error if `den == 0`.
    pub const fn new(num: u32, den: u32) -> Result<Self> {
        if den == 0 {
            return Err(MediaError::InvalidTimestamp(String::new()));
        }
        Ok(Self { num, den })
    }

    /// Converts the rational value to `f64`.
    pub fn as_f64(self) -> f64 {
        f64::from(self.num) / f64::from(self.den)
    }
}

impl fmt::Display for Rational {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.num, self.den)
    }
}

/// Time unit in seconds represented as a rational fraction `num / den`.
///
/// For example, `TimeBase::MPEG_TS` is `1 / 90_000` seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimeBase {
    num: u32,
    den: u32,
}

impl TimeBase {
    /// 1 second per tick (`1/1`).
    pub const SECONDS: Self = Self { num: 1, den: 1 };
    /// 1 millisecond per tick (`1/1000`).
    pub const MILLIS: Self = Self { num: 1, den: 1_000 };
    /// 1 microsecond per tick (`1/1_000_000`).
    pub const MICROSECONDS: Self = Self {
        num: 1,
        den: 1_000_000,
    };
    /// 1 nanosecond per tick (`1/1_000_000_000`).
    pub const NANOS: Self = Self {
        num: 1,
        den: 1_000_000_000,
    };
    /// Standard 90 kHz MPEG/RTP clock (`1/90_000`).
    pub const MPEG_TS: Self = Self {
        num: 1,
        den: 90_000,
    };

    /// Creates a validated `TimeBase` where both `num` and `den` must be non-zero.
    pub fn new(num: u32, den: u32) -> Result<Self> {
        if num == 0 || den == 0 {
            return Err(MediaError::InvalidTimestamp(format!(
                "time base numerator and denominator must be non-zero, got {num}/{den}"
            )));
        }
        Ok(Self { num, den })
    }

    /// Returns the numerator.
    pub const fn num(self) -> u32 {
        self.num
    }

    /// Returns the denominator.
    pub const fn den(self) -> u32 {
        self.den
    }

    /// Converts a [`Rational`] into a validated [`TimeBase`].
    pub fn from_rational(rational: Rational) -> Result<Self> {
        Self::new(rational.num, rational.den)
    }

    /// Returns this time base as a [`Rational`].
    pub const fn as_rational(self) -> Rational {
        Rational {
            num: self.num,
            den: self.den,
        }
    }

    /// Converts a tick count in this time base to seconds as `f64`.
    #[allow(clippy::cast_precision_loss)]
    pub fn ticks_to_seconds_f64(self, ticks: i64) -> f64 {
        (ticks as f64) * f64::from(self.num) / f64::from(self.den)
    }

    /// Rescales `value` from `from` time base to `to` time base using 128-bit
    /// intermediate arithmetic to avoid overflow.
    ///
    /// Returns `None` if the rescaled value does not fit into `i64`.
    pub fn rescale(value: i64, from: Self, to: Self) -> Option<i64> {
        if from == to {
            return Some(value);
        }
        let num = i128::from(value) * i128::from(from.num) * i128::from(to.den);
        let den = i128::from(from.den) * i128::from(to.num);
        let rescaled = num / den;
        i64::try_from(rescaled).ok()
    }
}

impl fmt::Display for TimeBase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.num, self.den)
    }
}

/// A media timestamp paired with its [`TimeBase`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timestamp {
    /// Tick count in `time_base` units.
    pub value: i64,
    /// Unit of `value`.
    pub time_base: TimeBase,
}

impl Timestamp {
    /// Creates a new timestamp.
    pub const fn new(value: i64, time_base: TimeBase) -> Self {
        Self { value, time_base }
    }

    /// Rescales this timestamp into `target` time base.
    pub fn rescale_to(self, target: TimeBase) -> Option<Self> {
        TimeBase::rescale(self.value, self.time_base, target).map(|value| Self::new(value, target))
    }

    /// Converts a non-negative timestamp into a [`Duration`].
    ///
    /// Returns `None` if `self.value < 0` or if the conversion overflows `u64` nanoseconds.
    pub fn as_duration(self) -> Option<Duration> {
        if self.value < 0 {
            return None;
        }
        let nanos = TimeBase::rescale(self.value, self.time_base, TimeBase::NANOS)?;
        u64::try_from(nanos).ok().map(Duration::from_nanos)
    }

    /// Adds `ticks` (in `self.time_base` units) using checked integer arithmetic.
    pub fn checked_add(self, ticks: i64) -> Option<Self> {
        self.value
            .checked_add(ticks)
            .map(|value| Self::new(value, self.time_base))
    }

    /// Subtracts `ticks` (in `self.time_base` units) using checked integer arithmetic.
    pub fn checked_sub(self, ticks: i64) -> Option<Self> {
        self.value
            .checked_sub(ticks)
            .map(|value| Self::new(value, self.time_base))
    }
}
