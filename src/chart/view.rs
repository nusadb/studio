//! Zoom and pan along X. A chart is built once over all its data; a view shows the window
//! `v0..v1` of it (fractions of the full X range) stretched across the plot. Ticks are made
//! again for the window, shapes outside it are dropped, and long lines are thinned to the
//! plot's resolution, so a million points pan as smoothly as a hundred.

use super::{Bar, Chart, Line, Note, Point, Tick, axis, fit_across};

/// What the X axis shows, so its ticks can be made again for any window.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum XAxis {
    /// Not zoomable (pie, treemap, funnel, map, horizontal bars).
    #[default]
    None,
    /// Labels at positions 0..1 (category centres).
    Categories(Vec<(f64, String)>),
    /// A number or time range mapped to 0..1.
    Values { lo: f64, hi: f64, time: bool },
}

/// Points drawn at most in a view; beyond this an even sample is drawn (hover still finds
/// every point).
const MAX_DOTS: usize = 4000;

/// The narrowest window: a hundredth of the data, or a few categories.
#[must_use]
pub fn min_span(chart: &Chart) -> f64 {
    match &chart.x_axis {
        XAxis::Categories(c) if !c.is_empty() => {
            #[allow(clippy::cast_precision_loss)]
            let n = c.len() as f64;
            (3.0 / n).min(1.0)
        },
        _ => 0.002,
    }
}

/// Keep a window inside 0..1 and no narrower than the chart allows.
#[must_use]
pub fn clamp(chart: &Chart, v0: f64, v1: f64) -> (f64, f64) {
    let span = (v1 - v0).clamp(min_span(chart), 1.0);
    let start = v0.clamp(0.0, 1.0 - span);
    (start, start + span)
}

fn map(x: f64, v0: f64, v1: f64) -> f64 {
    (x - v0) / (v1 - v0)
}

/// Thin a polyline to about four points per pixel column (first, lowest, highest, last), which
/// keeps its shape exactly as drawn.
fn thin(part: &[(f64, f64)], width: f64) -> Vec<(f64, f64)> {
    if (part.len() as f64) < width * 4.0 {
        return part.to_vec();
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < part.len() {
        #[allow(clippy::cast_possible_truncation)]
        let column = (part[i].0 * width).floor() as i64;
        let mut j = i;
        let (mut lo, mut hi) = (i, i);
        #[allow(clippy::cast_possible_truncation)]
        while j < part.len() && (part[j].0 * width).floor() as i64 == column {
            if part[j].1 < part[lo].1 {
                lo = j;
            }
            if part[j].1 > part[hi].1 {
                hi = j;
            }
            j += 1;
        }
        let mut keep = vec![i, lo, hi, j - 1];
        keep.sort_unstable();
        keep.dedup();
        out.extend(keep.into_iter().map(|k| part[k]));
        i = j;
    }
    out
}

/// The part of a polyline inside the window, with one point either side so it reaches the
/// edges.
fn window(part: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let inside = |p: &(f64, f64)| (0.0..=1.0).contains(&p.0);
    let Some(first) = part.iter().position(inside) else {
        // A segment can cross the window with both ends outside.
        let crosses = part.windows(2).any(|w| (w[0].0 < 0.0) != (w[1].0 < 0.0));
        return if crosses { part.to_vec() } else { Vec::new() };
    };
    let last = part.iter().rposition(inside).unwrap_or(first);
    part[first.saturating_sub(1)..=(last + 1).min(part.len() - 1)].to_vec()
}

/// The chart as seen through the window `v0..v1`, on a plot of `width` × `height` pixels.
#[must_use]
pub fn view(full: &Chart, v0: f64, v1: f64, width: f64, height: f64) -> Chart {
    let whole = v0 <= 1e-9 && v1 >= 1.0 - 1e-9;
    let mut out = full.clone();
    if !whole && full.x_axis != XAxis::None {
        let m = |x: f64| map(x, v0, v1);
        out.bars = full
            .bars
            .iter()
            .filter(|b| b.x1 >= v0 && b.x0 <= v1)
            .map(|b| Bar {
                x0: m(b.x0),
                x1: m(b.x1),
                ..b.clone()
            })
            .collect();
        out.points = full
            .points
            .iter()
            .filter(|p| p.x >= v0 - 1e-9 && p.x <= v1 + 1e-9)
            .map(|p| Point {
                x: m(p.x),
                ..p.clone()
            })
            .collect();
        out.notes = full
            .notes
            .iter()
            .filter(|n| n.pinned || (n.x >= v0 && n.x <= v1))
            .map(|n| Note {
                x: if n.pinned { n.x } else { m(n.x) },
                ..n.clone()
            })
            .collect();
        out.lines = full
            .lines
            .iter()
            .filter_map(|l| {
                if l.pinned {
                    return Some(l.clone());
                }
                let parts: Vec<Vec<(f64, f64)>> = l
                    .parts
                    .iter()
                    .map(|p| p.iter().map(|(x, y)| (m(*x), *y)).collect::<Vec<_>>())
                    .map(|p| if l.fill { p } else { window(&p) })
                    .filter(|p| p.len() > 1)
                    .collect();
                (!parts.is_empty()).then(|| Line { parts, ..l.clone() })
            })
            .collect();
        out.x_ticks = ticks(full, v0, v1, width);
        out.hover = full
            .hover
            .iter()
            .map(|t| super::Trace {
                series: t.series,
                name: t.name.clone(),
                at: t
                    .at
                    .iter()
                    .map(|(x, y, k, v)| (m(*x), *y, k.clone(), v.clone()))
                    .collect(),
            })
            .collect();
        if let super::Probe::Curves { at, xs, names, ys } = &full.probe {
            out.probe = super::Probe::Curves {
                at: at.iter().map(|x| m(*x)).collect(),
                xs: xs.clone(),
                names: names.clone(),
                ys: ys.clone(),
            };
        }
    }
    // Heatmap values show in every cell or in none, so no cell looks special.
    let widest = out
        .bars
        .iter()
        .filter(|b| b.series == super::HEAT && !b.caption.is_empty())
        .map(|b| b.caption.chars().count())
        .max();
    if let Some(widest) = widest {
        let narrowest = out
            .bars
            .iter()
            .filter(|b| b.series == super::HEAT)
            .map(|b| (b.x1 - b.x0) * width)
            .fold(f64::INFINITY, f64::min);
        #[allow(clippy::cast_precision_loss)]
        if narrowest < widest as f64 * 7.0 + 10.0 {
            for b in &mut out.bars {
                if b.series == super::HEAT {
                    b.caption.clear();
                }
            }
        }
    }
    // Long lines down to the plot's resolution, and at most MAX_DOTS dots.
    for l in &mut out.lines {
        if !l.fill {
            for p in &mut l.parts {
                *p = thin(p, width);
            }
        }
    }
    let hover_only = out.points.iter().all(|p| p.r < 0.0);
    if out.points.len() > MAX_DOTS || (hover_only && out.points.len() > 600) {
        // Lines too dense for dots keep none; the pointer still finds the nearest value.
        if hover_only {
            out.points.clear();
        } else {
            out.points = cells(std::mem::take(&mut out.points), width, height);
        }
    }
    out
}

/// One dot per occupied cell of a pixel grid, cells growing until at most MAX_DOTS remain:
/// the cloud keeps its true shape (an even sample of a regular series draws stripes).
fn cells(points: Vec<Point>, width: f64, height: f64) -> Vec<Point> {
    let mut size = 2.0_f64;
    loop {
        let mut seen = std::collections::HashSet::new();
        let kept: Vec<&Point> = points
            .iter()
            .filter(|p| {
                #[allow(clippy::cast_possible_truncation)]
                let key = (
                    (p.x * width / size).floor() as i64,
                    (p.y * height / size).floor() as i64,
                    p.series,
                );
                seen.insert(key)
            })
            .collect();
        if kept.len() <= MAX_DOTS || size > 64.0 {
            return kept.into_iter().cloned().collect();
        }
        size *= 1.5;
    }
}

/// X ticks for the window.
fn ticks(full: &Chart, v0: f64, v1: f64, width: f64) -> Vec<Tick> {
    match &full.x_axis {
        XAxis::None => full.x_ticks.clone(),
        XAxis::Categories(cats) => {
            let inside: Vec<&(f64, String)> = cats
                .iter()
                .filter(|(at, _)| *at >= v0 && *at <= v1)
                .collect();
            let labels: Vec<String> = inside.iter().map(|c| c.1.clone()).collect();
            let fit = fit_across(&labels, width);
            let every = labels.len().div_ceil(fit.max(1)).max(1);
            // Keep the thinning anchored to the category index so labels don't hop while panning.
            let base = cats.iter().position(|c| c.0 >= v0).unwrap_or(0);
            inside
                .iter()
                .enumerate()
                .filter(|(i, _)| (base + i) % every == 0)
                .map(|(_, (at, label))| Tick {
                    at: map(*at, v0, v1),
                    label: label.clone(),
                })
                .collect()
        },
        XAxis::Values { lo, hi, time } => {
            let a = lo + (hi - lo) * v0;
            let b = lo + (hi - lo) * v1;
            if *time {
                axis::time_ticks(a, b)
            } else {
                let (s, e, t) = axis::value_axis([a, b].into_iter(), false);
                t.into_iter()
                    .map(|tick| {
                        let v = s + tick.at * (e - s);
                        Tick {
                            at: (v - a) / (b - a),
                            label: tick.label,
                        }
                    })
                    .filter(|t| (-1e-9..=1.0 + 1e-9).contains(&t.at))
                    .collect()
            }
        },
    }
}

/// A readable account of the window: "12–40 of 540" or "2025-03-01 – 2025-06-30".
#[must_use]
pub fn describe(full: &Chart, v0: f64, v1: f64) -> String {
    match &full.x_axis {
        XAxis::None => String::new(),
        XAxis::Categories(cats) => {
            let first = cats.iter().position(|c| c.0 >= v0).unwrap_or(0);
            let last = cats.iter().rposition(|c| c.0 <= v1).unwrap_or(0);
            if first == 0 && last + 1 >= cats.len() {
                format!("All {}", cats.len())
            } else {
                format!("{} to {} of {}", first + 1, last + 1, cats.len())
            }
        },
        XAxis::Values { lo, hi, time } => {
            let a = lo + (hi - lo) * v0;
            let b = lo + (hi - lo) * v1;
            if *time {
                let with_time = b - a < 3.0;
                format!(
                    "{} to {}",
                    axis::time_label(a, with_time),
                    axis::time_label(b, with_time)
                )
            } else {
                format!("{} to {}", axis::fmt(a), axis::fmt(b))
            }
        },
    }
}

/// Category labels that fit a plot `width` wide, as a starting window: the first ones (the
/// last ones for a time series of candles).
#[must_use]
pub fn opening(full: &Chart, width: f64, from_end: bool) -> Option<(f64, f64)> {
    let XAxis::Categories(cats) = &full.x_axis else {
        return None;
    };
    // Bars at least 14 px wide.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let fit = ((width / 14.0).floor() as usize).max(4);
    if cats.len() <= fit {
        return None;
    }
    #[allow(clippy::cast_precision_loss)]
    let span = fit as f64 / cats.len() as f64;
    Some(if from_end {
        (1.0 - span, 1.0)
    } else {
        (0.0, span)
    })
}

/// What lies under the pointer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hit {
    pub text: String,
    pub bar: Option<usize>,
    pub dot: Option<usize>,
    /// Line charts: the values nearest along X (fraction x, y and series), for a crosshair.
    pub marks: Vec<(f64, f64, i32)>,
}

/// What lies under the pointer at plot fraction (`x`, `y`) on a `w` × `h` plot.
#[must_use]
pub fn hit(view: &Chart, x: f64, y: f64, w: f64, h: f64) -> Hit {
    // Dots first: the nearest within its radius and a little slack.
    let mut best: Option<(usize, f64)> = None;
    for (i, p) in view.points.iter().enumerate() {
        let dx = (p.x - x) * w;
        let dy = (p.y - y) * h;
        let d = (dx * dx + dy * dy).sqrt();
        let reach = p.r.abs().max(4.0) + 4.0;
        if d <= reach && best.is_none_or(|b| d < b.1) {
            best = Some((i, d));
        }
    }
    if let Some((i, _)) = best {
        return Hit {
            text: view.points[i].label.clone(),
            dot: Some(i),
            ..Hit::default()
        };
    }
    // Bars: the last drawn on top wins; invisible hover boxes count too.
    for (i, b) in view.bars.iter().enumerate().rev() {
        if x >= b.x0 && x <= b.x1 && y >= b.y0 && y <= b.y0 + b.h.max(2.0 / h) {
            let text = if b.value.is_empty() {
                b.label.clone()
            } else {
                format!("{}: {}", b.label, b.value)
            };
            return Hit {
                text,
                bar: (b.opacity > 0.0).then_some(i),
                ..Hit::default()
            };
        }
    }
    // Lines without dots: the nearest value along X of each series.
    if !view.hover.is_empty() {
        let (text, marks) = super::nearest(&view.hover, x);
        return Hit {
            text,
            marks,
            ..Hit::default()
        };
    }
    Hit {
        text: super::probe(view, x, y),
        ..Hit::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinning_keeps_extremes() {
        let part: Vec<(f64, f64)> = (0..10_000)
            .map(|i| {
                let x = f64::from(i) / 10_000.0;
                (x, if i == 5_000 { 1.0 } else { 0.5 })
            })
            .collect();
        let thin = thin(&part, 100.0);
        assert!(thin.len() <= 400);
        assert!(thin.iter().any(|p| (p.1 - 1.0).abs() < 1e-12));
    }

    #[test]
    fn windows_clip() {
        assert_eq!(
            window(&[(-0.5, 0.0), (0.5, 0.0), (1.5, 0.0), (2.0, 0.0)]).len(),
            3
        );
        assert_eq!(window(&[(-0.5, 0.0), (1.5, 0.0)]).len(), 2);
        assert!(window(&[(1.5, 0.0), (2.0, 0.0)]).is_empty());
    }
}
