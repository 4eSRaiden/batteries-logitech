//! Chiffres conçus sur la grille native de la barre des tâches.
//! Un pictogramme identifie l'appareil, même sans les couleurs.
use crate::State;

const INK: u32 = 0xffffffff;
const DIM: u32 = 0xffb3bec9;
const AMBER: u32 = 0xffffb239;

fn measured(mut s: &State) -> &State {
    while let State::Cached { value, .. } = s {
        s = value;
    }
    s
}

fn label(state: &State, side: usize) -> String {
    match measured(state) {
        State::Percent(n)
        | State::Estimated { percent: n, .. }
        | State::JblFlip3 { percent: n, .. }
            if *n <= 100 =>
        {
            if *n < 10 || (*n < 100 && side >= 24) || side >= 32 {
                format!("{n}%")
            } else {
                n.to_string()
            }
        }
        State::ProXReading {
            mode: crate::model::Power::Charging,
            ..
        } => "+".into(),
        State::ProXReading {
            mode: crate::model::Power::Full,
            ..
        } => "P".into(),
        State::Voltage(mv) => {
            let tenths = (u32::from(*mv) + 50) / 100;
            format!("{},{}V", tenths / 10, tenths % 10)
        }
        State::Label(s) => match s.trim().to_lowercase().as_str() {
            "faible" | "low" => "F".into(),
            "critique" | "critical" => "C".into(),
            "en charge" | "charge en cours" | "charging" => "+".into(),
            "plein" | "pleine" | "charge complète" | "chargé" | "full" => "P".into(),
            _ => "·".into(),
        },
        State::Offline => "-".into(),
        _ => "?".into(),
    }
}

// Coordonnées locales d'un chiffre. La largeur des traits est arrondie sur
// des pixels entiers, sans anticrénelage qui rendrait un trait presque invisible.
fn digit(ch: u8, x: usize, y: usize, w: usize, h: usize) -> bool {
    // De haut en bas : dessus, haut droite, bas droite, dessous,
    // bas gauche, haut gauche, barre médiane.
    let segments = [
        0x3f_u8, 0x06, 0x5b, 0x4f, 0x66, 0x6d, 0x7d, 0x07, 0x7f, 0x6f,
    ];
    let mask = segments[ch as usize];
    let tx = ((w + 1) / 3).clamp(1, (w.saturating_sub(1) / 2).max(1));
    let ty = ((h + 2) / 5).max(1);
    let mid = (h - ty) / 2;
    if ch == 1 {
        let stem = w.div_ceil(2).max(1);
        let x1 = (w - stem).div_ceil(2);
        return (x >= x1 && x < x1 + stem)
            || (y >= h - ty)
            || (x < x1 && y >= ty / 2 && y < ty + ty / 2);
    }
    // Adoucir seulement les angles où deux segments se rejoignent : les
    // terminaisons libres restent carrées et les chiffres gardent leur poids.
    let cut = tx.min(ty).div_ceil(2);
    if (mask & 0x21 == 0x21 && x + y < cut)
        || (mask & 0x03 == 0x03 && w - 1 - x + y < cut)
        || (mask & 0x18 == 0x18 && x + h - 1 - y < cut)
        || (mask & 0x0c == 0x0c && w - 1 - x + h - 1 - y < cut)
    {
        return false;
    }
    ((mask & 0x01 != 0) && y < ty)
        || ((mask & 0x02 != 0) && x >= w - tx && y < mid + ty)
        || ((mask & 0x04 != 0) && x >= w - tx && y >= mid)
        || ((mask & 0x08 != 0) && y >= h - ty)
        || ((mask & 0x10 != 0) && x < tx && y >= mid)
        || ((mask & 0x20 != 0) && x < tx && y < mid + ty)
        || ((mask & 0x40 != 0) && (mid..mid + ty).contains(&y))
}
fn mark(c: char, x: usize, y: usize, w: usize, h: usize) -> bool {
    if let Some(n) = c.to_digit(10) {
        return digit(n as u8, x, y, w, h);
    }
    match c {
        ',' => y < h * 2 / 3 && x >= w / 2 || y >= h * 2 / 3 && x < w.div_ceil(2),
        'V' => {
            let (cols, rows): (usize, [u8; 5]) = if w >= 5 {
                (5, [17, 17, 10, 10, 4])
            } else {
                (3, [5, 5, 5, 2, 2])
            };
            rows[y * 5 / h] & (1 << (cols - 1 - x * cols / w)) != 0
        }
        '%' => {
            let (cols, rows): (usize, [u8; 5]) = if w >= 5 {
                (5, [17, 2, 4, 8, 17])
            } else {
                (3, [5, 1, 2, 4, 5])
            };
            rows[y * 5 / h] & (1 << (cols - 1 - x * cols / w)) != 0
        }
        _ => {
            let rows = match c {
                'F' => [15, 8, 8, 14, 8, 8, 8],
                'C' => [7, 8, 8, 8, 8, 8, 7],
                '+' => [0, 6, 6, 15, 6, 6, 0],
                'P' => [14, 9, 9, 14, 8, 8, 8],
                '·' => [0, 0, 6, 6, 6, 0, 0],
                '-' => [0, 0, 0, 15, 15, 0, 0],
                _ => [6, 9, 1, 2, 4, 0, 4],
            };
            rows[y * 7 / h] & (1 << (3 - x * 4 / w)) != 0
        }
    }
}

// Grilles indépendantes de la couleur. La souris a deux boutons séparés,
// une molette et un dos fermé. L'arceau du casque reste ouvert entre les coussinets.
const MOUSE: [&[u8]; 7] = [
    b".###.", b"##.##", b"##o##", b"##.##", b"#####", b"#####", b".###.",
];
const HEADSET: [&[u8]; 7] = [
    b"..#####..",
    b".##...##.",
    b"##.....##",
    b"#.......#",
    b"###...###",
    b"###...###",
    b".##...##.",
];
const KEYBOARD: [&[u8]; 7] = [
    b".#########.",
    b"#.........#",
    b"#.#.#.#.#.#",
    b"#..#.#.#..#",
    b"#.........#",
    b"#..#####..#",
    b".#########.",
];
const GAMEPAD: [&[u8]; 7] = [
    b"..#####..",
    b".#######.",
    b"##.###.##",
    b"#...#####",
    b"##.##.###",
    b"###...###",
    b"##.....##",
];
const SPEAKER: [&[u8]; 7] = [
    b"#####", b"##.##", b"#####", b"#...#", b"#.#.#", b"#...#", b"#####",
];
const PEN: [&[u8]; 7] = [
    b"....##.", b"...####", b"...###.", b"..###..", b".###...", b".##....", b"#......",
];
const OTHER: [&[u8]; 7] = [
    b"..###..", b".#####.", b".#...#.", b".#...#.", b".#...#.", b".#...#.", b".#####.",
];
const APPROX: [&[u8]; 5] = [b".##..", b"#..##", b".....", b".##..", b"#..##"];
const APPROX_COLOR: u32 = 0xffeff1ff;

fn draw_grid<F: Fn(u8) -> Option<u32>>(
    px: &mut [u32],
    side: usize,
    rect: (usize, usize, usize, usize),
    grid: &[&[u8]],
    color: F,
) {
    let (left, top, w, h) = rect;
    for y in 0..h {
        for x in 0..w {
            if let Some(col) = color(grid[y * grid.len() / h][x * grid[0].len() / w]) {
                px[(top + y) * side + left + x] = col;
            }
        }
    }
}
fn band_height(side: usize) -> usize {
    side * 7 / 16 + (side / 16).max(1)
}

/// Pixels BGRA, sans interpolation et avec une opacité franche.
pub(super) fn raster(slot: usize, state: &State, side: usize) -> Vec<u32> {
    frame(slot, state, side, true)
}

fn frame(slot: usize, state: &State, side: usize, above: bool) -> Vec<u32> {
    let side = side.clamp(16, 128);
    let off = matches!(state, State::Offline);
    let cached = matches!(state, State::Cached { .. });
    let estimated = matches!(measured(state), State::Estimated { .. });
    let (mut face, mut accent) = match (slot, off) {
        (0, false) => (0xff003642, 0xff69f1cf),
        (1, false) => (0xff341650, 0xffe6b9ff),
        (0, true) => (0xff303d43, 0xff8e9da5),
        (_, true) => (0xff383540, 0xff9f98a9),
        (2, false) => (0xff12345a, 0xffa5d5ff),
        (3, false) => (0xff273621, 0xffb3ffa0),
        (4, false) => (0xff422141, 0xffffb9ee),
        (5, false) => (0xff3d2c12, 0xfff8d38b),
        (_, false) => (0xff243446, 0xffb3ccd9),
    };
    if matches!(
        state,
        State::Percent(0..=20)
            | State::JblFlip3 {
                percent: 0..=20,
                charging: false
            }
            | State::Estimated {
                percent: 0..=20,
                ..
            }
    ) {
        face = 0xff681f29;
        accent = 0xffffd6c6;
    }
    let mut px = vec![face; side * side];
    let sep = (side / 16).max(1);
    let band = band_height(side);
    let (rx, ry, rw, rh) = if above {
        (0, band, side, side - band)
    } else {
        (band, 0, side - band, side)
    };
    let grid = match slot {
        0 => &MOUSE,
        1 => &HEADSET,
        2 => &KEYBOARD,
        3 => &GAMEPAD,
        4 => &SPEAKER,
        5 => &PEN,
        _ => &OTHER,
    };
    let (icon_width, icon_height, icon_x, icon_y) = if above {
        let ih = band - sep;
        let iw = (ih * grid[0].len()).div_ceil(grid.len());
        let pane = if estimated || cached {
            side * 10 / 16
        } else {
            side
        };
        (iw, ih, pane.saturating_sub(iw) / 2, 0)
    } else {
        let iw = if slot == 0 {
            band.saturating_sub(2 * sep)
        } else {
            band - sep
        };
        let ih = (iw * grid.len()).div_ceil(grid[0].len());
        (iw, ih, (band - sep - iw) / 2, (side - ih) / 2)
    };
    draw_grid(
        &mut px,
        side,
        (icon_x, icon_y, icon_width, icon_height),
        grid,
        |v| match v {
            b'#' => Some(accent),
            b'o' => Some(if off { DIM } else { 0xff124e53 }),
            _ => None,
        },
    );
    let flag_w = side * 5 / 16;
    let flag_h = (side * 5 / 16).min(band - sep);
    if estimated {
        let left = if above { side - flag_w } else { 0 };
        draw_grid(&mut px, side, (left, 0, flag_w, flag_h), &APPROX, |v| {
            (v == b'#').then_some(APPROX_COLOR)
        });
    }
    if cached {
        // Deux traits ambre hors du dessin du périphérique et hors des chiffres.
        let (left, top, w, h) = if above {
            (
                side - flag_w,
                if estimated { flag_h + sep } else { sep },
                flag_w,
                if estimated {
                    (band - sep).saturating_sub(flag_h + sep).max(1)
                } else {
                    (flag_h * 2 / 3).max(2)
                },
            )
        } else {
            (0, side - 2 * sep, flag_w, 2 * sep)
        };
        draw_grid(&mut px, side, (left, top, w, h), &[b"##.##"], |v| {
            (v == b'#').then_some(AMBER)
        });
    }
    let text = label(state, rw);
    let chars: Vec<_> = text.chars().collect();
    let gap = (side / 16).max(1);
    let gaps: Vec<_> = (0..chars.len())
        .map(|i| {
            if i + 1 == chars.len() || chars[i] == ',' || chars[i + 1] == ',' {
                0
            } else {
                gap
            }
        })
        .collect();
    let mut widths: Vec<_> = chars
        .iter()
        .map(|&c| match c {
            ',' => (side / 8).max(2),
            'V' => (side * 3 / 16).max(3),
            '%' => (side / 4).max(4),
            _ => 0,
        })
        .collect();
    let n = chars.iter().filter(|c| c.is_ascii_digit()).count();
    let free = rw - widths.iter().sum::<usize>() - gaps.iter().sum::<usize>();
    if n == 0 {
        widths[0] = rw * 3 / 4;
    } else {
        let weight = |c| if c == '1' && n > 1 { 6 } else { 10 };
        let total: usize = chars
            .iter()
            .copied()
            .filter(char::is_ascii_digit)
            .map(weight)
            .sum();
        let mut acc = 0;
        for (i, &c) in chars.iter().enumerate() {
            if c.is_ascii_digit() {
                let left = acc * free / total;
                acc += weight(c);
                widths[i] = acc * free / total - left;
            }
        }
    }
    let h = rh;
    let mut left = rx + (rw - widths.iter().sum::<usize>() - gaps.iter().sum::<usize>()) / 2;
    for (i, &c) in chars.iter().enumerate() {
        let w = widths[i];
        let gh = match c {
            ',' => (side / 4).max(3),
            'V' | '%' => (side * 7 / 16).max(5),
            _ => h,
        };
        // Une vraie virgule déborde d'un pixel sous la ligne de base des volts.
        let baseline = if matches!(measured(state), State::Voltage(_)) && c != ',' {
            ry + rh - 1
        } else {
            ry + rh
        };
        let gh = gh.min(baseline - ry);
        let top = baseline - gh;
        for y in 0..gh {
            for x in 0..w {
                if mark(c, x, y, w, gh) {
                    px[(top + y) * side + left + x] = if off { DIM } else { INK };
                }
            }
        }
        left += w + gaps[i];
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    #[test]
    fn all_percentages_are_distinct_at_each_scale() {
        for s in [16, 20, 24, 32, 48] {
            for device in [0, 1] {
                let vals: HashSet<_> = (0..=100)
                    .map(|n| raster(device, &State::Percent(n), s))
                    .collect();
                assert_eq!(vals.len(), 101);
                assert!(vals.iter().all(|buf| buf.len() == s * s));
            }
        }
    }
    #[test]
    fn compact_units_and_sentinels() {
        for (side, n, expected) in [
            (16, 25, "25"),
            (20, 25, "25"),
            (24, 25, "25%"),
            (16, 100, "100"),
            (24, 100, "100"),
            (32, 100, "100%"),
            (16, 0, "0%"),
        ] {
            assert_eq!(label(&State::Percent(n), side), expected);
        }
        assert_eq!(label(&State::Voltage(3805), 16), "3,8V");
        assert_eq!(label(&State::Voltage(3951), 16), "4,0V");
        assert_ne!(
            raster(1, &State::Voltage(3805), 16),
            raster(1, &State::Percent(38), 16)
        );
        assert_eq!(label(&State::Label("Faible".into()), 16), "F");
        assert_eq!(label(&State::Offline, 16), "-");
        assert_ne!(
            raster(0, &State::Unavailable, 16),
            raster(0, &State::Offline, 16)
        );
        assert_ne!(
            raster(0, &State::Offline, 16),
            raster(1, &State::Offline, 16)
        );
    }
    #[test]
    fn small_numbers_fill_icon_and_keep_thick_strokes() {
        for s in [16, 20] {
            let p = raster(0, &State::Percent(25), s);
            let ink: Vec<_> = p
                .iter()
                .enumerate()
                .filter(|(_, v)| **v == INK)
                .map(|(i, _)| (i % s, i / s))
                .collect();
            assert_eq!(ink.iter().map(|v| v.0).min(), Some(0));
            assert_eq!(ink.iter().map(|v| v.0).max(), Some(s - 1));
            assert_eq!(
                s - ink.iter().map(|v| v.1).min().unwrap(),
                s - band_height(s)
            );
            assert!(ink.len() >= s * (s - band_height(s)) * 45 / 100);
            let y = band_height(s) + 2;
            assert_eq!((p[y * s + s / 2 - 2], p[y * s + s / 2 - 3]), (INK, INK));
        }
    }
    #[test]
    fn cached_displays_the_same_digits_and_a_stable_marker() {
        for slot in [0, 1] {
            for s in [16, 20, 24, 32] {
                for value in [
                    State::Percent(25),
                    State::Voltage(3805),
                    State::Label("Faible".into()),
                ] {
                    let old = State::Cached {
                        value: Box::new(value.clone()),
                        observed_at: 123,
                    };
                    let live = raster(slot, &value, s);
                    let cache = raster(slot, &old, s);
                    let first_digit = band_height(s) * s;
                    assert_eq!(&live[first_digit..], &cache[first_digit..]);
                    assert!(cache[..first_digit].iter().filter(|x| **x == AMBER).count() >= 6);
                    assert!(!live.contains(&AMBER));
                    assert_ne!(cache, raster(slot, &State::Offline, s));
                }
            }
        }
    }
    #[test]
    fn icons_represent_an_open_headset_and_a_mouse_with_a_wheel() {
        for s in [16, 20, 24, 32] {
            let mouse = raster(0, &State::Percent(25), s);
            let cans = raster(1, &State::Percent(25), s);
            let h = band_height(s) - (s / 16).max(1);
            let w = (h * HEADSET[0].len()).div_ceil(HEADSET.len());
            let x = (s - w) / 2;
            // Centre de l'arceau coloré en haut, ouvert au milieu et en bas.
            assert_ne!(cans[x + w / 2], cans[0]);
            assert_eq!(cans[(h / 2) * s + x + w / 2], cans[0]);
            assert_eq!(cans[(h - 1) * s + x + w / 2], cans[0]);
            // Deux oreillettes séparées au niveau du bord inférieur.
            assert_ne!(cans[(h * 5 / 7) * s + x + w * 2 / 9], cans[0]);
            assert_ne!(cans[(h * 5 / 7) * s + x + w * 7 / 9], cans[0]);
            assert!(mouse[..s * h].contains(&0xff124e53));
            assert_ne!(mouse[..s * h], cans[..s * h]);
        }
    }

    #[test]
    fn estimate_charge_and_low_alert_are_distinguished_from_measured_levels() {
        for s in [16, 20, 24, 32] {
            for n in 0..=100 {
                let v = State::Estimated {
                    percent: n,
                    mv: 3805,
                };
                let r = raster(1, &v, s);
                let exact = raster(1, &State::Percent(n), s);
                let from = band_height(s) * s;
                assert_eq!(r[from..], exact[from..]);
                assert!(r[..from].contains(&APPROX_COLOR));
                assert!(!exact.contains(&APPROX_COLOR));
            }
            let low = State::Estimated {
                percent: 20,
                mv: 3510,
            };
            let r = raster(1, &low, s);
            let cached = raster(
                1,
                &State::Cached {
                    value: Box::new(low),
                    observed_at: 20,
                },
                s,
            );
            assert!(r.contains(&0xff681f29));
            assert!(!cached.contains(&0xff681f29));
            assert!(cached.contains(&AMBER));
            assert!(cached.contains(&APPROX_COLOR));
            assert!(!raster(1, &State::Voltage(3805), s).contains(&APPROX_COLOR));
            assert_eq!(label(&State::Label("En charge".into()), s), "+");
            assert_eq!(label(&State::Label("Plein".into()), s), "P");
            assert_ne!(
                raster(1, &State::Label("Plein".into()), s),
                raster(1, &State::Percent(100), s)
            );
        }
    }
    #[test]
    fn extra_kinds_have_distinct_silhouettes_even_without_colour() {
        for side in [16, 20, 24, 32] {
            let bitmaps: HashSet<_> = (0..7)
                .map(|k| {
                    let p = raster(k, &State::Percent(75), side);
                    let bg = p[0];
                    p[..band_height(side) * side]
                        .iter()
                        .map(|&v| v != bg)
                        .collect::<Vec<_>>()
                })
                .collect();
            assert_eq!(bitmaps.len(), 7);
            for k in 2..7 {
                let v = State::Percent(20);
                let live = raster(k, &v, side);
                let saved = raster(
                    k,
                    &State::Cached {
                        value: Box::new(v),
                        observed_at: 1,
                    },
                    side,
                );
                assert!(live.contains(&0xff681f29));
                assert!(saved.contains(&AMBER));
                assert!(!saved.contains(&0xff681f29));
            }
        }
    }

    #[test]
    fn flip3_keeps_native_digits_and_only_warns_live_on_battery() {
        for side in [16, 20, 24, 32] {
            for percent in [0, 1, 19, 20, 21, 60, 99, 100] {
                let raw = State::JblFlip3 {
                    percent,
                    charging: false,
                };
                let chg = State::JblFlip3 {
                    percent,
                    charging: true,
                };
                let fresh = raster(4, &raw, side);
                assert_eq!(fresh, raster(4, &State::Percent(percent), side));
                let charged = raster(4, &chg, side);
                assert!(!charged.contains(&0xff681f29));
                assert!(!charged.contains(&APPROX_COLOR));
                // Même masque de chiffres, même lorsque la couleur de fond change.
                assert_eq!(
                    fresh.iter().map(|&p| p == INK).collect::<Vec<_>>(),
                    charged.iter().map(|&p| p == INK).collect::<Vec<_>>()
                );
                let cached = raster(
                    4,
                    &State::Cached {
                        value: Box::new(raw),
                        observed_at: 20,
                    },
                    side,
                );
                assert!(cached.contains(&AMBER));
                assert!(!cached.contains(&0xff681f29));
            }
        }
    }
}
