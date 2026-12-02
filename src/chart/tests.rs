use super::*;

fn data() -> ResultSet {
    ResultSet {
        columns: vec!["city".into(), "score".into(), "n".into(), "kind".into()],
        types: vec!["text".into(), "int".into(), "int".into(), "text".into()],
        rows: vec![
            vec![
                Some("A".into()),
                Some("10".into()),
                Some("1".into()),
                Some("x".into()),
            ],
            vec![
                Some("B".into()),
                Some("20".into()),
                Some("2".into()),
                Some("y".into()),
            ],
            vec![
                Some("A".into()),
                Some("30".into()),
                Some("3".into()),
                Some("y".into()),
            ],
            vec![None, Some("x".into()), Some("4".into()), Some("x".into())],
        ],
    }
}

fn opts(kind: Kind, x: usize, y: Option<usize>, agg: Agg) -> Options {
    Options::new(kind, x, y, agg)
}

fn rows(cols: &[&str], data: &[&[&str]]) -> ResultSet {
    ResultSet {
        columns: cols.iter().map(|c| (*c).to_owned()).collect(),
        types: vec!["text".to_owned(); cols.len()],
        rows: data
            .iter()
            .map(|r| r.iter().map(|v| Some((*v).to_owned())).collect())
            .collect(),
    }
}

#[test]
fn bars_group_and_sum() {
    let c = build(&data(), &opts(Kind::Bar, 0, Some(1), Agg::Sum));
    let labels: Vec<_> = c
        .bars
        .iter()
        .map(|b| (b.label.as_str(), b.value.as_str()))
        .collect();
    assert_eq!(labels, vec![("A", "40"), ("B", "20"), ("NULL", "0")]);
    assert_eq!(c.y_title, "sum(score)");
    let counted = build(&data(), &opts(Kind::Bar, 0, None, Agg::Sum));
    assert_eq!(counted.bars[0].value, "2");
    assert_eq!(table_tsv(&c).lines().next(), Some("city\tsum(score)"));
}

#[test]
fn order_top_and_series() {
    let mut o = opts(Kind::Bar, 0, Some(1), Agg::Sum);
    o.order = Order::Value;
    o.top = Some(1);
    let c = build(&data(), &o);
    let labels: Vec<_> = c.bars.iter().map(|b| b.label.as_str()).collect();
    assert_eq!(labels, vec!["A", "Other (2)"]);
    let mut s = opts(Kind::Bar, 0, Some(1), Agg::Sum);
    s.series = Some(3);
    let c = build(&data(), &s);
    let names: Vec<_> = c.legend.iter().map(|k| k.name.as_str()).collect();
    assert_eq!(names, vec!["x", "y"]);
    assert_eq!(c.bars.len(), 4);
}

#[test]
fn stacked_and_percent_bars() {
    let d = rows(
        &["g", "s", "v"],
        &[
            &["a", "p", "1"],
            &["a", "q", "3"],
            &["b", "p", "2"],
            &["b", "q", "2"],
        ],
    );
    let mut o = opts(Kind::Bar, 0, Some(2), Agg::Sum);
    o.series = Some(1);
    o.mode = Mode::Stacked;
    let c = build(&d, &o);
    // The second piece of "a" starts where the first ends.
    let a: Vec<&Bar> = c.bars.iter().filter(|b| b.label.ends_with("a")).collect();
    assert!((a[1].y0 - (a[0].y0 + a[0].h)).abs() < 1e-9);
    assert!((a[0].x0 - a[1].x0).abs() < 1e-12);
    o.mode = Mode::Percent;
    let c = build(&d, &o);
    assert_eq!(c.bars[1].value, "75 %");
    assert_eq!(c.y_ticks.last().map(|t| t.label.as_str()), Some("100 %"));
    o.horizontal = true;
    let c = build(&d, &o);
    assert!(c.x_grid && !c.y_grid);
    assert!(c.bars.iter().all(|b| b.h < 0.5));
}

#[test]
fn time_axis_and_buckets() {
    let mut d = rows(
        &["day", "v"],
        &[
            &["2026-01-03", "1"],
            &["2026-01-20", "2"],
            &["2026-02-02", "4"],
            &["2026-04-15", "8"],
        ],
    );
    d.types[0] = "date".to_owned();
    assert!(is_time(&d, 0));
    let line = build(&d, &opts(Kind::Line, 0, Some(1), Agg::Sum));
    // Proportional: April is much further from February than February from January.
    let xs: Vec<f64> = line.points.iter().map(|p| p.x).collect();
    assert!(xs[3] - xs[2] > 2.0 * (xs[2] - xs[1]));
    let mut o = opts(Kind::Bar, 0, Some(1), Agg::Sum);
    o.bucket = Bucket::Month;
    let c = build(&d, &o);
    let got: Vec<_> = c
        .bars
        .iter()
        .map(|b| (b.label.as_str(), b.value.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![("2026-01", "3"), ("2026-02", "4"), ("2026-04", "8")]
    );
    let mut o = opts(Kind::Area, 0, Some(1), Agg::Sum);
    o.cumulative = true;
    let c = build(&d, &o);
    assert_eq!(
        c.points.last().map(|p| p.label.ends_with(": 15")),
        Some(true)
    );
    assert!(c.lines.iter().any(|l| l.fill));
}

#[test]
fn second_axis_and_reference_lines() {
    let d = rows(
        &["m", "a", "b"],
        &[&["1", "10", "100"], &["2", "20", "50"], &["3", "30", "75"]],
    );
    let mut o = opts(Kind::Bar, 0, Some(1), Agg::Sum);
    o.y2 = Some(2);
    o.refs = true;
    let c = build(&d, &o);
    assert_eq!(c.y2_title, "sum(b)");
    assert!(!c.y2_ticks.is_empty());
    assert!(c.notes.iter().any(|n| n.text == "mean 20"));
    assert!(c.lines.iter().any(|l| l.dashed));
    assert_eq!(c.legend.len(), 2);
}

#[test]
fn pareto_and_funnel() {
    let d = rows(
        &["k", "v"],
        &[&["a", "50"], &["b", "30"], &["c", "15"], &["d", "5"]],
    );
    let c = build(&d, &opts(Kind::Pareto, 0, Some(1), Agg::Sum));
    assert_eq!(c.bars.len(), 4);
    assert!((c.points[1].y - 0.8).abs() < 1e-9);
    assert!(c.stats[0].name.contains("2 of 4"));
    let f = build(&d, &opts(Kind::Funnel, 0, Some(1), Agg::Sum));
    assert_eq!(f.bars.len(), 4);
    assert!(f.notes[1].text.starts_with("60 % of first"));
    assert!((f.bars[0].x1 - f.bars[0].x0) > (f.bars[3].x1 - f.bars[3].x0));
}

#[test]
fn heatmap_cells() {
    let d = rows(
        &["h", "d", "v"],
        &[&["1", "mon", "2"], &["2", "mon", "4"], &["1", "tue", "6"]],
    );
    let mut o = opts(Kind::Heatmap, 0, Some(2), Agg::Sum);
    assert!(build(&d, &o).note.contains("Rows"));
    o.series = Some(1);
    let c = build(&d, &o);
    assert_eq!(c.bars.len(), 3);
    assert!(c.bars.iter().all(|b| b.series == HEAT));
    let top = c.bars.iter().map(|b| b.shade).fold(0.0, f64::max);
    assert!((top - 1.0).abs() < 1e-9);
    assert_eq!(c.heat, Some(("2".to_owned(), "6".to_owned())));
}

#[test]
fn candles() {
    let d = rows(
        &["t", "p"],
        &[
            &["2026-01-01 09:00", "10"],
            &["2026-01-01 12:00", "14"],
            &["2026-01-01 15:00", "8"],
            &["2026-01-01 16:00", "12"],
            &["2026-01-02 09:00", "12"],
            &["2026-01-02 16:00", "9"],
        ],
    );
    let mut o = opts(Kind::Candle, 0, Some(1), Agg::Sum);
    o.bucket = Bucket::Day;
    let c = build(&d, &o);
    assert_eq!(c.bars.len(), 2);
    assert_eq!(c.bars[0].value, "open 10 · high 14 · low 8 · close 12");
    assert_eq!(c.bars[0].series, 0);
    assert_eq!(c.bars[1].series, 3);
}

#[test]
fn text_measures_are_refused() {
    let d = rows(&["k", "t"], &[&["a", "x"], &["b", "y"]]);
    let c = build(&d, &opts(Kind::Bar, 0, Some(1), Agg::Sum));
    assert!(!c.drawn() && c.note.contains("\"t\" is not one"));
    // Counting rows needs no numbers.
    assert!(build(&d, &opts(Kind::Bar, 0, Some(1), Agg::Count)).drawn());
}

#[test]
fn pie_shares() {
    let c = build(&data(), &opts(Kind::Pie, 0, Some(1), Agg::Sum));
    assert_eq!(c.slices.len(), 2);
    let total: f64 = c.slices.iter().map(|s| s.share).sum();
    assert!((total - 1.0).abs() < 1e-9);
    assert!(c.slices[0].path.starts_with('M'));
}

#[test]
fn treemap_tiles_fill_the_plot() {
    let t = parts::squarify_for_tests(&[6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0], 600.0, 400.0);
    let area: f64 = t.iter().map(|r| r.2 * r.3).sum();
    assert!((area - 240_000.0).abs() < 1e-6);
    let d = rows(
        &["region", "city", "v"],
        &[&["w", "a", "5"], &["w", "b", "3"], &["e", "c", "2"]],
    );
    let mut o = opts(Kind::Treemap, 0, Some(2), Agg::Sum);
    o.series = Some(1);
    let c = build(&d, &o);
    assert_eq!(c.bars.len(), 3);
    assert_eq!(c.notes.len(), 2);
    let share: f64 = c.bars.iter().map(|b| (b.x1 - b.x0) * b.h).sum();
    assert!(share > 0.85 && share <= 1.0);
}

#[test]
fn scatter_trend_and_bubbles() {
    let d = rows(
        &["x", "y", "s"],
        &[
            &["1", "2", "1"],
            &["2", "4", "4"],
            &["3", "6", "9"],
            &["4", "8", "16"],
        ],
    );
    let mut o = opts(Kind::Scatter, 0, Some(1), Agg::None);
    o.trend = true;
    o.size = Some(2);
    let c = build(&d, &o);
    assert_eq!(c.points.len(), 4);
    assert!(c.points[0].r > c.points[3].r);
    assert!(c.stats[0].name.contains("y = 2x") && c.stats[0].name.contains("R² 1.000"));
    let s = build(&data(), &opts(Kind::Scatter, 2, Some(1), Agg::None));
    assert_eq!(s.points.len(), 3);
    assert!(s.note.contains("1 rows"));
}

#[test]
fn histogram_box_violin_density() {
    let h = build(&data(), &opts(Kind::Histogram, 1, None, Agg::None));
    let total: u64 = h
        .bars
        .iter()
        .map(|b| b.value.parse::<u64>().unwrap_or(0))
        .sum();
    assert_eq!(total, 3);
    let mut o = opts(Kind::Histogram, 1, None, Agg::None);
    o.bins = 10;
    o.curve = true;
    o.refs = true;
    let h = build(&data(), &o);
    assert_eq!(h.bars.len(), 10);
    assert!(h.lines.iter().any(|l| !l.dashed));
    assert!(h.notes.iter().any(|n| n.text == "median 20"));

    let d = rows(
        &["v", "g"],
        &[
            &["1", "a"],
            &["2", "a"],
            &["3", "a"],
            &["4", "a"],
            &["50", "a"],
            &["5", "b"],
            &["6", "b"],
            &["7", "b"],
        ],
    );
    let mut o = opts(Kind::Box, 0, None, Agg::None);
    o.series = Some(1);
    let b = build(&d, &o);
    assert_eq!(b.bars.len(), 2);
    assert!(b.bars[0].value.contains("median 3"));
    assert!(b.points.iter().any(|p| p.label == "a outlier 50"));
    o.kind = Kind::Violin;
    let v = build(&d, &o);
    assert!(v.lines.iter().filter(|l| l.fill).count() == 2);
    o.kind = Kind::Density;
    let k = build(&d, &o);
    assert_eq!(k.legend.len(), 2);
    assert!(probe(&k, 0.3, 0.5).starts_with("x ≈"));
}

#[test]
fn maps() {
    let d = rows(
        &["prov", "v"],
        &[
            &["Jawa Barat", "10"],
            &["Bali", "4"],
            &["Atlantis", "1"],
            &["West Java", "5"],
        ],
    );
    let c = build(&d, &opts(Kind::Map, 0, Some(1), Agg::Sum));
    assert_eq!(c.lines.len(), 38);
    assert!(c.note.starts_with("1 values match no region: Atlantis"));
    let hot: Vec<&Line> = c.lines.iter().filter(|l| l.series == HEAT).collect();
    assert_eq!(hot.len(), 2);
    assert!(hot.iter().any(|l| (l.shade - 1.0).abs() < 1e-9));
    let p = rows(
        &["lat", "lon", "n"],
        &[&["-6.2", "106.8", "10"], &["-8.65", "115.2", "3"]],
    );
    assert!(map::looks_like_points(&p, 0, Some(1)));
    let mut o = opts(Kind::Map, 0, Some(1), Agg::Sum);
    o.points = true;
    o.size = Some(2);
    let c = build(&p, &o);
    assert_eq!(c.points.len(), 2);
    assert!(
        c.points
            .iter()
            .all(|p| (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y))
    );
    assert!(c.credit.contains("38"));
}

#[test]
fn paths_and_svg() {
    let l = Line::stroke(vec![vec![(0.0, 0.0), (1.0, 1.0)]], 0, 2.0);
    assert_eq!(commands(&l, 100.0, 50.0), "M 0.0 50.0 L 100.0 0.0 ");
    let d = Line::dashed(vec![vec![(0.0, 0.5), (1.0, 0.5)]]);
    assert_eq!(commands(&d, 100.0, 50.0).matches('M').count(), 10);
    for kind in Kind::ALL {
        let mut o = opts(kind, 0, Some(1), Agg::Sum);
        o.series = Some(3);
        let svg = svg(&build(&data(), &o), "t");
        assert!(
            svg.starts_with("<svg") && svg.ends_with("</svg>\n"),
            "{kind:?}"
        );
    }
}
