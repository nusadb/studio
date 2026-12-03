//! The Chart tab of a query result, drawn from the rows already fetched (nothing is re-run).
//!
//! Every kind is built from a few primitives (rectangles, polylines, dots, text) whose
//! positions are fractions of the plot area: 0 at the left / bottom, 1 at the right / top. The
//! UI only scales them; polylines become path commands in pixels (see [`commands`]).

mod axis;
mod cat;
mod dist;
mod geo;
mod map;
mod parts;
mod rows;
mod stat;
mod svg;
pub mod view;

use std::fmt::Write as _;

pub use axis::{Bucket, exact, fmt, parse_time};
pub use map::{geojson_column, looks_like_points, position_columns, region_column};
pub use rows::{is_numeric, is_time};
pub use svg::svg;

use rows::{GroupBy, Grouped, Scale, Sort, cell_number, group, key, label_cmp, scale_of, x_key};

use crate::backend::ResultSet;

/// Bar categories kept when no Top N is chosen (the rest go into "Other"); a long axis opens
/// on a window that pans.
pub const MAX_BARS: usize = 5000;
/// Series (colours) at most; further values are folded into "Other".
pub const MAX_SERIES: usize = 8;
pub const HISTOGRAM_BINS: usize = 20;

/// Colour codes besides the series palette (0..8).
pub const NEUTRAL: i32 = -1;
/// Filled by `shade` on a sequential scale (heatmap cells, map regions).
pub const HEAT: i32 = -2;
/// The page background (a dot on top of a coloured shape).
pub const PAPER: i32 = -3;

/// The categorical palette, light theme. Index `i % 8` per series; also used by the SVG export.
pub const PALETTE: [&str; MAX_SERIES] = [
    "#2E3A9E", "#D97706", "#0E7490", "#BE185D", "#4D7C0F", "#7C3AED", "#B45309", "#475569",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bar,
    Line,
    Area,
    Scatter,
    Histogram,
    Box,
    Violin,
    Density,
    Heatmap,
    Pie,
    Treemap,
    Funnel,
    Pareto,
    Candle,
    Map,
}

impl Kind {
    pub const ALL: [Self; 15] = [
        Self::Bar,
        Self::Line,
        Self::Area,
        Self::Scatter,
        Self::Histogram,
        Self::Box,
        Self::Violin,
        Self::Density,
        Self::Heatmap,
        Self::Pie,
        Self::Treemap,
        Self::Funnel,
        Self::Pareto,
        Self::Candle,
        Self::Map,
    ];

    #[must_use]
    pub fn from_id(id: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|k| k.id() == id)
            .unwrap_or(Self::Bar)
    }

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Bar => "bar",
            Self::Line => "line",
            Self::Area => "area",
            Self::Scatter => "scatter",
            Self::Histogram => "histogram",
            Self::Box => "box",
            Self::Violin => "violin",
            Self::Density => "density",
            Self::Heatmap => "heatmap",
            Self::Pie => "pie",
            Self::Treemap => "treemap",
            Self::Funnel => "funnel",
            Self::Pareto => "pareto",
            Self::Candle => "candle",
            Self::Map => "map",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agg {
    Count,
    Sum,
    Avg,
    Min,
    Max,
    /// Scatter: every row is a point.
    None,
}

impl Agg {
    #[must_use]
    pub fn from_id(id: &str) -> Self {
        match id {
            "count" => Self::Count,
            "avg" => Self::Avg,
            "min" => Self::Min,
            "max" => Self::Max,
            "none" => Self::None,
            _ => Self::Sum,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Sum => "sum",
            Self::Avg => "avg",
            Self::Min => "min",
            Self::Max => "max",
            Self::None => "",
        }
    }
}

/// Order of the categories along X.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// As the rows came.
    Result,
    /// Largest total first.
    Value,
    /// By label (numbers as numbers).
    Label,
}

impl Order {
    #[must_use]
    pub fn from_id(id: &str) -> Self {
        match id {
            "value" => Self::Value,
            "label" => Self::Label,
            _ => Self::Result,
        }
    }
}

/// How the series of a bar or area chart share a category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Side by side (bars) or overlapping (areas).
    #[default]
    Grouped,
    Stacked,
    /// Stacked to 100 %.
    Percent,
}

impl Mode {
    #[must_use]
    pub fn from_id(id: &str) -> Self {
        match id {
            "stacked" => Self::Stacked,
            "percent" => Self::Percent,
            _ => Self::Grouped,
        }
    }
}

/// What to draw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    pub kind: Kind,
    pub x: usize,
    pub y: Option<usize>,
    pub series: Option<usize>,
    pub agg: Agg,
    pub order: Order,
    /// Keep the largest N categories (the rest summed into "Other").
    pub top: Option<usize>,
    pub mode: Mode,
    pub horizontal: bool,
    /// Print each bar's value.
    pub values: bool,
    /// Mean and median reference lines.
    pub refs: bool,
    /// Scatter: a least-squares line with its R².
    pub trend: bool,
    /// Line / area: a running total.
    pub cumulative: bool,
    /// Histogram: a density curve over the bins.
    pub curve: bool,
    /// A second measure on a right-hand axis (bar, line).
    pub y2: Option<usize>,
    /// Scatter / map points: dot size.
    pub size: Option<usize>,
    /// Candlestick: optional high, low and close columns (Y is the open).
    pub high: Option<usize>,
    pub low: Option<usize>,
    pub close: Option<usize>,
    pub bucket: Bucket,
    /// Histogram bins (0: chosen from the data).
    pub bins: usize,
    /// Map: points from latitude (X) and longitude (Y) rather than regions.
    pub points: bool,
    /// The plot in pixels (treemap and map lay out to it).
    pub width: f64,
    pub height: f64,
}

impl Options {
    #[must_use]
    #[cfg(test)]
    pub const fn new(kind: Kind, x: usize, y: Option<usize>, agg: Agg) -> Self {
        Self {
            kind,
            x,
            y,
            series: None,
            agg,
            order: Order::Result,
            top: None,
            mode: Mode::Grouped,
            horizontal: false,
            values: false,
            refs: false,
            trend: false,
            cumulative: false,
            curve: false,
            y2: None,
            size: None,
            high: None,
            low: None,
            close: None,
            bucket: Bucket::None,
            bins: 0,
            points: false,
            width: 800.0,
            height: 400.0,
        }
    }
}

/// A rectangle: a bar, a box, a heatmap cell, a treemap tile, a candle body.
#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub x0: f64,
    pub x1: f64,
    /// Bottom and height as fractions of the plot.
    pub y0: f64,
    pub h: f64,
    pub label: String,
    pub value: String,
    pub series: i32,
    /// 0..1 on the sequential scale when `series` is [`HEAT`].
    pub shade: f64,
    /// Text inside, shown when it fits.
    pub caption: String,
    pub opacity: f64,
    /// Drawn with a 1.5 px border in its colour (box plots).
    pub outline: bool,
}

impl Bar {
    fn new(x0: f64, x1: f64, y0: f64, h: f64, series: i32) -> Self {
        Self {
            x0,
            x1,
            y0,
            h,
            label: String::new(),
            value: String::new(),
            series,
            shade: 0.0,
            caption: String::new(),
            opacity: 1.0,
            outline: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
    pub label: String,
    pub series: i32,
    /// Radius in pixels (0: the default dot).
    pub r: f64,
}

/// Polylines in one colour: a line, the outline of an area, whiskers, region borders.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub parts: Vec<Vec<(f64, f64)>>,
    pub series: i32,
    pub fill: bool,
    pub stroke: bool,
    pub dashed: bool,
    pub width: f64,
    pub opacity: f64,
    pub shade: f64,
    /// Spans the plot whatever the zoom (horizontal reference lines).
    pub pinned: bool,
}

impl Line {
    fn stroke(parts: Vec<Vec<(f64, f64)>>, series: i32, width: f64) -> Self {
        Self {
            parts,
            series,
            fill: false,
            stroke: true,
            dashed: false,
            width,
            opacity: 1.0,
            shade: 0.0,
            pinned: false,
        }
    }

    fn fill(parts: Vec<Vec<(f64, f64)>>, series: i32, opacity: f64) -> Self {
        Self {
            parts,
            series,
            fill: true,
            stroke: false,
            dashed: false,
            width: 0.0,
            opacity,
            shade: 0.0,
            pinned: false,
        }
    }

    fn dashed(parts: Vec<Vec<(f64, f64)>>) -> Self {
        Self {
            dashed: true,
            ..Self::stroke(parts, NEUTRAL, 1.0)
        }
    }
}

/// A label inside the plot. `align`: -1 starts at x, 0 centres on it, 1 ends at it. `valign`:
/// -1 sits above y, 0 centres on it, 1 hangs below it.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub x: f64,
    pub y: f64,
    pub text: String,
    pub align: i32,
    pub valign: i32,
    pub series: i32,
    /// Stays put whatever the zoom (labels of horizontal reference lines).
    pub pinned: bool,
}

/// A pie slice: an SVG path on a 200 × 200 box centred at (100, 100).
#[derive(Debug, Clone, PartialEq)]
pub struct Slice {
    pub path: String,
    pub label: String,
    pub value: String,
    pub share: f64,
    pub series: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tick {
    pub at: f64,
    pub label: String,
}

/// A legend or summary entry: a swatch in `series`' colour (a line when `line`).
#[derive(Debug, Clone, PartialEq)]
pub struct Key {
    pub name: String,
    pub series: i32,
    pub line: bool,
}

impl Key {
    fn new(name: impl Into<String>, series: usize) -> Self {
        Self {
            name: name.into(),
            series: i32::try_from(series).unwrap_or(0),
            line: false,
        }
    }
}

/// One line's values for the pointer: positions (fractions) and tooltips, sorted by X.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Trace {
    pub series: i32,
    /// The series' name ("" for a single line).
    pub name: String,
    /// X fraction, Y fraction, the X label and the value as text.
    pub at: Vec<(f64, f64, String, String)>,
}

/// A map region for the pointer: its tooltip and outline rings in plot fractions.
pub type Region = (String, Vec<Vec<(f64, f64)>>);

/// What the pointer reads where no shape has its own tooltip.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Probe {
    #[default]
    None,
    /// Map regions: tooltip text and outline in plot fractions.
    Regions(Vec<Region>),
    /// Density curves: X values at plot fractions `at`, one row of densities per name.
    Curves {
        at: Vec<f64>,
        xs: Vec<f64>,
        names: Vec<String>,
        ys: Vec<Vec<f64>>,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Chart {
    pub bars: Vec<Bar>,
    pub points: Vec<Point>,
    pub slices: Vec<Slice>,
    pub lines: Vec<Line>,
    pub notes: Vec<Note>,
    pub x_ticks: Vec<Tick>,
    pub y_ticks: Vec<Tick>,
    /// The right-hand axis (a second measure, cumulative %).
    pub y2_ticks: Vec<Tick>,
    /// Vertical grid lines at the X ticks (horizontal bars).
    pub x_grid: bool,
    /// Horizontal grid lines at the Y ticks.
    pub y_grid: bool,
    /// Axis line and titles (not for pie, treemap, map, funnel).
    pub axes: bool,
    pub x_title: String,
    pub y_title: String,
    pub y2_title: String,
    pub legend: Vec<Key>,
    /// Figures shown over the plot's top-left corner (trend lines, Pareto).
    pub stats: Vec<Key>,
    /// The sequential scale's two ends, when one is used.
    pub heat: Option<(String, String)>,
    /// What the sequential scale measures.
    pub heat_title: String,
    /// Why nothing is drawn, or what was left out.
    pub note: String,
    /// Data source credit (maps).
    pub credit: String,
    /// The numbers behind the chart, for "Copy data": header, then rows.
    pub table: Vec<Vec<String>>,
    pub probe: Probe,
    /// What the X axis shows, so a zoomed view can label its window.
    pub x_axis: view::XAxis,
    /// Line charts: each series' values along X, for the pointer.
    pub hover: Vec<Trace>,
}

impl Chart {
    #[must_use]
    pub fn drawn(&self) -> bool {
        !(self.bars.is_empty()
            && self.points.is_empty()
            && self.slices.is_empty()
            && self.lines.is_empty())
    }

    /// Room for the Y labels at the left, in pixels.
    #[must_use]
    pub fn left_margin(&self) -> f64 {
        if !self.axes && self.y_ticks.is_empty() {
            return 16.0;
        }
        #[allow(clippy::cast_precision_loss)]
        let widest = self
            .y_ticks
            .iter()
            .map(|t| t.label.chars().count())
            .max()
            .unwrap_or(0) as f64;
        (widest * 6.4 + 16.0).clamp(44.0, 190.0)
    }
}

fn column(result: &ResultSet, i: usize) -> String {
    result.columns.get(i).cloned().unwrap_or_default()
}

fn y_title(result: &ResultSet, y: Option<usize>, agg: Agg) -> String {
    match y {
        Some(y) => format!("{}({})", agg.label(), column(result, y)),
        None => "count".to_owned(),
    }
}

/// How many category labels fit across `width` pixels.
fn fit_across(labels: &[String], width: f64) -> usize {
    #[allow(clippy::cast_precision_loss)]
    let widest = labels
        .iter()
        .map(|l| l.chars().count().min(22))
        .max()
        .unwrap_or(1) as f64;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let fit = (width / (widest * 6.2 + 14.0)).floor() as usize;
    fit.max(2)
}

/// How many label rows fit down `height` pixels.
fn fit_down(height: f64) -> usize {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let fit = (height / 15.0).floor() as usize;
    fit.max(2)
}

/// X ticks at category centres, thinned so the labels fit across `width` pixels.
fn category_ticks(labels: &[String], width: f64) -> Vec<Tick> {
    thinned_ticks(labels, fit_across(labels, width))
}

/// Ticks at category centres, every n-th so that at most `fit` show.
fn thinned_ticks(labels: &[String], fit: usize) -> Vec<Tick> {
    #[allow(clippy::cast_precision_loss)]
    let n = labels.len() as f64;
    let every = labels.len().div_ceil(fit.max(1)).max(1);
    labels
        .iter()
        .enumerate()
        .filter(|(i, _)| i % every == 0)
        .map(|(i, l)| {
            #[allow(clippy::cast_precision_loss)]
            let at = (i as f64 + 0.5) / n;
            Tick {
                at,
                label: l.clone(),
            }
        })
        .collect()
}

fn effective_agg(o: &Options) -> Agg {
    if o.y.is_none() { Agg::Count } else { o.agg }
}

/// The category axis of evenly spaced labels.
fn category_axis(labels: &[String]) -> view::XAxis {
    #[allow(clippy::cast_precision_loss)]
    let n = labels.len() as f64;
    view::XAxis::Categories(
        labels
            .iter()
            .enumerate()
            .map(|(i, l)| {
                #[allow(clippy::cast_precision_loss)]
                let at = (i as f64 + 0.5) / n;
                (at, l.clone())
            })
            .collect(),
    )
}

fn series_index(i: usize) -> i32 {
    i32::try_from(i % MAX_SERIES).unwrap_or(0)
}

/// Mean and median of `values` as dashed lines across the plot (`scale` maps a value to 0..1).
fn reference_lines(chart: &mut Chart, values: &[f64], scale: &dyn Fn(f64) -> f64, vertical: bool) {
    if values.is_empty() {
        return;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mean = stat::mean(&sorted);
    let median = stat::quantile(&sorted, 0.5);
    // The larger value's label goes after its line, the smaller one's before, so they part.
    let mean_after = mean >= median;
    for (name, v, before) in [("mean", mean, mean_after), ("median", median, !mean_after)] {
        let at = scale(v);
        if !(0.0..=1.0).contains(&at) {
            continue;
        }
        let text = format!("{name} {}", fmt(v));
        if vertical {
            chart
                .lines
                .push(Line::dashed(vec![vec![(at, 0.0), (at, 1.0)]]));
            // Just above the plot, clear of the bars.
            chart.notes.push(Note {
                x: at,
                y: 1.0,
                text,
                align: if before { -1 } else { 1 },
                valign: -1,
                series: NEUTRAL,
                pinned: false,
            });
        } else {
            chart.lines.push(Line {
                pinned: true,
                ..Line::dashed(vec![vec![(0.0, at), (1.0, at)]])
            });
            chart.notes.push(Note {
                x: 1.0,
                y: at,
                text,
                align: 1,
                valign: if before { -1 } else { 1 },
                series: NEUTRAL,
                pinned: true,
            });
        }
    }
}

/// Build the chart for `result` as `o` asks.
#[must_use]
pub fn build(result: &ResultSet, o: &Options) -> Chart {
    let mut chart = Chart {
        x_title: column(result, o.x),
        y_grid: true,
        axes: true,
        ..Chart::default()
    };
    if result.rows.is_empty() || o.x >= result.columns.len() {
        chart.note = "No rows to draw.".to_owned();
        return chart;
    }
    // A measure must be numbers: summing text would draw a row of zeros.
    let counted = o.agg == Agg::Count && !matches!(o.kind, Kind::Scatter | Kind::Candle);
    let map_regions = o.kind == Kind::Map && !o.points;
    let measures = [
        (
            o.y.filter(|_| !counted || map_regions && o.agg != Agg::Count),
            "Y",
        ),
        (o.y2, "Right Y"),
        (o.size, "Size"),
        (o.high, "High"),
        (o.low, "Low"),
        (o.close, "Close"),
    ];
    for (col, role) in measures {
        if let Some(c) = col
            && !result.rows.iter().any(|r| cell_number(r, c).is_some())
        {
            chart.note = format!(
                "{role} needs a column of numbers; \"{}\" is not one.",
                column(result, c)
            );
            return chart;
        }
    }
    match o.kind {
        Kind::Bar | Kind::Line | Kind::Area => cat::categories(result, o, &mut chart),
        Kind::Pareto => parts::pareto(result, o, &mut chart),
        Kind::Heatmap => cat::heatmap(result, o, &mut chart),
        Kind::Funnel => parts::funnel(result, o, &mut chart),
        Kind::Candle => cat::candle(result, o, &mut chart),
        Kind::Pie => parts::pie(result, o, &mut chart),
        Kind::Treemap => parts::treemap(result, o, &mut chart),
        Kind::Scatter => dist::scatter(result, o, &mut chart),
        Kind::Histogram => dist::histogram(result, o, &mut chart),
        Kind::Box | Kind::Violin => dist::boxes(result, o, &mut chart),
        Kind::Density => dist::density(result, o, &mut chart),
        Kind::Map => map::map(result, o, &mut chart),
    }
    chart
}

/// The values of each line nearest to plot fraction `x`: their tooltips, and where they sit
/// (for a crosshair).
#[must_use]
pub fn nearest(hover: &[Trace], x: f64) -> (String, Vec<(f64, f64, i32)>) {
    let mut header = String::new();
    let mut lines: Vec<String> = Vec::new();
    let mut marks = Vec::new();
    for trace in hover.iter().filter(|t| !t.at.is_empty()) {
        let s = &trace.at;
        let i = s.partition_point(|p| p.0 < x);
        let pick = match (i.checked_sub(1), s.get(i)) {
            (Some(a), Some(b)) if (x - s[a].0) < (b.0 - x) => a,
            (Some(a), None) => a,
            _ => i.min(s.len() - 1),
        };
        let (px, py, key, value) = &s[pick];
        if !(0.0..=1.0).contains(px) {
            continue;
        }
        if header.is_empty() {
            header.clone_from(key);
        }
        marks.push((*px, *py, trace.series));
        lines.push(if trace.name.is_empty() {
            value.clone()
        } else if key == &header {
            format!("{}: {value}", trace.name)
        } else {
            format!("{} ({key}): {value}", trace.name)
        });
    }
    if lines.is_empty() {
        return (String::new(), marks);
    }
    let text = if lines.len() == 1 && hover.len() == 1 {
        format!("{header}: {}", lines[0])
    } else {
        format!("{header}\n{}", lines.join("\n"))
    };
    (text, marks)
}

/// The tooltip at plot fraction (`x`, `y`) where no shape has one (map regions, curves).
#[must_use]
pub fn probe(chart: &Chart, x: f64, y: f64) -> String {
    match &chart.probe {
        Probe::None => String::new(),
        Probe::Regions(regions) => regions
            .iter()
            .rev()
            .find(|(_, rings)| geo::inside(rings, (x, y)))
            .map(|(t, _)| t.clone())
            .unwrap_or_default(),
        Probe::Curves { at, xs, names, ys } => {
            let Some(i) = at
                .iter()
                .enumerate()
                .min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs()))
                .map(|(i, _)| i)
            else {
                return String::new();
            };
            let mut out = format!("x ≈ {}", fmt(xs[i]));
            for (name, row) in names.iter().zip(ys) {
                let _ = write!(
                    out,
                    "\n{}{}",
                    if name.is_empty() { "density " } else { name },
                    {
                        if name.is_empty() {
                            fmt(row[i])
                        } else {
                            format!(": {}", fmt(row[i]))
                        }
                    }
                );
            }
            out
        },
    }
}

// ── Output ──────────────────────────────────────────────────────────────────

/// Path commands for `line` in a plot of `w` × `h` pixels (y grows downwards). Dashed lines
/// become 6 px dashes with 4 px gaps.
#[must_use]
pub fn commands(line: &Line, w: f64, h: f64) -> String {
    let mut out = String::new();
    let px = |p: (f64, f64)| (p.0 * w, (1.0 - p.1) * h);
    for part in &line.parts {
        if part.len() < 2 {
            continue;
        }
        if line.dashed {
            for pair in part.windows(2) {
                let (a, b) = (px(pair[0]), px(pair[1]));
                let len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
                let mut t = 0.0;
                while t < len {
                    let e = (t + 6.0).min(len);
                    let at = |d: f64| (a.0 + (b.0 - a.0) * d / len, a.1 + (b.1 - a.1) * d / len);
                    let (s, f) = (at(t), at(e));
                    let _ = write!(out, "M {:.1} {:.1} L {:.1} {:.1} ", s.0, s.1, f.0, f.1);
                    t += 10.0;
                }
            }
            continue;
        }
        for (i, p) in part.iter().enumerate() {
            let (x, y) = px(*p);
            let _ = write!(out, "{} {x:.1} {y:.1} ", if i == 0 { "M" } else { "L" });
        }
        if line.fill {
            out.push_str("Z ");
        }
    }
    out
}

/// The numbers behind the chart as tab-separated text, ready for a spreadsheet.
#[must_use]
pub fn table_tsv(chart: &Chart) -> String {
    chart
        .table
        .iter()
        .map(|r| r.join("\t"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests;
