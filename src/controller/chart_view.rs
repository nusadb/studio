//! The Chart tab under the editor: draws the showing result set (see `crate::chart`), exports it
//! as SVG and copies its numbers. Its state lives in the `ChartStore` global.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::{AppWindow, Controller};
use crate::backend::ResultSet;
use crate::chart::{self, Agg, Bucket, Kind, Mode, Options, Order};
use crate::ui::{
    ChartBar, ChartKey, ChartLine, ChartNote, ChartPoint, ChartSlice, ChartStore, ChartTick,
};

/// What the user picked on the Chart tab; reset when a new result arrives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChartChoice {
    kind: Kind,
    x: Option<usize>,
    y: Option<usize>,
    series: Option<usize>,
    y2: Option<usize>,
    size: Option<usize>,
    high: Option<usize>,
    low: Option<usize>,
    close: Option<usize>,
    agg: String,
    order: String,
    mode: String,
    bucket: Bucket,
    top: Option<usize>,
    bins: usize,
    horizontal: bool,
    values: bool,
    refs: bool,
    trend: bool,
    cumulative: bool,
    curve: bool,
    map_points: bool,
}

impl Default for ChartChoice {
    fn default() -> Self {
        Self {
            kind: Kind::Bar,
            x: None,
            y: None,
            series: None,
            y2: None,
            size: None,
            high: None,
            low: None,
            close: None,
            agg: "sum".to_owned(),
            order: "result".to_owned(),
            mode: "grouped".to_owned(),
            bucket: Bucket::None,
            top: None,
            bins: 0,
            horizontal: false,
            values: false,
            refs: false,
            trend: false,
            cumulative: false,
            curve: false,
            map_points: false,
        }
    }
}

thread_local! {
    /// The plot's size in pixels, as the UI last reported it.
    static PLOT: Cell<(f64, f64)> = const { Cell::new((800.0, 400.0)) };
    /// The chart over all its data, built when a choice changes.
    static BUILT: RefCell<Option<chart::Chart>> = const { RefCell::new(None) };
    /// The window of X shown (fractions of the full range); `None` until the user zooms.
    static VIEW: Cell<Option<(f64, f64)>> = const { Cell::new(None) };
    /// The chart as shown in that window, for the pointer.
    static SHOWN: RefCell<Option<chart::Chart>> = const { RefCell::new(None) };
}

/// Labels of the column pickers for a kind: X, Y (empty hides it), whether Y may be left empty
/// (count rows), and the Series picker (empty hides it).
struct Controls {
    x: &'static str,
    y: &'static str,
    y_optional: bool,
    series: &'static str,
    size: bool,
    y2: bool,
    ohlc: bool,
}

const fn controls(kind: Kind, points: bool) -> Controls {
    let c = Controls {
        x: "X",
        y: "Y",
        y_optional: true,
        series: "Series",
        size: false,
        y2: false,
        ohlc: false,
    };
    match kind {
        Kind::Bar | Kind::Line => Controls { y2: true, ..c },
        Kind::Area => c,
        Kind::Scatter => Controls {
            y_optional: false,
            size: true,
            ..c
        },
        Kind::Histogram => Controls {
            x: "Values",
            y: "",
            series: "",
            ..c
        },
        Kind::Box | Kind::Violin | Kind::Density => Controls {
            x: "Values",
            y: "",
            series: "Group",
            ..c
        },
        Kind::Heatmap => Controls {
            x: "Columns",
            y: "Value",
            series: "Rows",
            ..c
        },
        Kind::Pie => Controls {
            x: "Slices",
            y: "Size",
            series: "",
            ..c
        },
        Kind::Treemap => Controls {
            x: "Groups",
            y: "Size",
            series: "Inside",
            ..c
        },
        Kind::Funnel => Controls {
            x: "Stages",
            y: "Value",
            series: "",
            ..c
        },
        Kind::Pareto => Controls {
            x: "Groups",
            y: "Value",
            series: "",
            ..c
        },
        Kind::Candle => Controls {
            x: "Time",
            y: "Open",
            y_optional: false,
            series: "",
            ohlc: true,
            ..c
        },
        Kind::Map if points => Controls {
            x: "Latitude",
            y: "Longitude",
            y_optional: false,
            size: true,
            ..c
        },
        Kind::Map => Controls {
            x: "Region",
            y: "Value",
            series: "",
            ..c
        },
    }
}

fn ticks(ticks: &[chart::Tick]) -> ModelRc<ChartTick> {
    #[allow(clippy::cast_possible_truncation)]
    let rows: Vec<ChartTick> = ticks
        .iter()
        .map(|t| ChartTick {
            at: t.at as f32,
            label: t.label.as_str().into(),
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

fn keys(keys: &[chart::Key]) -> ModelRc<ChartKey> {
    let rows: Vec<ChartKey> = keys
        .iter()
        .map(|k| ChartKey {
            name: k.name.as_str().into(),
            series: k.series,
            line: k.line,
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

#[allow(clippy::cast_possible_truncation)]
fn lines(built: &chart::Chart, w: f64, h: f64) -> ModelRc<ChartLine> {
    let rows: Vec<ChartLine> = built
        .lines
        .iter()
        .map(|l| ChartLine {
            commands: chart::commands(l, w, h).into(),
            series: l.series,
            fill: l.fill,
            stroke: l.stroke,
            width: l.width as f32,
            opacity: l.opacity as f32,
            shade: l.shade as f32,
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

fn index(i: Option<usize>) -> i32 {
    i.and_then(|v| i32::try_from(v).ok()).unwrap_or(-1)
}

fn numeric_columns(result: &ResultSet) -> Vec<usize> {
    (0..result.columns.len())
        .filter(|i| chart::is_numeric(result, *i))
        .collect()
}

/// A bucket that keeps a long time axis readable, if it has many distinct values.
fn suggest_bucket(result: &ResultSet, x: usize) -> Bucket {
    let mut days: Vec<f64> = result
        .rows
        .iter()
        .filter_map(|r| r.get(x).cloned().flatten())
        .filter_map(|t| chart::parse_time(&t))
        .collect();
    days.sort_by(f64::total_cmp);
    days.dedup();
    if days.len() <= 40 {
        return Bucket::None;
    }
    let span = days[days.len() - 1] - days[0];
    if span <= 3.0 {
        Bucket::Hour
    } else if span <= 120.0 {
        Bucket::Day
    } else if span <= 900.0 {
        Bucket::Month
    } else {
        Bucket::Year
    }
}

impl ChartChoice {
    /// Columns that suit a newly picked kind, carried over from the last one where they fit:
    /// "sum of Y per X" becomes "Y's distribution per X" for a box plot, and back.
    fn adapt(&mut self, result: &ResultSet, kind: Kind) {
        let numeric = numeric_columns(result);
        let is_num = |i: Option<usize>| i.is_some_and(|i| numeric.contains(&i));
        let time = |i: Option<usize>| i.is_some_and(|i| chart::is_time(result, i));
        let category = |i: Option<usize>| i.is_some() && !is_num(i) && !time(i);
        let first_numeric =
            |skip: Option<usize>| numeric.iter().copied().find(|i| Some(*i) != skip);
        let distribution = matches!(
            kind,
            Kind::Histogram | Kind::Box | Kind::Violin | Kind::Density
        );
        let was_distribution = matches!(
            self.kind,
            Kind::Histogram | Kind::Box | Kind::Violin | Kind::Density
        );
        if distribution && !is_num(self.x) {
            let group = self.x.filter(|_| category(self.x));
            self.x = if is_num(self.y) {
                self.y
            } else {
                first_numeric(None)
            }
            .or(self.x);
            if kind != Kind::Histogram && self.series.is_none() {
                self.series = group;
            }
        } else if !distribution && was_distribution && is_num(self.x) && category(self.series) {
            self.y = self.x;
            self.x = self.series;
            self.series = None;
        }
        match kind {
            Kind::Scatter if !is_num(self.x) => {
                // "Y per label" becomes "Y against the next number, coloured by label".
                let label = self.x.filter(|_| category(self.x));
                self.x = if is_num(self.y) {
                    self.y
                } else {
                    first_numeric(None)
                }
                .or(self.x);
                self.y = first_numeric(self.x);
                if self.series.is_none() {
                    self.series = label;
                }
            },
            Kind::Scatter if !is_num(self.y) || self.y == self.x => self.y = first_numeric(self.x),
            Kind::Heatmap if self.series.is_none() => {
                self.series = (0..result.columns.len()).find(|i| {
                    Some(*i) != self.x && category(Some(*i))
                        || (Some(*i) != self.x && time(Some(*i)))
                });
            },
            Kind::Candle => {
                if !time(self.x)
                    && let Some(t) = (0..result.columns.len()).find(|i| chart::is_time(result, *i))
                {
                    self.x = Some(t);
                }
                if !is_num(self.y) {
                    self.y = first_numeric(self.x);
                }
            },
            Kind::Map => {
                // Regions when a column names provinces or countries, else latitude and
                // longitude columns, else what is picked if it looks like positions.
                if let Some(shape) = chart::geojson_column(result) {
                    // Shapes from the data: named by the first other text column.
                    self.map_points = false;
                    self.x = (0..result.columns.len())
                        .find(|i| *i != shape && !is_num(Some(*i)))
                        .or(Some(shape));
                    if !is_num(self.y) {
                        self.y = first_numeric(None);
                    }
                } else if let Some(c) = chart::region_column(result) {
                    self.map_points = false;
                    self.x = Some(c);
                    // The value is a measure, never the latitude or longitude beside it.
                    let position = chart::position_columns(result);
                    let is_position = |i: Option<usize>| {
                        position.is_some_and(|(a, b)| i == Some(a) || i == Some(b))
                    };
                    if !is_num(self.y) || is_position(self.y) {
                        self.y = numeric.iter().copied().find(|i| !is_position(Some(*i)));
                    }
                } else if let Some((lat, lon)) = chart::position_columns(result) {
                    self.map_points = true;
                    self.x = Some(lat);
                    self.y = Some(lon);
                    // Dots sized by the first other number, as a map of sales or counts wants.
                    if self.size.is_none() {
                        self.size = (0..result.columns.len())
                            .find(|i| *i != lat && *i != lon && is_num(Some(*i)));
                    }
                } else {
                    self.map_points = self
                        .x
                        .is_some_and(|x| chart::looks_like_points(result, x, self.y));
                }
                self.series = None;
            },
            _ => {},
        }
        if matches!(
            kind,
            Kind::Bar | Kind::Heatmap | Kind::Candle | Kind::Line | Kind::Area
        ) && self.bucket == Bucket::None
            && let Some(x) = self.x.filter(|x| chart::is_time(result, *x))
            && matches!(kind, Kind::Bar | Kind::Heatmap | Kind::Candle)
        {
            self.bucket = suggest_bucket(result, x);
        }
        self.kind = kind;
    }
}

impl Controller {
    /// The tab was opened: choose sensible columns the first time, then draw.
    pub(super) fn chart_opened(&self, window: &AppWindow) {
        let Some(result) = self.query_result.borrow().clone() else {
            self.chart_draw(window);
            return;
        };
        let mut choice = self.chart.borrow().clone();
        if choice.x.is_none_or(|x| x >= result.columns.len()) {
            // A label column for X and the first number for Y, the usual shape of a report.
            let numeric = numeric_columns(&result);
            let time = (0..result.columns.len()).find(|i| chart::is_time(&result, *i));
            let label = (0..result.columns.len()).find(|i| !numeric.contains(i));
            choice.x = time
                .or(label)
                .or_else(|| numeric.first().copied())
                .or(Some(0));
            choice.y = numeric.iter().copied().find(|i| Some(*i) != choice.x);
            // Over time, a short text column (a ticker, a region) splits the line: adding up
            // the prices of two tickers per moment says nothing.
            if time.is_some() {
                choice.series = (0..result.columns.len()).find(|i| {
                    !numeric.contains(i) && Some(*i) != time && {
                        let mut seen = std::collections::HashSet::new();
                        result
                            .rows
                            .iter()
                            .take(2000)
                            .filter_map(|r| r.get(*i).cloned().flatten())
                            .all(|v| {
                                seen.insert(v);
                                seen.len() <= 12
                            })
                    }
                });
            }
            // Positions or shapes read best on a map.
            let mappable = chart::geojson_column(&result).is_some()
                || chart::position_columns(&result)
                    .is_some_and(|(lat, lon)| chart::looks_like_points(&result, lat, Some(lon)));
            let kind = if mappable {
                Kind::Map
            } else if time.is_some() && choice.y.is_some() {
                Kind::Line
            } else if label.is_none() && numeric.len() == 1 {
                Kind::Histogram
            } else if label.is_none() {
                Kind::Scatter
            } else {
                Kind::Bar
            };
            choice.adapt(&result, kind);
            self.chart.replace(choice);
        }
        self.chart_draw(window);
    }

    /// One control changed: `what` names it, `number` / `text` carry its new value.
    pub(super) fn chart_set(&self, window: &AppWindow, what: &str, number: i32, text: &str) {
        let result = self.query_result.borrow().clone();
        // A new choice is a new chart: it opens unzoomed.
        VIEW.with(|v| v.set(None));
        {
            let mut c = self.chart.borrow_mut();
            let pick = usize::try_from(number).ok();
            match what {
                "kind" => {
                    let kind = Kind::from_id(text);
                    match &result {
                        Some(r) => c.adapt(r, kind),
                        None => c.kind = kind,
                    }
                },
                "x" => {
                    c.x = pick;
                    c.bucket = Bucket::None;
                    if let (Some(r), Some(x)) = (&result, pick)
                        && matches!(c.kind, Kind::Bar | Kind::Heatmap | Kind::Candle)
                        && chart::is_time(r, x)
                    {
                        c.bucket = suggest_bucket(r, x);
                    }
                },
                "y" => c.y = pick,
                "series" => c.series = pick,
                "y2" => c.y2 = pick,
                "size" => c.size = pick,
                "high" => c.high = pick,
                "low" => c.low = pick,
                "close" => c.close = pick,
                "agg" => c.agg = text.to_owned(),
                "order" => c.order = text.to_owned(),
                "mode" => c.mode = text.to_owned(),
                "bucket" => c.bucket = Bucket::from_id(text),
                "top" => c.top = pick.filter(|n| *n > 0),
                "bins" => c.bins = pick.unwrap_or(0),
                "horizontal" => c.horizontal = !c.horizontal,
                "values" => c.values = !c.values,
                "refs" => c.refs = !c.refs,
                "trend" => c.trend = !c.trend,
                "cumulative" => c.cumulative = !c.cumulative,
                "curve" => c.curve = !c.curve,
                "map-points" => {
                    c.map_points = number == 1;
                    if let Some(r) = &result {
                        if c.map_points {
                            if let Some((lat, lon)) = chart::position_columns(r) {
                                c.x = Some(lat);
                                c.y = Some(lon);
                                if c.size.is_none() {
                                    c.size = numeric_columns(r)
                                        .into_iter()
                                        .find(|i| *i != lat && *i != lon);
                                }
                            }
                        } else if let Some(col) = chart::region_column(r) {
                            let position = chart::position_columns(r);
                            c.x = Some(col);
                            c.y = numeric_columns(r).into_iter().find(|i| {
                                Some(*i) != c.x
                                    && !position.is_some_and(|(a, b)| *i == a || *i == b)
                            });
                        }
                    }
                },
                _ => {},
            }
        }
        self.chart_draw(window);
    }

    /// A new result is showing: its columns differ, so the choice starts over.
    pub(super) fn chart_reset(&self, window: &AppWindow) {
        self.chart.replace(ChartChoice::default());
        VIEW.with(|v| v.set(None));
        if window.get_result_tab() == "chart" {
            self.chart_opened(window);
        } else {
            self.chart_draw(window);
        }
        self.pivot_reset(window);
    }

    fn chart_build(&self) -> Option<chart::Chart> {
        let result = self.query_result.borrow().clone()?;
        let c = self.chart.borrow().clone();
        let x = c.x?;
        let kind = c.kind;
        let ctl = controls(kind, c.map_points);
        let (w, h) = PLOT.with(Cell::get);
        let options = Options {
            kind,
            x,
            y: c.y.filter(|_| !ctl.y.is_empty()),
            series: c.series.filter(|_| !ctl.series.is_empty()),
            agg: if kind == Kind::Scatter {
                Agg::None
            } else {
                Agg::from_id(&c.agg)
            },
            order: Order::from_id(&c.order),
            top: c.top,
            mode: Mode::from_id(&c.mode),
            horizontal: c.horizontal,
            values: c.values,
            refs: c.refs,
            trend: c.trend,
            cumulative: c.cumulative,
            curve: c.curve,
            y2: c.y2.filter(|_| ctl.y2),
            size: c.size.filter(|_| ctl.size),
            high: c.high.filter(|_| ctl.ohlc),
            low: c.low.filter(|_| ctl.ohlc),
            close: c.close.filter(|_| ctl.ohlc),
            bucket: c.bucket,
            bins: c.bins,
            points: c.map_points,
            width: w,
            height: h,
        };
        Some(chart::build(&result, &options))
    }

    pub(super) fn chart_draw(&self, window: &AppWindow) {
        let store = window.global::<ChartStore>();
        let result = self.query_result.borrow().clone();
        let columns: Vec<SharedString> = result
            .as_ref()
            .map(|r| r.columns.iter().map(|c| c.as_str().into()).collect())
            .unwrap_or_default();
        let with_first = |first: &str| {
            let mut list: Vec<SharedString> = vec![first.into()];
            list.extend(columns.iter().cloned());
            ModelRc::new(VecModel::from(list))
        };
        store.set_columns_none(with_first("None"));
        store.set_columns_count(with_first("Count rows"));
        store.set_columns_open(with_first("From Open"));
        store.set_columns(ModelRc::new(VecModel::from(columns)));
        let c = self.chart.borrow().clone();
        let ctl = controls(c.kind, c.map_points);
        store.set_kind(c.kind.id().into());
        store.set_x(index(c.x));
        store.set_y(index(c.y));
        store.set_series(index(c.series));
        store.set_y2(index(c.y2));
        store.set_size(index(c.size));
        store.set_high(index(c.high));
        store.set_low(index(c.low));
        store.set_close(index(c.close));
        store.set_agg(c.agg.as_str().into());
        store.set_order(c.order.as_str().into());
        store.set_mode(c.mode.as_str().into());
        store.set_bucket(c.bucket.id().into());
        store.set_top(index(c.top));
        store.set_bins(i32::try_from(c.bins).unwrap_or(0));
        store.set_horizontal(c.horizontal);
        store.set_values(c.values);
        store.set_refs(c.refs);
        store.set_trend(c.trend);
        store.set_cumulative(c.cumulative);
        store.set_curve(c.curve);
        store.set_map_points(c.map_points);
        store.set_x_label(ctl.x.into());
        store.set_y_label(ctl.y.into());
        store.set_y_optional(ctl.y_optional);
        store.set_s_label(ctl.series.into());
        store.set_has_size(ctl.size);
        store.set_has_y2(ctl.y2);
        store.set_has_ohlc(ctl.ohlc);
        store.set_x_time(
            result
                .as_ref()
                .zip(c.x)
                .is_some_and(|(r, x)| chart::is_time(r, x)),
        );

        let built = self.chart_build().unwrap_or_else(|| chart::Chart {
            note: if result.is_some() {
                "Pick a column to draw.".to_owned()
            } else {
                "Run a query to chart its rows.".to_owned()
            },
            ..chart::Chart::default()
        });
        let candles = c.kind == Kind::Candle;
        BUILT.with(|b| b.replace(Some(built)));
        let (w, _) = PLOT.with(Cell::get);
        if VIEW.with(Cell::get).is_none() {
            // A long category axis opens on a readable window (the latest candles).
            let opening = BUILT.with(|b| {
                b.borrow()
                    .as_ref()
                    .and_then(|full| chart::view::opening(full, w, candles))
            });
            VIEW.with(|v| v.set(opening));
        }
        Self::chart_show(window);
    }

    /// Show the window of the built chart.
    fn chart_show(window: &AppWindow) {
        let store = window.global::<ChartStore>();
        let (w, h) = PLOT.with(Cell::get);
        let Some(full) = BUILT.with(|b| b.borrow().clone()) else {
            return;
        };
        // Worth zooming: a number or time axis, or more categories than a glance takes in.
        let zoomable = full.drawn()
            && match &full.x_axis {
                chart::view::XAxis::None => false,
                chart::view::XAxis::Categories(c) => c.len() > 12,
                chart::view::XAxis::Values { .. } => true,
            };
        let (v0, v1) = VIEW
            .with(Cell::get)
            .filter(|_| zoomable)
            .map_or((0.0, 1.0), |(a, b)| chart::view::clamp(&full, a, b));
        let built = chart::view::view(&full, v0, v1, w, h);
        #[allow(clippy::cast_possible_truncation)]
        {
            store.set_zoomable(zoomable);
            store.set_view_from(v0 as f32);
            store.set_view_to(v1 as f32);
        }
        store.set_zoomed(v1 - v0 < 1.0 - 1e-6);
        store.set_view_label(chart::view::describe(&full, v0, v1).into());
        store.set_hover_bar(-1);
        store.set_hover_dot(-1);
        store.set_marks(ModelRc::default());
        #[allow(clippy::cast_possible_truncation)]
        let bars: Vec<ChartBar> = built
            .bars
            .iter()
            .map(|b| ChartBar {
                x0: b.x0 as f32,
                x1: b.x1 as f32,
                y0: b.y0 as f32,
                h: b.h as f32,
                series: b.series,
                label: b.label.as_str().into(),
                value: b.value.as_str().into(),
                shade: b.shade as f32,
                caption: b.caption.as_str().into(),
                opacity: b.opacity as f32,
                outline: b.outline,
            })
            .collect();
        #[allow(clippy::cast_possible_truncation)]
        let dots: Vec<ChartPoint> = built
            .points
            .iter()
            .map(|p| ChartPoint {
                x: p.x as f32,
                y: p.y as f32,
                label: p.label.as_str().into(),
                series: p.series,
                r: p.r as f32,
            })
            .collect();
        let slices: Vec<ChartSlice> = built
            .slices
            .iter()
            .map(|s| ChartSlice {
                path: s.path.as_str().into(),
                label: s.label.as_str().into(),
                value: format!("{}  ({:.1} %)", s.value, s.share * 100.0).into(),
                series: i32::try_from(s.series).unwrap_or(0),
            })
            .collect();
        #[allow(clippy::cast_possible_truncation)]
        let notes: Vec<ChartNote> = built
            .notes
            .iter()
            .map(|n| ChartNote {
                x: n.x as f32,
                y: n.y as f32,
                text: n.text.as_str().into(),
                align: n.align,
                valign: n.valign,
                series: n.series,
            })
            .collect();
        store.set_bars(ModelRc::new(VecModel::from(bars)));
        store.set_dots(ModelRc::new(VecModel::from(dots)));
        store.set_slices(ModelRc::new(VecModel::from(slices)));
        store.set_notes(ModelRc::new(VecModel::from(notes)));
        #[allow(clippy::cast_possible_truncation)]
        {
            store.set_vb_w(w as f32);
            store.set_vb_h(h as f32);
        }
        store.set_lines(lines(&built, w, h));
        store.set_legend(keys(&built.legend));
        store.set_stats(keys(&built.stats));
        store.set_x_ticks(ticks(&built.x_ticks));
        store.set_y_ticks(ticks(&built.y_ticks));
        store.set_y2_ticks(ticks(&built.y2_ticks));
        store.set_x_grid(built.x_grid);
        store.set_y_grid(built.y_grid);
        store.set_axes(built.axes);
        store.set_x_title(built.x_title.as_str().into());
        store.set_y_title(built.y_title.as_str().into());
        store.set_y2_title(built.y2_title.as_str().into());
        store.set_note(built.note.as_str().into());
        store.set_credit(built.credit.as_str().into());
        let (lo, hi) = built.heat.clone().unwrap_or_default();
        store.set_heat_lo(lo.into());
        store.set_heat_hi(hi.into());
        store.set_heat_title(built.heat_title.as_str().into());
        #[allow(clippy::cast_possible_truncation)]
        store.set_left(built.left_margin() as f32);
        store.set_drawn(built.drawn());
        SHOWN.with(|b| b.replace(Some(built)));
    }

    /// Zoom by `factor` (below 1 zooms in) keeping plot fraction `at` where it is.
    pub(super) fn chart_zoom(window: &AppWindow, at: f32, factor: f32) {
        Self::chart_move(window, |full, (v0, v1)| {
            let at = f64::from(at).clamp(0.0, 1.0);
            let pivot = v0 + (v1 - v0) * at;
            let span = ((v1 - v0) * f64::from(factor)).clamp(chart::view::min_span(full), 1.0);
            (pivot - span * at, pivot - span * at + span)
        });
    }

    /// Pan by `delta` widths of the window (positive moves right, to later values).
    pub(super) fn chart_pan(window: &AppWindow, delta: f32) {
        Self::chart_move(window, |_, (v0, v1)| {
            let d = (v1 - v0) * f64::from(delta);
            (v0 + d, v1 + d)
        });
    }

    /// Put the window's start at `from` (the overview's thumb), keeping its width.
    pub(super) fn chart_view_at(window: &AppWindow, from: f32) {
        Self::chart_move(window, |_, (v0, v1)| {
            let from = f64::from(from);
            (from, from + (v1 - v0))
        });
    }

    pub(super) fn chart_reset_view(window: &AppWindow) {
        VIEW.with(|v| v.set(Some((0.0, 1.0))));
        Self::chart_show(window);
    }

    fn chart_move(window: &AppWindow, f: impl FnOnce(&chart::Chart, (f64, f64)) -> (f64, f64)) {
        let next = BUILT.with(|b| {
            let built = b.borrow();
            let full = built.as_ref()?;
            match &full.x_axis {
                chart::view::XAxis::None => return None,
                chart::view::XAxis::Categories(c) if c.len() <= 12 => return None,
                _ => {},
            }
            let now = VIEW.with(Cell::get).unwrap_or((0.0, 1.0));
            let (a, b) = f(full, now);
            let next = chart::view::clamp(full, a, b);
            ((next.0 - now.0).abs() > 1e-9 || (next.1 - now.1).abs() > 1e-9).then_some(next)
        });
        if let Some(next) = next {
            VIEW.with(|v| v.set(Some(next)));
            Self::chart_show(window);
        }
    }

    /// The plot was laid out at a new size.
    pub(super) fn chart_resized(&self, window: &AppWindow, w: f32, h: f32) {
        let size = (f64::from(w.max(1.0)), f64::from(h.max(1.0)));
        let old = PLOT.with(Cell::get);
        if (old.0 - size.0).abs() < 0.5 && (old.1 - size.1).abs() < 0.5 {
            return;
        }
        PLOT.with(|p| p.set(size));
        // Label thinning and the treemap / map layouts follow the size; a redraw is cheap.
        self.chart_draw(window);
    }

    /// What is under the pointer at plot fraction (x, y): its tooltip, and the shape to
    /// highlight.
    pub(super) fn chart_hit(window: &AppWindow, x: f32, y: f32) -> SharedString {
        let (w, h) = PLOT.with(Cell::get);
        let hit = SHOWN.with(|b| {
            b.borrow()
                .as_ref()
                .map(|c| chart::view::hit(c, f64::from(x), f64::from(y), w, h))
                .unwrap_or_default()
        });
        let store = window.global::<ChartStore>();
        store.set_hover_bar(hit.bar.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1));
        store.set_hover_dot(hit.dot.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1));
        #[allow(clippy::cast_possible_truncation)]
        let marks: Vec<ChartPoint> = hit
            .marks
            .iter()
            .map(|(x, y, s)| ChartPoint {
                x: *x as f32,
                y: *y as f32,
                label: SharedString::new(),
                series: *s,
                r: 4.0,
            })
            .collect();
        store.set_marks(ModelRc::new(VecModel::from(marks)));
        hit.text.into()
    }

    fn chart_svg(&self) -> Option<String> {
        // What the user sees: the zoomed window, if any.
        let built = SHOWN.with(|b| b.borrow().clone())?;
        if !built.drawn() {
            return None;
        }
        let title = if built.y_title.is_empty() {
            built.x_title.clone()
        } else if built.x_title.is_empty() {
            built.y_title.clone()
        } else {
            format!("{} by {}", built.y_title, built.x_title)
        };
        Some(chart::svg(&built, &title))
    }

    pub(super) fn chart_copy(&self, window: &AppWindow) {
        if let Some(svg) = self.chart_svg() {
            window.invoke_copy_text(svg.into());
            self.toast(window, "Copied the chart as SVG", false);
        }
    }

    pub(super) fn chart_copy_data(&self, window: &AppWindow) {
        if let Some(built) = self.chart_build()
            && built.table.len() > 1
        {
            window.invoke_copy_text(chart::table_tsv(&built).into());
            self.toast(
                window,
                "Copied the chart's numbers, separated by tabs for a spreadsheet",
                false,
            );
        }
    }

    pub(super) fn chart_export(&self, window: &AppWindow) {
        let Some(svg) = self.chart_svg() else {
            return;
        };
        let Some(path) = pick_svg() else {
            return;
        };
        match std::fs::write(&path, svg) {
            Ok(()) => self.toast(window, &format!("Saved {}", path.display()), false),
            Err(e) => self.toast(window, &format!("Could not save the chart: {e}"), true),
        }
    }
}

fn pick_svg() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("NUSADB_STUDIO_EXPORT_DIR") {
        return Some(PathBuf::from(dir).join("chart.svg"));
    }
    rfd::FileDialog::new()
        .set_title("Export chart")
        .set_file_name("chart.svg")
        .add_filter("SVG image", &["svg"])
        .save_file()
}
