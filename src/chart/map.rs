//! The map chart: regions shaded by a value (choropleth), or points from latitude and longitude
//! over the country outlines.

use std::collections::HashMap;

use super::geo::{self, Atlas, Fit};
use super::{
    Agg, Chart, GroupBy, HEAT, Key, Line, MAX_SERIES, NEUTRAL, Note, Options, Point, Probe, Sort,
    axis, cell_number, column, exact, group, key, series_index, y_title,
};
use crate::backend::ResultSet;

/// The world without Antarctica.
const WORLD_VIEW: (f64, f64, f64, f64) = (-180.0, -58.0, 180.0, 84.0);

fn view_of(atlas: &Atlas) -> (f64, f64, f64, f64) {
    if atlas.regions.len() > 100 {
        WORLD_VIEW
    } else {
        let (x0, y0, x1, y1) = atlas.bounds;
        (x0 - 0.5, y0 - 0.5, x1 + 0.5, y1 + 0.5)
    }
}

fn project(rings: &[Vec<(f64, f64)>], fit: &Fit) -> Vec<Vec<(f64, f64)>> {
    rings
        .iter()
        .map(|r| r.iter().map(|(lon, lat)| fit.at(*lon, *lat)).collect())
        .collect()
}

/// Columns named like a latitude and a longitude ("lat", "latitude", "lintang"; "lon", "lng",
/// "longitude", "bujur").
#[must_use]
pub fn position_columns(result: &ResultSet) -> Option<(usize, usize)> {
    let find = |names: &[&str]| {
        result
            .columns
            .iter()
            .position(|c| names.contains(&c.to_ascii_lowercase().as_str()))
    };
    Some((
        find(&["lat", "latitude", "lintang", "y_lat"])?,
        find(&["lon", "lng", "long", "longitude", "bujur", "x_lon"])?,
    ))
}

/// The column whose values most often name a province or a country.
#[must_use]
pub fn region_column(result: &ResultSet) -> Option<usize> {
    (0..result.columns.len())
        .map(|c| {
            let values: Vec<String> = result
                .rows
                .iter()
                .take(200)
                .filter_map(|r| r.get(c).cloned().flatten())
                .collect();
            let hits = values
                .iter()
                .filter(|v| geo::indonesia().find(v).is_some() || geo::world().find(v).is_some())
                .count();
            (c, hits, values.len())
        })
        .filter(|(_, hits, n)| *hits * 2 > *n && *n > 0)
        .max_by_key(|(_, hits, _)| *hits)
        .map(|(c, ..)| c)
}

/// Whether the X and Y columns look like latitude and longitude.
#[must_use]
pub fn looks_like_points(result: &ResultSet, x: usize, y: Option<usize>) -> bool {
    let Some(y) = y else { return false };
    let mut seen = 0;
    for row in result.rows.iter().take(200) {
        match (cell_number(row, x), cell_number(row, y)) {
            (Some(lat), Some(lon)) if lat.abs() <= 90.0 && lon.abs() <= 180.0 => seen += 1,
            (Some(_), Some(_)) => return false,
            _ => {},
        }
    }
    seen > 0
}

pub fn map(result: &ResultSet, o: &Options, chart: &mut Chart) {
    chart.axes = false;
    chart.y_grid = false;
    if o.points {
        points(result, o, chart);
    } else {
        regions(result, o, chart);
    }
}

/// A dot on the points map: latitude, longitude, series and size value.
type Dot = (f64, f64, usize, Option<f64>);

/// A region drawn on the map: its name, code and outer rings in degrees.
struct Shape<'a> {
    name: &'a str,
    code: &'a str,
    rings: &'a [Vec<(f64, f64)>],
}

/// The rings of a GeoJSON geometry or feature, as (longitude, latitude): Polygon and
/// MultiPolygon give their outer rings, a Point a small square. `None` when `text` is no
/// GeoJSON geometry.
fn geojson_rings(text: &str) -> Option<Vec<Vec<(f64, f64)>>> {
    let value: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    let geometry = match value.get("type")?.as_str()? {
        "Feature" => value.get("geometry")?.clone(),
        _ => value,
    };
    let ring = |r: &serde_json::Value| -> Option<Vec<(f64, f64)>> {
        r.as_array()?
            .iter()
            .map(|p| {
                let p = p.as_array()?;
                Some((p.first()?.as_f64()?, p.get(1)?.as_f64()?))
            })
            .collect()
    };
    let coords = geometry.get("coordinates")?;
    let rings: Vec<Vec<(f64, f64)>> = match geometry.get("type")?.as_str()? {
        "Polygon" => vec![ring(coords.as_array()?.first()?)?],
        "MultiPolygon" => coords
            .as_array()?
            .iter()
            .filter_map(|poly| ring(poly.as_array()?.first()?))
            .collect(),
        "Point" => {
            let p = coords.as_array()?;
            let (x, y) = (p.first()?.as_f64()?, p.get(1)?.as_f64()?);
            let d = 0.05;
            vec![vec![
                (x - d, y - d),
                (x + d, y - d),
                (x + d, y + d),
                (x - d, y + d),
            ]]
        },
        _ => return None,
    };
    let rings: Vec<Vec<(f64, f64)>> = rings.into_iter().filter(|r| r.len() >= 3).collect();
    (!rings.is_empty()).then_some(rings)
}

/// The column whose values are GeoJSON shapes, when most of them are.
#[must_use]
pub fn geojson_column(result: &ResultSet) -> Option<usize> {
    (0..result.columns.len()).find(|c| {
        let values: Vec<&String> = result
            .rows
            .iter()
            .take(50)
            .filter_map(|r| r.get(*c).and_then(Option::as_ref))
            .collect();
        !values.is_empty()
            && values.iter().filter(|v| geojson_rings(v).is_some()).count() * 2 > values.len()
    })
}

fn regions(result: &ResultSet, o: &Options, chart: &mut Chart) {
    if let Some(shapes) = geojson_column(result) {
        db_regions(result, o, shapes, chart);
        return;
    }
    let agg = if o.y.is_none() { Agg::Count } else { o.agg };
    let k = |row: &[Option<String>]| (key(row, o.x), None);
    let by = GroupBy {
        key: &k,
        y: o.y,
        series: None,
        agg,
        max_series: 1,
        sort: Sort::Result,
        limit: None,
    };
    let g = group(result, &by);
    chart.y_title = y_title(result, o.y, agg);
    let atlas = geo::pick(g.categories.iter().map(String::as_str));
    // Several spellings of one region add up ("Jakarta" and "DKI Jakarta").
    let mut value: HashMap<usize, f64> = HashMap::new();
    let mut missing: Vec<String> = Vec::new();
    for (ci, c) in g.categories.iter().enumerate() {
        let Some(v) = g.get(ci, 0) else { continue };
        match atlas.find(c) {
            Some(r) => *value.entry(r).or_insert(0.0) += v,
            None => missing.push(c.clone()),
        }
    }
    if value.is_empty() {
        chart.note =
            "No value names a province or country. Use names, codes or ISO codes.".to_owned();
        return;
    }
    let shapes: Vec<Shape<'_>> = atlas
        .regions
        .iter()
        .map(|r| Shape {
            name: &r.name,
            code: &r.code,
            rings: &r.rings,
        })
        .collect();
    let kind = if atlas.regions.len() > 100 {
        "country"
    } else {
        "province"
    };
    shade(chart, o, &shapes, &value, view_of(atlas), kind);
    chart.credit = if atlas.regions.len() > 100 {
        geo::CREDIT_WORLD
    } else {
        geo::CREDIT_INDONESIA
    }
    .to_owned();
    if !missing.is_empty() {
        let shown: Vec<&str> = missing.iter().take(4).map(String::as_str).collect();
        chart.note = format!(
            "{} values match no region: {}{}",
            missing.len(),
            shown.join(", "),
            if missing.len() > 4 { ", …" } else { "" }
        );
    }
}

/// Regions whose shapes come from a GeoJSON column of the result, named by the Region column.
fn db_regions(result: &ResultSet, o: &Options, shapes_col: usize, chart: &mut Chart) {
    let agg = if o.y.is_none() { Agg::Count } else { o.agg };
    chart.y_title = y_title(result, o.y, agg);
    // One shape per name (the first row's), values folded per name.
    let mut names: Vec<String> = Vec::new();
    let mut rings: Vec<Vec<Vec<(f64, f64)>>> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut sums: HashMap<usize, (f64, usize)> = HashMap::new();
    for row in &result.rows {
        let Some(r) = row
            .get(shapes_col)
            .and_then(Option::as_deref)
            .and_then(geojson_rings)
        else {
            continue;
        };
        let name = if o.x == shapes_col {
            format!("#{}", names.len() + 1)
        } else {
            key(row, o.x)
        };
        let i = *at.entry(name.clone()).or_insert_with(|| {
            names.push(name);
            rings.push(r);
            names.len() - 1
        });
        let v = match o.y {
            Some(c) => cell_number(row, c),
            None => Some(1.0),
        };
        if let Some(v) = v {
            let e = sums.entry(i).or_insert((0.0, 0));
            e.0 += v;
            e.1 += 1;
        }
    }
    if names.is_empty() {
        chart.note = "No row holds a GeoJSON Polygon, MultiPolygon or Point.".to_owned();
        return;
    }
    let value: HashMap<usize, f64> = sums
        .into_iter()
        .map(|(i, (sum, n))| {
            #[allow(clippy::cast_precision_loss)]
            let v = match agg {
                Agg::Count => n as f64,
                Agg::Avg => sum / n as f64,
                _ => sum,
            };
            (i, v)
        })
        .collect();
    let mut bounds = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for (x, y) in rings.iter().flatten().flatten() {
        bounds = (
            bounds.0.min(*x),
            bounds.1.min(*y),
            bounds.2.max(*x),
            bounds.3.max(*y),
        );
    }
    let pad = ((bounds.2 - bounds.0).max(bounds.3 - bounds.1) * 0.05).max(0.01);
    let view = (
        bounds.0 - pad,
        bounds.1 - pad,
        bounds.2 + pad,
        bounds.3 + pad,
    );
    // The coastlines and borders around the shapes, faint, so their place reads at a glance.
    let fit = Fit::new(view, o.width, o.height);
    let id = geo::indonesia();
    let inside_id = {
        let (a, b, c, d) = id.bounds;
        bounds.0 >= a - 1.0 && bounds.2 <= c + 1.0 && bounds.1 >= b - 1.0 && bounds.3 <= d + 1.0
    };
    let base = if inside_id { id } else { geo::world() };
    for region in &base.regions {
        let mut line = Line::fill(project(&region.rings, &fit), NEUTRAL, 0.06);
        line.stroke = true;
        line.width = 0.5;
        chart.lines.push(line);
    }
    let shapes: Vec<Shape<'_>> = names
        .iter()
        .zip(&rings)
        .map(|(n, r)| Shape {
            name: n,
            code: "",
            rings: r,
        })
        .collect();
    shade(chart, o, &shapes, &value, view, &column(result, o.x));
    chart.credit = format!(
        "Shapes: the GeoJSON in column {} · background: {}",
        column(result, shapes_col),
        if inside_id {
            geo::CREDIT_INDONESIA
        } else {
            geo::CREDIT_WORLD
        }
    );
}

/// Draw `shapes` shaded by `value` (by shape index), with value labels where they fit, a
/// ranking beside the map and a hover readout for every shape.
#[allow(clippy::too_many_lines)]
fn shade(
    chart: &mut Chart,
    o: &Options,
    shapes: &[Shape<'_>],
    value: &HashMap<usize, f64>,
    view: (f64, f64, f64, f64),
    kind: &str,
) {
    let lo = value.values().copied().fold(f64::INFINITY, f64::min);
    let hi = value.values().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = if hi > lo { hi - lo } else { 1.0 };
    let total: f64 = value.values().sum();
    let short = axis::unit_format(lo.abs().max(hi.abs()));
    let fit = Fit::new(view, o.width, o.height);
    let mut probe = Vec::new();
    chart.table.push(vec![
        kind.to_owned(),
        "code".to_owned(),
        chart.y_title.clone(),
        "share".to_owned(),
    ]);
    let mut projected = Vec::with_capacity(shapes.len());
    for (ri, region) in shapes.iter().enumerate() {
        let parts = project(region.rings, &fit);
        let v = value.get(&ri).copied();
        let mut line = Line::fill(
            parts.clone(),
            if v.is_some() { HEAT } else { NEUTRAL },
            0.12,
        );
        line.stroke = true;
        line.width = 0.7;
        if let Some(v) = v {
            // The smallest value still reads as data, well apart from "no data".
            line.shade = 0.3 + 0.7 * (v - lo) / span;
            line.opacity = 1.0;
        }
        let share = |v: f64| {
            if total > 0.0 {
                format!("{:.1} %", v / total * 100.0)
            } else {
                String::new()
            }
        };
        probe.push((
            match v {
                Some(v) => format!("{}: {} ({} of the total)", region.name, exact(v), share(v)),
                None => format!("{}: no data", region.name),
            },
            parts.clone(),
        ));
        projected.push(parts);
        chart.lines.push(line);
    }
    chart.probe = Probe::Regions(probe);

    // Ranked, largest first: the table, the list beside the map and the labels.
    let mut ranked: Vec<(usize, f64)> = value.iter().map(|(i, v)| (*i, *v)).collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (i, v) in &ranked {
        let share = if total > 0.0 {
            format!("{:.1} %", v / total * 100.0)
        } else {
            String::new()
        };
        chart.table.push(vec![
            shapes[*i].name.to_owned(),
            shapes[*i].code.to_owned(),
            exact(*v),
            share,
        ]);
    }
    chart.stats.push(Key {
        name: format!(
            "Total {} · {} of {} {kind}s with data",
            axis::unit_format(total.abs())(total),
            value.len(),
            shapes.len()
        ),
        series: NEUTRAL,
        line: false,
    });
    for (n, (i, v)) in ranked.iter().take(8).enumerate() {
        chart.stats.push(Key {
            name: format!(
                "{}. {}  {}{}",
                n + 1,
                shapes[*i].name,
                short(*v),
                if total > 0.0 {
                    format!("\u{a0}·\u{a0}{}", percent(v / total * 100.0))
                } else {
                    String::new()
                }
            ),
            series: NEUTRAL,
            line: false,
        });
    }
    if ranked.len() > 8 {
        chart.stats.push(Key {
            name: format!("… {} more in the data table", ranked.len() - 8),
            series: NEUTRAL,
            line: false,
        });
    }

    // Value labels on the shapes, largest first, where they fit without touching another.
    let mut placed: Vec<(f64, f64, f64, f64)> = Vec::new();
    for (i, v) in &ranked {
        let Some(ring) = projected[*i]
            .iter()
            .max_by(|a, b| extent(a).total_cmp(&extent(b)))
        else {
            continue;
        };
        let (x0, y0, x1, y1) = bbox(ring);
        let width_px = (x1 - x0) * o.width;
        let wide = width_px >= 90.0;
        let text = if wide {
            format!("{} {}", shapes[*i].name, short(*v))
        } else {
            short(*v)
        };
        #[allow(clippy::cast_precision_loss)]
        let w = (text.chars().count() as f64 * 6.5 + 8.0) / o.width.max(1.0);
        let h = 16.0 / o.height.max(1.0);
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let mine = (cx - w / 2.0, cy - h / 2.0, cx + w / 2.0, cy + h / 2.0);
        let clash = placed
            .iter()
            .any(|p| mine.0 < p.2 && p.0 < mine.2 && mine.1 < p.3 && p.1 < mine.3);
        if clash || width_px < 18.0 {
            continue;
        }
        placed.push(mine);
        chart.notes.push(Note {
            x: cx,
            y: cy,
            text,
            align: 0,
            valign: 0,
            series: NEUTRAL,
            pinned: false,
        });
    }
    chart.heat = Some((short(lo), short(hi)));
    chart.heat_title.clone_from(&chart.y_title);
}

/// A share for the ranking: whole percents, one decimal below 10 %.
fn percent(p: f64) -> String {
    if p < 10.0 {
        format!("{p:.1}\u{a0}%")
    } else {
        format!("{p:.0}\u{a0}%")
    }
}

fn bbox(ring: &[(f64, f64)]) -> (f64, f64, f64, f64) {
    ring.iter().fold(
        (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ),
        |(a, b, c, d), (x, y)| (a.min(*x), b.min(*y), c.max(*x), d.max(*y)),
    )
}

fn extent(ring: &[(f64, f64)]) -> f64 {
    let (x0, y0, x1, y1) = bbox(ring);
    (x1 - x0) * (y1 - y0)
}

#[allow(clippy::too_many_lines)]
fn points(result: &ResultSet, o: &Options, chart: &mut Chart) {
    let Some(lon_col) = o.y else {
        chart.note = "Pick the Longitude column.".to_owned();
        return;
    };
    let mut names: Vec<String> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut dots: Vec<Dot> = Vec::new();
    // A name for each dot: the first text column that is not already in use.
    let used = [Some(o.x), Some(lon_col), o.series, o.size];
    let name_col = (0..result.columns.len())
        .find(|c| !used.contains(&Some(*c)) && !super::is_numeric(result, *c));
    let mut dot_names: Vec<String> = Vec::new();
    for row in &result.rows {
        let (Some(lat), Some(lon)) = (cell_number(row, o.x), cell_number(row, lon_col)) else {
            continue;
        };
        if lat.abs() > 90.0 || lon.abs() > 180.0 {
            continue;
        }
        let s = o.series.map_or(0, |c| {
            let k = key(row, c);
            let i = *at.entry(k.clone()).or_insert_with(|| {
                names.push(k);
                names.len() - 1
            });
            i.min(MAX_SERIES - 1)
        });
        dots.push((lat, lon, s, o.size.and_then(|c| cell_number(row, c))));
        dot_names.push(name_col.map(|c| key(row, c)).unwrap_or_default());
    }
    if dots.is_empty() {
        chart.note = "No rows have a latitude (-90..90) and longitude (-180..180).".to_owned();
        return;
    }
    if names.len() > MAX_SERIES {
        names.truncate(MAX_SERIES);
        names[MAX_SERIES - 1] = "Other".to_owned();
    }
    // Frame the points with some room; at least a few degrees across.
    let (mut x0, mut y0, mut x1, mut y1) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for (lat, lon, ..) in &dots {
        x0 = x0.min(*lon);
        x1 = x1.max(*lon);
        y0 = y0.min(*lat);
        y1 = y1.max(*lat);
    }
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let half_w = ((x1 - x0) * 0.6).max(2.0);
    let half_h = ((y1 - y0) * 0.6).max(2.0);
    let view = (
        (cx - half_w).max(-180.0),
        (cy - half_h).max(-85.0),
        (cx + half_w).min(180.0),
        (cy + half_h).min(85.0),
    );
    let fit = Fit::new(view, o.width, o.height);
    let id = geo::indonesia();
    let in_indonesia = {
        let (a, b, c, d) = id.bounds;
        x0 >= a - 1.0 && x1 <= c + 1.0 && y0 >= b - 1.0 && y1 <= d + 1.0
    };
    let mut probe = Vec::new();
    for region in &geo::world().regions {
        if in_indonesia && region.code == "IDN" {
            continue;
        }
        let parts = project(&region.rings, &fit);
        let mut line = Line::fill(parts.clone(), NEUTRAL, 0.14);
        line.stroke = true;
        line.width = 0.7;
        probe.push((region.name.clone(), parts));
        chart.lines.push(line);
    }
    if in_indonesia {
        for region in &id.regions {
            let parts = project(&region.rings, &fit);
            let mut line = Line::fill(parts.clone(), NEUTRAL, 0.14);
            line.stroke = true;
            line.width = 0.7;
            probe.push((region.name.clone(), parts));
            chart.lines.push(line);
        }
    }
    chart.probe = Probe::Regions(probe);
    let (slo, shi) = dots
        .iter()
        .filter_map(|d| d.3)
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
            (lo.min(v), hi.max(v))
        });
    // Many dots stay small, so a dense area reads as dense rather than as one blob.
    let (r_min, r_span, r_flat) = match dots.len() {
        0..=60 => (3.0, 17.0, 7.0),
        61..=500 => (2.0, 8.0, 4.0),
        _ => (1.5, 4.5, 2.5),
    };
    let radius = |v: Option<f64>| match v {
        Some(v) if shi > slo => r_min + r_span * ((v - slo) / (shi - slo)).sqrt(),
        Some(_) => r_flat,
        None => 0.0,
    };
    let size_name = o.size.map(|c| column(result, c));
    let mut sorted: Vec<(usize, &Dot)> = dots.iter().enumerate().collect();
    sorted.sort_by(|a, b| radius(b.1.3).total_cmp(&radius(a.1.3)));
    let total: f64 = dots.iter().filter_map(|d| d.3).sum();
    let short = axis::unit_format(shi.abs().max(slo.abs()));
    chart.table.push(vec![
        column(result, o.x),
        column(result, lon_col),
        size_name.clone().unwrap_or_default(),
    ]);
    let mut placed: Vec<(f64, f64, f64, f64)> = Vec::new();
    for (di, (lat, lon, s, size)) in sorted.iter().copied().take(5000) {
        let (x, y) = fit.at(*lon, *lat);
        let name = dot_names.get(di).cloned().unwrap_or_default();
        let mut label = format!("{}, {}", exact(*lat), exact(*lon));
        if o.series.is_some() {
            label = format!("{}: {label}", names.get(*s).cloned().unwrap_or_default());
        }
        if !name.is_empty() {
            label = format!("{name} · {label}");
        }
        // The name beside the dot, biggest dots first, where it does not touch another.
        // Names only while the dots are few enough to read one by one.
        if !name.is_empty() && dots.len() <= 60 && placed.len() < 40 {
            let text = match size {
                Some(v) => format!("{name} {}", short(*v)),
                None => name.clone(),
            };
            let r = radius(*size).max(3.0);
            #[allow(clippy::cast_precision_loss)]
            let w = (text.chars().count() as f64 * 6.5 + 8.0) / o.width.max(1.0);
            let h = 16.0 / o.height.max(1.0);
            // Right of the dot, or left of it when the right has no room.
            let gap = (r + 3.0) / o.width.max(1.0);
            let right = (x + gap, y - h / 2.0, x + gap + w, y + h / 2.0);
            let left = (x - gap - w, y - h / 2.0, x - gap, y + h / 2.0);
            let free = |b: &(f64, f64, f64, f64)| {
                b.0 >= 0.0
                    && b.2 <= 1.0
                    && !placed
                        .iter()
                        .any(|p| b.0 < p.2 && p.0 < b.2 && b.1 < p.3 && p.1 < b.3)
            };
            let spot = if free(&right) {
                Some((right, x + gap, -1))
            } else if free(&left) {
                Some((left, x - gap, 1))
            } else {
                None
            };
            if let Some((bounds, at, align)) = spot {
                placed.push(bounds);
                chart.notes.push(Note {
                    x: at,
                    y,
                    text,
                    align,
                    valign: 0,
                    series: NEUTRAL,
                    pinned: false,
                });
            }
        }
        if let (Some(v), Some(n)) = (size, &size_name) {
            label.push_str(&format!(" · {n} {}", exact(*v)));
        }
        chart.points.push(Point {
            x,
            y,
            label,
            series: series_index(*s),
            r: radius(*size),
        });
        chart.table.push(vec![
            exact(*lat),
            exact(*lon),
            size.map(exact).unwrap_or_default(),
        ]);
    }
    // A ranking beside the map when the dots carry a size.
    if let Some(n) = &size_name
        && total > 0.0
    {
        chart.stats.push(Key {
            name: format!(
                "Total {n} {} over {} points",
                axis::unit_format(total.abs())(total),
                dots.len()
            ),
            series: NEUTRAL,
            line: false,
        });
        if dots.len() > 60 {
            chart.stats.push(Key {
                name: "Too many points to rank one by one: GROUP BY a place to compare places."
                    .to_owned(),
                series: NEUTRAL,
                line: false,
            });
        }
        let ranked = if dots.len() > 60 { 0 } else { 8 };
        for (rank, (di, d)) in sorted
            .iter()
            .filter(|(_, d)| d.3.is_some())
            .take(ranked)
            .enumerate()
        {
            let v = d.3.unwrap_or(0.0);
            let name = dot_names.get(*di).cloned().unwrap_or_default();
            chart.stats.push(Key {
                name: format!(
                    "{}. {}  {}\u{a0}·\u{a0}{}",
                    rank + 1,
                    if name.is_empty() {
                        format!("{}, {}", exact(d.0), exact(d.1))
                    } else {
                        name
                    },
                    short(v),
                    percent(v / total * 100.0)
                ),
                series: NEUTRAL,
                line: false,
            });
        }
    }
    if o.series.is_some() {
        chart.legend = names
            .iter()
            .enumerate()
            .map(|(i, n)| Key::new(n.clone(), i))
            .collect();
    }
    chart.credit = if in_indonesia {
        geo::CREDIT_INDONESIA
    } else {
        geo::CREDIT_WORLD
    }
    .to_owned();
    let skipped = result.rows.len() - dots.len();
    if skipped > 0 {
        chart.note = format!("{skipped} rows without a valid position are left out.");
    }
}

#[cfg(test)]
mod tests {
    use super::geojson_rings;

    #[test]
    fn geojson_shapes_are_read_from_a_cell() {
        let poly = r#"{"type":"Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]]}"#;
        assert_eq!(geojson_rings(poly).unwrap()[0].len(), 4);
        let feature = r#"{"type":"Feature","geometry":{"type":"MultiPolygon","coordinates":[[[[0,0],[1,0],[1,1],[0,0]]],[[[5,5],[6,5],[6,6],[5,5]]]]}}"#;
        assert_eq!(geojson_rings(feature).unwrap().len(), 2);
        assert_eq!(
            geojson_rings(r#"{"type":"Point","coordinates":[106.8,-6.2]}"#).unwrap()[0].len(),
            4
        );
        assert!(geojson_rings("Jawa Barat").is_none());
        assert!(geojson_rings(r#"{"type":"LineString","coordinates":[[0,0],[1,1]]}"#).is_none());
    }
}
