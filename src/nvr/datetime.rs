use std::fmt;

/// Lightweight Gregorian calendar date (`YYYY-MM-DD`) without external date crate dependencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SimpleDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

impl SimpleDate {
    pub fn new(year: i32, month: u8, day: u8) -> Option<Self> {
        if !(1..=12).contains(&month) {
            return None;
        }
        let max_day = days_in_month(year, month);
        if day == 0 || day > max_day {
            return None;
        }
        Some(Self { year, month, day })
    }

    pub fn parse_iso(raw: &str) -> Option<Self> {
        let mut parts = raw.trim().split('-');
        let year = parts.next()?.parse::<i32>().ok()?;
        let month = parts.next()?.parse::<u8>().ok()?;
        let day = parts.next()?.parse::<u8>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Self::new(year, month, day)
    }

    pub fn format_iso(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn month_name(self) -> &'static str {
        match self.month {
            1 => "January",
            2 => "February",
            3 => "March",
            4 => "April",
            5 => "May",
            6 => "June",
            7 => "July",
            8 => "August",
            9 => "September",
            10 => "October",
            11 => "November",
            12 => "December",
            _ => "Unknown",
        }
    }

    /// Day of week using Sakamoto's algorithm: `0 = Sunday .. 6 = Saturday`.
    pub fn weekday(self) -> u8 {
        const OFFSETS: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
        let mut y = self.year;
        if self.month < 3 {
            y -= 1;
        }
        let dow = (y + y / 4 - y / 100 + y / 400 + OFFSETS[(self.month - 1) as usize]
            + i32::from(self.day))
            .rem_euclid(7);
        dow as u8
    }

    pub fn prev_month(self) -> Self {
        let (year, month) = if self.month == 1 {
            (self.year - 1, 12)
        } else {
            (self.year, self.month - 1)
        };
        let day = self.day.min(days_in_month(year, month));
        Self { year, month, day }
    }

    pub fn next_month(self) -> Self {
        let (year, month) = if self.month == 12 {
            (self.year + 1, 1)
        } else {
            (self.year, self.month + 1)
        };
        let day = self.day.min(days_in_month(year, month));
        Self { year, month, day }
    }

    pub fn prev_day(self) -> Self {
        if self.day > 1 {
            return Self {
                day: self.day - 1,
                ..self
            };
        }
        let prev = self.prev_month();
        Self {
            day: days_in_month(prev.year, prev.month),
            ..prev
        }
    }

    pub fn next_day(self) -> Self {
        if self.day < days_in_month(self.year, self.month) {
            return Self {
                day: self.day + 1,
                ..self
            };
        }
        let next = self.next_month();
        Self { day: 1, ..next }
    }

    /// Returns today's date in UTC derived from `std::time::SystemTime` as a safe initial fallback
    /// until the NVR's own clock is fetched via `getCurrentTime`.
    pub fn approx_today_utc() -> Self {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let days = (secs / 86_400) as i64;
        civil_from_days(days)
    }
}

impl fmt::Display for SimpleDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

pub fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

pub fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(z: i64) -> SimpleDate {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    SimpleDate {
        year,
        month: m as u8,
        day: d as u8,
    }
}

/// Local NVR timestamp (`YYYY-MM-DD HH:MM:SS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SimpleDateTime {
    pub date: SimpleDate,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl SimpleDateTime {
    pub fn new(date: SimpleDate, hour: u8, minute: u8, second: u8) -> Option<Self> {
        if hour > 23 || minute > 59 || second > 59 {
            return None;
        }
        Some(Self {
            date,
            hour,
            minute,
            second,
        })
    }

    /// Parses Intelbras/Dahua timestamp format `YYYY-MM-DD HH:MM:SS`.
    pub fn parse_nvr(raw: &str) -> Option<Self> {
        let (date_part, time_part) = raw.trim().split_once(' ')?;
        let date = SimpleDate::parse_iso(date_part)?;
        let mut t = time_part.trim().split(':');
        let hour = t.next()?.parse::<u8>().ok()?;
        let minute = t.next()?.parse::<u8>().ok()?;
        let second = t.next()?.parse::<u8>().ok()?;
        Self::new(date, hour, minute, second)
    }

    /// Formats for RTSP playback query parameters: `YYYY_MM_DD_HH_MM_SS`.
    pub fn format_rtsp(self) -> String {
        format!(
            "{:04}_{:02}_{:02}_{:02}_{:02}_{:02}",
            self.date.year, self.date.month, self.date.day, self.hour, self.minute, self.second
        )
    }

    /// Formats `HH:MM:SS`.
    pub fn format_hms(self) -> String {
        format!("{:02}:{:02}:{:02}", self.hour, self.minute, self.second)
    }

    /// Seconds elapsed since `00:00:00` of `self.date` (`0..=86399`).
    pub fn seconds_of_day(self) -> u32 {
        u32::from(self.hour) * 3600 + u32::from(self.minute) * 60 + u32::from(self.second)
    }

    /// Constructs a `SimpleDateTime` from a date and seconds since midnight (clamped to `0..=86399`).
    pub fn from_date_and_seconds(date: SimpleDate, total_seconds: u32) -> Self {
        let clamped = total_seconds.min(86_399);
        let hour = (clamped / 3600) as u8;
        let minute = ((clamped % 3600) / 60) as u8;
        let second = (clamped % 60) as u8;
        Self {
            date,
            hour,
            minute,
            second,
        }
    }
}

impl fmt::Display for SimpleDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {:02}:{:02}:{:02}",
            self.date, self.hour, self.minute, self.second
        )
    }
}

/// Formats a duration in seconds as `MM:SS` or `HH:MM:SS`.
pub fn format_duration_hms(total_secs: u32) -> String {
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Formats seconds-of-day (`0..=86400`) as `HH:MM:SS`.
pub fn format_clock_hms(total_secs: u32) -> String {
    let clamped = total_secs.min(86_399);
    let h = clamped / 3600;
    let m = (clamped % 3600) / 60;
    let s = clamped % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats_nvr_datetime_and_rtsp() {
        let dt = SimpleDateTime::parse_nvr("2026-12-20 01:25:37").expect("valid");
        assert_eq!(dt.date, SimpleDate::new(2026, 12, 20).unwrap());
        assert_eq!(dt.format_hms(), "01:25:37");
        assert_eq!(dt.format_rtsp(), "2026_12_20_01_25_37");
        assert_eq!(dt.seconds_of_day(), 5137);
        assert_eq!(SimpleDateTime::from_date_and_seconds(dt.date, 5137), dt);
    }

    #[test]
    fn calendar_math_handles_leap_years_and_weekdays() {
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        // 2026-12-20 is a Sunday (0)
        assert_eq!(SimpleDate::new(2026, 12, 20).unwrap().weekday(), 0);
        assert_eq!(
            SimpleDate::new(2026, 1, 1).unwrap().prev_day(),
            SimpleDate::new(2025, 12, 31).unwrap()
        );
        assert_eq!(
            SimpleDate::new(2026, 12, 31).unwrap().next_day(),
            SimpleDate::new(2027, 1, 1).unwrap()
        );
    }
}
