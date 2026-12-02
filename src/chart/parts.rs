//! Charts of parts of a whole: Pareto (largest first with the running share), funnel (stages
//! and what each keeps), pie and treemap.

use super::{
    Bar, Chart, GroupBy, Key, Line, MAX_BARS, MAX_SERIES, NEUTRAL, Note, Options, Order, Point,
    Slice, Sort, Tick, axis, category_axis, category_ticks, column, effective_agg, exact, fmt,
    group, scale_of, series_index, x_key, y_title,
};
use crate::backend::ResultSet;
use axis::Bucket;

/// Pareto: groups largest first with the cumulative share on the right.
pub fn pareto(result: &ResultSet, o: &Options, chart: &mut Chart) {
    let agg = effective_agg(o);
    let scale = scale_of(result, o.x);
    let key = |row: &[Option<String>]| x_key(row, o.x, scale, Bucket::None);
    let by = GroupBy {
        key: &key,
        y: o.y,
        series: None,
        agg,
        max_series: 1,
        sort: Sort::Value,
        // Every group: the 80 % count must not include a folded "Other". Many groups pan.
        limit: o.top.or(Some(MAX_BARS)),
    };
    let g = group(result, &by);
    chart.y_title = y_title(result, o.y, agg);
    let parts: Vec<(String, f64)> = g
        .categories
        .iter()
        .enumerate()
        .filter_map(|(ci, c)| g.get(ci, 0).map(|v| (c.clone(), v)))
        .filter(|(_, v)| *v > 0.0)
        .collect();
    let total: f64 = parts.iter().map(|p| p.1).sum();
    if parts.is_empty() || total <= 0.0 {
        chart.note = "A Pareto chart needs positive values.".to_owned();
        return;
    }
    let (lo, hi, ticks) = axis::value_axis(parts.iter().map(|p| p.1), true);
    chart.y_ticks = ticks;
    chart.y2_ticks = axis::percent_ticks();
    chart.y2_title = "cumulative %".to_owned();
    let labels: Vec<String> = parts.iter().map(|p| p.0.clone()).collect();
    chart.x_ticks = category_ticks(&labels, o.width);
    chart.x_axis = category_axis(&labels);
    #[allow(clippy::cast_precision_loss)]
    let n = parts.len() as f64;
    let mut run = 0.0;
    let mut line = Vec::new();
    let mut reached: Option<usize> = None;
    chart.table.push(vec![
        chart.x_title.clone(),
        chart.y_title.clone(),
        "cumulative %".to_owned(),
    ]);
    for (i, (label, v)) in parts.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let x = (i as f64 + 0.5) / n;
        let top = (v - lo) / (hi - lo);
        #[allow(clippy::cast_precision_loss)]
        let mut bar = Bar::new((i as f64 + 0.14) / n, (i as f64 + 0.86) / n, 0.0, top, 0);
        bar.label = label.clone();
        bar.value = exact(*v);
        chart.bars.push(bar);
        run += v;
        let share = run / total;
        if reached.is_none() && share >= 0.8 - 1e-9 {
            reached = Some(i + 1);
        }
        line.push((x, share));
        chart.points.push(Point {
            x,
            y: share,
            label: format!("{label}: {:.1} % cumulative", share * 100.0),
            series: 1,
            r: 3.5,
        });
        chart.table.push(vec![
            label.clone(),
            exact(*v),
            format!("{:.1} %", share * 100.0),
        ]);
    }
    chart.lines.push(Line::stroke(vec![line], 1, 2.0));
    chart.lines.push(Line {
        pinned: true,
        ..Line::dashed(vec![vec![(0.0, 0.8), (1.0, 0.8)]])
    });
    chart.notes.push(Note {
        x: 1.0,
        y: 0.8,
        text: "80 %".to_owned(),
        align: 1,
        valign: -1,
        series: NEUTRAL,
        pinned: true,
    });
    chart.legend = vec![
        Key::new(chart.y_title.clone(), 0),
        Key {
            line: true,
            ..Key::new("cumulative % (right)", 1)
        },
    ];
    if let Some(k) = reached {
        chart.stats.push(Key {
            name: format!("80 % of the total comes from {k} of {} groups", parts.len()),
            series: NEUTRAL,
            line: false,
        });
    }
    if g.folded() {
        chart.note = "Smaller groups are summed into Other.".to_owned();
    }
}

/// Funnel: stages top to bottom, each as wide as its value, with the share kept.
pub fn funnel(result: &ResultSet, o: &Options, chart: &mut Chart) {
    let agg = effective_agg(o);
    let key = |row: &[Option<String>]| (super::key(row, o.x), None);
    let by = GroupBy {
        key: &key,
        y: o.y,
        series: None,
        agg,
        max_series: 1,
        sort: if o.order == Order::Value {
            Sort::Value
        } else {
            Sort::Result
        },
        limit: Some(o.top.unwrap_or(12)),
    };
    let g = group(result, &by);
    chart.y_title = y_title(result, o.y, agg);
    let stages: Vec<(String, f64)> = g
        .categories
        .iter()
        .enumerate()
        .filter_map(|(ci, c)| g.get(ci, 0).map(|v| (c.clone(), v.max(0.0))))
        .collect();
    let max = stages.iter().map(|s| s.1).fold(0.0, f64::max);
    if stages.is_empty() || max <= 0.0 {
        chart.note = "A funnel needs positive values.".to_owned();
        return;
    }
    #[allow(clippy::cast_precision_loss)]
    let n = stages.len() as f64;
    let first = stages[0].1;
    chart.table.push(vec![
        chart.x_title.clone(),
        chart.y_title.clone(),
        "% of first".to_owned(),
        "% of previous".to_owned(),
    ]);
    for (i, (label, v)) in stages.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let i_f = i as f64;
        let w = 0.7 * v / max;
        let band = 1.0 / n;
        let y0 = 1.0 - (i_f + 1.0) * band + band * 0.1;
        let mut bar = Bar::new(0.36 - w / 2.0, 0.36 + w / 2.0, y0, band * 0.8, 0);
        let of_first = if first > 0.0 { v / first * 100.0 } else { 0.0 };
        let prev = if i > 0 { stages[i - 1].1 } else { *v };
        let of_prev = if prev > 0.0 { v / prev * 100.0 } else { 0.0 };
        bar.label = label.clone();
        bar.value = format!("{} · {of_first:.1} % of first", exact(*v));
        bar.caption = exact(*v);
        bar.opacity = 1.0 - 0.5 * (i_f / n);
        chart.bars.push(bar);
        chart.notes.push(Note {
            x: 0.73,
            y: y0 + band * 0.4,
            text: if i == 0 {
                "100 %".to_owned()
            } else {
                format!("{of_first:.0} % of first, {of_prev:.0} % of previous")
            },
            align: -1,
            valign: 0,
            series: NEUTRAL,
            pinned: false,
        });
        chart.table.push(vec![
            label.clone(),
            exact(*v),
            format!("{of_first:.1} %"),
            format!("{of_prev:.1} %"),
        ]);
    }
    let labels: Vec<String> = stages.iter().map(|s| s.0.clone()).collect();
    chart.y_ticks = labels
        .iter()
        .enumerate()
        .map(|(i, l)| {
            #[allow(clippy::cast_precision_loss)]
            let at = 1.0 - (i as f64 + 0.5) / n;
            Tick {
                at,
                label: l.clone(),
            }
        })
        .collect();
    chart.axes = false;
    chart.y_grid = false;
    if g.folded() {
        chart.note = "Later stages are summed into Other.".to_owned();
    }
}

/// An SVG arc path for a slice from `a0` to `a1` (radians, 0 at the top, clockwise), as a donut
/// with outer radius 96 and inner radius 56 on a 200 × 200 box.
fn arc(a0: f64, a1: f64) -> String {
    let (r1, r0) = (96.0, 56.0);
    let p = |r: f64, a: f64| (100.0 + r * a.sin(), 100.0 - r * a.cos());
    // A full circle cannot be one arc: split it in two.
    if a1 - a0 >= std::f64::consts::TAU - 1e-9 {
        let mid = a0 + std::f64::consts::PI;
        return format!("{} {}", arc(a0, mid), arc(mid, a1));
    }
    let large = i32::from(a1 - a0 > std::f64::consts::PI);
    let (x0, y0) = p(r1, a0);
    let (x1, y1) = p(r1, a1);
    let (x2, y2) = p(r0, a1);
    let (x3, y3) = p(r0, a0);
    format!(
        "M {x0:.2} {y0:.2} A {r1} {r1} 0 {large} 1 {x1:.2} {y1:.2} L {x2:.2} {y2:.2} A {r0} {r0} 0 {large} 0 {x3:.2} {y3:.2} Z"
    )
}

pub fn pie(result: &ResultSet, o: &Options, chart: &mut Chart) {
    let agg = effective_agg(o);
    chart.y_title = y_title(result, o.y, agg);
    chart.axes = false;
    let key = |row: &[Option<String>]| (super::key(row, o.x), None);
    let by = GroupBy {
        key: &key,
        y: o.y,
        series: None,
        agg,
        max_series: 1,
        sort: match o.order {
            Order::Label => Sort::Label,
            Order::Value => Sort::Value,
            Order::Result => Sort::Result,
        },
        limit: Some(o.top.unwrap_or(MAX_SERIES - 1)),
    };
    let g = group(result, &by);
    let parts: Vec<(String, f64)> = g
        .categories
        .iter()
        .enumerate()
        .filter_map(|(ci, c)| g.get(ci, 0).map(|v| (c.clone(), v)))
        .filter(|(_, v)| *v > 0.0)
        .collect();
    let total: f64 = parts.iter().map(|p| p.1).sum();
    if parts.is_empty() || total <= 0.0 {
        chart.note = "A pie needs positive values.".to_owned();
        return;
    }
    chart.table.push(vec![
        chart.x_title.clone(),
        chart.y_title.clone(),
        "share".to_owned(),
    ]);
    let mut at = 0.0;
    for (i, (label, v)) in parts.iter().enumerate() {
        let share = v / total;
        let a0 = at * std::f64::consts::TAU;
        at += share;
        let a1 = at * std::f64::consts::TAU;
        chart.slices.push(Slice {
            path: arc(a0, a1),
            label: label.clone(),
            value: exact(*v),
            share,
            series: i % MAX_SERIES,
        });
        chart
            .legend
            .push(Key::new(format!("{label}  {:.1} %", share * 100.0), i));
        chart.table.push(vec![
            label.clone(),
            exact(*v),
            format!("{:.1} %", share * 100.0),
        ]);
    }
    if parts.len() < g.categories.len() {
        chart.note = "Zero and negative groups are left out.".to_owned();
    } else if g.folded() {
        chart.note =
            "Smaller slices are summed into Other. Pick Top 10 or Top 20 for more.".to_owned();
    }
}

/// Squarified treemap layout of `values` (descending, positive) in `rect` (x, y, w, h).
fn squarify(values: &[f64], rect: (f64, f64, f64, f64)) -> Vec<(f64, f64, f64, f64)> {
    let total: f64 = values.iter().sum();
    let (x, y, w, h) = rect;
    if values.is_empty() || total <= 0.0 || w <= 0.0 || h <= 0.0 {
        return vec![(x, y, 0.0, 0.0); values.len()];
    }
    let area: Vec<f64> = values.iter().map(|v| v / total * w * h).collect();
    let mut out = Vec::with_capacity(values.len());
    let (mut x, mut y, mut w, mut h) = (x, y, w, h);
    let mut i = 0;
    while i < area.len() {
        let side = w.min(h);
        let worst = |row: &[f64]| {
            let s: f64 = row.iter().sum();
            let max = row.iter().copied().fold(0.0, f64::max);
            let min = row.iter().copied().fold(f64::INFINITY, f64::min);
            (side * side * max / (s * s)).max(s * s / (side * side * min))
        };
        let mut end = i + 1;
        while end < area.len() && worst(&area[i..=end]) <= worst(&area[i..end]) {
            end += 1;
        }
        let row = &area[i..end];
        let s: f64 = row.iter().sum();
        if w >= h {
            // A column at the left.
            let cw = s / h;
            let mut cy = y;
            for a in row {
                let ch = a / cw;
                out.push((x, cy, cw, ch));
                cy += ch;
            }
            x += cw;
            w -= cw;
        } else {
            let rh = s / w;
            let mut cx = x;
            for a in row {
                let rw = a / rh;
                out.push((cx, y, rw, rh));
                cx += rw;
            }
            y += rh;
            h -= rh;
        }
        i = end;
    }
    out
}

/// Treemap: X groups as tiles sized by value; with an Inside column, tiles within tiles.
#[allow(clippy::too_many_lines)]
pub fn treemap(result: &ResultSet, o: &Options, chart: &mut Chart) {
    const MAX_CHILDREN: usize = 12;
    let agg = effective_agg(o);
    chart.y_title = y_title(result, o.y, agg);
    chart.axes = false;
    chart.y_grid = false;
    let key = |row: &[Option<String>]| (super::key(row, o.x), None);
    let by = GroupBy {
        key: &key,
        y: o.y,
        series: o.series,
        agg,
        max_series: usize::MAX,
        sort: Sort::Value,
        limit: Some(o.top.unwrap_or(20)),
    };
    let g = group(result, &by);
    // Parent → children (label, value), positive values only, largest first.
    let mut parents: Vec<(String, Vec<(String, f64)>)> = g
        .categories
        .iter()
        .enumerate()
        .map(|(ci, c)| {
            let mut kids: Vec<(String, f64)> = (0..g.series.len())
                .filter_map(|si| {
                    g.get(ci, si)
                        .filter(|v| *v > 0.0)
                        .map(|v| (g.series[si].clone(), v))
                })
                .collect();
            kids.sort_by(|a, b| b.1.total_cmp(&a.1));
            if kids.len() > MAX_CHILDREN {
                let rest: f64 = kids[MAX_CHILDREN - 1..].iter().map(|k| k.1).sum();
                let n = kids.len() - (MAX_CHILDREN - 1);
                kids.truncate(MAX_CHILDREN - 1);
                kids.push((format!("Other ({n})"), rest));
            }
            (c.clone(), kids)
        })
        .filter(|(_, kids)| !kids.is_empty())
        .collect();
    parents.sort_by(|a, b| {
        let s = |p: &(String, Vec<(String, f64)>)| p.1.iter().map(|k| k.1).sum::<f64>();
        s(b).total_cmp(&s(a))
    });
    let total: f64 = parents.iter().flat_map(|p| p.1.iter().map(|k| k.1)).sum();
    if parents.is_empty() || total <= 0.0 {
        chart.note = "A treemap needs positive values.".to_owned();
        return;
    }
    let nested = o.series.is_some();
    let (w, h) = (o.width.max(1.0), o.height.max(1.0));
    let sums: Vec<f64> = parents
        .iter()
        .map(|p| p.1.iter().map(|k| k.1).sum())
        .collect();
    let rects = squarify(&sums, (0.0, 0.0, w, h));
    let to_bar = |r: (f64, f64, f64, f64), series: i32| {
        Bar::new(
            r.0 / w,
            (r.0 + r.2) / w,
            1.0 - (r.1 + r.3) / h,
            r.3 / h,
            series,
        )
    };
    let mut header = vec![chart.x_title.clone()];
    if nested {
        header.push(column(result, o.series.unwrap_or(0)));
    }
    header.extend([chart.y_title.clone(), "share".to_owned()]);
    chart.table.push(header);
    for (pi, ((parent, kids), r)) in parents.iter().zip(&rects).enumerate() {
        let colour = series_index(pi);
        if nested {
            // A 2 px gutter between groups and a line at the top for the group's name.
            let head = if r.3 > 48.0 { 17.0 } else { 0.0 };
            let inner = (
                r.0 + 1.0,
                r.1 + 1.0 + head,
                (r.2 - 2.0).max(0.0),
                (r.3 - 2.0 - head).max(0.0),
            );
            let values: Vec<f64> = kids.iter().map(|k| k.1).collect();
            let tiles = squarify(&values, inner);
            for (ki, ((kid, v), t)) in kids.iter().zip(tiles).enumerate() {
                let mut bar = to_bar(t, colour);
                #[allow(clippy::cast_precision_loss)]
                let fade = 0.06 * ki as f64;
                bar.opacity = (1.0 - fade).max(0.55);
                bar.label = format!("{parent} · {kid}");
                bar.value = format!("{} ({:.1} %)", exact(*v), v / total * 100.0);
                bar.caption = format!("{kid}\n{}", fmt(*v));
                chart.bars.push(bar);
                chart.table.push(vec![
                    parent.clone(),
                    kid.clone(),
                    exact(*v),
                    format!("{:.1} %", v / total * 100.0),
                ]);
            }
            // The group's name on its block; colours repeat past eight groups.
            chart.notes.push(Note {
                x: r.0 / w,
                y: 1.0 - r.1 / h,
                text: parent.clone(),
                align: -1,
                valign: 1,
                series: colour,
                pinned: false,
            });
        } else {
            let v = sums[pi];
            let mut bar = to_bar(*r, colour);
            bar.label = parent.clone();
            bar.value = format!("{} ({:.1} %)", exact(v), v / total * 100.0);
            bar.caption = format!("{parent}\n{}", fmt(v));
            chart.bars.push(bar);
            chart.table.push(vec![
                parent.clone(),
                exact(v),
                format!("{:.1} %", v / total * 100.0),
            ]);
        }
    }
    if g.folded() {
        chart.note = "Smaller groups are summed into Other.".to_owned();
    }
}

#[cfg(test)]
pub(super) fn squarify_for_tests(values: &[f64], w: f64, h: f64) -> Vec<(f64, f64, f64, f64)> {
    squarify(values, (0.0, 0.0, w, h))
}
