//! The chart as a standalone SVG image, laid out like the screen: fills, bars, dots, lines and
//! labels, axes, the legend and the summary beside it.

use std::fmt::Write as _;

use super::{Chart, HEAT, Line, MAX_SERIES, NEUTRAL, PALETTE, PAPER};

fn colour(series: i32, shade: f64) -> String {
    match series {
        NEUTRAL => "#6b7280".to_owned(),
        PAPER => "#ffffff".to_owned(),
        HEAT => {
            // The primary colour over white, by shade.
            let t = 0.1 + 0.9 * shade.clamp(0.0, 1.0);
            let mix = |c: f64| 255.0 + (c - 255.0) * t;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let hex = |c: f64| mix(c).round() as u8;
            format!("#{:02x}{:02x}{:02x}", hex(46.0), hex(58.0), hex(158.0))
        },
        s => PALETTE[usize::try_from(s).unwrap_or(0) % MAX_SERIES].to_owned(),
    }
}

/// The chart as a standalone SVG, for a report or a slide.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn svg(chart: &Chart, title: &str) -> String {
    let (w, h) = (900.0, 520.0);
    let legend_w = if chart.legend.is_empty() && chart.heat.is_none() && chart.stats.is_empty() {
        0.0
    } else {
        170.0
    };
    let left = chart.left_margin() + 12.0;
    let right = 20.0 + legend_w + if chart.y2_ticks.is_empty() { 0.0 } else { 50.0 };
    let (top, bottom) = (48.0, 70.0);
    let pw = w - left - right;
    let ph = h - top - bottom;
    let px = |f: f64| left + f * pw;
    let py = |f: f64| top + (1.0 - f) * ph;
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" font-family="Inter, Arial, sans-serif" font-size="11">"#
    );
    let _ = writeln!(out, r##"<rect width="{w}" height="{h}" fill="#ffffff"/>"##);
    let _ = writeln!(
        out,
        r##"<text x="16" y="20" font-size="14" font-weight="600" fill="#1f2328">{}</text>"##,
        esc(title)
    );
    for t in &chart.y_ticks {
        let y = py(t.at);
        if chart.y_grid {
            let _ = writeln!(
                out,
                r##"<line x1="{left}" x2="{}" y1="{y:.1}" y2="{y:.1}" stroke="#e5e7eb"/>"##,
                left + pw
            );
        }
        let _ = writeln!(
            out,
            r##"<text x="{:.1}" y="{:.1}" text-anchor="end" fill="#6b7280">{}</text>"##,
            left - 6.0,
            y + 4.0,
            esc(&t.label)
        );
    }
    for t in &chart.y2_ticks {
        let _ = writeln!(
            out,
            r##"<text x="{:.1}" y="{:.1}" fill="#6b7280">{}</text>"##,
            left + pw + 6.0,
            py(t.at) + 4.0,
            esc(&t.label)
        );
    }
    for t in &chart.x_ticks {
        if chart.x_grid {
            let _ = writeln!(
                out,
                r##"<line x1="{x:.1}" x2="{x:.1}" y1="{top}" y2="{:.1}" stroke="#e5e7eb"/>"##,
                top + ph,
                x = px(t.at)
            );
        }
        let _ = writeln!(
            out,
            r##"<text x="{:.1}" y="{:.1}" text-anchor="middle" fill="#6b7280">{}</text>"##,
            px(t.at),
            top + ph + 16.0,
            esc(&t.label)
        );
    }
    // Filled shapes first, strokes over the dots, as on screen.
    let path = |l: &Line| {
        let mut d = String::new();
        for part in &l.parts {
            for (i, p) in part.iter().enumerate() {
                let _ = write!(
                    d,
                    "{}{:.1} {:.1} ",
                    if i == 0 { "M" } else { "L" },
                    px(p.0),
                    py(p.1)
                );
            }
            if l.fill {
                d.push_str("Z ");
            }
        }
        let c = colour(l.series, l.shade);
        let fill = if l.fill {
            format!(r#"fill="{c}" fill-opacity="{:.2}""#, l.opacity)
        } else {
            r#"fill="none""#.to_owned()
        };
        let stroke = match (l.fill, l.stroke) {
            (true, true) => r##" stroke="#ffffff" stroke-width="0.7""##.to_owned(),
            (_, true) => format!(
                r#" stroke="{c}" stroke-width="{}"{}"#,
                l.width,
                if l.dashed {
                    r#" stroke-dasharray="6 4""#
                } else {
                    ""
                }
            ),
            _ => String::new(),
        };
        format!(r#"<path d="{d}" {fill}{stroke}/>"#)
    };
    for l in chart.lines.iter().filter(|l| l.fill) {
        let _ = writeln!(out, "{}", path(l));
    }
    for b in &chart.bars {
        let fill = colour(b.series, b.shade);
        let stroke = if b.outline {
            format!(r#" stroke="{fill}" stroke-width="1.5""#)
        } else {
            String::new()
        };
        let (x, y) = (px(b.x0), py(b.y0 + b.h));
        let (bw, bh) = ((px(b.x1) - px(b.x0)).max(1.0), (b.h * ph).max(1.0));
        let _ = writeln!(
            out,
            r#"<rect x="{x:.1}" y="{y:.1}" width="{bw:.1}" height="{bh:.1}" fill="{fill}" fill-opacity="{:.2}"{stroke}><title>{}: {}</title></rect>"#,
            b.opacity,
            esc(&b.label),
            esc(&b.value)
        );
        if !b.caption.is_empty() && bw > 40.0 && bh > 16.0 {
            let ink = if b.series == HEAT && b.shade < 0.55 {
                "#1f2328"
            } else {
                "#ffffff"
            };
            let _ = writeln!(
                out,
                r#"<text x="{:.1}" y="{:.1}" text-anchor="middle" fill="{ink}">{}</text>"#,
                x + bw / 2.0,
                y + bh / 2.0 + 4.0,
                esc(&b.caption.replace('\n', " "))
            );
        }
    }
    for p in chart.points.iter().filter(|p| p.r >= 0.0) {
        let r = if p.r > 0.0 { p.r } else { 3.0 };
        let _ = writeln!(
            out,
            r#"<circle cx="{:.1}" cy="{:.1}" r="{r:.1}" fill="{}" fill-opacity="{}"><title>{}</title></circle>"#,
            px(p.x),
            py(p.y),
            colour(p.series, 0.0),
            if p.r > 6.0 { 0.6 } else { 1.0 },
            esc(&p.label)
        );
    }
    for l in chart.lines.iter().filter(|l| !l.fill) {
        let _ = writeln!(out, "{}", path(l));
    }
    for n in &chart.notes {
        let anchor = match n.align {
            -1 => "start",
            0 => "middle",
            _ => "end",
        };
        let dy = match n.valign {
            -1 => -5.0,
            0 => 4.0,
            _ => 13.0,
        };
        let dx = f64::from(n.align) * -4.0;
        let _ = writeln!(
            out,
            r#"<text x="{:.1}" y="{:.1}" text-anchor="{anchor}" fill="{}">{}</text>"#,
            px(n.x) + dx,
            py(n.y) + dy,
            if n.series == NEUTRAL {
                "#6b7280".to_owned()
            } else {
                colour(n.series, 0.0)
            },
            esc(&n.text)
        );
    }
    if !chart.slices.is_empty() {
        let size = ph.min(pw);
        let scale = size / 200.0;
        let _ = writeln!(
            out,
            r#"<g transform="translate({:.1} {:.1}) scale({scale:.3})">"#,
            left + (pw - size) / 2.0,
            top
        );
        for s in &chart.slices {
            let _ = writeln!(
                out,
                r#"<path d="{}" fill="{}"><title>{}: {}</title></path>"#,
                s.path,
                PALETTE[s.series % MAX_SERIES],
                esc(&s.label),
                esc(&s.value)
            );
        }
        out.push_str("</g>\n");
    } else if chart.axes {
        let _ = writeln!(
            out,
            r##"<line x1="{left}" x2="{}" y1="{:.1}" y2="{:.1}" stroke="#9ca3af"/>"##,
            left + pw,
            top + ph,
            top + ph
        );
        let _ = writeln!(
            out,
            r##"<text x="{:.1}" y="{:.1}" text-anchor="middle" fill="#374151">{}</text>"##,
            left + pw / 2.0,
            h - 16.0,
            esc(&chart.x_title)
        );
        let _ = writeln!(
            out,
            r##"<text x="16" y="{:.1}" fill="#374151" font-weight="600">{}</text>"##,
            top - 10.0,
            esc(&chart.y_title)
        );
        if !chart.y2_title.is_empty() {
            let _ = writeln!(
                out,
                r##"<text x="{:.1}" y="{:.1}" text-anchor="end" fill="#374151" font-weight="600">{}</text>"##,
                left + pw + 40.0,
                top - 10.0,
                esc(&chart.y2_title)
            );
        }
    }
    let lx = w - legend_w;
    let mut ly = top + 10.0;
    if let Some((lo, hi)) = &chart.heat {
        let _ = writeln!(
            out,
            r##"<defs><linearGradient id="heat"><stop offset="0" stop-color="{}"/><stop offset="1" stop-color="{}"/></linearGradient></defs><rect x="{lx:.1}" y="{:.1}" width="120" height="10" fill="url(#heat)"/><text x="{lx:.1}" y="{:.1}" fill="#374151">{}</text><text x="{:.1}" y="{:.1}" text-anchor="end" fill="#374151">{}</text>"##,
            colour(HEAT, 0.0),
            colour(HEAT, 1.0),
            ly - 9.0,
            ly + 14.0,
            esc(lo),
            lx + 120.0,
            ly + 14.0,
            esc(hi)
        );
        ly += 36.0;
    }
    for item in &chart.legend {
        let c = colour(item.series, 0.0);
        let swatch = if item.line {
            format!(
                r#"<rect x="{lx:.1}" y="{:.1}" width="12" height="3" fill="{c}"/>"#,
                ly - 5.0
            )
        } else {
            format!(
                r#"<rect x="{lx:.1}" y="{:.1}" width="10" height="10" rx="2" fill="{c}"/>"#,
                ly - 9.0
            )
        };
        let _ = writeln!(
            out,
            r##"{swatch}<text x="{:.1}" y="{ly:.1}" fill="#374151">{}</text>"##,
            lx + 16.0,
            esc(&item.name)
        );
        ly += 20.0;
    }
    // The summary under the legend, one line per row.
    if !chart.stats.is_empty() {
        ly += 10.0;
    }
    for item in &chart.stats {
        if item.line {
            let _ = writeln!(
                out,
                r#"<rect x="{lx:.1}" y="{:.1}" width="12" height="3" fill="{}"/>"#,
                ly - 5.0,
                colour(item.series, 0.0)
            );
        }
        for line in item.name.lines() {
            let _ = writeln!(
                out,
                r##"<text x="{:.1}" y="{ly:.1}" fill="#374151">{}</text>"##,
                lx + if item.line { 16.0 } else { 0.0 },
                esc(line)
            );
            ly += 15.0;
        }
        ly += 6.0;
    }
    if !chart.credit.is_empty() {
        let _ = writeln!(
            out,
            r##"<text x="{:.1}" y="{:.1}" text-anchor="end" font-size="9" fill="#9ca3af">{}</text>"##,
            w - 12.0,
            h - 8.0,
            esc(&chart.credit)
        );
    }
    out.push_str("</svg>\n");
    out
}
