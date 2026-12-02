//! Boundaries for the map chart, compiled in so maps work offline: the 38 provinces of
//! Indonesia and the countries of the world. Regions are found by name, code or a common
//! alias in any letter case ("Jawa Barat", "West Java", "ID-JB", "32"; "Malaysia", "MY", "MYS").

use std::collections::HashMap;
use std::sync::OnceLock;

const INDONESIA: &str = include_str!("../../assets/maps/indonesia.txt");
const WORLD: &str = include_str!("../../assets/maps/world.txt");

/// Where the boundaries come from, shown under a map.
pub const CREDIT_INDONESIA: &str =
    "Provinces: Indonesia GeoJSON Maps (38 Provinces), CC BY 4.0 · Natural Earth";
pub const CREDIT_WORLD: &str = "Boundaries: Natural Earth";

pub struct Region {
    pub code: String,
    pub name: String,
    /// Outer rings, (longitude, latitude) in degrees.
    pub rings: Vec<Vec<(f64, f64)>>,
}

pub struct Atlas {
    pub regions: Vec<Region>,
    lookup: HashMap<String, usize>,
    /// Longitude / latitude bounds of the whole atlas.
    pub bounds: (f64, f64, f64, f64),
}

/// Lower case letters and digits only, without a leading "provinsi" / "province".
#[must_use]
pub fn normalise(s: &str) -> String {
    let key: String = s
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    for prefix in ["provinsi", "province", "prov"] {
        if let Some(rest) = key.strip_prefix(prefix)
            && rest.len() > 2
        {
            return rest.to_owned();
        }
    }
    key
}

fn parse(text: &str) -> Atlas {
    let mut regions = Vec::new();
    let mut lookup = HashMap::new();
    let mut bounds = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut cols = line.split('\t');
        let (Some(code), Some(name), Some(aliases), Some(rings)) =
            (cols.next(), cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        let rings: Vec<Vec<(f64, f64)>> = rings
            .split(';')
            .map(|ring| {
                ring.split(' ')
                    .filter_map(|p| {
                        let (x, y) = p.split_once(',')?;
                        Some((
                            x.parse::<f64>().ok()? / 100.0,
                            y.parse::<f64>().ok()? / 100.0,
                        ))
                    })
                    .collect::<Vec<_>>()
            })
            .filter(|r| r.len() >= 3)
            .collect();
        for (x, y) in rings.iter().flatten() {
            bounds = (
                bounds.0.min(*x),
                bounds.1.min(*y),
                bounds.2.max(*x),
                bounds.3.max(*y),
            );
        }
        let at = regions.len();
        for key in [code, name].into_iter().chain(aliases.split('|')) {
            let k = normalise(key);
            if !k.is_empty() {
                lookup.entry(k).or_insert(at);
            }
        }
        regions.push(Region {
            code: code.to_owned(),
            name: name.to_owned(),
            rings,
        });
    }
    Atlas {
        regions,
        lookup,
        bounds,
    }
}

#[must_use]
pub fn indonesia() -> &'static Atlas {
    static ATLAS: OnceLock<Atlas> = OnceLock::new();
    ATLAS.get_or_init(|| parse(INDONESIA))
}

#[must_use]
pub fn world() -> &'static Atlas {
    static ATLAS: OnceLock<Atlas> = OnceLock::new();
    ATLAS.get_or_init(|| parse(WORLD))
}

impl Atlas {
    /// The region a value names, if any.
    #[must_use]
    pub fn find(&self, value: &str) -> Option<usize> {
        self.lookup.get(&normalise(value)).copied()
    }
}

/// The atlas most of `values` name: Indonesia's provinces or the world's countries.
#[must_use]
pub fn pick<'a>(values: impl Iterator<Item = &'a str> + Clone) -> &'static Atlas {
    let id = values
        .clone()
        .filter(|v| indonesia().find(v).is_some())
        .count();
    let world_hits = values.filter(|v| world().find(v).is_some()).count();
    if id > 0 && id >= world_hits {
        indonesia()
    } else {
        world()
    }
}

/// An equirectangular projection fitted into a plot of `w` × `h` pixels, keeping the shape:
/// longitude is shrunk by the cosine of the middle latitude.
#[derive(Debug, Clone, Copy)]
pub struct Fit {
    lon0: f64,
    lat0: f64,
    k: f64,
    scale: f64,
    off_x: f64,
    off_y: f64,
    w: f64,
    h: f64,
}

impl Fit {
    #[must_use]
    pub fn new(bounds: (f64, f64, f64, f64), w: f64, h: f64) -> Self {
        let (w, h) = (w.max(1.0), h.max(1.0));
        let (x0, y0, x1, y1) = bounds;
        let k = ((y0 + y1) / 2.0).to_radians().cos().max(0.2);
        let bw = ((x1 - x0) * k).max(1e-6);
        let bh = (y1 - y0).max(1e-6);
        let scale = (w / bw).min(h / bh);
        Self {
            lon0: x0,
            lat0: y0,
            k,
            scale,
            off_x: (w - bw * scale) / 2.0,
            off_y: (h - bh * scale) / 2.0,
            w,
            h,
        }
    }

    /// A longitude / latitude as plot fractions (0 at the left / bottom).
    #[must_use]
    pub fn at(&self, lon: f64, lat: f64) -> (f64, f64) {
        (
            (self.off_x + (lon - self.lon0) * self.k * self.scale) / self.w,
            (self.off_y + (lat - self.lat0) * self.scale) / self.h,
        )
    }
}

/// Whether plot point `p` lies inside any of `rings` (even–odd rule).
#[must_use]
pub fn inside(rings: &[Vec<(f64, f64)>], p: (f64, f64)) -> bool {
    rings.iter().any(|ring| {
        let mut odd = false;
        let mut j = ring.len() - 1;
        for i in 0..ring.len() {
            let (xi, yi) = ring[i];
            let (xj, yj) = ring[j];
            if (yi > p.1) != (yj > p.1) && p.0 < (xj - xi) * (p.1 - yi) / (yj - yi) + xi {
                odd = !odd;
            }
            j = i;
        }
        odd
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atlases_load_and_match() {
        assert_eq!(indonesia().regions.len(), 38);
        assert!(world().regions.len() > 170);
        let id = indonesia();
        for name in [
            "Jawa Barat",
            "west java",
            "ID-JB",
            "32",
            "Provinsi Jawa Barat",
            "JAWA BARAT",
        ] {
            assert_eq!(
                id.find(name).map(|i| id.regions[i].code.as_str()),
                Some("32"),
                "{name}"
            );
        }
        assert!(id.find("DKI Jakarta").is_some() && id.find("Jakarta").is_some());
        assert!(id.find("Papua Pegunungan").is_some());
        let w = world();
        for name in ["Malaysia", "MY", "MYS", "malaysia"] {
            assert_eq!(
                w.find(name).map(|i| w.regions[i].name.as_str()),
                Some("Malaysia")
            );
        }
        let names = ["Bali", "Aceh", "Jawa Timur"];
        assert_eq!(pick(names.iter().copied()).regions.len(), 38);
        let countries = ["France", "Japan", "Brazil"];
        assert!(pick(countries.iter().copied()).regions.len() > 100);
    }

    #[test]
    fn hit_testing() {
        let id = indonesia();
        let bali = &id.regions[id.find("Bali").unwrap_or(0)];
        // Denpasar.
        assert!(inside(&bali.rings, (115.22, -8.65)));
        assert!(!inside(&bali.rings, (106.8, -6.2)));
    }
}
