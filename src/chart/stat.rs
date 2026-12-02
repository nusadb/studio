//! Statistics behind the distribution charts: quantiles (as `percentile_cont` computes them),
//! box-plot summaries, a Gaussian kernel density and a least-squares line.

/// The `p` quantile of sorted `v` by linear interpolation (`percentile_cont`).
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn quantile(v: &[f64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    let at = p.clamp(0.0, 1.0) * (v.len() - 1) as f64;
    let lo = at.floor() as usize;
    let hi = at.ceil() as usize;
    v[lo] + (v[hi] - v[lo]) * (at - lo as f64)
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn mean(v: &[f64]) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.iter().sum::<f64>() / v.len() as f64
}

/// Five numbers, the mean and the outliers of one group (Tukey's 1.5 × IQR fences).
#[derive(Debug, Clone, PartialEq)]
pub struct BoxStats {
    pub n: usize,
    pub min: f64,
    pub q1: f64,
    pub median: f64,
    pub q3: f64,
    pub max: f64,
    pub mean: f64,
    /// Ends of the whiskers: the most extreme values inside the fences.
    pub low: f64,
    pub high: f64,
    pub outliers: Vec<f64>,
}

/// `sorted` must be sorted ascending and non-empty.
#[must_use]
pub fn box_stats(sorted: &[f64]) -> BoxStats {
    let q1 = quantile(sorted, 0.25);
    let q3 = quantile(sorted, 0.75);
    let iqr = q3 - q1;
    let (lo_fence, hi_fence) = (q1 - 1.5 * iqr, q3 + 1.5 * iqr);
    let inside = || {
        sorted
            .iter()
            .copied()
            .filter(|v| *v >= lo_fence && *v <= hi_fence)
    };
    BoxStats {
        n: sorted.len(),
        min: sorted[0],
        q1,
        median: quantile(sorted, 0.5),
        q3,
        max: sorted[sorted.len() - 1],
        mean: mean(sorted),
        low: inside().fold(f64::INFINITY, f64::min).min(q1),
        high: inside().fold(f64::NEG_INFINITY, f64::max).max(q3),
        outliers: sorted
            .iter()
            .copied()
            .filter(|v| *v < lo_fence || *v > hi_fence)
            .collect(),
    }
}

fn std_dev(v: &[f64]) -> f64 {
    if v.len() < 2 {
        return 0.0;
    }
    let m = mean(v);
    #[allow(clippy::cast_precision_loss)]
    let var = v.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / (v.len() - 1) as f64;
    var.sqrt()
}

/// Silverman's rule-of-thumb bandwidth for sorted `v`.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn bandwidth(sorted: &[f64]) -> f64 {
    let sd = std_dev(sorted);
    let iqr = quantile(sorted, 0.75) - quantile(sorted, 0.25);
    let spread = if iqr > 0.0 { sd.min(iqr / 1.34) } else { sd };
    let bw = 0.9 * spread * (sorted.len() as f64).powf(-0.2);
    if bw > 0.0 && bw.is_finite() {
        bw
    } else {
        // All values equal: a narrow bump around them.
        sorted.first().map_or(1.0, |v| (v.abs() * 0.05).max(0.5))
    }
}

/// The kernel density of sorted `v` at each of `grid`, with bandwidth `bw`. Large inputs are
/// binned first so a million rows stays quick.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub fn kde(sorted: &[f64], grid: &[f64], bw: f64) -> Vec<f64> {
    if sorted.is_empty() {
        return vec![0.0; grid.len()];
    }
    let (lo, hi) = (sorted[0], sorted[sorted.len() - 1]);
    let weighted: Vec<(f64, f64)> = if sorted.len() > 2000 && hi > lo {
        let bins = 1024;
        let width = (hi - lo) / bins as f64;
        let mut counts = vec![0.0; bins];
        for v in sorted {
            counts[(((v - lo) / width) as usize).min(bins - 1)] += 1.0;
        }
        counts
            .into_iter()
            .enumerate()
            .filter(|(_, c)| *c > 0.0)
            .map(|(i, c)| (lo + width * (i as f64 + 0.5), c))
            .collect()
    } else {
        sorted.iter().map(|v| (*v, 1.0)).collect()
    };
    let n = sorted.len() as f64;
    let norm = 1.0 / (n * bw * (2.0 * std::f64::consts::PI).sqrt());
    grid.iter()
        .map(|g| {
            weighted
                .iter()
                .map(|(x, w)| {
                    let u = (g - x) / bw;
                    if u.abs() > 6.0 {
                        0.0
                    } else {
                        w * (-0.5 * u * u).exp()
                    }
                })
                .sum::<f64>()
                * norm
        })
        .collect()
}

/// An even grid of `n` points over `lo..hi`.
#[must_use]
pub fn grid(lo: f64, hi: f64, n: usize) -> Vec<f64> {
    #[allow(clippy::cast_precision_loss)]
    (0..n)
        .map(|i| lo + (hi - lo) * i as f64 / (n - 1).max(1) as f64)
        .collect()
}

/// A least-squares line y = slope · x + intercept, and its R².
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    pub slope: f64,
    pub intercept: f64,
    pub r2: f64,
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn least_squares(points: &[(f64, f64)]) -> Option<Fit> {
    if points.len() < 2 {
        return None;
    }
    let n = points.len() as f64;
    let mx = points.iter().map(|p| p.0).sum::<f64>() / n;
    let my = points.iter().map(|p| p.1).sum::<f64>() / n;
    let sxx: f64 = points.iter().map(|p| (p.0 - mx) * (p.0 - mx)).sum();
    let sxy: f64 = points.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    let syy: f64 = points.iter().map(|p| (p.1 - my) * (p.1 - my)).sum();
    if sxx <= 0.0 {
        return None;
    }
    let slope = sxy / sxx;
    Some(Fit {
        slope,
        intercept: my - slope * mx,
        r2: if syy > 0.0 {
            (sxy * sxy) / (sxx * syy)
        } else {
            1.0
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_match_percentile_cont() {
        let v = [1.0, 2.0, 3.0, 4.0];
        assert!((quantile(&v, 0.5) - 2.5).abs() < 1e-12);
        assert!((quantile(&v, 0.25) - 1.75).abs() < 1e-12);
        let b = box_stats(&[1.0, 2.0, 3.0, 4.0, 5.0, 100.0]);
        assert_eq!(b.outliers, vec![100.0]);
        assert!((b.high - 5.0).abs() < 1e-12);
        assert!((b.median - 3.5).abs() < 1e-12);
    }

    #[test]
    fn density_integrates_to_one() {
        let v: Vec<f64> = (0..500).map(|i| f64::from(i % 50)).collect();
        let mut sorted = v.clone();
        sorted.sort_by(f64::total_cmp);
        let bw = bandwidth(&sorted);
        let g = grid(-20.0, 70.0, 400);
        let d = kde(&sorted, &g, bw);
        let step = g[1] - g[0];
        let area: f64 = d.iter().sum::<f64>() * step;
        assert!((area - 1.0).abs() < 0.02, "{area}");
    }

    #[test]
    fn regression() {
        let f = least_squares(&[(0.0, 1.0), (1.0, 3.0), (2.0, 5.0)]).unwrap_or(Fit {
            slope: 0.0,
            intercept: 0.0,
            r2: 0.0,
        });
        assert!((f.slope - 2.0).abs() < 1e-12 && (f.intercept - 1.0).abs() < 1e-12);
        assert!((f.r2 - 1.0).abs() < 1e-12);
    }
}
