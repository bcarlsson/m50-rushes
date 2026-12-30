//! Clips as the camera writes them: RAWnnnA.MMR, B, ... read as one stream.
//! A piece of the stream is a head of 512 bytes and what belongs to it; the
//! format is described in m50-raw-video, docs/CLIP_FORMAT.md.
use std::fs::File;
use std::os::raw::c_int;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

const HEAD: u64 = 512;
const FRAME: u32 = 0x3157_5243; // "CRW1"
const SOUND: u32 = 0x3144_4E53; // "SND1"
pub const RATE: u32 = 48000;

extern "C" {
    fn craw_unpack(plane: *const *const u8, size: *const u32, w: c_int, h: c_int, bits: c_int, cfa: c_int, out: *mut u16) -> c_int;
}

struct Part {
    file: File,
    start: u64,
    size: u64,
}
pub struct Frame {
    at: u64,
    total: u32,
    pub number: u32,
    plane: [(u32, u32); 4],
    us: u32,
    state: [u32; 12],
}
struct Piece {
    at: u64,
    size: u32,
    before: u32,
    us: i32,
}
pub struct Clip {
    pub path: PathBuf,
    parts: Vec<Part>,
    pub w: usize,
    pub h: usize,
    pub bits: u32,
    /// frames per second: num / den
    pub num: u32,
    pub den: u32,
    pub frames: Vec<Frame>,
    sound: Vec<Piece>,
    /// for each picture of the finished video, the frame that is shown: the one before, where one was lost
    pub timeline: Vec<u32>,
    /// what is wrong with the file, if anything
    pub note: Option<String>,
}
/// What was set in the camera, if the clip says so.
#[derive(Clone, Copy, serde::Serialize)]
pub struct Shot {
    pub iso: f64,
    pub shutter: f64,
    pub fstop: f64,
}

fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap())
}

/// RAW057A.MMR: "RAW057" and its files in order, whichever of them was given. Other names stand alone.
pub fn files_of(path: &Path) -> Vec<PathBuf> {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let b = name.as_bytes();
    let stem_ok = b.len() == 11 && name.is_ascii() && name[..3].eq_ignore_ascii_case("RAW") && b[3..6].iter().all(u8::is_ascii_digit);
    if !stem_ok || !(b'A'..=b'E').contains(&b[6].to_ascii_uppercase()) {
        return vec![path.to_path_buf()];
    }
    let all: Vec<PathBuf> = ('A'..='E').map(|c| path.with_file_name(format!("{}{}{}", &name[..6], c, &name[7..]))).take_while(|p| p.is_file()).collect();
    if all.is_empty() { vec![path.to_path_buf()] } else { all }
}

impl Clip {
    pub fn open(path: &Path) -> Result<Clip, String> {
        let files = files_of(path);
        let mut parts = vec![];
        let mut start = 0;
        for p in &files {
            let file = File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
            let size = file.metadata().map_err(|e| e.to_string())?.len();
            parts.push(Part { file, start, size });
            start += size;
        }
        let end = start;
        let mut c = Clip { path: files[0].clone(), parts, w: 0, h: 0, bits: 0, num: 25, den: 1, frames: vec![], sound: vec![], timeline: vec![], note: None };
        let (mut at, mut b) = (0, [0u8; HEAD as usize]);
        while at < end {
            if at + HEAD > end || c.read(at, &mut b).is_err() {
                c.note = Some("The end of the clip is missing".into());
                break;
            }
            let (magic, total) = (word(&b, 0), word(&b, 1));
            if (magic != FRAME && magic != SOUND) || (total as u64) < HEAD || total > 64_000_000 {
                if at == 0 {
                    return Err("This isn't a RAW clip from the camera".into());
                }
                c.note = Some(format!("The clip is damaged after {} frames", c.frames.len()));
                break;
            }
            if at + total as u64 > end {
                c.note = Some("The end of the clip is missing".into());
                break;
            }
            let ok = if magic == FRAME { c.frame(&b, at) } else { c.piece(&b, at) };
            if !ok {
                c.note = Some(format!("The clip is damaged after {} frames", c.frames.len()));
                break;
            }
            at += total as u64;
        }
        if c.frames.is_empty() {
            return Err("There is no picture in this clip".into());
        }
        let first = c.frames[0].number;
        for (i, f) in c.frames.iter().enumerate() {
            let last = i.saturating_sub(1) as u32;
            c.timeline.resize((f.number - first) as usize, last);
            c.timeline.push(i as u32);
        }
        Ok(c)
    }

    fn frame(&mut self, b: &[u8], at: u64) -> bool {
        let (total, number, w, h, bits) = (word(b, 1), word(b, 2), word(b, 4), word(b, 5), word(b, 6));
        let (rate, per) = (word(b, 16 + 64), word(b, 17 + 64));
        let (num, den) = if rate == 0 { (25, 1) } else { (rate, per) };
        if w == 0 || h == 0 || w > 4096 || h > 4096 || w % 8 != 0 || h % 2 != 0 || (bits != 10 && bits != 12) || num > 120_000 || den == 0 || den > 1001 {
            return false;
        }
        if self.frames.is_empty() {
            (self.w, self.h, self.bits, self.num, self.den) = (w as usize, h as usize, bits, num, den);
        } else {
            let before = self.frames.last().unwrap().number;
            // a gap of more than a minute isn't a gap
            if (w as usize, h as usize, bits, num, den) != (self.w, self.h, self.bits, self.num, self.den) || number <= before || number - before > 3600 {
                return false;
            }
        }
        let plane: [(u32, u32); 4] = std::array::from_fn(|i| (word(b, 7 + i), word(b, 11 + i)));
        if plane.iter().any(|&(a, s)| (a as u64) < HEAD || a >= total || s > total - a) {
            return false;
        }
        self.frames.push(Frame { at, total, number, plane, us: word(b, 15), state: std::array::from_fn(|i| word(b, 19 + 64 + i)) });
        true
    }

    fn piece(&mut self, b: &[u8], at: u64) -> bool {
        let (total, before, size) = (word(b, 1), word(b, 3), word(b, 4));
        if word(b, 5) != RATE || word(b, 6) != 2 || word(b, 7) != 16 || size > total - HEAD as u32 || size % 4 != 0 || before % 4 != 0 || before as u64 + size as u64 > 1 << 30 {
            return false;
        }
        self.sound.push(Piece { at: at + HEAD, size, before, us: word(b, 8) as i32 });
        true
    }

    /// Across the end of a file: the camera changes files in the middle of a frame.
    fn read(&self, mut at: u64, mut to: &mut [u8]) -> std::io::Result<()> {
        for p in &self.parts {
            if to.is_empty() {
                break;
            }
            if at < p.start + p.size {
                let n = to.len().min((p.start + p.size - at) as usize);
                let (now, rest) = to.split_at_mut(n);
                p.file.read_exact_at(now, at - p.start)?;
                to = rest;
                at += n as u64;
            }
        }
        if to.is_empty() { Ok(()) } else { Err(std::io::ErrorKind::UnexpectedEof.into()) }
    }

    /// The values of a frame, w x h, RGGB.
    pub fn raw(&self, frame: usize, packed: &mut Vec<u8>, out: &mut Vec<u16>) -> Result<(), String> {
        let f = &self.frames[frame];
        packed.resize(f.total as usize, 0);
        out.resize(self.w * self.h, 0);
        self.read(f.at, packed).map_err(|e| e.to_string())?;
        let plane = f.plane.map(|(a, _)| packed[a as usize..].as_ptr());
        let size = f.plane.map(|(_, s)| s);
        // each plane lies inside `packed` (checked in frame()), and out has w x h values
        match unsafe { craw_unpack(plane.as_ptr(), size.as_ptr(), self.w as c_int, self.h as c_int, self.bits as c_int, 0, out.as_mut_ptr()) } {
            0 => Ok(()),
            e => Err(format!("Frame {} can't be unpacked ({e})", f.number)),
        }
    }

    /// Knows the clip again when it has moved: from its first head, which holds samples of the picture, and its length.
    pub fn key(&self) -> String {
        let mut b = [0u8; HEAD as usize];
        let _ = self.read(self.frames[0].at, &mut b);
        let all = b.iter().copied().chain((self.frames.len() as u64).to_le_bytes());
        format!("{:016x}", all.fold(0xcbf2_9ce4_8422_2325u64, |h, v| (h ^ v as u64).wrapping_mul(0x100_0000_01b3)))
    }
    /// The camera's compressed size, as a part of the size without compression.
    pub fn packed_part(&self) -> f64 {
        let size: u64 = self.frames.iter().flat_map(|f| f.plane).map(|(_, s)| s as u64).sum();
        size as f64 / (self.frames.len() * self.w * self.h * self.bits as usize / 8) as f64
    }
    /// The sound that belongs to pictures from..end.
    pub fn sound_of(&self, from: usize, end: usize) -> Result<Vec<u8>, String> {
        let pcm = self.sound()?;
        let at = |n: usize| ((n as u64 * RATE as u64 * self.den as u64 / self.num as u64) as usize * 4).min(pcm.len());
        Ok(pcm[at(from)..at(end)].to_vec())
    }
    pub fn fps(&self) -> f64 {
        self.num as f64 / self.den as f64
    }
    pub fn lost(&self) -> usize {
        self.timeline.len() - self.frames.len()
    }
    pub fn has_sound(&self) -> bool {
        !self.sound.is_empty()
    }
    pub fn black(&self) -> f32 {
        if self.bits == 10 { 128.0 } else { 512.0 }
    }
    /// Where the highlights end (m50-raw-video, docs/CLIP_FORMAT.md).
    pub fn white(&self) -> f32 {
        if self.bits == 10 { 940.0 } else { 3760.0 }
    }
    pub fn shot(&self) -> Option<Shot> {
        let s = &self.frames[0].state;
        let stops = |v: u32| (v as u16 as i16) as f64 / 768.0;
        (s[7] != 0).then(|| Shot { iso: 100.0 * 2f64.powf(stops(s[7]) - 5.0), shutter: 2f64.powf(-stops(s[5])), fstop: 2f64.powf(stops(s[6]) / 2.0) })
    }

    /// The sound from the first picture to the end of the last, 16 bits, stereo; what was lost is silent.
    /// The rule is craw_clip's: a piece's time is when it was complete, a frame's about 20 ms after its last line.
    pub fn sound(&self) -> Result<Vec<u8>, String> {
        let frame_us = 1e6 * self.den as f64 / self.num as f64;
        let bytes = self.timeline.len() as f64 * frame_us * RATE as f64 / 1e6;
        let mut out = vec![0u8; bytes as usize * 4];
        let Some(first) = self.sound.first() else { return Ok(out) };
        // when frame number 1 was there: from the frame that came with the least delay
        let one = self.frames.iter().map(|f| f.us as f64 - (f.number as f64 - 1.0) * frame_us).fold(f64::MAX, f64::min);
        let from = one + (self.frames[0].number as f64 - 2.0) * frame_us;
        let began = first.us as f64 - (first.before + first.size) as f64 / (RATE as f64 * 4.0 / 1e6);
        let skip = ((from - began) * RATE as f64 / 1e6) as i64 * 4;
        for p in &self.sound {
            let mut data = vec![0u8; p.size as usize];
            self.read(p.at, &mut data).map_err(|e| e.to_string())?;
            let at = p.before as i64 - skip;
            let (a, b) = (at.clamp(0, out.len() as i64), (at + p.size as i64).clamp(0, out.len() as i64));
            if a < b {
                out[a as usize..b as usize].copy_from_slice(&data[(a - at) as usize..(b - at) as usize]);
            }
        }
        Ok(out)
    }
}

pub fn wav(pcm: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(44 + pcm.len());
    v.extend(b"RIFF");
    v.extend((pcm.len() as u32 + 36).to_le_bytes());
    v.extend(b"WAVEfmt ");
    for n in [16, 2 << 16 | 1, RATE, RATE * 4, 16 << 16 | 4] {
        v.extend((n as u32).to_le_bytes());
    }
    v.extend(b"data");
    v.extend((pcm.len() as u32).to_le_bytes());
    v.extend(pcm);
    v
}
