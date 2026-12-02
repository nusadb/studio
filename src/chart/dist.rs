//! Charts of how numbers spread: scatter (with bubbles and trend lines), histogram, box plot,
//! violin and density.

use std::collections::HashMap;

use super::stat::{self, BoxStats};
use super::view::XAxis;
use super::{
    Bar, Chart, HISTOGRAM_BINS, Key, Kind, Line, MAX_SERIES, NEUTRAL, Options, Order, PAPER, Point,
    Probe, Tick, axis, category_ticks, cell_number, column, exact, key, reference_lines,
    series_index,
};
use crate::backend::ResultSet;

/// Scatter dots kept at most; a view draws an even sample of those in its window.
const MAX_DOTS: usize = 200_000;

/// Clip the segment `a`–`b` to the unit square (Liang–Barsky).
fn clip(a: (f64, f64), b: (f64, f64)) -> Option<((f64, f64), (f64, f64))> {
    let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
    let d = (b.0 - a.0, b.1 - a.1);
    for (p, q) in [(-d.0, a.0), (d.0, 1.0 - a.0), (-d.1, a.1), (d.1, 1.0 - a.1)] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
        }
    }
    (t0 <= t1).then_some((
        (a.0 + t0 * d.0, a.1 + t0 * d.1),
        (a.0 + t1 * d.0, a.1 + t1 * d.1),
    ))
}

/// Series names for a column, in order of first appearance, folded past `max` into "Other".
fn series_of(result: &ResultSet, col: Option<usize>, max: usize) -> (Vec<String>, Vec<usize>) {
    let mut names: Vec<String> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut per_row = Vec::with_capacity(result.rows.len());
    for row in &result.rows {
        let Some(c) = col else {
            per_row.push(0);
            continue;
        };
        let k = key(row, c);
        let i = *at.entry(k.clone()).or_insert_with(|| {
            names.push(k);
            names.len() - 1
        });
        per_row.push(i.min(max - 1));
    }
    if names.len() > max {
        names.truncate(max);
        names[max - 1] = "Other".to_owned();
    }
    (names, per_row)
}

#[allow(clippy::too_many_lines)]
pub fn scatter(result: &ResultSet, o: &Options, chart: &mut Chart) {
    let Some(y) = o.y else {
        chart.note = "Pick a Y column.".to_owned();
        return;
    };
    chart.y_title = column(result, y);
    let (names, per_row) = series_of(result, o.series, MAX_SERIES);
    let mut dots: Vec<(f64, f64, usize, Option<f64>)> = Vec::new();
    for (row, s) in result.rows.iter().zip(&per_row) {
        let (Some(a), Some(b)) = (cell_number(row, o.x), cell_number(row, y)) else {
            continue;
        };
        let size = o.size.and_then(|c| cell_number(row, c));
        if o.size.is_some() && size.is_none() {
            continue;
        }
        dots.push((a, b, *s, size));
    }
    if dots.is_empty() {
        chart.note = "Scatter needs numbers in both columns.".to_owned();
        return;
    }
    if o.series.is_some() {
        chart.legend = names
            .iter()
            .enumerate()
            .map(|(i, n)| Key::new(n.clone(), i))
            .collect();
    }
    let (xlo, xhi, xt) = axis::value_axis(dots.iter().map(|p| p.0), false);
    let (ylo, yhi, yt) = axis::value_axis(dots.iter().map(|p| p.1), false);
    chart.x_ticks = xt;
    chart.y_ticks = yt;
    chart.x_axis = XAxis::Values {
        lo: xlo,
        hi: xhi,
        time: false,
    };
    let sx = |v: f64| (v - xlo) / (xhi - xlo);
    let sy = |v: f64| (v - ylo) / (yhi - ylo);
    let (slo, shi) = dots
        .iter()
        .filter_map(|d| d.3)
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
            (lo.min(v), hi.max(v))
        });
    let radius = |v: Option<f64>| match v {
        Some(v) if shi > slo => 3.0 + 19.0 * ((v - slo) / (shi - slo)).sqrt(),
        Some(_) => 8.0,
        None => 0.0,
    };
    let mut header = vec![chart.x_title.clone(), chart.y_title.clone()];
    if let Some(c) = o.size {
        header.push(column(result, c));
    }
    if o.series.is_some() {
        header.push(column(result, o.series.unwrap_or(0)));
    }
    chart.table.push(header);
    let step = dots.len().div_ceil(MAX_DOTS);
    let mut shown: Vec<&(f64, f64, usize, Option<f64>)> = dots.iter().step_by(step).collect();
    // Large bubbles first so small ones stay on top.
    shown.sort_by(|a, b| radius(b.3).total_cmp(&radius(a.3)));
    for (a, b, s, size) in &dots {
        let mut row = vec![exact(*a), exact(*b)];
        if let Some(v) = size {
            row.push(exact(*v));
        }
        if o.series.is_some() {
            row.push(names.get(*s).cloned().unwrap_or_default());
        }
        chart.table.push(row);
    }
    let size_name = o.size.map(|c| column(result, c));
    chart.points = shown
        .into_iter()
        .map(|(a, b, s, size)| {
            let mut label = match names.get(*s) {
                Some(n) if o.series.is_some() => format!("{n}: {}, {}", exact(*a), exact(*b)),
                _ => format!("{}, {}", exact(*a), exact(*b)),
            };
            if let (Some(v), Some(n)) = (size, &size_name) {
                label.push_str(&format!(" · {n} {}", exact(*v)));
            }
            Point {
                x: sx(*a),
                y: sy(*b),
                label,
                series: series_index(*s),
                r: radius(*size),
            }
        })
        .collect();
    if o.trend {
        let groups = if o.series.is_some() { names.len() } else { 1 };
        #[allow(clippy::needless_range_loop)]
        for si in 0..groups {
            let pts: Vec<(f64, f64)> = dots
                .iter()
                .filter(|d| d.2 == si)
                .map(|d| (d.0, d.1))
                .collect();
            let Some(fit) = stat::least_squares(&pts) else {
                continue;
            };
            let lo = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
            let hi = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
            let a = (sx(lo), sy(fit.slope * lo + fit.intercept));
            let b = (sx(hi), sy(fit.slope * hi + fit.intercept));
            if let Some((a, b)) = clip(a, b) {
                chart
                    .lines
                    .push(Line::stroke(vec![vec![a, b]], series_index(si), 2.0));
            }
            let sign = if fit.intercept < 0.0 { "−" } else { "+" };
            let who = if o.series.is_some() {
                format!("{}\n", names[si])
            } else {
                String::new()
            };
            chart.stats.push(Key {
                name: format!(
                    "{who}y = {}x {sign} {}\nR² {:.3}",
                    exact(fit.slope),
                    exact(fit.intercept.abs()),
                    fit.r2
                ),
                series: if o.series.is_some() {
                    series_index(si)
                } else {
                    NEUTRAL
                },
                line: true,
            });
        }
    }
    if o.refs {
        let ys: Vec<f64> = dots.iter().map(|d| d.1).collect();
        reference_lines(chart, &ys, &sy, false);
    }
    let skipped = result.rows.len() - dots.len();
    let mut note = Vec::new();
    if skipped > 0 {
        note.push(format!("{skipped} rows without numbers are left out."));
    }
    if step > 1 {
        note.push(format!("Showing every {step}th of {} points.", dots.len()));
    }
    chart.note = note.join(" ");
}

/// Freedman–Diaconis bins for sorted `v`, between 5 and 50.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn auto_bins(sorted: &[f64]) -> usize {
    let iqr = stat::quantile(sorted, 0.75) - stat::quantile(sorted, 0.25);
    let span = sorted[sorted.len() - 1] - sorted[0];
    if iqr <= 0.0 || span <= 0.0 {
        return HISTOGRAM_BINS;
    }
    let width = 2.0 * iqr / (sorted.len() as f64).cbrt();
    ((span / width).ceil() as usize).clamp(5, 50)
}

pub fn histogram(result: &ResultSet, o: &Options, chart: &mut Chart) {
    chart.y_title = "rows".to_owned();
    let mut values: Vec<f64> = result
        .rows
        .iter()
        .filter_map(|r| cell_number(r, o.x))
        .collect();
    if values.is_empty() {
        chart.note = "A histogram needs a numeric column.".to_owned();
        return;
    }
    values.sort_by(f64::total_cmp);
    let lo = values[0];
    let hi = values[values.len() - 1];
    let bins = if hi > lo {
        if o.bins > 0 {
            o.bins
        } else {
            auto_bins(&values)
        }
    } else {
        1
    };
    #[allow(clippy::cast_precision_loss)]
    let width = if hi > lo {
        (hi - lo) / bins as f64
    } else {
        1.0
    };
    let mut counts = vec![0_u64; bins];
    for v in &values {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let at = (((v - lo) / width) as usize).min(bins - 1);
        counts[at] += 1;
    }
    // The density curve, scaled to counts per bin.
    #[allow(clippy::cast_precision_loss)]
    let n = values.len() as f64;
    let curve: Option<(Vec<f64>, Vec<f64>)> = (o.curve && hi > lo).then(|| {
        let grid = stat::grid(lo, hi, 120);
        let bw = stat::bandwidth(&values);
        let d = stat::kde(&values, &grid, bw);
        (grid, d.into_iter().map(|v| v * n * width).collect())
    });
    #[allow(clippy::cast_precision_loss)]
    let top_count = counts.iter().copied().max().unwrap_or(0) as f64;
    let peak = curve
        .as_ref()
        .map_or(0.0, |c| c.1.iter().copied().fold(0.0, f64::max))
        .max(top_count);
    let (_, top, ticks) = axis::value_axis([0.0, peak].into_iter(), true);
    chart.y_ticks = ticks;
    let range = hi - lo;
    let sx = |v: f64| if range > 0.0 { (v - lo) / range } else { 0.5 };
    chart
        .table
        .push(vec!["from".to_owned(), "to".to_owned(), "rows".to_owned()]);
    #[allow(clippy::cast_precision_loss)]
    for (i, c) in counts.iter().enumerate() {
        let from = lo + width * i as f64;
        let mut bar = Bar::new(
            i as f64 / bins as f64,
            (i + 1) as f64 / bins as f64,
            0.0,
            *c as f64 / top,
            0,
        );
        bar.label = format!("{} to {}", exact(from), exact(from + width));
        bar.value = c.to_string();
        chart.bars.push(bar);
        chart
            .table
            .push(vec![exact(from), exact(from + width), c.to_string()]);
    }
    let (s, e, t) = axis::value_axis([lo, hi].into_iter(), false);
    // Value ticks placed on the bins' scale (which runs exactly lo..hi).
    chart.x_ticks = t
        .into_iter()
        .map(|tick| {
            let v = s + tick.at * (e - s);
            Tick {
                at: sx(v),
                label: tick.label,
            }
        })
        .filter(|t| (-1e-9..=1.0 + 1e-9).contains(&t.at))
        .collect();
    chart.x_axis = XAxis::Values {
        lo,
        hi,
        time: false,
    };
    if let Some((grid, d)) = curve {
        let pts = grid
            .iter()
            .zip(&d)
            .map(|(g, v)| (sx(*g), v / top))
            .collect();
        chart.lines.push(Line::stroke(vec![pts], 1, 2.0));
    }
    if o.refs {
        reference_lines(chart, &values, &sx, true);
    }
    let skipped = result.rows.len() - values.len();
    if skipped > 0 {
        chart.note = format!("{skipped} rows without a number are left out.");
    }
}

/// Values of column `x` grouped by the Group column (all rows in one group without it).
fn grouped_values(result: &ResultSet, o: &Options) -> Vec<(String, Vec<f64>)> {
    let mut groups: Vec<(String, Vec<f64>)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for row in &result.rows {
        let Some(v) = cell_number(row, o.x) else {
            continue;
        };
        let name = o
            .series
            .map_or_else(|| column(result, o.x), |c| key(row, c));
        let i = *at.entry(name.clone()).or_insert_with(|| {
            groups.push((name, Vec::new()));
            groups.len() - 1
        });
        groups[i].1.push(v);
    }
    for g in &mut groups {
        g.1.sort_by(f64::total_cmp);
    }
    groups
}

fn describe(s: &BoxStats) -> String {
    format!(
        "n {} · min {} · q1 {} · median {} · q3 {} · max {} · mean {}",
        s.n,
        exact(s.min),
        exact(s.q1),
        exact(s.median),
        exact(s.q3),
        exact(s.max),
        exact(s.mean)
    )
}

/// Box plot and violin: one shape per group along X.
#[allow(clippy::too_many_lines)]
pub fn boxes(result: &ResultSet, o: &Options, chart: &mut Chart) {
    const MAX_GROUPS: usize = 500;
    const MAX_OUTLIERS: usize = 300;
    let mut groups = grouped_values(result, o);
    chart.y_title = column(result, o.x);
    chart.x_title = o.series.map(|c| column(result, c)).unwrap_or_default();
    if groups.is_empty() {
        chart.note = "Pick a numeric Values column.".to_owned();
        return;
    }
    let dropped = groups.len().saturating_sub(MAX_GROUPS);
    if dropped > 0 {
        groups.sort_by_key(|g| std::cmp::Reverse(g.1.len()));
        groups.truncate(MAX_GROUPS);
    }
    let mut stats: Vec<(String, Vec<f64>, BoxStats)> = groups
        .into_iter()
        .map(|(n, v)| {
            let s = stat::box_stats(&v);
            (n, v, s)
        })
        .collect();
    match o.order {
        Order::Value => stats.sort_by(|a, b| b.2.median.total_cmp(&a.2.median)),
        Order::Label => stats.sort_by(|a, b| super::label_cmp(&a.0, &b.0)),
        Order::Result => {},
    }
    let violin = o.kind == Kind::Violin;
    // Violins reach a little past the data, as their curves do.
    let curves: Vec<Option<(Vec<f64>, Vec<f64>)>> = stats
        .iter()
        .map(|(_, v, s)| {
            if !violin || s.max <= s.min {
                return None;
            }
            let bw = stat::bandwidth(v);
            let grid = stat::grid(s.min - bw, s.max + bw, 80);
            let d = stat::kde(v, &grid, bw);
            Some((grid, d))
        })
        .collect();
    let extent = stats.iter().zip(&curves).flat_map(|((_, _, s), c)| {
        let (a, b) = c
            .as_ref()
            .map_or((s.min, s.max), |c| (c.0[0], c.0[c.0.len() - 1]));
        [a, b]
    });
    let (lo, hi, ticks) = axis::value_axis(extent, false);
    chart.y_ticks = ticks;
    let sy = |v: f64| (v - lo) / (hi - lo);
    #[allow(clippy::cast_precision_loss)]
    let n = stats.len() as f64;
    chart.table.push(
        [
            "group", "n", "min", "q1", "median", "q3", "max", "mean", "outliers",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect(),
    );
    for (gi, ((name, _, s), curve)) in stats.iter().zip(&curves).enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let cx = (gi as f64 + 0.5) / n;
        let colour = series_index(gi);
        // Boxes no wider than 90 px, however few the groups.
        let half = (0.25 / n).min(45.0 / o.width.max(1.0));
        match curve {
            Some((grid, d)) => {
                let peak = d.iter().copied().fold(0.0, f64::max).max(1e-12);
                let width = (0.42 / n).min(90.0 / o.width.max(1.0));
                let mut outline: Vec<(f64, f64)> = grid
                    .iter()
                    .zip(d)
                    .map(|(g, v)| (cx + width * v / peak, sy(*g)))
                    .collect();
                outline.extend(
                    grid.iter()
                        .zip(d)
                        .rev()
                        .map(|(g, v)| (cx - width * v / peak, sy(*g))),
                );
                chart
                    .lines
                    .push(Line::fill(vec![outline.clone()], colour, 0.35));
                outline.push(outline[0]);
                chart.lines.push(Line::stroke(vec![outline], colour, 1.5));
                // The quartiles as a narrow bar and the median as a dot, inside the violin.
                let w = (0.035 / n).max(0.002);
                let mut iqr = Bar::new(cx - w, cx + w, sy(s.q1), sy(s.q3) - sy(s.q1), NEUTRAL);
                iqr.opacity = 0.85;
                chart.bars.push(iqr);
                chart.lines.push(Line::stroke(
                    vec![vec![(cx, sy(s.low)), (cx, sy(s.high))]],
                    NEUTRAL,
                    1.0,
                ));
                chart.points.push(Point {
                    x: cx,
                    y: sy(s.median),
                    label: format!("{name} median {}", exact(s.median)),
                    series: PAPER,
                    r: 3.0,
                });
                // An invisible box over the whole violin carries its tooltip.
                let mut hover = Bar::new(cx - width, cx + width, 0.0, 1.0, colour);
                hover.opacity = 0.0;
                hover.label = name.clone();
                hover.value = describe(s);
                chart.bars.insert(0, hover);
            },
            None => {
                let mut body = Bar::new(
                    cx - half,
                    cx + half,
                    sy(s.q1),
                    (sy(s.q3) - sy(s.q1)).max(0.0),
                    colour,
                );
                body.opacity = 0.28;
                body.outline = true;
                body.label = name.clone();
                body.value = describe(s);
                chart.bars.push(body);
                let cap = half * 0.5;
                chart.lines.push(Line::stroke(
                    vec![
                        vec![(cx, sy(s.q3)), (cx, sy(s.high))],
                        vec![(cx - cap, sy(s.high)), (cx + cap, sy(s.high))],
                        vec![(cx, sy(s.q1)), (cx, sy(s.low))],
                        vec![(cx - cap, sy(s.low)), (cx + cap, sy(s.low))],
                    ],
                    colour,
                    1.5,
                ));
                chart.lines.push(Line::stroke(
                    vec![vec![(cx - half, sy(s.median)), (cx + half, sy(s.median))]],
                    colour,
                    2.5,
                ));
                let step = s.outliers.len().div_ceil(MAX_OUTLIERS).max(1);
                for v in s.outliers.iter().step_by(step) {
                    chart.points.push(Point {
                        x: cx,
                        y: sy(*v),
                        label: format!("{name} outlier {}", exact(*v)),
                        series: colour,
                        r: 2.5,
                    });
                }
                chart.points.push(Point {
                    x: cx,
                    y: sy(s.mean),
                    label: format!("{name} mean {}", exact(s.mean)),
                    series: NEUTRAL,
                    r: 2.5,
                });
            },
        }
        chart.table.push(vec![
            name.clone(),
            s.n.to_string(),
            exact(s.min),
            exact(s.q1),
            exact(s.median),
            exact(s.q3),
            exact(s.max),
            exact(s.mean),
            s.outliers.len().to_string(),
        ]);
    }
    let labels: Vec<String> = stats.iter().map(|s| s.0.clone()).collect();
    chart.x_ticks = category_ticks(&labels, o.width);
    #[allow(clippy::cast_precision_loss)]
    let n = labels.len() as f64;
    chart.x_axis = XAxis::Categories(
        labels
            .iter()
            .enumerate()
            .map(|(i, l)| {
                #[allow(clippy::cast_precision_loss)]
                let at = (i as f64 + 0.5) / n;
                (at, l.clone())
            })
            .collect(),
    );
    if dropped > 0 {
        chart.note = format!("The {MAX_GROUPS} largest groups are shown; {dropped} left out.");
    }
}

/// Density: a smoothed distribution per group, on one value axis.
pub fn density(result: &ResultSet, o: &Options, chart: &mut Chart) {
    let mut groups = grouped_values(result, o);
    chart.y_title = "density".to_owned();
    if groups.is_empty() {
        chart.note = "Pick a numeric Values column.".to_owned();
        return;
    }
    if groups.len() > MAX_SERIES {
        groups.sort_by_key(|g| std::cmp::Reverse(g.1.len()));
        groups.truncate(MAX_SERIES);
        chart.note = format!("The {MAX_SERIES} largest groups are shown.");
    }
    let bws: Vec<f64> = groups.iter().map(|g| stat::bandwidth(&g.1)).collect();
    let lo = groups
        .iter()
        .zip(&bws)
        .map(|(g, bw)| g.1[0] - 3.0 * bw)
        .fold(f64::INFINITY, f64::min);
    let hi = groups
        .iter()
        .zip(&bws)
        .map(|(g, bw)| g.1[g.1.len() - 1] + 3.0 * bw)
        .fold(f64::NEG_INFINITY, f64::max);
    let grid = stat::grid(lo, hi, 160);
    let curves: Vec<Vec<f64>> = groups
        .iter()
        .zip(&bws)
        .map(|(g, bw)| stat::kde(&g.1, &grid, *bw))
        .collect();
    let peak = curves.iter().flatten().copied().fold(0.0, f64::max);
    let (_, top, yt) = axis::value_axis([0.0, peak].into_iter(), true);
    // The curves fill the plot: the axis runs exactly over them, ticks inside.
    let (xs, xe) = (lo, hi);
    let (ts, te, xt) = axis::value_axis([lo, hi].into_iter(), false);
    chart.y_ticks = yt;
    chart.x_ticks = xt
        .into_iter()
        .map(|t| Tick {
            at: (ts + t.at * (te - ts) - xs) / (xe - xs),
            label: t.label,
        })
        .filter(|t| (-1e-9..=1.0 + 1e-9).contains(&t.at))
        .collect();
    chart.x_axis = XAxis::Values {
        lo: xs,
        hi: xe,
        time: false,
    };
    let sx = |v: f64| (v - xs) / (xe - xs);
    let at: Vec<f64> = grid.iter().map(|g| sx(*g)).collect();
    for (gi, d) in curves.iter().enumerate() {
        let pts: Vec<(f64, f64)> = at.iter().zip(d).map(|(x, v)| (*x, v / top)).collect();
        let mut poly = pts.clone();
        poly.push((at[at.len() - 1], 0.0));
        poly.push((at[0], 0.0));
        // Overlaid curves keep light fills so every outline stays readable.
        let fill = if curves.len() > 2 { 0.05 } else { 0.16 };
        chart
            .lines
            .push(Line::fill(vec![poly], series_index(gi), fill));
        chart
            .lines
            .push(Line::stroke(vec![pts], series_index(gi), 2.0));
    }
    let named = o.series.is_some();
    if named {
        chart.legend = groups
            .iter()
            .enumerate()
            .map(|(i, g)| Key {
                line: true,
                ..Key::new(format!("{} (n {})", g.0, g.1.len()), i)
            })
            .collect();
    }
    let mut header = vec![chart.x_title.clone()];
    header.extend(groups.iter().map(|g| g.0.clone()));
    chart.table.push(header);
    for (i, g) in grid.iter().enumerate().step_by(4) {
        let mut row = vec![exact(*g)];
        row.extend(curves.iter().map(|c| format!("{:.6}", c[i])));
        chart.table.push(row);
    }
    if o.refs && !named {
        reference_lines(chart, &groups[0].1, &sx, true);
    }
    if !named {
        let s = stat::box_stats(&groups[0].1);
        chart.stats.push(Key {
            name: format!(
                "n {}\nmean {}\nmedian {}\nbandwidth {}",
                exact(f64::from(u32::try_from(s.n).unwrap_or(u32::MAX))),
                exact(s.mean),
                exact(s.median),
                exact(bws[0])
            ),
            series: NEUTRAL,
            line: false,
        });
    }
    chart.probe = Probe::Curves {
        at,
        xs: grid,
        names: if named {
            groups.iter().map(|g| g.0.clone()).collect()
        } else {
            vec![String::new()]
        },
        ys: curves,
    };
}
