//! Number and time text. T11.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::Time::{
    SystemTimeToTzSpecificLocalTimeEx, TzSpecificLocalTimeToSystemTimeEx,
    DYNAMIC_TIME_ZONE_INFORMATION,
};

use crate::lang;

/// What stands before the decimals.
fn point() -> char {
    match lang::decimal_comma() {
        true => ',',
        false => '.',
    }
}

/// With that many decimals: what `{:.1}` gives, but as the user's language writes it.
pub fn decimal(v: f64, places: usize) -> String {
    let text = format!("{v:.places$}");
    match lang::decimal_comma() {
        true => text.replace('.', ","),
        false => text,
    }
}

/// 0.01% units to text: 1234 gives `12.3%`.
pub fn pct(v: u64) -> String {
    let tenths = (v + 5) / 10;
    if v == 0 {
        "0%".into()
    } else if tenths >= 1000 {
        format!("{}%", (v + 50) / 100)
    } else {
        format!("{}{}{}%", tenths / 10, point(), tenths % 10)
    }
}

/// Bytes to text in 1024 steps: one decimal below 10 of a unit, none from 10 up.
pub fn bytes(v: u64) -> String {
    const UNITS: [&str; 7] = ["B", "KB", "MB", "GB", "TB", "PB", "EB"];
    if v < 1024 {
        return format!("{v} B");
    }
    let v = v as u128;
    let mut unit = 1;
    let mut div = 1024u128;
    while unit < UNITS.len() - 1 && v >= div * 1024 {
        unit += 1;
        div *= 1024;
    }
    loop {
        let tenths = (v * 10 + div / 2) / div;
        if tenths < 100 {
            let (whole, tenth) = (tenths / 10, tenths % 10);
            return format!("{whole}{}{tenth} {}", point(), UNITS[unit]);
        }
        let whole = (v + div / 2) / div;
        if whole < 1024 || unit == UNITS.len() - 1 {
            return format!("{whole} {}", UNITS[unit]);
        }
        // Rounded up to 1024: say it in the next unit instead.
        unit += 1;
        div *= 1024;
    }
}

/// With a comma for each thousand, or a point: 128926 gives `128,926`.
pub fn count(v: u64) -> String {
    let digits = v.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    let between = if lang::decimal_comma() { '.' } else { ',' };
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(between);
        }
        out.push(c);
    }
    out
}

/// Bytes per second.
pub fn rate(v: u64) -> String {
    format!("{}/s", bytes(v))
}

static FAHRENHEIT: AtomicBool = AtomicBool::new(false);

/// The setting `temp_unit`, for every `temp` from now on.
pub fn set_fahrenheit(on: bool) {
    FAHRENHEIT.store(on, Relaxed);
}

/// 0.1 °C units to text, in the unit the user has chosen: `45 °C` or `113 °F`.
pub fn temp(v: u64) -> String {
    temp_in(v, FAHRENHEIT.load(Relaxed))
}

fn temp_in(v: u64, fahrenheit: bool) -> String {
    let c = v as f64 / 10.0;
    if fahrenheit {
        format!("{:.0} \u{b0}F", c * 1.8 + 32.0)
    } else {
        format!("{c:.0} \u{b0}C")
    }
}

/// 0.1 W units to text: `8.4 W`, and from 100 W on `185 W`.
pub fn watts(v: u64) -> String {
    if v < 1000 {
        format!("{}{}{} W", v / 10, point(), v % 10)
    } else {
        format!("{} W", (v + 5) / 10)
    }
}

const MONTHS: [&str; 12] = [
    n!("Jan"),
    n!("Feb"),
    n!("Mar"),
    n!("Apr"),
    n!("May"),
    n!("Jun"),
    n!("Jul"),
    n!("Aug"),
    n!("Sep"),
    n!("Oct"),
    n!("Nov"),
    n!("Dec"),
];

/// Axis label for Unix time `t` in local time; `span` is the visible range in seconds.
///
/// Up to 10 minutes `14:30:05`, up to a day `14:30`, up to 30 days `Dec 26 14:30`,
/// up to a year `Dec 26`, longer `2026-12-26`.
pub fn axis_time(t: i64, span: i64) -> String {
    let Some(l) = to_local(t, None) else {
        return String::new();
    };
    let month = lang::get(MONTHS[(l.wMonth as usize).clamp(1, 12) - 1]);
    let day = l.wDay;
    if span <= 600 {
        format!("{:02}:{:02}:{:02}", l.wHour, l.wMinute, l.wSecond)
    } else if span <= 86_400 {
        format!("{:02}:{:02}", l.wHour, l.wMinute)
    } else if span <= 30 * 86_400 {
        let time = format!("{:02}:{:02}", l.wHour, l.wMinute);
        tf!(
            "{month} {day} {time}",
            month = month,
            day = day,
            time = time
        )
    } else if span <= 366 * 86_400 {
        tf!("{month} {day}", month = month, day = day)
    } else {
        format!("{:04}-{:02}-{:02}", l.wYear, l.wMonth, l.wDay)
    }
}

/// `YYYY-MM-DD HH:MM` in local time to Unix seconds.
///
/// `None` for anything else, for dates that do not exist, and for times skipped when clocks go forward.
pub fn parse_local(s: &str) -> Option<i64> {
    from_local(parse_fields(s)?, None)
}

fn parse_fields(s: &str) -> Option<SYSTEMTIME> {
    let b = s.as_bytes();
    if b.len() != 16 || b[4] != b'-' || b[7] != b'-' || b[10] != b' ' || b[13] != b':' {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<u16> {
        let part = &s[from..to];
        if part.bytes().all(|c| c.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
    let (year, month, day, hour, minute) = (
        num(0, 4)?,
        num(5, 7)?,
        num(8, 10)?,
        num(11, 13)?,
        num(14, 16)?,
    );
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    // Windows time conversion starts at 1601; 1970 keeps the result non-negative.
    if year < 1970 || day == 0 || day > days || hour > 23 || minute > 59 {
        return None;
    }
    Some(SYSTEMTIME {
        wYear: year,
        wMonth: month,
        wDay: day,
        wHour: hour,
        wMinute: minute,
        ..Default::default()
    })
}

/// Days since 1970-01-01 for a civil date.
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn unix_to_utc(t: i64) -> Option<SYSTEMTIME> {
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    if !(1601..=30_827).contains(&year) {
        return None;
    }
    Some(SYSTEMTIME {
        wYear: year as u16,
        wMonth: month as u16,
        wDay: (doy - (153 * mp + 2) / 5 + 1) as u16,
        wHour: (secs / 3600) as u16,
        wMinute: (secs / 60 % 60) as u16,
        wSecond: (secs % 60) as u16,
        ..Default::default()
    })
}

fn utc_to_unix(s: &SYSTEMTIME) -> i64 {
    days_from_civil(s.wYear.into(), s.wMonth.into(), s.wDay.into()) * 86_400
        + i64::from(s.wHour) * 3600
        + i64::from(s.wMinute) * 60
        + i64::from(s.wSecond)
}

/// Local time by Windows' own rules for that date. `zone` of `None` is the PC's time zone.
fn to_local(t: i64, zone: Option<&DYNAMIC_TIME_ZONE_INFORMATION>) -> Option<SYSTEMTIME> {
    let utc = unix_to_utc(t)?;
    let mut local = SYSTEMTIME::default();
    // SAFETY: both pointers are to live SYSTEMTIME values; `zone` is null or a live struct.
    unsafe {
        SystemTimeToTzSpecificLocalTimeEx(zone.map(|z| z as *const _), &utc, &mut local).ok()?
    };
    Some(local)
}

/// Start of the local day that holds `t`. The day has 23 or 25 hours when the clocks change.
pub fn day_start(t: i64) -> Option<i64> {
    day_start_in(t, None)
}

fn day_start_in(t: i64, zone: Option<&DYNAMIC_TIME_ZONE_INFORMATION>) -> Option<i64> {
    let now = to_local(t, zone)?;
    let hour = |h| {
        let start = SYSTEMTIME {
            wHour: h,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
            ..now
        };
        from_local(start, zone)
    };
    // In some countries the clocks go forward at midnight: that day starts at 1.
    hour(0).or_else(|| hour(1))
}

fn from_local(local: SYSTEMTIME, zone: Option<&DYNAMIC_TIME_ZONE_INFORMATION>) -> Option<i64> {
    let mut utc = SYSTEMTIME::default();
    // SAFETY: as in `to_local`.
    unsafe {
        TzSpecificLocalTimeToSystemTimeEx(zone.map(|z| z as *const _), &local, &mut utc).ok()?
    };
    let t = utc_to_unix(&utc);
    // Windows accepts a time inside the spring-forward gap and shifts it: reject it instead.
    let back = to_local(t, zone)?;
    let same = (back.wYear, back.wMonth, back.wDay, back.wHour, back.wMinute)
        == (
            local.wYear,
            local.wMonth,
            local.wDay,
            local.wHour,
            local.wMinute,
        );
    same.then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temperatures_and_watts() {
        assert_eq!(temp_in(452, false), "45 \u{b0}C");
        assert_eq!(temp_in(450, true), "113 \u{b0}F");
        assert_eq!(temp_in(0, true), "32 \u{b0}F");
        assert_eq!(watts(0), "0.0 W");
        assert_eq!(watts(84), "8.4 W");
        assert_eq!(watts(999), "99.9 W");
        assert_eq!(watts(1854), "185 W");
    }
    use windows::Win32::System::Time::EnumDynamicTimeZoneInformation;

    #[test]
    fn percent() {
        assert_eq!(pct(1234), "12.3%");
        assert_eq!(pct(10000), "100%");
        assert_eq!(pct(0), "0%");
        assert_eq!(pct(5), "0.1%");
        assert_eq!(pct(1200), "12.0%");
        assert_eq!(pct(9994), "99.9%");
        assert_eq!(pct(9995), "100%");
    }

    #[test]
    fn counts_have_commas() {
        let all = [0, 999, 1000, 128_926, 1_234_567].map(count);
        assert_eq!(all, ["0", "999", "1,000", "128,926", "1,234,567"]);
    }

    #[test]
    fn numbers_and_dates_of_other_languages() {
        use crate::lang::{within, Lang};
        let t = parse_local("2026-12-26 14:30").unwrap();
        let all = || {
            let numbers = [pct(1234), pct(10_000), bytes(1536), count(1_234_567)];
            let more = [watts(84), watts(1854), rate(1536), decimal(0.25, 2)];
            let dates = [axis_time(t, 3 * 86_400), axis_time(t, 90 * 86_400)];
            [numbers.join(" "), more.join(" "), dates.join(" ")].join(" ")
        };
        let english = "12.3% 100% 1.5 KB 1,234,567 8.4 W 185 W 1.5 KB/s 0.25 Dec 26 14:30 Dec 26";
        assert_eq!(all(), english);
        let german = "12,3% 100% 1,5 KB 1.234.567 8,4 W 185 W 1,5 KB/s 0,25 26. Dez 14:30 26. Dez";
        assert_eq!(within(Lang::German, all), german);
        let spanish = "12,3% 100% 1,5 KB 1.234.567 8,4 W 185 W 1,5 KB/s 0,25 26 dic 14:30 26 dic";
        assert_eq!(within(Lang::Spanish, all), spanish);
        // What a program reads stays.
        let year = || axis_time(t, 3 * 366 * 86_400);
        assert_eq!(within(Lang::German, year), "2026-12-26");
    }

    #[test]
    fn byte_sizes() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1024), "1.0 KB");
        assert_eq!(bytes(1536 * 1024), "1.5 MB");
        assert_eq!(bytes(16 * 1024 * 1024 * 1024), "16 GB");
        assert_eq!(bytes(68 * 1024), "68 KB");
        assert_eq!(bytes(u64::MAX), "16 EB");
        assert_eq!(rate(0), "0 B/s");
        assert_eq!(rate(19 * 1024 * 1024), "19 MB/s");
    }

    #[test]
    fn rounding_never_prints_1024_of_a_unit() {
        assert_eq!(bytes(1024 * 1024 - 1), "1.0 MB");
        assert_eq!(bytes(1024 * 1024 * 1024 - 1), "1.0 GB");
        assert_eq!(bytes(1023 * 1024 + 511), "1023 KB");
        assert_eq!(bytes(1023 * 1024 + 512), "1.0 MB");
        // 9.96 rounds to 10, which has no decimal.
        assert_eq!(bytes(10 * 1024 * 1024 - 40_000), "10 MB");
        for shift in [10u32, 20, 30, 40, 50, 60] {
            for times in [1u64, 10, 100] {
                let near = (1u64 << shift).saturating_mul(times);
                for v in near.saturating_sub(3000)..near.saturating_add(3000) {
                    let s = bytes(v);
                    let number: f64 = s.split(' ').next().unwrap().parse().unwrap();
                    assert!(number < 1024.0, "{v} gave {s}");
                    assert!(!s.contains('.') || number < 10.0, "{v} gave {s}");
                }
            }
        }
    }

    #[test]
    fn local_time_round_trips_through_axis_labels() {
        let t = parse_local("2026-12-26 14:30").unwrap();
        assert_eq!(axis_time(t, 300), "14:30:00");
        assert_eq!(axis_time(t, 3 * 3600), "14:30");
        assert_eq!(axis_time(t, 3 * 86_400), "Dec 26 14:30");
        assert_eq!(axis_time(t, 90 * 86_400), "Dec 26");
        assert_eq!(axis_time(t, 3 * 366 * 86_400), "2026-12-26");
        let text = format!(
            "{} {}",
            axis_time(t, 3 * 366 * 86_400),
            axis_time(t, 3 * 3600)
        );
        assert_eq!(parse_local(&text), Some(t));
    }

    #[test]
    fn impossible_dates_are_refused() {
        for s in [
            "2026-02-30 10:00",
            "2026-02-29 10:00",
            "2026-13-01 10:00",
            "2026-00-10 10:00",
            "2026-04-31 10:00",
            "2026-12-26 24:00",
            "2026-12-26 14:60",
            "2026-12-00 14:00",
            "2026-12-26 14:3",
            "2026-12-26T14:30",
            "2026-12-26 14:30:00",
            "+026-12-26 14:30",
            "1600-01-01 00:00",
            "",
        ] {
            assert_eq!(parse_local(s), None, "{s}");
        }
        assert!(parse_local("2028-02-29 10:00").is_some());
    }

    #[test]
    fn unix_and_civil_agree() {
        let s = unix_to_utc(1_798_295_400).unwrap(); // 2026-12-26 14:30:00 UTC
        assert_eq!(
            (s.wYear, s.wMonth, s.wDay, s.wHour, s.wMinute, s.wSecond),
            (2026, 12, 26, 14, 30, 0)
        );
        for t in [0, 951_782_400, 1_709_164_799, 1_798_295_400, 4_102_444_800] {
            assert_eq!(utc_to_unix(&unix_to_utc(t).unwrap()), t);
        }
    }

    fn zone(key: &str) -> DYNAMIC_TIME_ZONE_INFORMATION {
        let mut z = DYNAMIC_TIME_ZONE_INFORMATION::default();
        let mut i = 0;
        // SAFETY: `z` is a live struct; the call returns non-zero when the list ends.
        while unsafe { EnumDynamicTimeZoneInformation(i, &mut z) } == 0 {
            let len = z.TimeZoneKeyName.iter().position(|&c| c == 0).unwrap();
            if String::from_utf16_lossy(&z.TimeZoneKeyName[..len]) == key {
                return z;
            }
            i += 1;
        }
        panic!("Windows has no time zone named {key}");
    }

    fn at(y: u16, mo: u16, d: u16, h: u16, mi: u16) -> SYSTEMTIME {
        SYSTEMTIME {
            wYear: y,
            wMonth: mo,
            wDay: d,
            wHour: h,
            wMinute: mi,
            ..Default::default()
        }
    }

    #[test]
    fn days_with_a_clock_change() {
        let hours = |key: &str, noon: SYSTEMTIME| {
            let zone = zone(key);
            let t = from_local(noon, Some(&zone)).unwrap();
            let start = day_start_in(t, Some(&zone)).unwrap();
            assert_eq!(day_start_in(start, Some(&zone)), Some(start));
            assert_ne!(day_start_in(start - 1, Some(&zone)), Some(start));
            // 36 hours after its start is always in the next day.
            let next = day_start_in(start + 36 * 3600, Some(&zone)).unwrap();
            assert_eq!(day_start_in(next - 1, Some(&zone)), Some(start));
            (next - start) / 3600
        };
        let west = "W. Europe Standard Time";
        assert_eq!(hours(west, at(2026, 12, 27, 12, 0)), 24);
        assert_eq!(hours(west, at(2026, 3, 29, 12, 0)), 23);
        assert_eq!(hours(west, at(2026, 10, 25, 12, 0)), 25);
        // The clocks go forward at midnight.
        assert_eq!(hours("Cuba Standard Time", at(2026, 3, 8, 12, 0)), 23);
        assert!(day_start(1_798_295_400).is_some());
    }

    /// Runs on any PC: the zone is passed in, so the PC's own setting does not matter.
    #[test]
    fn daylight_saving_follows_windows_rules() {
        let pacific = zone("Pacific Standard Time");
        let utc = |s: SYSTEMTIME| utc_to_unix(&s);
        // Winter is UTC-8, summer is UTC-7.
        assert_eq!(
            from_local(at(2026, 1, 15, 12, 0), Some(&pacific)),
            Some(utc(at(2026, 1, 15, 20, 0)))
        );
        assert_eq!(
            from_local(at(2026, 7, 15, 12, 0), Some(&pacific)),
            Some(utc(at(2026, 7, 15, 19, 0)))
        );
        let summer = to_local(utc(at(2026, 7, 15, 19, 0)), Some(&pacific)).unwrap();
        assert_eq!((summer.wHour, summer.wMinute), (12, 0));
        // Clocks went from 02:00 to 03:00 on 2026-03-08, so 02:30 never happened.
        assert_eq!(from_local(at(2026, 3, 8, 2, 30), Some(&pacific)), None);
        assert!(from_local(at(2026, 3, 8, 1, 30), Some(&pacific)).is_some());
        assert!(from_local(at(2026, 3, 8, 3, 30), Some(&pacific)).is_some());
        // The rule was different before 2007 (first Sunday of April): Windows keeps the old years.
        assert_eq!(
            from_local(at(2006, 3, 20, 12, 0), Some(&pacific)),
            Some(utc(at(2006, 3, 20, 20, 0)))
        );
        // A zone without daylight saving.
        let dhaka = zone("Bangladesh Standard Time");
        assert_eq!(
            from_local(at(2026, 7, 15, 12, 0), Some(&dhaka)),
            Some(utc(at(2026, 7, 15, 6, 0)))
        );
    }

    #[test]
    fn every_hour_of_a_year_round_trips_in_this_pcs_zone() {
        let start = utc_to_unix(&at(2026, 1, 1, 0, 0));
        for hour in 0..366 * 24 {
            let t = start + hour * 3600;
            let l = to_local(t, None).unwrap();
            let text = format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                l.wYear, l.wMonth, l.wDay, l.wHour, l.wMinute
            );
            // The repeated hour when clocks go back has two answers, one hour apart.
            let back = parse_local(&text).unwrap_or_else(|| panic!("{text} refused"));
            assert!(back == t || (back - t).abs() == 3600, "{text}");
        }
    }
}
