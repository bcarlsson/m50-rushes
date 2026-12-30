//! Colour tables: .cube files of one's own. A table only
//! gives the right colours if the picture comes in the form it was made for; see `Made`.
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// What a .cube file expects.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Made {
    /// a finished picture (Rec. 709), as most "looks" do
    #[default]
    Rec709,
    /// ARRI LogC3 (EI 800) in ARRI Wide Gamut 3
    LogC3,
    /// Sony S-Log3 in S-Gamut3.Cine
    SLog3,
}

pub struct Lut {
    n: usize,
    low: [f32; 3],
    span: [f32; 3],
    v: Vec<[f32; 3]>,
}
impl Lut {
    /// Between the grid's points, by the four corners of the tetrahedron the colour lies in.
    #[inline(always)]
    pub fn at(&self, c: [f32; 3]) -> [f32; 3] {
        let n = self.n;
        let mut i = [0usize; 3];
        let mut f = [0f32; 3];
        for k in 0..3 {
            let x = ((c[k] - self.low[k]) * self.span[k]).clamp(0.0, (n - 1) as f32);
            i[k] = (x as usize).min(n - 2);
            f[k] = x - i[k] as f32;
        }
        let step = [1, n, n * n];
        let base = i[0] + n * (i[1] + n * i[2]);
        // from the corner nearest black to the one nearest white, along the largest part first
        let (a, b, d) = match (f[0] >= f[1], f[1] >= f[2], f[0] >= f[2]) {
            (true, true, _) => (0, 1, 2),
            (true, false, true) => (0, 2, 1),
            (true, false, false) => (2, 0, 1),
            (false, true, true) => (1, 0, 2),
            (false, true, false) => (1, 2, 0),
            (false, false, _) => (2, 1, 0),
        };
        let p0 = &self.v[base];
        let p1 = &self.v[base + step[a]];
        let p2 = &self.v[base + step[a] + step[b]];
        let p3 = &self.v[base + step[0] + step[1] + step[2]];
        std::array::from_fn(|k| p0[k] + f[a] * (p1[k] - p0[k]) + f[b] * (p2[k] - p1[k]) + f[d] * (p3[k] - p2[k]))
    }
}

fn cube(text: &str) -> Result<Lut, String> {
    let (mut n, mut low, mut high, mut v) = (0usize, [0f32; 3], [1f32; 3], vec![]);
    for line in text.lines() {
        let line = line.split('#').next().unwrap().trim();
        let w: Vec<&str> = line.split_whitespace().collect();
        let Some(&first) = w.first() else { continue };
        let three = |w: &[&str]| -> Option<[f32; 3]> {
            let mut o = [0f32; 3];
            for (o, w) in o.iter_mut().zip([w.first()?, w.get(1)?, w.get(2)?]) {
                *o = w.parse().ok().filter(|v: &f32| v.is_finite())?;
            }
            Some(o)
        };
        match first {
            "TITLE" => {}
            "LUT_3D_SIZE" => n = w.get(1).and_then(|s| s.parse().ok()).filter(|n| (2..=129).contains(n)).ok_or("its size makes no sense")?,
            "LUT_1D_SIZE" => return Err("it has a one-dimensional table; only plain 3D LUTs work".into()),
            "DOMAIN_MIN" => low = three(&w[1..]).ok_or("it is damaged")?,
            "DOMAIN_MAX" => high = three(&w[1..]).ok_or("it is damaged")?,
            "LUT_3D_INPUT_RANGE" => {
                let two = |i: usize| w.get(i).and_then(|s| s.parse::<f32>().ok()).ok_or("it is damaged");
                (low, high) = ([two(1)?; 3], [two(2)?; 3]);
            }
            _ if first.starts_with(|c: char| c.is_ascii_alphabetic()) => {}
            _ => v.push(three(&w).ok_or("it is damaged")?),
        }
    }
    if n == 0 || v.len() != n * n * n {
        return Err("it isn't a whole 3D LUT".into());
    }
    if (0..3).any(|k| high[k] <= low[k]) {
        return Err("its range makes no sense".into());
    }
    Ok(Lut { n, low, span: std::array::from_fn(|k| (n - 1) as f32 / (high[k] - low[k])), v })
}

/// A .cube file; read again when it has changed.
pub fn file(path: &str) -> Result<Arc<Lut>, String> {
    type Seen = (Option<std::time::SystemTime>, Arc<Lut>);
    static KEPT: OnceLock<Mutex<HashMap<String, Seen>>> = OnceLock::new();
    let name = path.rsplit('/').next().unwrap_or(path);
    let when = std::fs::metadata(path).map_err(|_| format!("The LUT {name} isn't there any more"))?.modified().ok();
    let mut kept = KEPT.get_or_init(Default::default).lock().unwrap();
    if let Some((w, l)) = kept.get(path) {
        if *w == when {
            return Ok(l.clone());
        }
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
    let l = Arc::new(cube(&String::from_utf8_lossy(&bytes)).map_err(|e| format!("The LUT {name} can't be used: {e}"))?);
    kept.insert(path.into(), (when, l.clone()));
    Ok(l)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_table_that_changes_nothing() {
        let mut t = "TITLE \"x\"\n# note\nLUT_3D_SIZE 5\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n".to_string();
        for i in 0..125 {
            t += &format!("{} {} {}\n", (i % 5) as f32 / 4.0, (i / 5 % 5) as f32 / 4.0, (i / 25) as f32 / 4.0);
        }
        let l = cube(&t).unwrap();
        for c in [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0], [0.1, 0.5, 0.9], [0.9, 0.5, 0.1], [0.5, 0.9, 0.1], [0.3, 0.2, 0.7], [0.6, 0.1, 0.4], [0.2, 0.8, 0.5]] {
            let o = l.at(c);
            assert!((0..3).all(|k| (o[k] - c[k]).abs() < 1e-5), "{c:?} {o:?}");
        }
        assert_eq!(l.at([2.0, -1.0, 0.5]), [1.0, 0.0, 0.5]);
        assert!(cube(&t[..t.len() - 20]).is_err() && cube("LUT_1D_SIZE 4").is_err() && cube("hello").is_err());
    }
}
