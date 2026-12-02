//! Reading result rows: numbers and dates out of the text the server sends, and grouping rows
//! by an X key (and a series) into folded values.

use std::collections::HashMap;

use super::axis::{self, Bucket};
use super::{Agg, ResultSet};

pub(super) fn number(v: Option<&String>) -> Option<f64> {
    v.and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
}

pub(super) fn cell_number(row: &[Option<String>], i: usize) -> Option<f64> {
    number(row.get(i).and_then(Option::as_ref))
}

/// Whether most non-null values of column `i` are numbers.
#[must_use]
pub fn is_numeric(result: &ResultSet, i: usize) -> bool {
    let mut seen = 0;
    let mut numbers = 0;
    for row in result.rows.iter().take(200) {
        if let Some(Some(v)) = row.get(i) {
            seen += 1;
            if v.trim().parse::<f64>().is_ok() {
                numbers += 1;
            }
        }
    }
    seen > 0 && numbers * 10 >= seen * 9
}

/// Whether column `i` holds dates or timestamps (by type, or by most of its text).
#[must_use]
pub fn is_time(result: &ResultSet, i: usize) -> bool {
    if let Some(t) = result.types.get(i)
        && matches!(t.as_str(), "date" | "timestamp" | "timestamptz")
    {
        return true;
    }
    if is_numeric(result, i) {
        return false;
    }
    let mut seen = 0;
    let mut dates = 0;
    for row in result.rows.iter().take(200) {
        if let Some(Some(v)) = row.get(i) {
            seen += 1;
            if axis::parse_time(v).is_some() {
                dates += 1;
            }
        }
    }
    seen > 0 && dates * 10 >= seen * 9
}

/// How the X column spreads along its axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scale {
    Category,
    Number,
    Time,
}

pub(super) fn scale_of(result: &ResultSet, i: usize) -> Scale {
    if is_time(result, i) {
        Scale::Time
    } else if is_numeric(result, i) {
        Scale::Number
    } else {
        Scale::Category
    }
}

pub(super) fn key(row: &[Option<String>], i: usize) -> String {
    row.get(i)
        .cloned()
        .flatten()
        .unwrap_or_else(|| "NULL".to_owned())
}

/// A row's X: its label and, on a number or time axis, its position (a time bucket's start).
pub(super) fn x_key(
    row: &[Option<String>],
    i: usize,
    scale: Scale,
    bucket: Bucket,
) -> (String, Option<f64>) {
    let raw = key(row, i);
    match scale {
        Scale::Category => (raw, None),
        Scale::Number => {
            let at = cell_number(row, i);
            (raw, at)
        },
        Scale::Time => match row
            .get(i)
            .cloned()
            .flatten()
            .and_then(|t| axis::parse_time(&t))
        {
            Some(days) if bucket != Bucket::None => {
                let (start, label) = bucket.floor(days);
                (label, Some(start))
            },
            Some(days) => (raw, Some(days)),
            None => (raw, None),
        },
    }
}

pub(super) fn label_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => x.total_cmp(&y),
        _ => a.cmp(b),
    }
}

/// Running fold of one group.
#[derive(Debug, Clone, Copy)]
pub(super) struct Acc {
    pub(super) sum: f64,
    pub(super) n: u64,
    pub(super) min: f64,
    pub(super) max: f64,
}

impl Acc {
    const EMPTY: Self = Self {
        sum: 0.0,
        n: 0,
        min: f64::INFINITY,
        max: f64::NEG_INFINITY,
    };

    pub(super) fn add(&mut self, v: f64) {
        self.sum += v;
        self.n += 1;
        self.min = self.min.min(v);
        self.max = self.max.max(v);
    }

    #[allow(clippy::cast_precision_loss)]
    pub(super) fn value(self, agg: Agg) -> Option<f64> {
        match agg {
            Agg::Count => Some(self.n as f64),
            Agg::Sum | Agg::None => Some(self.sum),
            _ if self.n == 0 => None,
            Agg::Avg => Some(self.sum / self.n as f64),
            Agg::Min => Some(self.min),
            Agg::Max => Some(self.max),
        }
    }
}

/// How categories are ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sort {
    Result,
    Value,
    Label,
    /// By position on a number or time axis (labels for the rest).
    Position,
}

/// A row's X label and its position on a number or time axis.
pub(super) type KeyFn<'a> = dyn Fn(&[Option<String>]) -> (String, Option<f64>) + 'a;

/// What to group by.
pub(super) struct GroupBy<'a> {
    pub(super) key: &'a KeyFn<'a>,
    pub(super) y: Option<usize>,
    pub(super) series: Option<usize>,
    pub(super) agg: Agg,
    /// Series beyond this are folded into "Other".
    pub(super) max_series: usize,
    pub(super) sort: Sort,
    /// Categories beyond this are summed into "Other (n)".
    pub(super) limit: Option<usize>,
}

/// Grouped values: categories (X) in their chosen order, series names, and the value of each
/// (category, series) pair.
pub(super) struct Grouped {
    pub(super) categories: Vec<String>,
    /// Positions on a number or time axis (`None` for "Other" and unparsable values).
    pub(super) pos: Vec<Option<f64>>,
    pub(super) series: Vec<String>,
    pub(super) values: HashMap<(usize, usize), f64>,
}

impl Grouped {
    pub(super) fn get(&self, ci: usize, si: usize) -> Option<f64> {
        self.values.get(&(ci, si)).copied()
    }

    pub(super) fn total(&self, ci: usize) -> f64 {
        (0..self.series.len())
            .filter_map(|si| self.get(ci, si))
            .sum()
    }

    pub(super) fn folded(&self) -> bool {
        self.categories.iter().any(|c| c.starts_with("Other ("))
    }
}

pub(super) fn group(result: &ResultSet, by: &GroupBy) -> Grouped {
    let mut cat_order: Vec<String> = Vec::new();
    let mut cat_pos: Vec<Option<f64>> = Vec::new();
    let mut cat_at: HashMap<String, usize> = HashMap::new();
    let mut ser_order: Vec<String> = Vec::new();
    let mut ser_at: HashMap<String, usize> = HashMap::new();
    let mut acc: HashMap<(usize, usize), Acc> = HashMap::new();
    let agg = if by.y.is_none() { Agg::Count } else { by.agg };
    for row in &result.rows {
        let (c, at) = (by.key)(row);
        let s = by.series.map_or_else(String::new, |i| key(row, i));
        let ci = *cat_at.entry(c.clone()).or_insert_with(|| {
            cat_order.push(c);
            cat_pos.push(at);
            cat_order.len() - 1
        });
        let si = *ser_at.entry(s.clone()).or_insert_with(|| {
            ser_order.push(s);
            ser_order.len() - 1
        });
        let entry = acc.entry((ci, si)).or_insert(Acc::EMPTY);
        match (agg, by.y) {
            (Agg::Count, _) | (_, None) => entry.add(1.0),
            (_, Some(y)) => {
                if let Some(v) = cell_number(row, y) {
                    entry.add(v);
                }
            },
        }
    }
    let mut values: HashMap<(usize, usize), f64> = acc
        .into_iter()
        .filter_map(|(k, a)| a.value(agg).map(|v| (k, v)))
        .collect();

    // Series beyond the limit are folded into "Other" (largest totals kept).
    if ser_order.len() > by.max_series {
        let total = |s: usize| -> f64 {
            values
                .iter()
                .filter(|((_, si), _)| *si == s)
                .map(|(_, v)| *v)
                .sum()
        };
        let mut series_ix: Vec<usize> = (0..ser_order.len()).collect();
        series_ix.sort_by(|a, b| total(*b).total_cmp(&total(*a)));
        let keep: Vec<usize> = series_ix[..by.max_series - 1].to_vec();
        let mut folded: HashMap<(usize, usize), f64> = HashMap::new();
        for ((ci, si), v) in values.drain() {
            let to = keep
                .iter()
                .position(|k| *k == si)
                .unwrap_or(by.max_series - 1);
            *folded.entry((ci, to)).or_insert(0.0) += v;
        }
        values = folded;
        let mut names: Vec<String> = keep.iter().map(|k| ser_order[*k].clone()).collect();
        names.push("Other".to_owned());
        ser_order = names;
    }

    let total = |ci: usize| -> f64 {
        values
            .iter()
            .filter(|((c, _), _)| *c == ci)
            .map(|(_, v)| *v)
            .sum()
    };
    let mut cats: Vec<usize> = (0..cat_order.len()).collect();
    match by.sort {
        Sort::Result => {},
        Sort::Value => cats.sort_by(|a, b| total(*b).total_cmp(&total(*a))),
        Sort::Label => cats.sort_by(|a, b| label_cmp(&cat_order[*a], &cat_order[*b])),
        Sort::Position => cats.sort_by(|a, b| match (cat_pos[*a], cat_pos[*b]) {
            (Some(x), Some(y)) => x.total_cmp(&y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => label_cmp(&cat_order[*a], &cat_order[*b]),
        }),
    }
    let keep: Vec<usize> = match by.limit {
        Some(n) if cats.len() > n => {
            let mut by_value = cats.clone();
            by_value.sort_by(|a, b| total(*b).total_cmp(&total(*a)));
            let kept: Vec<usize> = by_value[..n].to_vec();
            cats.iter().copied().filter(|c| kept.contains(c)).collect()
        },
        _ => cats.clone(),
    };
    let mut categories = Vec::new();
    let mut pos = Vec::new();
    let mut out: HashMap<(usize, usize), f64> = HashMap::new();
    for (new_ci, ci) in keep.iter().enumerate() {
        categories.push(cat_order[*ci].clone());
        pos.push(cat_pos[*ci]);
        for si in 0..ser_order.len() {
            if let Some(v) = values.get(&(*ci, si)) {
                out.insert((new_ci, si), *v);
            }
        }
    }
    if keep.len() < cats.len() {
        let at = categories.len();
        for ci in cats.iter().filter(|c| !keep.contains(c)) {
            for si in 0..ser_order.len() {
                if let Some(v) = values.get(&(*ci, si)) {
                    *out.entry((at, si)).or_insert(0.0) += v;
                }
            }
        }
        categories.push(format!("Other ({})", cats.len() - keep.len()));
        pos.push(None);
    }
    Grouped {
        categories,
        pos,
        series: ser_order,
        values: out,
    }
}
