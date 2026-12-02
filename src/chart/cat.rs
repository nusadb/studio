//! Charts along an X axis of groups or time: bar (grouped, stacked, 100 %, horizontal), line,
//! area, heatmap and candlestick.

use std::collections::HashMap;

use super::axis::{self, Bucket};
use super::view::XAxis;
use super::{
    Bar, Chart, GroupBy, Grouped, HEAT, Key, Kind, Line, MAX_BARS, MAX_SERIES, Mode, NEUTRAL, Note,
    Options, Order, Point, Scale, Sort, Tick, category_axis, category_ticks, column, effective_agg,
    exact, group, reference_lines, scale_of, series_index, x_key, y_title,
};
use crate::backend::ResultSet;

/// The category order for a kind on an X column of `scale`.
fn sort_for(o: &Options, scale: Scale) -> Sort {
    let positional = scale != Scale::Category;
    match (o.kind, o.order) {
        (Kind::Line | Kind::Area | Kind::Candle, _) if positional => Sort::Position,
        (Kind::Line | Kind::Area, _) => Sort::Label,
        (_, Order::Value) => Sort::Value,
        (_, Order::Label) if positional => Sort::Position,
        (_, Order::Label) => Sort::Label,
        (_, Order::Result) if o.bucket != Bucket::None && scale == Scale::Time => Sort::Position,
        (_, Order::Result) => Sort::Result,
    }
}

/// Where each category sits along X (0..1), the X ticks, and the axis for zooming:
/// proportional on a number or time axis for lines and areas, evenly spaced slots otherwise.
fn x_layout(
    g: &Grouped,
    scale: Scale,
    proportional: bool,
    width: f64,
) -> (Vec<f64>, Vec<Tick>, XAxis) {
    #[allow(clippy::cast_precision_loss)]
    let n = g.categories.len() as f64;
    let positions: Vec<f64> = g.pos.iter().flatten().copied().collect();
    if proportional && scale != Scale::Category && positions.len() == g.categories.len() {
        let lo = positions.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = positions.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        if hi > lo {
            let time = scale == Scale::Time;
            let ticks = if time {
                axis::time_ticks(lo, hi)
            } else {
                let (s, e, t) = axis::value_axis([lo, hi].into_iter(), false);
                t.into_iter()
                    .map(|tick| Tick {
                        at: (s + tick.at * (e - s) - lo) / (hi - lo),
                        label: tick.label,
                    })
                    .filter(|t| (-1e-9..=1.0 + 1e-9).contains(&t.at))
                    .collect()
            };
            let at = positions.iter().map(|p| (p - lo) / (hi - lo)).collect();
            return (at, ticks, XAxis::Values { lo, hi, time });
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let at: Vec<f64> = (0..g.categories.len())
        .map(|i| (i as f64 + 0.5) / n)
        .collect();
    let axis = XAxis::Categories(
        at.iter()
            .copied()
            .zip(g.categories.iter().cloned())
            .collect(),
    );
    (at, category_ticks(&g.categories, width), axis)
}

/// Bar, line and area.
#[allow(clippy::too_many_lines)]
pub fn categories(result: &ResultSet, o: &Options, chart: &mut Chart) {
    let agg = effective_agg(o);
    let scale = scale_of(result, o.x);
    let bucket = if scale == Scale::Time {
        o.bucket
    } else {
        Bucket::None
    };
    let key = |row: &[Option<String>]| x_key(row, o.x, scale, bucket);
    let by = GroupBy {
        key: &key,
        y: o.y,
        series: o.series,
        agg,
        max_series: MAX_SERIES,
        sort: sort_for(o, scale),
        // Every category; a long axis opens on a window and pans (Top N still folds).
        limit: if o.kind == Kind::Bar {
            Some(o.top.unwrap_or(MAX_BARS))
        } else {
            None
        },
    };
    let mut g = group(result, &by);
    chart.y_title = y_title(result, o.y, agg);
    if g.values.is_empty() {
        chart.note = "The Y column has no numbers.".to_owned();
        return;
    }
    let mode = if o.kind == Kind::Line {
        Mode::Grouped
    } else {
        o.mode
    };
    let ns = g.series.len();
    let nc = g.categories.len();
    let multi = o.series.is_some();

    // A running total along X, per series.
    if o.cumulative && o.kind != Kind::Bar {
        for si in 0..ns {
            let mut run = 0.0;
            for ci in 0..nc {
                if let Some(v) = g.get(ci, si) {
                    run += v;
                    g.values.insert((ci, si), run);
                } else if mode != Mode::Grouped {
                    g.values.insert((ci, si), run);
                }
            }
        }
        chart.y_title = format!("running {}", chart.y_title);
    }
    // 100 %: each category's values as shares of its total magnitude.
    if mode == Mode::Percent {
        for ci in 0..nc {
            let total: f64 = (0..ns).filter_map(|si| g.get(ci, si)).map(f64::abs).sum();
            for si in 0..ns {
                if let Some(v) = g.get(ci, si) {
                    g.values
                        .insert((ci, si), if total > 0.0 { v / total * 100.0 } else { 0.0 });
                }
            }
        }
        chart.y_title = format!("% of {}", chart.y_title);
    }

    // Stacks: the bottom of each (category, series) piece and the category extents.
    let stacked = mode != Mode::Grouped;
    let mut base: HashMap<(usize, usize), f64> = HashMap::new();
    let mut extents: Vec<f64> = Vec::new();
    if stacked {
        for ci in 0..nc {
            let (mut up, mut down) = (0.0, 0.0);
            for si in 0..ns {
                let v = g.get(ci, si).unwrap_or(0.0);
                if v >= 0.0 {
                    base.insert((ci, si), up);
                    up += v;
                } else {
                    base.insert((ci, si), down);
                    down += v;
                }
            }
            extents.push(up);
            extents.push(down);
        }
    } else {
        extents.extend(g.values.values().copied());
    }
    let from_zero = o.kind != Kind::Line;
    let (lo, hi, ticks) = if mode == Mode::Percent {
        let down = extents.iter().copied().fold(0.0, f64::min);
        if down < 0.0 {
            axis::value_axis(extents.iter().copied(), true)
        } else {
            (0.0, 100.0, axis::percent_ticks())
        }
    } else {
        axis::value_axis(extents.iter().copied(), from_zero)
    };
    chart.y_ticks = ticks;
    let sc = move |v: f64| (v - lo) / (hi - lo);
    let zero = sc(0.0_f64.clamp(lo, hi));
    if multi {
        chart.legend = g
            .series
            .iter()
            .enumerate()
            .map(|(i, s)| Key {
                line: o.kind == Kind::Line,
                ..Key::new(s.clone(), i)
            })
            .collect();
    }
    let proportional = o.kind != Kind::Bar;
    let (xs, x_ticks, x_axis) = x_layout(&g, scale, proportional, o.width);
    if !(o.horizontal && o.kind == Kind::Bar) {
        chart.x_axis = x_axis;
    }
    chart.x_ticks = if o.horizontal && o.kind == Kind::Bar {
        // Category labels go down the left after the bars are turned.
        super::thinned_ticks(&g.categories, super::fit_down(o.height))
    } else {
        x_ticks
    };
    let short = axis::unit_format(extents.iter().map(|v| v.abs()).fold(0.0, f64::max));

    let mut header = vec![chart.x_title.clone()];
    if multi {
        header.extend(g.series.iter().cloned());
    } else {
        header.push(chart.y_title.clone());
    }
    chart.table.push(header);
    for (ci, label) in g.categories.iter().enumerate() {
        let mut row = vec![label.clone()];
        for si in 0..ns {
            row.push(g.get(ci, si).map(exact).unwrap_or_default());
        }
        chart.table.push(row);
    }
    let unit = if mode == Mode::Percent { " %" } else { "" };
    let name = |si: usize| {
        if multi {
            format!("{} · ", g.series[si])
        } else {
            String::new()
        }
    };

    #[allow(clippy::cast_precision_loss)]
    let n = nc as f64;
    #[allow(clippy::cast_precision_loss)]
    let ns_f = ns as f64;
    // Stacked pieces carry their value inside only if the widest value fits every piece.
    #[allow(clippy::cast_precision_loss)]
    let captions_fit = {
        let widest = g
            .values
            .values()
            .map(|v| format!("{}{unit}", short(*v)).chars().count())
            .max()
            .unwrap_or(0) as f64;
        let across = if o.horizontal { o.height } else { o.width };
        0.72 / n * across >= widest * 6.3 + 8.0 || o.horizontal
    };
    match o.kind {
        Kind::Bar => {
            for ci in 0..nc {
                #[allow(clippy::cast_precision_loss)]
                let ci_f = ci as f64;
                for si in 0..ns {
                    let Some(v) = g.get(ci, si) else { continue };
                    #[allow(clippy::cast_precision_loss)]
                    let si_f = si as f64;
                    let (left, width, from) = if stacked {
                        (
                            (ci_f + 0.14) / n,
                            0.72 / n,
                            base.get(&(ci, si)).copied().unwrap_or(0.0),
                        )
                    } else {
                        let slot = 0.76 / n / ns_f;
                        ((ci_f + 0.12) / n + slot * si_f, slot, 0.0)
                    };
                    let (a, b) = (sc(from), sc(from + v));
                    let mut bar = Bar::new(
                        left,
                        left + width,
                        a.min(b),
                        (b - a).abs(),
                        series_index(si),
                    );
                    bar.label = format!("{}{}", name(si), g.categories[ci]);
                    bar.value = format!("{}{unit}", exact(v));
                    if o.values && stacked && captions_fit {
                        bar.caption = format!("{}{unit}", short(v));
                    }
                    // A value label only where it fits: across a vertical bar, or beside a
                    // horizontal one that is at least a line of text thick.
                    let label_fits = |text: &str| {
                        #[allow(clippy::cast_precision_loss)]
                        let need = text.chars().count() as f64 * 6.3 + 6.0;
                        if o.horizontal {
                            width * o.height >= 11.0
                        } else {
                            width * o.width >= need
                        }
                    };
                    if o.values && !stacked && label_fits(&short(v)) {
                        chart.notes.push(Note {
                            x: left + width / 2.0,
                            y: b.max(a),
                            text: short(v),
                            align: 0,
                            valign: if v < 0.0 { 1 } else { -1 },
                            series: NEUTRAL,
                            pinned: false,
                        });
                    }
                    chart.bars.push(bar);
                }
                if o.values && mode == Mode::Stacked && 0.72 / n * o.width >= 34.0 {
                    let total = g.total(ci);
                    let top = (0..ns)
                        .filter_map(|si| g.get(ci, si).filter(|v| *v >= 0.0))
                        .sum::<f64>();
                    chart.notes.push(Note {
                        x: (ci_f + 0.5) / n,
                        y: sc(top),
                        text: short(total),
                        align: 0,
                        valign: -1,
                        series: NEUTRAL,
                        pinned: false,
                    });
                }
            }
        },
        _ => {
            let many = nc * ns > 150;
            for si in 0..ns {
                let mut top: Vec<(f64, f64)> = Vec::new();
                let mut bottom: Vec<(f64, f64)> = Vec::new();
                let mut hover: Vec<(f64, f64, String, String)> = Vec::new();
                #[allow(clippy::needless_range_loop)]
                for ci in 0..nc {
                    let v = match (g.get(ci, si), stacked) {
                        (Some(v), _) => v,
                        (None, true) => 0.0,
                        (None, false) => continue,
                    };
                    let from = if stacked {
                        base.get(&(ci, si)).copied().unwrap_or(0.0)
                    } else {
                        0.0
                    };
                    let y = sc(from + v);
                    top.push((xs[ci], y));
                    bottom.push((xs[ci], if stacked { sc(from) } else { zero }));
                    let label = format!("{}{}: {}{unit}", name(si), g.categories[ci], exact(v));
                    hover.push((
                        xs[ci],
                        y,
                        g.categories[ci].clone(),
                        format!("{}{unit}", exact(v)),
                    ));
                    // Dense lines get no dots; the pointer still reads the nearest value.
                    if !many {
                        chart.points.push(Point {
                            x: xs[ci],
                            y,
                            label,
                            series: series_index(si),
                            r: 3.5,
                        });
                    }
                }
                if o.kind == Kind::Area && top.len() > 1 {
                    let mut poly = top.clone();
                    poly.extend(bottom.iter().rev());
                    chart.lines.push(Line::fill(
                        vec![poly],
                        series_index(si),
                        match (stacked, ns) {
                            (true, _) => 0.55,
                            (false, 1 | 2) => 0.16,
                            (false, _) => 0.07,
                        },
                    ));
                }
                chart.lines.push(Line::stroke(
                    vec![top],
                    series_index(si),
                    if o.kind == Kind::Area { 1.5 } else { 2.0 },
                ));
                hover.sort_by(|a, b| a.0.total_cmp(&b.0));
                chart.hover.push(super::Trace {
                    series: series_index(si),
                    name: if multi {
                        g.series[si].clone()
                    } else {
                        String::new()
                    },
                    at: hover,
                });
            }
        },
    }

    // A second measure on the right.
    if let Some(y2) = o.y2.filter(|_| mode != Mode::Percent && !o.horizontal) {
        let by2 = GroupBy {
            y: Some(y2),
            series: None,
            max_series: 1,
            sort: Sort::Result,
            limit: None,
            ..by
        };
        let g2 = group(result, &by2);
        let at: HashMap<&str, usize> = g2
            .categories
            .iter()
            .enumerate()
            .map(|(i, c)| (c.as_str(), i))
            .collect();
        let mut vals: Vec<(usize, f64)> = g
            .categories
            .iter()
            .enumerate()
            .filter_map(|(ci, c)| {
                at.get(c.as_str())
                    .and_then(|i| g2.get(*i, 0))
                    .map(|v| (ci, v))
            })
            .collect();
        if o.cumulative && o.kind != Kind::Bar {
            let mut run = 0.0;
            for v in &mut vals {
                run += v.1;
                v.1 = run;
            }
        }
        if !vals.is_empty() {
            let (lo2, hi2, ticks2) =
                axis::value_axis(vals.iter().map(|v| v.1), o.kind == Kind::Bar);
            chart.y2_ticks = ticks2;
            chart.y2_title = y_title(result, Some(y2), agg);
            let colour = series_index(if multi { ns } else { 1 });
            let pts: Vec<(f64, f64)> = vals
                .iter()
                .map(|(ci, v)| (xs[*ci], (v - lo2) / (hi2 - lo2)))
                .collect();
            for ((ci, v), p) in vals.iter().zip(&pts) {
                chart.points.push(Point {
                    x: p.0,
                    y: p.1,
                    label: format!("{} · {}: {}", chart.y2_title, g.categories[*ci], exact(*v)),
                    series: colour,
                    r: 3.5,
                });
            }
            chart.lines.push(Line::stroke(vec![pts], colour, 2.0));
            if !multi {
                chart.legend.push(Key {
                    line: o.kind == Kind::Line,
                    ..Key::new(chart.y_title.clone(), 0)
                });
            }
            chart.legend.push(Key {
                name: format!("{} (right)", chart.y2_title),
                series: colour,
                line: true,
            });
            if let Some(h) = chart.table.first_mut() {
                h.push(chart.y2_title.clone());
            }
            for (ci, v) in &vals {
                if let Some(r) = chart.table.get_mut(ci + 1) {
                    r.push(exact(*v));
                }
            }
        }
    }

    if o.horizontal && o.kind == Kind::Bar {
        transpose(chart);
    }
    if o.refs && mode != Mode::Percent {
        let values: Vec<f64> = if stacked {
            (0..nc).map(|ci| g.total(ci)).collect()
        } else {
            g.values.values().copied().collect()
        };
        let horizontal = o.horizontal && o.kind == Kind::Bar;
        reference_lines(chart, &values, &sc, horizontal);
    }
    if g.folded() {
        chart.note = "Smaller groups are summed into Other.".to_owned();
    }
}

/// Bars along Y instead of X: categories down the left, values along the bottom.
fn transpose(chart: &mut Chart) {
    for b in &mut chart.bars {
        let (x0, x1, y0, h) = (b.x0, b.x1, b.y0, b.h);
        b.x0 = y0;
        b.x1 = y0 + h;
        b.y0 = 1.0 - x1;
        b.h = x1 - x0;
    }
    for n in &mut chart.notes {
        let (x, y) = (n.x, n.y);
        n.x = y;
        n.y = 1.0 - x;
        n.align = if n.valign > 0 { 1 } else { -1 };
        n.valign = 0;
    }
    let cats = std::mem::take(&mut chart.x_ticks);
    chart.x_ticks = std::mem::take(&mut chart.y_ticks);
    chart.y_ticks = cats
        .into_iter()
        .map(|t| Tick {
            at: 1.0 - t.at,
            label: t.label,
        })
        .collect();
    // Show every category on the left when there is room (one per row).
    std::mem::swap(&mut chart.x_title, &mut chart.y_title);
    chart.x_grid = true;
    chart.y_grid = false;
}

/// Heatmap: X across, the Rows column down, a colour per cell.
pub fn heatmap(result: &ResultSet, o: &Options, chart: &mut Chart) {
    const MAX_ROWS: usize = 40;
    // Columns pan when they don't fit; rows stay within the plot's height.
    const MAX_COLUMNS: usize = 2000;
    let Some(rows_col) = o.series else {
        chart.note = "Pick a Rows column.".to_owned();
        return;
    };
    let agg = effective_agg(o);
    let scale = scale_of(result, o.x);
    let bucket = if scale == Scale::Time {
        o.bucket
    } else {
        Bucket::None
    };
    let key = |row: &[Option<String>]| x_key(row, o.x, scale, bucket);
    let sort = match (o.order, scale) {
        (Order::Value, _) => Sort::Value,
        (_, Scale::Time | Scale::Number) => Sort::Position,
        (Order::Label, _) => Sort::Label,
        (Order::Result, _) => Sort::Result,
    };
    let by = GroupBy {
        key: &key,
        y: o.y,
        series: Some(rows_col),
        agg,
        max_series: usize::MAX,
        sort,
        limit: None,
    };
    let g = group(result, &by);
    chart.y_title = column(result, rows_col);
    let value_title = y_title(result, o.y, agg);
    if g.values.is_empty() {
        chart.note = "The Value column has no numbers.".to_owned();
        return;
    }
    // Rows in label order when they are numbers or dates, else as they came.
    let mut rows: Vec<usize> = (0..g.series.len()).collect();
    let ordered = g
        .series
        .iter()
        .all(|s| s.parse::<f64>().is_ok() || axis::parse_time(s).is_some());
    if ordered || o.order == Order::Label {
        rows.sort_by(|a, b| super::label_cmp(&g.series[*a], &g.series[*b]));
    }
    let dropped_rows = rows.len().saturating_sub(MAX_ROWS);
    rows.truncate(MAX_ROWS);
    let cols = g.categories.len().min(MAX_COLUMNS);
    let dropped_cols = g.categories.len() - cols;
    let shown: Vec<f64> = rows
        .iter()
        .flat_map(|si| (0..cols).filter_map(|ci| g.get(ci, *si)))
        .collect();
    // The colour scale runs from the smallest value to the largest, for contrast.
    let lo = shown.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = shown.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = if hi > lo { hi - lo } else { 1.0 };
    let short = axis::unit_format(lo.abs().max(hi.abs()));
    #[allow(clippy::cast_precision_loss)]
    let (nc, nr) = (cols as f64, rows.len() as f64);
    let mut header = vec![format!("{} \\ {}", chart.y_title, chart.x_title)];
    header.extend(g.categories.iter().take(cols).cloned());
    chart.table.push(header);
    for (ri, si) in rows.iter().enumerate() {
        let mut line = vec![g.series[*si].clone()];
        #[allow(clippy::cast_precision_loss)]
        let ri_f = ri as f64;
        for ci in 0..cols {
            let v = g.get(ci, *si);
            line.push(v.map(exact).unwrap_or_default());
            let Some(v) = v else { continue };
            #[allow(clippy::cast_precision_loss)]
            let ci_f = ci as f64;
            let mut cell = Bar::new(
                ci_f / nc,
                (ci_f + 1.0) / nc,
                1.0 - (ri_f + 1.0) / nr,
                1.0 / nr,
                HEAT,
            );
            cell.shade = (v - lo) / span;
            cell.label = format!("{} · {}", g.series[*si], g.categories[ci]);
            cell.value = format!("{} {}", value_title, exact(v));
            cell.caption = short(v);
            chart.bars.push(cell);
        }
        chart.table.push(line);
    }
    let labels: Vec<String> = g.categories.iter().take(cols).cloned().collect();
    chart.x_ticks = category_ticks(&labels, o.width);
    chart.x_axis = category_axis(&labels);
    let every = (rows.len() / 20).max(1);
    chart.y_ticks = rows
        .iter()
        .enumerate()
        .filter(|(i, _)| i % every == 0)
        .map(|(ri, si)| {
            #[allow(clippy::cast_precision_loss)]
            let at = 1.0 - (ri as f64 + 0.5) / nr;
            Tick {
                at,
                label: g.series[*si].clone(),
            }
        })
        .collect();
    chart.y_grid = false;
    chart.heat = Some((exact(lo), exact(hi)));
    chart.heat_title = value_title;
    if dropped_rows + dropped_cols > 0 {
        chart.note = format!(
            "Showing {} × {}; {dropped_rows} rows and {dropped_cols} columns left out.",
            rows.len(),
            cols
        );
    }
}

/// Candlestick: open, high, low and close per period (from the High / Low / Close columns, or
/// from Y alone: first, highest, lowest and last value in the period).
#[allow(clippy::too_many_lines)]
pub fn candle(result: &ResultSet, o: &Options, chart: &mut Chart) {
    const MAX_CANDLES: usize = 20_000;
    let Some(y) = o.y else {
        chart.note = "Pick the Open (or price) column.".to_owned();
        return;
    };
    let scale = scale_of(result, o.x);
    let bucket = if scale == Scale::Time {
        o.bucket
    } else {
        Bucket::None
    };
    let mut rows: Vec<(usize, String, Option<f64>, [f64; 4])> = Vec::new();
    for (i, row) in result.rows.iter().enumerate() {
        let Some(open) = super::cell_number(row, y) else {
            continue;
        };
        let pick = |c: Option<usize>| c.and_then(|c| super::cell_number(row, c)).unwrap_or(open);
        let (label, at) = x_key(row, o.x, scale, bucket);
        rows.push((
            i,
            label,
            at,
            [open, pick(o.high), pick(o.low), pick(o.close)],
        ));
    }
    if rows.is_empty() {
        chart.note = "The Open column has no numbers.".to_owned();
        return;
    }
    if scale != Scale::Category {
        rows.sort_by(|a, b| match (a.2, b.2) {
            (Some(x), Some(y)) => x.total_cmp(&y).then(a.0.cmp(&b.0)),
            _ => a.0.cmp(&b.0),
        });
    }
    // One candle per label, in order of first appearance.
    let mut candles: Vec<(String, [f64; 4])> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for (_, label, _, [open, high, low, close]) in rows {
        match at.get(&label) {
            Some(i) => {
                let c = &mut candles[*i].1;
                c[1] = c[1].max(high).max(open).max(close);
                c[2] = c[2].min(low).min(open).min(close);
                c[3] = close;
            },
            None => {
                at.insert(label.clone(), candles.len());
                candles.push((
                    label,
                    [
                        open,
                        high.max(open).max(close),
                        low.min(open).min(close),
                        close,
                    ],
                ));
            },
        }
    }
    let dropped = candles.len().saturating_sub(MAX_CANDLES);
    if dropped > 0 {
        candles.drain(..dropped);
        chart.note =
            format!("The last {MAX_CANDLES} periods. Group per day, week or month to see more.");
    }
    let (lo, hi, ticks) = axis::value_axis(candles.iter().flat_map(|c| [c.1[1], c.1[2]]), false);
    chart.y_ticks = ticks;
    chart.y_title = column(result, y);
    let sc = |v: f64| (v - lo) / (hi - lo);
    #[allow(clippy::cast_precision_loss)]
    let n = candles.len() as f64;
    let (mut up_wicks, mut down_wicks) = (Vec::new(), Vec::new());
    chart.table.push(
        ["period", "open", "high", "low", "close"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    );
    for (i, (label, [open, high, low, close])) in candles.iter().enumerate() {
        #[allow(clippy::cast_precision_loss)]
        let x = (i as f64 + 0.5) / n;
        let up = close >= open;
        let colour = if up { 0 } else { 3 };
        let w = (0.7 / n).min(0.05);
        let (a, b) = (sc(*open), sc(*close));
        let mut body = Bar::new(x - w / 2.0, x + w / 2.0, a.min(b), (a - b).abs(), colour);
        body.label = label.clone();
        body.value = format!(
            "open {} · high {} · low {} · close {}",
            exact(*open),
            exact(*high),
            exact(*low),
            exact(*close)
        );
        chart.bars.push(body);
        let wick = vec![(x, sc(*low)), (x, sc(*high))];
        if up {
            up_wicks.push(wick);
        } else {
            down_wicks.push(wick);
        }
        chart.table.push(vec![
            label.clone(),
            exact(*open),
            exact(*high),
            exact(*low),
            exact(*close),
        ]);
    }
    chart.lines.push(Line::stroke(up_wicks, 0, 1.2));
    chart.lines.push(Line::stroke(down_wicks, 3, 1.2));
    let labels: Vec<String> = candles.iter().map(|c| c.0.clone()).collect();
    chart.x_ticks = category_ticks(&labels, o.width);
    chart.x_axis = category_axis(&labels);
    chart.legend = vec![Key::new("Up (close ≥ open)", 0), Key::new("Down", 3)];
}
