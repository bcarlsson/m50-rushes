//! Finished files. ffmpeg does the encoding, as its own process.
use crate::clip::{self, Clip};
use crate::color::{Log, Look, Pipe};
use crate::develop::{Debayer, Reel};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    /// 8 bits, plays everywhere
    H264,
    /// 10 bits, smaller
    H265,
    /// for editing
    Prores,
    /// CinemaDNG and WAV: undeveloped, for grading elsewhere (dng.rs)
    Dng,
}
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Size {
    /// 1920 wide; Full HD clips are cut to 16:9, 4K clips keep their wide shape
    Hd,
    /// every pixel
    Full,
}
/// How much work the MP4 encoder does: slower makes smaller files of the same quality.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Speed {
    Fast,
    Medium,
    Slow,
}
/// The kinds of ProRes. Each has its own bitrate; all have 10 bits. (12-bit pictures were tried for 4444, on the
/// graphics card's encoder: no nearer to the original, the camera's noise is larger than a step.)
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Lt,
    #[serde(rename = "422")]
    Normal,
    Hq,
    /// full resolution for the colours too
    #[serde(rename = "4444")]
    Full,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub look: Look,
    pub debayer: Debayer,
    pub format: Format,
    pub size: Size,
    /// first and last picture + 1; None = the whole clip
    pub range: Option<(usize, usize)>,
    /// MP4: 0 small, 1 good, 2 high, 3 very high; the bitrate follows from the picture
    pub quality: usize,
    /// MP4: megabits per second, instead of `quality`
    pub mbit: Option<f32>,
    pub speed: Speed,
    /// MP4: the sound, in kilobits per second
    pub sound: u32,
    /// CinemaDNG: lossless compression
    pub compressed: bool,
    pub kind: Kind,
    /// ProRes: flat in this log, for grading elsewhere; None = the finished picture
    pub log: Option<Log>,
}
impl Job {
    /// Only ProRes can be flat.
    pub fn log(&self) -> Option<Log> {
        self.log.filter(|_| self.format == Format::Prores)
    }
    pub fn pipe(&self) -> Result<Pipe, String> {
        match self.log() {
            Some(log) => Ok(Pipe::flat(&self.look, log)),
            None => Pipe::new(&self.look),
        }
    }
}
impl Default for Job {
    fn default() -> Job {
        Job {
            look: Look::default(),
            debayer: Debayer::Amaze,
            format: Format::H264,
            size: Size::Hd,
            range: None,
            quality: 2,
            mbit: None,
            speed: Speed::Medium,
            sound: 256,
            compressed: true,
            kind: Kind::Hq,
            log: None,
        }
    }
}

/// Any export; `to` is the file, or the folder for CinemaDNG.
pub fn run(clip: &Arc<Clip>, guide: [f32; 3], job: &Job, to: &Path, stop: &AtomicBool, say: &dyn Fn(usize, usize)) -> Result<PathBuf, String> {
    match job.format {
        Format::Dng => crate::dng::export(clip, job, to, stop, say),
        _ => video(clip, guide, job, to, stop, say),
    }
}

/// What is cut out of the picture, and the size it gets.
pub fn frame_size(w: usize, h: usize, size: Size) -> ((usize, usize), (usize, usize)) {
    if size == Size::Full {
        return ((w, h), (w, h));
    }
    let aspect = w as f64 / h as f64;
    if (aspect * 9.0 / 16.0 - 1.0).abs() < 0.02 {
        let cw = ((h as f64 * 16.0 / 9.0 / 2.0).round() as usize * 2).min(w);
        let ch = ((w as f64 * 9.0 / 16.0 / 2.0).round() as usize * 2).min(h);
        return ((cw, ch), (1920, 1080));
    }
    ((w, h), (1920, (1920.0 / aspect / 2.0).round() as usize * 2))
}

/// "a.mp4", or "a 2.mp4"...: nothing is ever written over. The name is taken with an empty file.
pub fn free_name(to: &Path) -> Result<PathBuf, String> {
    let (stem, ext) = (to.file_stem().unwrap_or_default().to_string_lossy(), to.extension().unwrap_or_default().to_string_lossy());
    for n in 1..10000 {
        let p = if n == 1 { to.to_path_buf() } else { to.with_file_name(format!("{stem} {n}.{ext}")) };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(_) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", p.display())),
        }
    }
    Err("Too many files with the same name".into())
}

/// The same for a folder, which is made here, empty.
pub fn free_folder(to: &Path) -> Result<PathBuf, String> {
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    for n in 1..10000 {
        let p = if n == 1 { to.to_path_buf() } else { to.with_file_name(format!("{name} {n}")) };
        match std::fs::create_dir(&p) {
            Ok(_) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", p.display())),
        }
    }
    Err("Too many folders with the same name".into())
}

/// Unfinished files and folders, all made by this program just now. They go away when the
/// export is over, however it ends, or when the program does.
static UNFINISHED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(vec![]);
pub struct Gone(Vec<PathBuf>);
impl Gone {
    pub fn new(p: Vec<PathBuf>) -> Gone {
        UNFINISHED.lock().unwrap().extend(p.iter().cloned());
        Gone(p)
    }
}
fn remove(p: &Path) {
    let _ = if p.is_dir() { std::fs::remove_dir_all(p) } else { std::fs::remove_file(p) };
}
impl Drop for Gone {
    fn drop(&mut self) {
        self.0.iter().for_each(|p| remove(p));
        UNFINISHED.lock().unwrap().retain(|p| !self.0.contains(p));
    }
}
/// The program ends: nobody waits for the exports any more.
pub fn tidy() {
    let all = UNFINISHED.lock().unwrap().clone();
    for _ in 0..20 {
        all.iter().for_each(|p| remove(p)); // a picture may still be on its way into a folder
        std::thread::sleep(std::time::Duration::from_millis(15));
        if all.iter().all(|p| !p.exists()) {
            return;
        }
    }
}

/// Returns the file's name; it may differ from `to` if that was taken.
fn video(clip: &Arc<Clip>, guide: [f32; 3], job: &Job, to: &Path, stop: &AtomicBool, say: &dyn Fn(usize, usize)) -> Result<PathBuf, String> {
    let (from, end) = job.range.unwrap_or((0, clip.timeline.len()));
    let end = end.min(clip.timeline.len());
    if from >= end {
        return Err("There is nothing to export".into());
    }
    let dir = to.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let reel = Reel::new(clip.clone(), job.pipe()?, guide, job.debayer, from, end);
    static N: AtomicU64 = AtomicU64::new(0);
    let part = |ext: &str| dir.join(format!(".m50-rushes-{}-{}.{ext}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let (video, sound) = (part("part"), part("wav"));
    let _temp = Gone::new(vec![video.clone(), sound.clone()]);

    let mut c = Command::new("ffmpeg");
    c.args(["-hide_banner", "-nostdin", "-v", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb48le"]);
    c.args(["-s", &format!("{}x{}", clip.w, clip.h), "-r", &format!("{}/{}", clip.num, clip.den), "-i", "pipe:0"]);
    if clip.has_sound() {
        std::fs::write(&sound, clip::wav(&clip.sound_of(from, end)?)).map_err(|e| e.to_string())?;
        c.arg("-i").arg(&sound).args(["-map", "0:v", "-map", "1:a"]);
    }
    let ((cw, ch), (w, h)) = frame_size(clip.w, clip.h, job.size);
    let pix = match job.format {
        Format::H264 => "yuv420p",
        Format::H265 => "yuv420p10le",
        _ if job.kind == Kind::Full => "yuv444p10le",
        _ => "yuv422p10le",
    };
    // A log has no number of its own in a MOV. "Unspecified" is better than a wrong one: the grading program is told by hand.
    let (primaries, curve) = if job.log().is_some() { ("unknown", "unknown") } else { ("bt709", "bt709") };
    c.args(["-vf", &format!("crop={cw}:{ch},scale={w}:{h}:flags=lanczos+accurate_rnd+full_chroma_int:out_color_matrix=bt709:out_range=tv,setsar=1,format={pix},setparams=range=tv:color_primaries={primaries}:color_trc={curve}:colorspace=bt709")]);
    let speed = match job.speed {
        Speed::Fast => "veryfast",
        Speed::Medium => "medium",
        Speed::Slow => "slow",
    };
    let q = job.quality.min(3);
    match job.format {
        Format::H264 => c.args(["-c:v", "libx264", "-preset", speed]),
        Format::H265 => c.args(["-c:v", "libx265", "-preset", speed, "-tag:v", "hvc1", "-x265-params", "log-level=error"]),
        _ => c.args(["-c:v", "prores_ks", "-profile:v", ["1", "2", "3", "4"][job.kind as usize], "-vendor", "apl0"]),
    };
    match (job.format, job.mbit) {
        (Format::Prores | Format::Dng, _) => {}
        (_, Some(m)) if !(0.5..=400.0).contains(&m) => return Err("The bitrate can be 0.5 to 400 Mbit/s".into()),
        (_, Some(m)) => {
            // an average; difficult moments may take half as much again
            c.args(["-b:v", &format!("{:.0}k", m * 1000.0), "-maxrate", &format!("{:.0}k", m * 1500.0), "-bufsize", &format!("{:.0}k", m * 2000.0)]);
        }
        (Format::H264, None) => drop(c.args(["-crf", ["23", "19", "16", "12"][q]])),
        (Format::H265, None) => drop(c.args(["-crf", ["24", "20", "17", "13"][q]])),
    }
    c.args(["-color_primaries", primaries, "-color_trc", curve, "-colorspace", "bt709", "-color_range", "tv"]);
    match job.format {
        Format::Prores => c.args(["-c:a", "pcm_s16le", "-f", "mov"]),
        _ => c.args(["-c:a", "aac", "-b:a", &format!("{}k", job.sound.clamp(64, 320)), "-movflags", "+faststart", "-f", "mp4"]),
    };
    let mut child = c.arg(&video).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "ffmpeg isn't installed on this computer".to_string(),
        _ => e.to_string(),
    })?;
    let mut input = child.stdin.take().unwrap();
    let mut errors = child.stderr.take().unwrap();
    let errors = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = errors.read_to_string(&mut s);
        s
    });
    let mut result = Ok(());
    for (i, picture) in reel.enumerate() {
        if stop.load(Ordering::Relaxed) {
            result = Err("Stopped".to_string());
            break;
        }
        match picture {
            Ok(p) if input.write_all(&p).is_ok() => say(i + 1, end - from),
            Ok(_) => break, // ffmpeg says why
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    drop(input);
    if result.is_err() {
        let _ = child.kill();
    }
    let ended = child.wait().map_err(|e| e.to_string())?;
    let errors = errors.join().unwrap_or_default();
    result?;
    if !ended.success() {
        return Err(errors.lines().last().unwrap_or("ffmpeg stopped").to_string());
    }
    let to = free_name(to)?;
    std::fs::rename(&video, &to).map_err(|e| e.to_string())?;
    Ok(to)
}

pub fn png(w: usize, h: usize, rgb16: &[u8], to: &Path) -> Result<PathBuf, String> {
    let to = free_name(to)?;
    let f = std::fs::File::create(&to).map_err(|e| e.to_string())?;
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), w as u32, h as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Sixteen);
    e.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let big: Vec<u8> = rgb16.chunks_exact(2).flat_map(|p| [p[1], p[0]]).collect();
    e.write_header().and_then(|mut w| w.write_image_data(&big)).map_err(|e| e.to_string())?;
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sizes() {
        assert_eq!(frame_size(2000, 1120, Size::Hd), ((1992, 1120), (1920, 1080)));
        assert_eq!(frame_size(3200, 1360, Size::Hd), ((3200, 1360), (1920, 816)));
        assert_eq!(frame_size(2000, 1120, Size::Full), ((2000, 1120), (2000, 1120)));
    }
    #[test]
    fn nothing_is_written_over() {
        let d = std::env::temp_dir().join(format!("rushes-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let a = free_name(&d.join("a.mp4")).unwrap();
        let b = free_name(&d.join("a.mp4")).unwrap();
        assert!(a.ends_with("a.mp4") && b.ends_with("a 2.mp4"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
