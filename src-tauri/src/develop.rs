//! From a frame in the file to a finished picture, and many of them in order.
use crate::clip::Clip;
use crate::color::{self, Pipe};
use std::os::raw::{c_double, c_int};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::Arc;

extern "C" {
    fn rushes_debayer(kind: c_int, w: c_int, h: c_int, raw: *const f32, r: *mut f32, g: *mut f32, b: *mut f32, spread: c_double) -> c_int;
}

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Debayer {
    Amaze,
    Rcd,
    Lmmse,
    Igv,
    /// Half the size, 2 x 2 values into one: for playing
    Half,
}
impl Debayer {
    pub fn named(s: &str) -> Option<Debayer> {
        serde_json::from_value(serde_json::Value::String(s.into())).ok()
    }
}

/// A frame in the camera's colours: 0 = black, 1 = clipped, before white balance.
#[derive(Default, Clone)]
pub struct Planes {
    pub w: usize,
    pub h: usize,
    pub c: [Vec<f32>; 3],
    pub hues: Hues,
}

/// The colour of the bright things in a frame, on a coarse grid: from pixels that are bright but not clipped,
/// carried on into the clipped places between them. For each place what `Pipe::near` takes. Empty if nothing is clipped.
#[derive(Default, Clone)]
pub struct Hues {
    w: usize,
    h: usize,
    v: Vec<[f32; 3]>,
}
const GRID: usize = 125;
impl Hues {
    fn of(w: usize, h: usize, c: &[Vec<f32>; 3]) -> Hues {
        let n = w.div_ceil(GRID).max(1);
        let (gw, gh) = (w.div_ceil(n), h.div_ceil(n));
        // sums of ln(red/green), ln(blue/green), and how much there is
        let (mut sums, mut clipped) = (vec![[0f32; 3]; gw * gh], false);
        let step = if w > 1500 { 2 } else { 1 };
        for y in (0..h).step_by(step) {
            let [r, g, b] = [0, 1, 2].map(|i| &c[i][y * w..][..w]);
            let to = &mut sums[y / n * gw..][..gw];
            for x in (0..w).step_by(step) {
                let top = r[x].max(g[x]).max(b[x]);
                if top > 0.9 {
                    clipped = true;
                } else if top > 0.4 && r[x].min(g[x]).min(b[x]) > 0.01 {
                    // the nearer to clipping, the more likely it is the same thing
                    let k = (top - 0.4) * (top - 0.4) * 4.0;
                    let s = &mut to[x / n];
                    *s = [s[0] + k * (r[x] / g[x]).ln(), s[1] + k * (b[x] / g[x]).ln(), s[2] + k];
                }
            }
        }
        if !clipped {
            return Hues::default();
        }
        // a tenth of a square full of good pixels is enough to be sure
        let enough = (n * n / step / step) as f32 * 0.1;
        let mut level = Hues { w: gw, h: gh, v: sums.iter().map(|s| if s[2] > 0.0 { [s[0] / s[2], s[1] / s[2], (s[2] / enough).min(1.0)] } else { [0.0; 3] }).collect() };
        // coarser and coarser; then back, where each place that knows too little asks the coarser one
        let mut all = vec![];
        while level.w > 1 || level.h > 1 {
            let (w, h) = (level.w.div_ceil(2), level.h.div_ceil(2));
            let mut s = vec![[0f32; 3]; w * h];
            for (i, v) in level.v.iter().enumerate() {
                let s = &mut s[i / level.w / 2 * w + i % level.w / 2];
                *s = [s[0] + v[2] * v[0], s[1] + v[2] * v[1], s[2] + v[2]];
            }
            let v = s.iter().map(|s| if s[2] > 0.0 { [s[0] / s[2], s[1] / s[2], s[2].min(1.0)] } else { [0.0; 3] }).collect();
            all.push(std::mem::replace(&mut level, Hues { w, h, v }));
        }
        while let Some(mut fine) = all.pop() {
            for i in 0..fine.v.len() {
                let (x, y) = (i % fine.w, i / fine.w);
                let from = level.at((x as f32 + 0.5) / fine.w as f32, (y as f32 + 0.5) / fine.h as f32);
                let v = &mut fine.v[i];
                let k = (1.0 - v[2]) * from[2];
                let sum = v[2] + k;
                if sum > 0.0 {
                    *v = [(v[2] * v[0] + k * from[0]) / sum, (v[2] * v[1] + k * from[1]) / sum, sum];
                }
            }
            level = fine;
        }
        level
    }
    /// x, y from 0 to 1
    fn at(&self, x: f32, y: f32) -> [f32; 3] {
        if self.v.is_empty() {
            return [0.0; 3];
        }
        let place = |x: f32, n: usize| {
            let x = (x * n as f32 - 0.5).clamp(0.0, (n - 1) as f32);
            (x as usize, (x as usize + 1).min(n - 1), x.fract())
        };
        let ((x0, x1, a), (y0, y1, b)) = (place(x, self.w), place(y, self.h));
        let v = |x: usize, y: usize| self.v[y * self.w + x];
        let (p, q, r, s) = (v(x0, y0), v(x1, y0), v(x0, y1), v(x1, y1));
        std::array::from_fn(|i| (p[i] * (1.0 - a) + q[i] * a) * (1.0 - b) + (r[i] * (1.0 - a) + s[i] * a) * b)
    }
}
/// The finished colour of pixel i
#[inline(always)]
fn colour(p: &Planes, pipe: &Pipe, i: usize, cam: [f32; 3]) -> [f32; 3] {
    let hue = if cam[0].max(cam[1]).max(cam[2]) > 0.9 { p.hues.at(((i % p.w) as f32 + 0.5) / p.w as f32, ((i / p.w) as f32 + 0.5) / p.h as f32) } else { [0.0; 3] };
    pipe.near(cam, hue)
}

/// Memory for one frame at a time; one per thread.
#[derive(Default)]
pub struct Bench {
    packed: Vec<u8>,
    pub raw: Vec<u16>,
    even: Vec<f32>,
    pub planes: Planes,
}
impl Bench {
    /// guide: the white balance the debayer works with. It finds edges better when the colours are
    /// about even. It is taken out again, so the picture's own can change afterwards.
    pub fn debayer(&mut self, clip: &Clip, frame: usize, kind: Debayer, guide: [f32; 3]) -> Result<(), String> {
        clip.raw(frame, &mut self.packed, &mut self.raw)?;
        let (w, h, black) = (clip.w, clip.h, clip.black());
        let one = 1.0 / (clip.white() - black);
        let p = &mut self.planes;
        if kind == Debayer::Half {
            (p.w, p.h) = (w / 2, h / 2);
            for c in &mut p.c {
                c.resize(p.w * p.h, 0.0);
            }
            let [r, g, b] = &mut p.c;
            let line = |y: usize| &self.raw[y * w..][..w];
            for y in 0..h / 2 {
                // Red lies up and left of the middle of the four, blue down and right: the neighbours
                // bring them there (9:3:3:1), or edges would get coloured seams.
                let (top, low) = (line(2 * y), line(2 * y + 1));
                let (red2, blue2) = (line((2 * y + 2).min(h - 2)), line((2 * y).max(1) - 1 + (y == 0) as usize));
                let at = y * w / 2;
                let (r, g, b) = (&mut r[at..][..w / 2], &mut g[at..][..w / 2], &mut b[at..][..w / 2]);
                let v = |sum: u32, n: f32| ((sum as f32 / n - black) * one).clamp(0.0, 1.0);
                for x in 0..w / 2 {
                    let (x0, x1, xb) = (2 * x, (2 * x + 2).min(w - 2), if x == 0 { 1 } else { 2 * x - 1 });
                    let u = |v: u16| v as u32;
                    r[x] = v(9 * u(top[x0]) + 3 * u(top[x1]) + 3 * u(red2[x0]) + u(red2[x1]), 16.0);
                    g[x] = v(u(top[x0 + 1]) + u(low[x0]), 2.0);
                    b[x] = v(9 * u(low[x0 + 1]) + 3 * u(low[xb]) + 3 * u(blue2[x0 + 1]) + u(blue2[xb]), 16.0);
                }
            }
            p.hues = Hues::of(p.w, p.h, &p.c);
            return Ok(());
        }
        (p.w, p.h) = (w, h);
        for c in &mut p.c {
            c.resize(w * h, 0.0);
        }
        let (most, least) = (guide.iter().fold(0f32, |a, &b| a.max(b)), guide.iter().fold(f32::MAX, |a, &b| a.min(b)));
        let up = guide.map(|g| g / most * 65535.0);
        self.even.resize(w * h, 0.0);
        for (y, (to, from)) in self.even.chunks_exact_mut(w).zip(self.raw.chunks_exact(w)).enumerate() {
            let (a, b) = if y % 2 == 0 { (up[0] * one, up[1] * one) } else { (up[1] * one, up[2] * one) };
            for (t, f) in to.chunks_exact_mut(2).zip(from.chunks_exact(2)) {
                t[0] = ((f[0] as f32 - black) * a).clamp(0.0, a / one);
                t[1] = ((f[1] as f32 - black) * b).clamp(0.0, b / one);
            }
        }
        let [r, g, b] = &mut p.c;
        // all four have w x h values
        let e = unsafe { rushes_debayer(kind as c_int, w as c_int, h as c_int, self.even.as_ptr(), r.as_mut_ptr(), g.as_mut_ptr(), b.as_mut_ptr(), (most / least) as c_double) };
        if e != 0 {
            return Err(format!("The debayer failed ({e})"));
        }
        for (c, up) in p.c.iter_mut().zip(up) {
            let down = 1.0 / up;
            c.iter_mut().for_each(|v| *v = (*v * down).max(0.0));
        }
        p.hues = Hues::of(w, h, &p.c);
        Ok(())
    }
}

/// White in 16 bits as ffmpeg's scaler counts it: 255 x 256. With 65535 everything gets 0.4 % too bright
/// (white 943 instead of 940 in 10 bits; tried with ffmpeg 9.0.2, for all RGB formats).
const WHITE_FFMPEG: f32 = 65280.0;
/// 16 bits per colour, for files
pub fn rgb16(p: &Planes, pipe: &Pipe, white: f32, out: &mut Vec<u8>) {
    out.resize(p.w * p.h * 6, 0);
    let [r, g, b] = &p.c;
    for (i, (o, ((&r, &g), &b))) in out.chunks_exact_mut(6).zip(r.iter().zip(g).zip(b)).enumerate() {
        for (o, v) in o.chunks_exact_mut(2).zip(colour(p, pipe, i, [r, g, b])) {
            o.copy_from_slice(&((v * white + 0.5) as u16).to_le_bytes());
        }
    }
}

/// 8 bits per colour and a byte for the canvas, for the screen. The same colours as in a file.
pub fn rgba8(p: &Planes, pipe: &Pipe) -> Vec<u8> {
    let mut out = vec![255; p.w * p.h * 4];
    let bands = if p.w * p.h > 300_000 { 8 } else { 1 };
    let rows = p.h.div_ceil(bands) * p.w;
    std::thread::scope(|s| {
        for (i, o) in out.chunks_mut(rows * 4).enumerate() {
            s.spawn(move || {
                let at = i * rows;
                let n = o.len() / 4;
                let [r, g, b] = &p.c;
                for (i, (o, ((&r, &g), &b))) in o.chunks_exact_mut(4).zip(r[at..at + n].iter().zip(&g[at..at + n]).zip(&b[at..at + n])).enumerate() {
                    let c = colour(p, pipe, at + i, [r, g, b]);
                    for k in 0..3 {
                        o[k] = (c[k] * 255.0 + 0.5) as u8;
                    }
                }
            });
        }
    });
    out
}
/// What is lost in each pixel, for the window: 1 = a colour was too bright for the camera, 2 = a colour is
/// at the top of the picture's range, 4 = black: nothing in the camera, or nothing left in the picture.
pub fn lost(p: &Planes, rgba: &[u8]) -> Vec<u8> {
    let [r, g, b] = &p.c;
    let cam = r.iter().zip(g).zip(b).map(|((&r, &g), &b)| r.max(g).max(b));
    cam.zip(rgba.chunks_exact(4))
        .map(|(top, o)| {
            let most = o[0].max(o[1]).max(o[2]);
            (top > 0.985) as u8 | ((most == 255) as u8) << 1 | ((top < 0.0005 || most == 0) as u8) << 2
        })
        .collect()
}
/// n x n into one
pub fn smaller(p: &Planes, n: usize) -> Planes {
    let (w, h) = (p.w / n, p.h / n);
    let c = std::array::from_fn(|c| {
        (0..w * h).map(|i| (0..n * n).map(|k| p.c[c][(i / w * n + k / n) * p.w + i % w * n + k % n]).sum::<f32>() / (n * n) as f32).collect()
    });
    Planes { w, h, c, hues: p.hues.clone() }
}

/// The light of a clip, guessed from five of its frames. The same clip always gives the same.
pub fn guess(clip: &Clip) -> (f32, f32) {
    let n = clip.frames.len();
    let samples: Vec<_> = std::thread::scope(|s| {
        let all: Vec<_> = (0..5)
            .map(|i| {
                s.spawn(move || {
                    let mut b = Bench::default();
                    if b.debayer(clip, n * (2 * i + 1) / 10, Debayer::Half, [1.0; 3]).is_err() {
                        return vec![];
                    }
                    let p = smaller(&b.planes, 8); // so that noise doesn't count
                    (0..p.w * p.h).map(|i| [p.c[0][i], p.c[1][i], p.c[2][i]]).collect()
                })
            })
            .collect();
        all.into_iter().flat_map(|t| t.join().unwrap_or_default()).collect()
    });
    color::guess_light(&samples)
}

pub type Picture = Result<Vec<u8>, String>;
/// Pictures `from..to` of the finished video in order, made by all processors. Dropping it stops the work.
pub struct Reel {
    lanes: Vec<Receiver<Picture>>,
    next: usize,
}
impl Reel {
    pub fn new(clip: Arc<Clip>, pipe: Pipe, guide: [f32; 3], kind: Debayer, from: usize, to: usize) -> Reel {
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let pipe = Arc::new(pipe);
        let lanes = (0..cores.min(16))
            .map(|lane| {
                let (tx, rx) = sync_channel(1);
                let (clip, pipe) = (clip.clone(), pipe.clone());
                std::thread::spawn(move || {
                    let mut b = Bench::default();
                    for i in (from + lane..to).step_by(cores.min(16)) {
                        let mut out = vec![];
                        let r = b.debayer(&clip, clip.timeline[i] as usize, kind, guide).map(|_| {
                            rgb16(&b.planes, &pipe, WHITE_FFMPEG, &mut out);
                            out
                        });
                        if tx.send(r).is_err() {
                            return;
                        }
                    }
                });
                rx
            })
            .collect();
        Reel { lanes, next: 0 }
    }
}
impl Iterator for Reel {
    type Item = Picture;
    fn next(&mut self) -> Option<Picture> {
        let lane = self.next % self.lanes.len();
        self.next += 1;
        self.lanes[lane].recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::Look;
    #[test]
    fn the_screen_shows_what_the_file_gets() {
        let n = 1000 * 560;
        let p = Planes { w: 1000, h: 560, c: std::array::from_fn(|c| (0..n).map(|i| ((i * (7 + 6 * c)) % 1009) as f32 / 1008.0).collect()), hues: Hues::default() };
        let pipe = Pipe::new(&Look { exposure: 0.4, contrast: 20.0, highlights: -50.0, shadows: 30.0, saturation: 15.0, ..Default::default() }).unwrap();
        let (a, mut b) = (rgba8(&p, &pipe), vec![]);
        rgb16(&p, &pipe, 65535.0, &mut b);
        for i in 0..n {
            for c in 0..3 {
                let v = u16::from_le_bytes([b[i * 6 + c * 2], b[i * 6 + c * 2 + 1]]) as f32 / 257.0;
                assert!((a[i * 4 + c] as f32 - v).abs() < 0.51, "{i} {c}");
            }
        }
    }
    /// A yellow lamp on one side and a white window on the other: each blown middle gets the colour around it.
    #[test]
    fn hues_come_from_nearby() {
        let (w, h) = (1000, 560);
        let c = std::array::from_fn(|c| {
            (0..w * h)
                .map(|i| {
                    let (x, y) = ((i % w) as f32, (i / w) as f32);
                    let (lamp, window) = ((x - 200.0).hypot(y - 280.0), (x - 800.0).hypot(y - 280.0));
                    let v = 1.6 * (-(lamp.min(window) / 130.0).powi(2)).exp() + 0.02;
                    (v * if lamp < window { [1.0, 1.0, 0.4][c] } else { [0.6, 1.0, 0.7][c] }).min(1.0f32)
                })
                .collect()
        });
        let hues = Hues::of(w, h, &c);
        for (x, want) in [(0.2, [1.0f32, 0.4f32]), (0.8, [0.6, 0.7])] {
            let got = hues.at(x, 0.5);
            assert!((got[0] - want[0].ln()).abs() < 0.03 && (got[1] - want[1].ln()).abs() < 0.03 && got[2] > 0.95, "{x}: {got:?}");
        }
        let dark = std::array::from_fn(|_| (0..w * h).map(|i| if i == 5000 { 1.0 } else { 0.1 }).collect());
        assert_eq!(Hues::of(w, h, &dark).at(0.5, 0.5)[2], 0.0); // nothing bright to learn from
    }
    #[test]
    fn what_is_lost() {
        // blown in the camera, only in the picture, neither, black
        let p = Planes { w: 4, h: 1, c: [vec![0.5, 0.5, 0.1, 0.0], vec![1.0, 0.6, 0.1, 0.0], vec![0.5, 0.5, 0.1, 0.0]], hues: Hues::default() };
        let l = Look { exposure: 2.0, ..Default::default() };
        assert_eq!(lost(&p, &rgba8(&p, &Pipe::new(&l).unwrap())), [3, 2, 0, 4]);
        assert_eq!(lost(&p, &rgba8(&p, &Pipe::flat(&l, color::Log::LogC3))), [1, 0, 0, 4]);
    }
    #[test]
    fn smaller_is_the_mean() {
        let p = Planes { w: 4, h: 2, c: std::array::from_fn(|_| (0..8).map(|v| v as f32).collect()), hues: Hues::default() };
        assert_eq!(smaller(&p, 2).c[1], [2.5, 4.5]);
    }
}
