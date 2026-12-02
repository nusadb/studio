//! The map chart: regions shaded by a value (choropleth), or points from latitude and longitude
//! over the country outlines.

use std::collections::HashMap;

use super::geo::{self, Atlas, Fit};
use super::{
    Agg, Chart, GroupBy, HEAT, Key, Line, MAX_SERIES, NEUTRAL, Options, Point, Probe, Sort,
    cell_number, column, exact, group, key, series_index, y_title,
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

fn regions(result: &ResultSet, o: &Options, chart: &mut Chart) {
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
    // Shades run from the smallest value to the largest.
    let lo = value.values().copied().fold(f64::INFINITY, f64::min);
    let hi = value.values().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = if hi > lo { hi - lo } else { 1.0 };
    let fit = Fit::new(view_of(atlas), o.width, o.height);
    let mut probe = Vec::new();
    chart.table.push(vec![
        if atlas.regions.len() > 100 {
            "country"
        } else {
            "province"
        }
        .to_owned(),
        "code".to_owned(),
        chart.y_title.clone(),
    ]);
    for (ri, region) in atlas.regions.iter().enumerate() {
        let parts = project(&region.rings, &fit);
        let v = value.get(&ri).copied();
        let mut line = Line::fill(
            parts.clone(),
            if v.is_some() { HEAT } else { NEUTRAL },
            0.12,
        );
        line.stroke = true;
        line.width = 0.7;
        if let Some(v) = v {
            line.shade = (v - lo) / span;
            line.opacity = 1.0;
            chart
                .table
                .push(vec![region.name.clone(), region.code.clone(), exact(v)]);
        }
        probe.push((
            match v {
                Some(v) => format!("{}: {}", region.name, exact(v)),
                None => format!("{}: no data", region.name),
            },
            parts,
        ));
        chart.lines.push(line);
    }
    chart.probe = Probe::Regions(probe);
    chart.heat = Some((exact(lo), exact(hi)));
    chart.heat_title.clone_from(&chart.y_title);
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

#[allow(clippy::too_many_lines)]
fn points(result: &ResultSet, o: &Options, chart: &mut Chart) {
    let Some(lon_col) = o.y else {
        chart.note = "Pick the Longitude column.".to_owned();
        return;
    };
    let mut names: Vec<String> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut dots: Vec<(f64, f64, usize, Option<f64>)> = Vec::new();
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
    let radius = |v: Option<f64>| match v {
        Some(v) if shi > slo => 3.0 + 17.0 * ((v - slo) / (shi - slo)).sqrt(),
        Some(_) => 7.0,
        None => 0.0,
    };
    let size_name = o.size.map(|c| column(result, c));
    let mut sorted: Vec<&(f64, f64, usize, Option<f64>)> = dots.iter().collect();
    sorted.sort_by(|a, b| radius(b.3).total_cmp(&radius(a.3)));
    chart.table.push(vec![
        column(result, o.x),
        column(result, lon_col),
        size_name.clone().unwrap_or_default(),
    ]);
    for (lat, lon, s, size) in sorted.into_iter().take(5000) {
        let (x, y) = fit.at(*lon, *lat);
        let mut label = format!("{}, {}", exact(*lat), exact(*lon));
        if o.series.is_some() {
            label = format!("{}: {label}", names.get(*s).cloned().unwrap_or_default());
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
