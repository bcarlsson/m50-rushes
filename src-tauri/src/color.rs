//! From the camera's colours to the picture. This is the only place where that
//! happens: preview and export call the same code.
use crate::lut::{self, Lut, Made};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

type V3 = [f32; 3];
type M3 = [[f64; 3]; 3];

/// The adjustments of a clip. The sliders go from -100 to 100, exposure is in stops.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub kelvin: f32,
    pub tint: f32,
    pub exposure: f32,
    pub contrast: f32,
    pub highlights: f32,
    pub shadows: f32,
    pub blacks: f32,
    pub saturation: f32,
    /// "file:" and the path of a .cube file; empty: none
    pub film: String,
    /// what the .cube file expects
    pub made: Made,
}
impl Default for Look {
    fn default() -> Look {
        Look { kelvin: 5500.0, tint: 10.0, exposure: 0.0, contrast: 0.0, highlights: 0.0, shadows: 0.0, blacks: 0.0, saturation: 0.0, film: String::new(), made: Made::Rec709 }
    }
}

/// XYZ to camera: Adobe's matrix for the M50 (D65), as it is for photos. The clips need no
/// correction: white and grey things under one lamp have the same ratios between the colours in
/// clips and in CR3 photos (within 2 %), and 4K the same as Full HD.
pub const CAM_XYZ: M3 = [[0.8532, -0.0701, -0.1167], [-0.4095, 1.1879, 0.2508], [-0.0797, 0.2424, 0.7010]];
/// linear Rec. 709 to XYZ
const XYZ_709: M3 = [[0.4124564, 0.3575761, 0.1804375], [0.2126729, 0.7151522, 0.0721750], [0.0193339, 0.1191920, 0.9503041]];
pub const LUMA: V3 = [0.2126, 0.7152, 0.0722];

fn mul(a: &M3, b: &M3) -> M3 {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}
fn apply(a: &M3, v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| (0..3).map(|k| a[i][k] * v[k]).sum())
}
fn inverse(m: &M3) -> M3 {
    let c = |i: usize, j: usize| {
        let (a, b, d, e) = ((i + 1) % 3, (i + 2) % 3, (j + 1) % 3, (j + 2) % 3);
        m[a][d] * m[b][e] - m[a][e] * m[b][d]
    };
    let det: f64 = (0..3).map(|j| m[0][j] * c(0, j)).sum();
    std::array::from_fn(|i| std::array::from_fn(|j| c(j, i) / det))
}

/// Light of a temperature, in the CIE 1960 diagram (Krystek's formula for the black body).
fn planck(t: f64) -> (f64, f64) {
    (
        (0.860117757 + 1.54118254e-4 * t + 1.28641212e-7 * t * t) / (1.0 + 8.42420235e-4 * t + 7.08145163e-7 * t * t),
        (0.317398726 + 4.22806245e-5 * t + 4.20481691e-8 * t * t) / (1.0 - 2.89741816e-5 * t + 1.61456053e-7 * t * t),
    )
}
/// Away from the black body's line, towards green
fn across(t: f64) -> (f64, f64) {
    let (a, b) = (planck(t * 0.999), planck(t * 1.001));
    let (du, dv) = (a.0 - b.0, a.1 - b.1);
    let n = du.hypot(dv);
    (-dv / n, du / n)
}
/// Tint in the usual scale: 3000 per unit, plus makes the picture more magenta. Daylight has about 10.
const TINT: f64 = 3000.0;

/// What each colour is multiplied by, green = 1.
pub fn gains(kelvin: f32, tint: f32) -> V3 {
    let t = (kelvin as f64).clamp(1500.0, 20000.0);
    let ((u, v), n) = (planck(t), across(t));
    let (u, v) = (u + n.0 * tint as f64 / TINT, v + n.1 * tint as f64 / TINT);
    let d = 2.0 * u - 8.0 * v + 4.0;
    let (x, y) = (3.0 * u / d, 2.0 * v / d);
    let c = apply(&CAM_XYZ, [x / y, 1.0, (1.0 - x - y) / y]).map(|c| c.max(0.02));
    [(c[1] / c[0]) as f32, 1.0, (c[1] / c[2]) as f32]
}
/// Temperature and tint that make this camera colour grey.
pub fn light_of(cam: V3) -> (f32, f32) {
    let [x, y, z] = apply(&inverse(&CAM_XYZ), cam.map(|c| c.max(1e-6) as f64));
    let d = x + 15.0 * y + 3.0 * z;
    let (u, v) = (4.0 * x / d, 6.0 * y / d);
    let away = |t: f64| (planck(t).0 - u).hypot(planck(t).1 - v);
    let (mut a, mut b) = (1e6 / 20000.0, 1e6 / 1800.0); // in mired, where the line is even
    let best = (0..=200).map(|i| a + (b - a) * i as f64 / 200.0).min_by(|p, q| away(1e6 / p).total_cmp(&away(1e6 / q))).unwrap();
    let step = (b - a) / 200.0;
    (a, b) = ((best - step).max(a), (best + step).min(b));
    for _ in 0..40 {
        let (p, q) = (a + (b - a) / 3.0, b - (b - a) / 3.0);
        if away(1e6 / p) < away(1e6 / q) { b = q } else { a = p }
    }
    let t = 2e6 / (a + b);
    let n = across(t);
    let tint = ((u - planck(t).0) * n.0 + (v - planck(t).1) * n.1) * TINT;
    (t as f32, (tint as f32).clamp(-100.0, 100.0))
}

/// A curve over 20 stops, 256 steps in each; the place in it comes straight from the float's bits.
struct Curve(Vec<f32>);
const LOW: u32 = (127 - 14) << 23; // 2^-14
const STEPS: usize = 20 * 256;
impl Curve {
    fn new(f: impl Fn(f32) -> f32) -> Curve {
        Curve((0..=STEPS as u32 + 1).map(|i| f(f32::from_bits(LOW + (i << 15)))).collect())
    }
    #[inline(always)]
    fn at(&self, x: f32) -> f32 {
        let b = (x.max(f32::from_bits(LOW)).to_bits() - LOW).min((STEPS as u32) << 15);
        let i = (b >> 15) as usize;
        let t = (b & 0x7FFF) as f32 / 32768.0;
        self.0[i] + (self.0[i + 1] - self.0[i]) * t
    }
}

const GREY: f32 = 0.18;
/// The camera leaves about 3 stops above middle grey; without this everything looks too dark.
const BASE: f32 = 0.7;

fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
fn encode(x: f32) -> f32 {
    if x <= 0.0031308 { x * 12.92 } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 }
}

fn logc3(x: f32) -> f32 {
    if x > 0.010591 { 0.247190 * (5.555556 * x + 0.052272).log10() + 0.385537 } else { 5.367655 * x + 0.092809 }
}
fn slog3(x: f32) -> f32 {
    if x >= 0.01125 { (420.0 + ((x + 0.01) / 0.19).log10() * 261.5) / 1023.0 } else { (x * (171.210_3 - 95.0) / 0.01125 + 95.0) / 1023.0 }
}
/// Canon Log 3 as ACES and Canon's own transforms have it: the value of a full-range signal, 0.343 for middle
/// grey. (An older form of the formula gives 0.328 for the same; that one counts from video black.)
fn clog3(x: f32) -> f32 {
    let x = x / 0.9;
    if x < -0.014 {
        0.12783901 - 0.36726845 * (1.0 - 14.98325 * x).log10()
    } else if x <= 0.014 {
        1.9754798 * x + 0.12512219
    } else {
        0.36726845 * (14.98325 * x + 1.0).log10() + 0.12240537
    }
}
/// linear colours of these primaries (x, y of red, green, blue; white D65) to XYZ
fn to_xyz(p: [[f64; 2]; 3]) -> M3 {
    let column = |c: usize| [p[c][0] / p[c][1], 1.0, (1.0 - p[c][0] - p[c][1]) / p[c][1]];
    let m: M3 = std::array::from_fn(|i| std::array::from_fn(|c| column(c)[i]));
    let s = apply(&inverse(&m), [0.3127 / 0.3290, 1.0, 0.3583 / 0.3290]);
    std::array::from_fn(|i| std::array::from_fn(|c| m[i][c] * s[c]))
}
const ARRI_WIDE: [[f64; 2]; 3] = [[0.6840, 0.3130], [0.2210, 0.8480], [0.0861, -0.1020]];
const S_CINE: [[f64; 2]; 3] = [[0.7660, 0.2750], [0.2250, 0.8000], [0.0890, -0.0870]];
const CANON_CINEMA: [[f64; 2]; 3] = [[0.7400, 0.2700], [0.1700, 1.1400], [0.0800, -0.1000]];

/// A flat picture for grading elsewhere, with the wide colours that belong to each log.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Log {
    /// ARRI Wide Gamut 3
    LogC3,
    /// Cinema Gamut
    CLog3,
    /// S-Gamut3.Cine
    SLog3,
}
impl Log {
    fn code(self) -> (fn(f32) -> f32, [[f64; 2]; 3]) {
        match self {
            Log::LogC3 => (logc3, ARRI_WIDE),
            Log::CLog3 => (clog3, CANON_CINEMA),
            Log::SLog3 => (slog3, S_CINE),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Log::LogC3 => "LogC3",
            Log::CLog3 => "C-Log3",
            Log::SLog3 => "S-Log3",
        }
    }
}
/// White-balanced camera colours to linear colours with this matrix to XYZ; white stays white.
fn from_camera(xyz: &M3, scale: f32) -> [V3; 3] {
    let even = mul(&CAM_XYZ, xyz).map(|r| r.map(|v| v / r.iter().sum::<f64>()));
    inverse(&even).map(|r| r.map(|v| v as f32 * scale))
}

/// The way from linear light to the screen.
enum Finish {
    /// our own curve; then perhaps a LUT for finished pictures
    Curve(Curve, Option<Arc<Lut>>),
    /// into the light and colours that a table expects, through it, then the blacks
    Table { wide: Option<[V3; 3]>, code: Curve, lut: Arc<Lut>, blacks: f32 },
    /// flat; the function itself is for what lies below the curve's first step
    Log(Curve, fn(f32) -> f32),
}
fn blacks(v: f32, b: f32) -> f32 {
    if b > 0.0 { v + 0.12 * b * (1.0 - v) * (1.0 - v) } else { ((v + 0.12 * b) / (1.0 + 0.12 * b)).max(0.0) }
}

pub struct Pipe {
    gain: V3,
    mat: [V3; 3],
    light: Curve,
    finish: Finish,
    sat: f32,
}
impl Pipe {
    pub fn new(l: &Look) -> Result<Pipe, String> {
        let mat = from_camera(&XYZ_709, 2f32.powf(BASE + l.exposure));
        let steep = 2f32.powf(l.contrast / 100.0 * if l.contrast > 0.0 { 0.8 } else { 0.4 });
        let b = l.blacks / 100.0;
        let own = || {
            // An S curve that leaves middle grey alone and reaches white where the camera clips.
            let p = 1.25 * steep;
            let white = (2f32.powf(BASE + l.exposure.max(0.0))).powf(p);
            let a = GREY.powf(p);
            let k = (1.0 - GREY) * a * white / (GREY * white - a);
            Curve::new(|x| {
                let x = x.powf(p);
                blacks(encode((x / (x + k) * (white + k) / white).min(1.0)), b)
            })
        };
        let table = |lut, code: fn(f32) -> f32, primaries: Option<[[f64; 2]; 3]>| {
            let wide = primaries.map(|p| mul(&inverse(&to_xyz(p)), &XYZ_709).map(|r| r.map(|v| v as f32)));
            Finish::Table { wide, code: Curve::new(code), lut, blacks: b }
        };
        let finish = match (l.film.strip_prefix("file:"), l.made) {
            (Some(path), Made::Rec709) => Finish::Curve(own(), Some(lut::file(path)?)),
            (Some(path), Made::LogC3) => table(lut::file(path)?, logc3, Some(ARRI_WIDE)),
            (Some(path), Made::SLog3) => table(lut::file(path)?, slog3, Some(S_CINE)),
            _ => Finish::Curve(own(), None),
        };
        // Highlights and shadows: up to 1.5 stops, the same for all three colours, so they keep their hue.
        // Before a table the contrast is made here too, around middle grey.
        let steep = if matches!(finish, Finish::Table { .. }) { steep } else { 1.0 };
        let (hi, lo) = (l.highlights / 100.0, l.shadows / 100.0);
        let light = Curve::new(|y| {
            let d = (y / GREY).log2();
            2f32.powf(1.5 * (hi * smooth(0.0, 4.0, d) + lo * smooth(0.0, 4.0, -d)) + (steep - 1.0) * d)
        });
        Ok(Pipe { gain: gains(l.kelvin, l.tint), mat, light, finish, sat: 1.0 + l.saturation / 100.0 })
    }

    /// Flat: only light and exposure of the adjustments count. From the camera straight into the wide colours,
    /// not by way of what the screen can show. Middle grey lies where the log wants it, white (about 1.6) well below its top.
    pub fn flat(l: &Look, log: Log) -> Pipe {
        let (code, primaries) = log.code();
        let mat = from_camera(&to_xyz(primaries), 2f32.powf(BASE + l.exposure));
        Pipe { gain: gains(l.kelvin, l.tint), mat, light: Curve(vec![]), finish: Finish::Log(Curve::new(code), code), sat: 1.0 }
    }

    /// For the graphs: where white lies that is blown in the camera (nothing gets brighter), and middle grey.
    pub fn marks(&self) -> [f32; 2] {
        let scale: f32 = self.mat[1].iter().sum();
        [[1.0; 3], self.gain.map(|g| GREY / scale / g)].map(|c| self.near(c, [0.0; 3])[1])
    }

    /// As `near`, with nothing known about the surroundings.
    #[cfg(test)]
    pub fn pixel(&self, cam: V3) -> V3 {
        self.near(cam, [0.0; 3])
    }

    /// cam: 0 = black, 1 = where the camera clips, before white balance. Returns 0 to 1, ready for the screen.
    /// hue: the colour of bright things nearby, for what is clipped: ln(red/green) and ln(blue/green) in the camera's
    /// values, and how sure that is, 0 to 1 (`develop::Hues`).
    #[inline(always)]
    pub fn near(&self, cam: V3, hue: V3) -> V3 {
        let mut c: V3 = std::array::from_fn(|i| cam[i] * self.gain[i]);
        // A clipped colour is as bright as the others say, in the colour of the surroundings; if nothing is known
        // about them, or all three are clipped, it is white. It is never darker than where it was clipped.
        if cam[0].max(cam[1]).max(cam[2]) > 0.9 {
            let keep = cam.map(|v| 1.0 - smooth(0.9, 0.99, v));
            let left = keep[0] + keep[1] + keep[2];
            let mut tint = [1.0; 3];
            if hue[2] * left > 0.0 {
                let (r, b) = (hue[0] + self.gain[0].ln(), hue[1] + self.gain[2].ln());
                // Light so bright is hardly ever green; leaves around a window are. So green is never the strongest.
                let green = -r.max(b).min(0.0);
                let sure = hue[2] * left.min(1.0) * (1.0 - 4.0 * green).max(0.0);
                tint = [(sure * (r + green)).exp(), 1.0, (sure * (b + green)).exp()];
            }
            let light: V3 = std::array::from_fn(|i| c[i] / tint[i]);
            let top = light[0].max(light[1]).max(light[2]);
            let says = (keep[0] * light[0] + keep[1] * light[1] + keep[2] * light[2] + 0.05 * top) / (left + 0.05);
            let least = (0..3).fold(0f32, |a, i| a.max((1.0 - keep[i]) * light[i]));
            for i in 0..3 {
                c[i] = keep[i] * c[i] + (1.0 - keep[i]) * c[i].max(says.max(least) * tint[i]);
            }
        }
        // At the edges of clipped spots the debayer mixes in too little green, and they would get pink.
        let t = smooth(0.6, 0.9, cam[1]);
        if t > 0.0 {
            c[1] += t * (c[0].min(c[2]) - c[1]).max(0.0);
        }
        let turn = |m: &[V3; 3], c: V3| -> V3 { std::array::from_fn(|i| m[i][0] * c[0] + m[i][1] * c[1] + m[i][2] * c[2]) };
        let rgb = turn(&self.mat, c);
        if let Finish::Log(curve, code) = &self.finish {
            return rgb.map(|v| if v > 0.001 { curve.at(v) } else { code(v) }.clamp(0.0, 1.0));
        }
        let y = LUMA[0] * rgb[0] + LUMA[1] * rgb[1] + LUMA[2] * rgb[2];
        let lit = if y <= 0.0 {
            [0.0; 3]
        } else {
            let g = self.light.at(y);
            // colours that the screen can't show are made paler, not cut off
            let low = rgb[0].min(rgb[1]).min(rgb[2]);
            let s = if y - low * self.sat.min(1.0) > 0.0 && y + self.sat * (low - y) < 0.0 { y / (y - low) } else { self.sat };
            std::array::from_fn(|i| (y + s * (rgb[i] - y)) * g)
        };
        match &self.finish {
            Finish::Curve(curve, None) => lit.map(|v| curve.at(v)),
            Finish::Curve(curve, Some(lut)) => lut.at(lit.map(|v| curve.at(v))).map(|v| v.clamp(0.0, 1.0)),
            Finish::Table { wide, code, lut, blacks: b } => {
                let lit = match wide {
                    Some(m) => turn(m, lit),
                    None => lit,
                };
                lut.at(lit.map(|v| code.at(v))).map(|v| blacks(v.clamp(0.0, 1.0), *b))
            }
            Finish::Log(..) => unreachable!(),
        }
    }
}

/// The light in the scene, guessed: the temperature at which most of the picture comes near grey.
/// cam: samples between 0 and 1, before white balance.
pub fn guess_light(cam: &[V3]) -> (f32, f32) {
    let use_: Vec<&V3> = cam.iter().filter(|c| c[1] > 0.015 && c.iter().all(|&v| v < 0.9)).collect();
    if use_.len() < 100 {
        let d = Look::default();
        return (d.kelvin, d.tint);
    }
    let mut best = (0.0f32, 5500.0, 10.0);
    for i in 0..=30 {
        let kelvin = 1e6 / (125.0 + i as f32 * 9.0); // 8000 to 2530
        for tint in [-20.0, -10.0, 0.0, 10.0, 20.0, 30.0f32] {
            let g = gains(kelvin, tint);
            let near: f32 = use_
                .iter()
                .map(|c| {
                    let (r, b) = ((c[0] * g[0] / c[1]).max(1e-3).ln(), (c[2] * g[2] / c[1]).max(1e-3).ln());
                    (-(r * r + b * b) / 0.02).exp()
                })
                .sum();
            // when in doubt, ordinary light
            let score = near * (1.0 - 0.004 * (tint - 7.0).abs());
            if score > best.0 {
                best = (score, kelvin, tint);
            }
        }
    }
    ((best.1 / 50.0).round() * 50.0, best.2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_there_and_back() {
        for k in [2500.0, 3200.0, 4400.0, 5500.0, 7500.0f32] {
            for t in [-20.0, 0.0, 10.0, 35.0f32] {
                let g = gains(k, t);
                let (k2, t2) = light_of([1.0 / g[0], 1.0, 1.0 / g[2]]);
                assert!((k2 / k - 1.0).abs() < 0.01 && (t2 - t).abs() < 0.7, "{k} {t}: {k2} {t2}");
            }
        }
    }
    #[test]
    fn as_the_cameras_own_table() {
        // the presets that this M50 writes into its photos (ColorData): green/red, green/blue
        for (k, r, b) in [(3200.0, 1.123, 1.883), (5200.0, 1.570, 1.291), (6000.0, 1.689, 1.205), (7000.0, 1.815, 1.119f32)] {
            let g = gains(k, 10.0);
            assert!((g[0] / r - 1.0).abs() < 0.08 && (g[2] / b - 1.0).abs() < 0.08, "{k}: {g:?}, the camera has {r} {b}");
        }
    }
    #[test]
    fn grey_stays_grey_and_gets_brighter() {
        for l in [Look::default(), Look { kelvin: 3200.0, tint: 0.0, exposure: -2.0, contrast: 100.0, highlights: -100.0, shadows: 100.0, blacks: 50.0, saturation: 40.0, ..Default::default() }, Look { exposure: 3.0, contrast: -100.0, highlights: 100.0, shadows: -100.0, blacks: -100.0, ..Default::default() }] {
            let p = Pipe::new(&l).unwrap();
            let g = gains(l.kelvin, l.tint);
            let mut before = -1.0;
            let top = g.iter().map(|g| 1.0 / g).fold(1.0, f32::max);
            for i in 0..=1000 {
                let v = i as f32 / 1000.0;
                let c = p.pixel([v / g[0], v / g[1], v / g[2]].map(|c| (c / top).min(1.0)));
                let (a, b) = (c[0].min(c[1]).min(c[2]), c[0].max(c[1]).max(c[2]));
                assert!(b - a < 0.004, "{l:?} {v}: {c:?}");
                assert!(c[1] >= before - 1e-4 && (0.0..=1.0).contains(&c[1]), "{l:?} {v}: {c:?} after {before}");
                before = c[1];
            }
        }
    }
    #[test]
    fn no_pink_where_green_is_clipped() {
        let l = Look { kelvin: 4000.0, ..Default::default() };
        let (p, g) = (Pipe::new(&l).unwrap(), gains(l.kelvin, l.tint));
        for i in 0..200 {
            let v = 0.8 + i as f32 * 0.005; // grey, brighter and brighter
            let c = p.pixel([v / g[0], v, v / g[2]].map(|c| c.min(1.0)));
            assert!((c[0].min(c[2]) - c[1]) < 0.01, "{v}: {c:?}");
        }
        let c = p.pixel([0.9, 0.1, 0.9]); // a magenta light
        assert!(c[0] - c[1] > 0.3, "{c:?}");
    }
    /// Lamp light on a wall, brighter and brighter: red and green clip, blue stays. The colour has to stay too.
    #[test]
    fn clipped_light_keeps_its_colour() {
        let l = Look { kelvin: 4000.0, exposure: -2.0, ..Default::default() };
        let pipe = Pipe::flat(&l, Log::LogC3);
        let wall = [0.9, 1.0, 0.35f32]; // in the camera's values
        let hue = [wall[0].ln(), wall[2].ln(), 1.0];
        let ratios = |c: V3| [c[0] - c[1], c[2] - c[1]]; // in a log, a colour is a difference
        let right = ratios(pipe.near(wall.map(|v| v * 0.8), hue));
        for i in 0..100 {
            let v = 0.8 + i as f32 * 0.015; // up to 2.3; blue reaches 0.8
            let c = ratios(pipe.near(wall.map(|w| (w * v).min(1.0)), hue));
            assert!((c[0] - right[0]).abs() < 0.012 && (c[1] - right[1]).abs() < 0.012, "{v}: {c:?}, not {right:?}");
        }
    }
    /// A white window frame before green leaves must not get green edges.
    #[test]
    fn leaves_do_not_colour_what_is_clipped() {
        let l = Look { kelvin: 4300.0, tint: 20.0, exposure: -2.0, ..Default::default() };
        let (pipe, g) = (Pipe::flat(&l, Log::LogC3), gains(l.kelvin, l.tint));
        let leaves = [(0.6 / g[0]).ln(), (0.5 / g[2]).ln(), 1.0];
        for i in 0..100 {
            let v = 0.8 + i as f32 * 0.01;
            let c = pipe.near(g.map(|g| (v / g).min(1.0)), leaves);
            assert!(c[1] - c[0].max(c[2]) < 0.004, "{v}: {c:?}");
        }
    }
    #[test]
    fn logs_are_the_makers() {
        // published values for middle grey and black
        assert!((logc3(0.18) - 0.391).abs() < 0.0005 && (logc3(0.0) - 0.0928).abs() < 0.0005);
        assert!((slog3(0.18) - 420.0 / 1023.0).abs() < 1e-5 && (slog3(0.0) - 95.0 / 1023.0).abs() < 1e-5);
        // Canon's: 0 %, 18 % and 90 %
        for (x, v) in [(0.0, 0.125), (0.18, 0.343), (0.9, 0.564)] {
            assert!((clog3(x) - v).abs() < 0.0006, "{x}: {}", clog3(x));
        }
        // the pieces of the curve meet
        for x in [-0.014 * 0.9, 0.014 * 0.9] {
            assert!((clog3(x - 1e-5) - clog3(x + 1e-5)).abs() < 1e-4);
        }
        // ARRI's own matrix, Wide Gamut 3 to XYZ
        let arri = [[0.638008, 0.214704, 0.097744], [0.291954, 0.823841, -0.115795], [0.002798, -0.067034, 1.153294]];
        let m = to_xyz(ARRI_WIDE);
        for i in 0..3 {
            for j in 0..3 {
                assert!((m[i][j] - arri[i][j]).abs() < 5e-4, "{m:?}");
            }
        }
    }
    /// Undone, a flat picture is the camera's light again: the same as straight to Rec. 709, also for strong colours.
    #[test]
    fn flat_can_be_undone() {
        let l = Look { kelvin: 4000.0, tint: 20.0, exposure: 0.5, contrast: 70.0, saturation: -50.0, ..Default::default() };
        let g = gains(l.kelvin, l.tint).map(|v| v as f64);
        for log in [Log::LogC3, Log::CLog3, Log::SLog3] {
            let (code, primaries) = log.code();
            let pipe = Pipe::flat(&l, log);
            let to709 = mul(&inverse(&XYZ_709), &to_xyz(primaries));
            let straight = from_camera(&XYZ_709, 2f32.powf(BASE + l.exposure));
            let undo = |v: f32| {
                let (mut a, mut b) = (-0.2f32, 60.0f32);
                for _ in 0..60 {
                    let m = (a + b) / 2.0;
                    if code(m) < v { a = m } else { b = m }
                }
                a as f64
            };
            for cam in [[0.1, 0.1, 0.1], [0.3, 0.05, 0.02], [0.1, 0.3, 0.1], [0.03, 0.06, 0.3], [0.3, 0.3, 0.08], [0.002, 0.001, 0.003f64]] {
                let c = std::array::from_fn(|i| (cam[i] / g[i]) as f32);
                let got = apply(&to709, pipe.pixel(c).map(undo));
                let want: [f64; 3] = std::array::from_fn(|i| (0..3).map(|k| straight[i][k] as f64 * cam[k]).sum());
                let top = want.iter().fold(0.01f64, |a, b| a.max(b.abs()));
                assert!((0..3).all(|i| (got[i] - want[i]).abs() < 0.004 * top), "{log:?} {cam:?}: {got:?}, not {want:?}");
            }
            // middle grey is where the log wants it, whatever the exposure's name for it
            let v = GREY / 2f32.powf(BASE + l.exposure);
            let c = pipe.pixel(std::array::from_fn(|i| v / g[i] as f32));
            assert!(c.iter().all(|c| (c - code(GREY)).abs() < 0.0005), "{log:?}: {c:?}");
        }
    }
    #[test]
    fn marks_for_the_graphs() {
        let l = Look { kelvin: 4000.0, exposure: 1.0, ..Default::default() };
        let [top, grey] = Pipe::flat(&l, Log::LogC3).marks();
        assert!((grey - logc3(GREY)).abs() < 0.001 && (top - logc3(gains(4000.0, 10.0)[2] * 2f32.powf(BASE + 1.0))).abs() < 0.001, "{top} {grey}");
        let [top, grey] = Pipe::new(&Look::default()).unwrap().marks();
        assert!(top > 0.99 && (grey - encode(GREY)).abs() < 0.003, "{top} {grey}");
    }
    #[test]
    fn middle_grey_and_white() {
        let l = Look::default();
        let g = gains(l.kelvin, l.tint);
        let p = Pipe::new(&l).unwrap();
        let v = GREY / 2f32.powf(BASE);
        assert!((p.pixel([v / g[0], v, v / g[2]])[1] - encode(GREY)).abs() < 0.003);
        assert!(p.pixel([1.0; 3]).iter().all(|&c| c > 0.99));
    }
}
