//! CinemaDNG: a folder with one DNG for each picture and the sound as a WAV file beside them.
//! The RAW values go in unchanged. White balance goes with them as a starting point; the other
//! adjustments don't.
use crate::clip::{self, Clip};
use crate::color::{self, CAM_XYZ};
use crate::export::{free_folder, Gone, Job};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;

/// Lossless JPEG as Adobe writes it into DNGs: two values next to each other are a pixel of two
/// colours, each predicted by the one before it in its row.
fn jpeg(raw: &[u16], w: usize, bits: u32, diffs: &mut Vec<i32>) -> Vec<u8> {
    let h = raw.len() / w;
    diffs.clear();
    diffs.reserve(raw.len());
    let mut count = [0u32; 18];
    count[17] = 1; // so that no code is all ones
    let size = |d: i32| 32 - d.unsigned_abs().leading_zeros();
    let mut above = [1 << (bits - 1); 2];
    for line in raw.chunks_exact(w) {
        let mut before = above;
        above = [line[0] as i32, line[1] as i32];
        for p in line.chunks_exact(2) {
            for k in 0..2 {
                let d = p[k] as i32 - before[k];
                before[k] = p[k] as i32;
                count[size(d) as usize] += 2; // twice, so that the reserved one is the rarest
                diffs.push(d);
            }
        }
    }
    // Huffman: join the two rarest until one is left. 14 symbols at most, so no code gets longer than 16.
    let mut length = [0usize; 18];
    let mut groups: Vec<(u32, u32)> = (0..18).filter(|&i| count[i] > 0).map(|i| (count[i], 1 << i)).collect();
    while groups.len() > 1 {
        // the reserved one is rarest, so it ends up among the longest
        groups.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let (a, b) = (groups.pop().unwrap(), groups.pop().unwrap());
        let both = a.1 | b.1;
        (0..18).filter(|i| both >> i & 1 == 1).for_each(|i| length[i] += 1);
        groups.push((a.0 + b.0, both));
    }
    let mut order: Vec<usize> = (0..18).filter(|&i| length[i] > 0).collect();
    order.sort_by_key(|&i| (length[i], i)); // the reserved one, 17, is last of the longest
    let mut code = [(0u32, 0u32); 18];
    let (mut next, mut long) = (0u32, 0);
    let mut per = [0u8; 16];
    for &i in &order {
        next <<= length[i] - long;
        long = length[i];
        code[i] = (next, long as u32);
        next += 1;
        if i != 17 {
            per[long - 1] += 1;
        }
    }
    let symbols: Vec<u8> = order.iter().filter(|&&i| i != 17).map(|&i| i as u8).collect();

    let mut o = Vec::with_capacity(raw.len());
    o.extend([0xFF, 0xD8, 0xFF, 0xC4]);
    o.extend((19 + symbols.len() as u16).to_be_bytes());
    o.push(0);
    o.extend(per);
    o.extend(&symbols);
    o.extend([0xFF, 0xC3, 0, 14, bits as u8]);
    o.extend((h as u16).to_be_bytes());
    o.extend((w as u16 / 2).to_be_bytes());
    o.extend([2, 0, 0x11, 0, 1, 0x11, 0]);
    o.extend([0xFF, 0xDA, 0, 10, 2, 0, 0, 1, 0, 1, 0, 0]);
    let (mut held, mut have) = (0u64, 0u32);
    let mut put = |v: u32, n: u32, o: &mut Vec<u8>| {
        held = held << n | v as u64;
        have += n;
        while have >= 8 {
            have -= 8;
            let b = (held >> have) as u8;
            o.push(b);
            if b == 0xFF {
                o.push(0);
            }
        }
    };
    for &d in diffs.iter() {
        let n = size(d);
        let (c, l) = code[n as usize];
        let extra = if d < 0 { (d - 1) as u32 & ((1 << n) - 1) } else { d as u32 };
        put(c << n | extra, l + n, &mut o);
    }
    put(0x7F, 7, &mut o); // fills the last byte; what is left over is dropped
    o.extend([0xFF, 0xD9]);
    o
}
/// Not compressed: the values one after the other, highest bit first.
fn packed(raw: &[u16], bits: u32) -> Vec<u8> {
    let mut o = Vec::with_capacity(raw.len() * bits as usize / 8 + 1);
    let (mut held, mut have) = (0u64, 0u32);
    for &v in raw {
        held = held << bits | v as u64;
        have += bits;
        while have >= 8 {
            have -= 8;
            o.push((held >> have) as u8);
        }
    }
    o
}

/// The entries of a TIFF directory
#[derive(Default)]
struct Tags(Vec<(u16, u16, u32, Vec<u8>)>);
impl Tags {
    fn put(&mut self, tag: u16, kind: u16, n: usize, data: Vec<u8>) {
        self.0.push((tag, kind, n as u32, data));
    }
    fn bytes(&mut self, tag: u16, v: &[u8]) {
        self.put(tag, 1, v.len(), v.to_vec());
    }
    fn text(&mut self, tag: u16, v: &str) {
        self.put(tag, 2, v.len() + 1, [v.as_bytes(), &[0]].concat());
    }
    fn short(&mut self, tag: u16, v: &[u16]) {
        self.put(tag, 3, v.len(), v.iter().flat_map(|v| v.to_le_bytes()).collect());
    }
    fn long(&mut self, tag: u16, v: u32) {
        self.put(tag, 4, 1, v.to_le_bytes().to_vec());
    }
    /// signed ones have another type
    fn ratio(&mut self, tag: u16, signed: bool, v: &[(i32, i32)]) {
        self.put(tag, if signed { 10 } else { 5 }, v.len(), v.iter().flat_map(|v| [v.0.to_le_bytes(), v.1.to_le_bytes()].concat()).collect());
    }
    /// The directory as it stands at this place in the file, with the long values after it.
    fn write(mut self, at: usize) -> Vec<u8> {
        self.0.sort_by_key(|t| t.0);
        let mut far = at + 2 + self.0.len() * 12 + 4;
        let mut o = (self.0.len() as u16).to_le_bytes().to_vec();
        let mut more = vec![];
        for (tag, kind, n, mut data) in self.0 {
            o.extend(tag.to_le_bytes());
            o.extend(kind.to_le_bytes());
            o.extend(n.to_le_bytes());
            if data.len() <= 4 {
                data.resize(4, 0);
                o.extend(data);
            } else {
                data.resize(data.len().next_multiple_of(2), 0);
                o.extend((far as u32).to_le_bytes());
                far += data.len();
                more.extend(data);
            }
        }
        o.extend([0; 4]);
        o.extend(more);
        o
    }
}

/// Hours, minutes, seconds, pictures, from the start of the clip
fn time_code(n: usize, fps: usize) -> [u8; 8] {
    let bcd = |v: usize| (v / 10 << 4 | v % 10) as u8;
    let s = n / fps;
    [bcd(n % fps), bcd(s % 60), bcd(s / 60 % 60), bcd(s / 3600 % 24), 0, 0, 0, 0]
}

fn file(clip: &Clip, name: &str, n: usize, neutral: [f32; 3], data: &[u8], compressed: bool) -> Vec<u8> {
    let ratio = |v: f64, d: i32| ((v * d as f64).round() as i32, d);
    let mut t = Tags::default();
    t.long(254, 0);
    t.long(256, clip.w as u32);
    t.long(257, clip.h as u32);
    t.short(258, &[clip.bits as u16]);
    t.short(259, &[if compressed { 7 } else { 1 }]);
    t.short(262, &[32803]);
    t.text(271, "Canon");
    t.text(272, "Canon EOS M50");
    t.long(273, 0); // where the picture starts; below
    t.short(274, &[1]);
    t.short(277, &[1]);
    t.long(278, clip.h as u32);
    t.long(279, data.len() as u32);
    t.short(284, &[1]);
    t.text(305, concat!("M50 Rushes ", env!("CARGO_PKG_VERSION")));
    t.short(33421, &[2, 2]);
    t.bytes(33422, &[0, 1, 1, 2]);
    // exposure: in the usual place (Exif), and beside it for programs that only look here
    let mut exif = Tags::default();
    if let Some(s) = clip.shot() {
        for t in [&mut t, &mut exif] {
            t.ratio(33434, false, &[(1000, (1000.0 / s.shutter).round() as i32)]);
            t.ratio(33437, false, &[ratio(s.fstop, 100)]);
            t.short(34855, &[s.iso.round().min(65535.0) as u16]);
        }
        t.long(34665, 0);
    }
    t.bytes(50706, &[1, 4, 0, 0]);
    t.bytes(50707, &[1, 1, 0, 0]);
    t.text(50708, "Canon EOS M50");
    t.bytes(50710, &[0, 1, 2]);
    t.short(50711, &[1]);
    t.short(50714, &[clip.black() as u16]);
    t.short(50717, &[clip.white() as u16]);
    t.ratio(50721, true, &CAM_XYZ.iter().flatten().map(|&v| ratio(v, 10000)).collect::<Vec<_>>());
    t.ratio(50728, false, &neutral.map(|v| ratio(v as f64, 1_000_000)));
    t.ratio(50730, true, &[(0, 1)]);
    t.short(50778, &[21]); // the matrix is for daylight
    t.put(51043, 1, 8, time_code(n, (clip.fps()).round() as usize).to_vec());
    t.ratio(51044, true, &[(clip.num as i32, clip.den as i32)]);
    t.text(51081, name);
    let count = t.0.len();
    let mut o = b"II\x2A\0\x08\0\0\0".to_vec();
    o.extend(t.write(8));
    let point = |o: &mut Vec<u8>, tag: u16| {
        let at = (o.len() as u32).to_le_bytes();
        for p in (0..count).map(|e| 10 + e * 12) {
            if o[p..p + 2] == tag.to_le_bytes() {
                o[p + 8..p + 12].copy_from_slice(&at);
            }
        }
    };
    if !exif.0.is_empty() {
        point(&mut o, 34665);
        let at = o.len();
        o.extend(exif.write(at));
    }
    o.resize(o.len().next_multiple_of(16), 0);
    point(&mut o, 273);
    o.extend(data);
    o
}

/// The WAV file with a chunk that says at which time it starts: 0, as the pictures.
fn wav(pcm: &[u8], name: &str) -> Vec<u8> {
    let plain = clip::wav(pcm);
    let mut b = vec![0u8; 602];
    let name = &name.as_bytes()[..name.len().min(200)];
    b[..name.len()].copy_from_slice(name); // what it is
    b[256..266].copy_from_slice(b"M50 Rushes"); // who made it
    b[320..338].copy_from_slice(b"2000-01-0100:00:00"); // the camera's clock isn't set; 8 bytes of time in samples follow: 0
    b[346] = 1; // version
    let mut o = plain[..12].to_vec();
    o.extend(b"bext");
    o.extend((b.len() as u32).to_le_bytes());
    o.extend(b);
    o.extend(&plain[12..]);
    let size = (o.len() - 8) as u32;
    o[4..8].copy_from_slice(&size.to_le_bytes());
    o
}

/// About how many bytes a clip takes.
pub fn estimate(clip: &Clip, pictures: usize, compressed: bool) -> u64 {
    let whole = (clip.w * clip.h * clip.bits as usize / 8 * pictures) as f64;
    let sound = pictures as f64 / clip.fps() * clip::RATE as f64 * 4.0;
    (whole * if compressed { clip.packed_part() * 1.2 } else { 1.0 } + sound) as u64
}

/// `to`: the folder; another name is taken if it is there already.
pub fn export(clip: &Clip, job: &Job, to: &Path, stop: &AtomicBool, say: &dyn Fn(usize, usize)) -> Result<PathBuf, String> {
    let (from, end) = job.range.unwrap_or((0, clip.timeline.len()));
    let end = end.min(clip.timeline.len());
    if from >= end {
        return Err("There is nothing to export".into());
    }
    let dir = to.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (need, free) = (estimate(clip, end - from, job.compressed), free_space(dir));
    if free < need + 500_000_000 {
        return Err(format!("This needs about {:.1} GB, and {:.1} GB are free", need as f64 / 1e9, free as f64 / 1e9));
    }
    let name = to.file_name().unwrap_or_default().to_string_lossy().into_owned();
    static N: AtomicUsize = AtomicUsize::new(0);
    let part = dir.join(format!(".m50-rushes-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    let _temp = Gone::new(vec![part.clone()]);
    (|| {
        let neutral = color::gains(job.look.kelvin, job.look.tint).map(|g| 1.0 / g);
        let top = neutral.iter().fold(0f32, |a, &b| a.max(b));
        let neutral = neutral.map(|v| v / top);
        let next = AtomicUsize::new(from);
        let failed = AtomicBool::new(false);
        let (tx, rx) = channel::<Result<(), String>>();
        std::thread::scope(|s| {
            for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()).min(16) {
                let (tx, next, failed, part, name) = (tx.clone(), &next, &failed, &part, &name);
                s.spawn(move || {
                    let (mut buf, mut raw, mut diffs) = (vec![], vec![], vec![]);
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= end || failed.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                            return;
                        }
                        let done = clip.raw(clip.timeline[i] as usize, &mut buf, &mut raw).and_then(|_| {
                            let data = if job.compressed { jpeg(&raw, clip.w, clip.bits, &mut diffs) } else { packed(&raw, clip.bits) };
                            let f = part.join(format!("{name}_{:06}.dng", i - from + 1));
                            std::fs::write(f, file(clip, name, i - from, neutral, &data, job.compressed)).map_err(|e| e.to_string())
                        });
                        failed.fetch_or(done.is_err(), Ordering::Relaxed);
                        let _ = tx.send(done);
                    }
                });
            }
            drop(tx);
            let mut n = 0;
            for r in rx {
                r?;
                n += 1;
                say(n, end - from);
            }
            if n < end - from { Err("Stopped".to_string()) } else { Ok(()) }
        })?;
        if clip.has_sound() {
            std::fs::write(part.join(format!("{name}.wav")), wav(&clip.sound_of(from, end)?, &name)).map_err(|e| e.to_string())?;
        }
        let to = free_folder(to)?;
        std::fs::rename(&part, &to).map_err(|e| e.to_string())?; // onto an empty folder
        Ok(to)
    })()
}

/// Bytes free where this folder is, or its nearest parent that exists.
pub fn free_space(dir: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    let Some(p) = dir.ancestors().find(|p| p.is_dir()) else { return 0 };
    let Ok(p) = std::ffi::CString::new(p.as_os_str().as_bytes()) else { return 0 };
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(p.as_ptr(), &mut s) } != 0 {
        return 0;
    }
    s.f_bavail as u64 * s.f_frsize as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bits_in_order() {
        assert_eq!(packed(&[0xABC, 0x123], 12), [0xAB, 0xC1, 0x23]);
        assert_eq!(packed(&[0x3FF, 0, 0x3FF, 0], 10), [0xFF, 0xC0, 0x0F, 0xFC, 0]);
    }
    #[test]
    fn times() {
        assert_eq!(time_code(25 * 3661 + 24, 25)[..4], [0x24, 0x01, 0x01, 0x01]);
    }
    #[test]
    fn a_flat_picture_too() {
        // one symbol only: the code must still be usable
        let j = jpeg(&vec![2048; 64], 8, 12, &mut vec![]);
        assert_eq!((&j[..2], &j[j.len() - 2..]), (&[0xFF, 0xD8][..], &[0xFF, 0xD9][..]));
        assert_eq!(j[6 + 1..6 + 17].iter().map(|&n| n as usize).sum::<usize>(), 1);
    }
}
