//! Axis helpers: short numbers, round tick steps, and a real time axis (dates parsed from the
//! text the server sends, ticks on calendar boundaries, rows grouped per hour … year).

use super::Tick;

/// A short number for an axis or a bar: 1234567 → 1.23M, 0.000123 → 1.23e-4.
#[must_use]
pub fn fmt(v: f64) -> String {
    let a = v.abs();
    let s = if a >= 1e9 {
        format!("{:.2}B", v / 1e9)
    } else if a >= 1e6 {
        format!("{:.2}M", v / 1e6)
    } else if a >= 1e4 {
        format!("{:.1}k", v / 1e3)
    } else if a == 0.0 || a >= 0.01 {
        format!("{v:.2}")
    } else if a >= 0.0001 {
        // Small but readable: 0.003, 0.0025.
        format!("{v:.4}")
    } else {
        format!("{v:.2e}")
    };
    if s.contains('.') && !s.contains('e') {
        let (num, unit) = s.split_at(s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len()));
        let num = num.trim_end_matches('0').trim_end_matches('.');
        let num = if num == "-0" { "0" } else { num };
        format!("{num}{unit}")
    } else {
        s
    }
}

/// A number in full for tooltips and copied data: 77,397 or 1,234.57 (at most two decimals;
/// very small or very large values in scientific notation).
#[must_use]
pub fn exact(v: f64) -> String {
    let a = v.abs();
    if a != 0.0 && !(1e-4..1e15).contains(&a) {
        return format!("{v:e}");
    }
    let decimals = if a >= 1.0 || a == 0.0 { 2 } else { 6 };
    let text = format!("{v:.decimals$}");
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        text
    };
    let (sign, rest) = text
        .strip_prefix('-')
        .map_or(("", text.as_str()), |r| ("-", r));
    let (int, frac) = rest.split_once('.').map_or((rest, ""), |(i, f)| (i, f));
    let mut grouped = String::new();
    for (i, ch) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let out = if frac.is_empty() {
        format!("{sign}{grouped}")
    } else {
        format!("{sign}{grouped}.{frac}")
    };
    if out == "-0" { "0".to_owned() } else { out }
}

/// Round tick positions for the range `lo..hi` (about five of them).
pub fn nice_ticks(lo: f64, hi: f64) -> (f64, f64, Vec<f64>) {
    if hi.partial_cmp(&lo) != Some(std::cmp::Ordering::Greater) {
        let pad = if lo == 0.0 { 1.0 } else { lo.abs() * 0.1 };
        return nice_ticks(lo - pad, hi + pad);
    }
    let raw = (hi - lo) / 5.0;
    let mag = 10_f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .iter()
        .map(|m| m * mag)
        .find(|s| *s >= raw)
        .unwrap_or(10.0 * mag);
    let start = (lo / step).floor() * step;
    let end = (hi / step).ceil() * step;
    let mut ticks = Vec::new();
    let mut t = start;
    while t <= end + step * 0.5 {
        // -0.0 and 1e-17 print as noise.
        ticks.push(if t.abs() < step * 1e-9 { 0.0 } else { t });
        t += step;
    }
    (start, end, ticks)
}

/// A numeric axis over `values`: its range and labelled ticks (positions 0..1).
pub fn value_axis(values: impl Iterator<Item = f64>, from_zero: bool) -> (f64, f64, Vec<Tick>) {
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    for v in values {
        lo = lo.min(v);
        hi = hi.max(v);
    }
    if !lo.is_finite() {
        return (0.0, 1.0, Vec::new());
    }
    if from_zero {
        lo = lo.min(0.0);
        hi = hi.max(0.0);
    }
    let (start, end, ticks) = nice_ticks(lo, hi);
    let label = unit_format(ticks.iter().map(|t| t.abs()).fold(0.0, f64::max));
    let mut labels: Vec<String> = ticks.iter().map(|t| label(*t)).collect();
    // A short form that rounds two ticks to the same text (101.5 and 102 as "102") says
    // nothing; those axes get the numbers in full.
    if labels.windows(2).any(|w| w[0] == w[1]) {
        labels = ticks.iter().map(|t| exact(*t)).collect();
    }
    let ticks = ticks
        .iter()
        .zip(labels)
        .map(|(t, label)| Tick {
            at: (t - start) / (end - start),
            label,
        })
        .collect();
    (start, end, ticks)
}

/// One unit for every number on an axis whose largest magnitude is `top` (0, 5k, 10k rather
/// than 0, 5000, 10k).
pub fn unit_format(top: f64) -> impl Fn(f64) -> String {
    let (div, unit) = if top >= 1e9 {
        (1e9, "B")
    } else if top >= 1e6 {
        (1e6, "M")
    } else if top >= 1e4 {
        (1e3, "k")
    } else {
        (1.0, "")
    };
    move |t: f64| {
        if div == 1.0 {
            return if top >= 100.0 {
                format!("{t:.0}")
            } else {
                fmt(t)
            };
        }
        let v = t / div;
        let text = format!("{v:.2}");
        let text = text.trim_end_matches('0').trim_end_matches('.');
        let text = if text == "-0" { "0" } else { text };
        if text == "0" {
            "0".to_owned()
        } else {
            format!("{text}{unit}")
        }
    }
}

/// A percent axis 0 … 100 %.
pub fn percent_ticks() -> Vec<Tick> {
    (0..=5)
        .map(|i| Tick {
            at: f64::from(i) / 5.0,
            label: format!("{} %", i * 20),
        })
        .collect()
}

// ── Dates ───────────────────────────────────────────────────────────────────

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
#[must_use]
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date of a day number.
#[must_use]
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if m <= 2 {
            yoe + era * 400 + 1
        } else {
            yoe + era * 400
        },
        m,
        d,
    )
}

fn digits(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// A date or timestamp as fractional days since 1970: `2026-03-16`, `2026-03-16 14:05:09.5+07`,
/// `2026-03-16T14:05`, or a month `2026-03`. The zone suffix is ignored (wall-clock time).
#[must_use]
pub fn parse_time(text: &str) -> Option<f64> {
    let t = text.trim();
    let (date, time) = match t.find([' ', 'T']) {
        Some(i) => (&t[..i], Some(&t[i + 1..])),
        None => (t, None),
    };
    let mut parts = date.split('-');
    let y = parts.next().filter(|p| p.len() == 4).and_then(digits)?;
    let m = parts.next().filter(|p| p.len() == 2).and_then(digits)?;
    let d = match parts.next() {
        Some(p) if p.len() == 2 => digits(p)?,
        Some(_) => return None,
        None if time.is_none() => 1,
        None => return None,
    };
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let mut days = days_from_civil(y, m, d) as f64;
    if let Some(time) = time {
        let clock = time
            .split(['+', 'Z', 'z'])
            .next()
            .unwrap_or("")
            .split('-')
            .next()
            .unwrap_or("");
        let mut hms = clock.split(':');
        let h = hms.next().and_then(digits)?;
        let mi = hms.next().and_then(digits).unwrap_or(0);
        let sec: f64 = hms.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
        if h > 24 || mi > 59 {
            return None;
        }
        #[allow(clippy::cast_precision_loss)]
        let frac = (h * 3600 + mi * 60) as f64 + sec;
        days += frac / 86_400.0;
    }
    Some(days)
}

/// How rows on a time axis are grouped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Bucket {
    /// Each distinct value on its own.
    #[default]
    None,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

impl Bucket {
    #[must_use]
    pub fn from_id(id: &str) -> Self {
        match id {
            "hour" => Self::Hour,
            "day" => Self::Day,
            "week" => Self::Week,
            "month" => Self::Month,
            "quarter" => Self::Quarter,
            "year" => Self::Year,
            _ => Self::None,
        }
    }

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Quarter => "quarter",
            Self::Year => "year",
        }
    }

    /// The start of the bucket holding `days`, and its label.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub fn floor(self, days: f64) -> (f64, String) {
        let day = days.floor() as i64;
        let (y, m, d) = civil_from_days(day);
        match self {
            Self::None => (days, time_label(days, days.fract().abs() > 1e-9)),
            Self::Hour => {
                let h = ((days - days.floor()) * 24.0 + 1e-9).floor();
                let start = day as f64 + h / 24.0;
                (start, format!("{y:04}-{m:02}-{d:02} {h:02}:00"))
            },
            Self::Day => (day as f64, format!("{y:04}-{m:02}-{d:02}")),
            Self::Week => {
                // ISO weeks start on Monday; 1970-01-01 was a Thursday.
                let monday = day - (day + 3).rem_euclid(7);
                let (y, m, d) = civil_from_days(monday);
                (monday as f64, format!("{y:04}-{m:02}-{d:02}"))
            },
            Self::Month => (days_from_civil(y, m, 1) as f64, format!("{y:04}-{m:02}")),
            Self::Quarter => {
                let q = (m - 1) / 3;
                (
                    days_from_civil(y, q * 3 + 1, 1) as f64,
                    format!("{y:04} Q{}", q + 1),
                )
            },
            Self::Year => (days_from_civil(y, 1, 1) as f64, format!("{y:04}")),
        }
    }
}

/// A date (and time of day when it has one) as text.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn time_label(days: f64, with_time: bool) -> String {
    let day = days.floor() as i64;
    let (y, m, d) = civil_from_days(day);
    if with_time {
        let minutes = ((days - days.floor()) * 1440.0).round() as i64;
        format!(
            "{y:04}-{m:02}-{d:02} {:02}:{:02}",
            minutes / 60 % 24,
            minutes % 60
        )
    } else {
        format!("{y:04}-{m:02}-{d:02}")
    }
}

/// Ticks for a time axis over `lo..hi` days, on calendar boundaries.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
pub fn time_ticks(lo: f64, hi: f64) -> Vec<Tick> {
    let span = (hi - lo).max(1e-6);
    let at = |t: f64| (t - lo) / span;
    let mut out = Vec::new();
    // Steps in days below a month, else in months.
    let day_steps = [1.0 / 24.0, 3.0 / 24.0, 6.0 / 24.0, 0.5, 1.0, 2.0, 7.0, 14.0];
    if let Some(step) = day_steps.iter().copied().find(|s| span / s <= 7.0) {
        let mut t = if step >= 7.0 {
            // Weeks on Mondays.
            let d = lo.ceil() as i64;
            (d + (7 - (d + 3).rem_euclid(7)) % 7) as f64
        } else {
            (lo / step).ceil() * step
        };
        while t <= hi + 1e-9 {
            out.push(Tick {
                at: at(t),
                label: if step < 1.0 {
                    let minutes = ((t - t.floor()) * 1440.0).round() as i64;
                    let (_, m, d) = civil_from_days(t.floor() as i64);
                    format!("{m:02}-{d:02} {:02}:{:02}", minutes / 60, minutes % 60)
                } else {
                    time_label(t, false)
                },
            });
            t += step;
        }
        return out;
    }
    let months = span / 30.44;
    let step = [1, 2, 3, 6, 12, 24, 60, 120, 240, 600]
        .into_iter()
        .find(|s| months / f64::from(*s) <= 7.0)
        .unwrap_or(1200);
    let (y, m, _) = civil_from_days(lo.floor() as i64);
    let mut index = y * 12 + (m - 1);
    // Start at the first boundary at or after `lo` that is a multiple of the step.
    let step = i64::from(step);
    index = index.div_euclid(step) * step;
    loop {
        let (yy, mm) = (index.div_euclid(12), index.rem_euclid(12) + 1);
        let t = days_from_civil(yy, mm, 1) as f64;
        if t > hi + 1e-9 {
            break;
        }
        if t >= lo - 1e-9 {
            out.push(Tick {
                at: at(t),
                label: if step >= 12 {
                    format!("{yy:04}")
                } else {
                    format!("{yy:04}-{mm:02}")
                },
            });
        }
        index += step;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(
            civil_from_days(days_from_civil(2026, 2, 28) + 1),
            (2026, 3, 1)
        );
        assert_eq!(
            parse_time("2026-03-16"),
            Some(days_from_civil(2026, 3, 16) as f64)
        );
        let t = parse_time("2026-03-16 12:00:00+07").unwrap_or_default();
        assert!((t.fract() - 0.5).abs() < 1e-9);
        assert_eq!(
            parse_time("2026-03"),
            Some(days_from_civil(2026, 3, 1) as f64)
        );
        assert_eq!(parse_time("2026"), None);
        assert_eq!(parse_time("12.5"), None);
        assert_eq!(parse_time("2026-13-01"), None);
    }

    #[test]
    fn buckets() {
        let t = parse_time("2026-11-27 10:30").unwrap_or_default();
        assert_eq!(Bucket::Month.floor(t).1, "2026-11");
        assert_eq!(Bucket::Quarter.floor(t).1, "2026 Q4");
        // 2026-11-27 is a Friday; its week starts on Monday the 23rd.
        assert_eq!(Bucket::Week.floor(t).1, "2026-11-23");
        assert_eq!(Bucket::Hour.floor(t).1, "2026-11-27 10:00");
        assert_eq!(Bucket::Year.floor(t).1, "2026");
    }

    #[test]
    fn time_ticks_fall_on_boundaries() {
        let lo = parse_time("2026-01-10").unwrap_or_default();
        let hi = parse_time("2026-12-20").unwrap_or_default();
        let ticks = time_ticks(lo, hi);
        assert!(
            ticks
                .iter()
                .all(|t| t.label.len() == 7 && t.at >= 0.0 && t.at <= 1.0)
        );
        assert!(ticks.len() >= 4 && ticks.len() <= 8);
        let days = time_ticks(lo, lo + 5.0);
        assert_eq!(days.first().map(|t| t.label.as_str()), Some("2026-01-10"));
    }

    #[test]
    fn a_narrow_axis_keeps_its_ticks_apart() {
        let (_, _, ticks) = value_axis([101.0, 102.0, 103.0].into_iter(), false);
        let labels: Vec<&str> = ticks.iter().map(|t| t.label.as_str()).collect();
        assert!(labels.contains(&"101.5"), "{labels:?}");
        assert!(labels.windows(2).all(|w| w[0] != w[1]), "{labels:?}");
    }

    #[test]
    fn exact_numbers() {
        assert_eq!(exact(77_397.0), "77,397");
        assert_eq!(exact(1_234.567), "1,234.57");
        assert_eq!(exact(-1_000_000.0), "-1,000,000");
        assert_eq!(exact(0.003_25), "0.00325");
        assert_eq!(exact(0.0), "0");
    }

    #[test]
    fn short_numbers() {
        assert_eq!(fmt(1_234_567.0), "1.23M");
        assert_eq!(fmt(12_500.0), "12.5k");
        assert_eq!(fmt(40.0), "40");
        assert_eq!(fmt(0.5), "0.5");
        assert_eq!(fmt(-0.001), "-0.001");
        assert_eq!(fmt(0.00002), "2.00e-5");
    }
}
