//! M50 Rushes: RAW clips of a Canon EOS M50 into finished video.
mod clip;
mod color;
mod develop;
mod dng;
mod export;
mod lut;
mod window;

use clip::Clip;
use develop::{Bench, Debayer};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

const USAGE: &str = "m50-rushes [CLIP.MMR or FOLDER ...]     open the window
m50-rushes info CLIP.MMR
m50-rushes export [--format h264|h265|prores|dng] [--size hd|full] [--from N --to N] [adjustments] CLIP.MMR OUT
  MP4:  --quality 0-3 (2), or --bitrate MBIT; --speed fast|medium|slow; --sound KBIT (256)
  prores: --kind lt|422|hq|4444; --log logc3|clog3|slog3 for a flat picture (of the adjustments only light and exposure)
  dng:  OUT is a folder; --compressed yes|no
m50-rushes frame N [adjustments] CLIP.MMR OUT.png
m50-rushes raw CLIP.MMR OUT.raw          all frames undeveloped, 16 bits, as craw_clip -o; - is stdout
adjustments: --kelvin 5500 --tint 10 (guessed if not given) --exposure STOPS
  --contrast --highlights --shadows --blacks --saturation, all -100 to 100
  --lut FILE.cube [--made rec709|logc3|slog3] for what the LUT expects
  --debayer amaze|rcd|lmmse|igv|half";

fn cli(args: &[String]) -> Result<(), String> {
    let (mut set, mut job) = (
        serde_json::Map::new(),
        export::Job::default(),
    );
    let (mut from, mut to, mut words, mut i) = (0, usize::MAX, vec![], 1);
    while i < args.len() {
        let Some(key) = args[i].strip_prefix("--") else {
            words.push(args[i].as_str());
            i += 1;
            continue;
        };
        let v = args.get(i + 1).ok_or(USAGE)?;
        let bad = || format!("--{key} {v}: that isn't possible\n{USAGE}");
        let text = serde_json::Value::String(v.clone());
        match key {
            "format" => job.format = serde_json::from_value(text).map_err(|_| bad())?,
            "size" => job.size = serde_json::from_value(text).map_err(|_| bad())?,
            "debayer" => job.debayer = Debayer::named(v).ok_or_else(bad)?,
            "quality" => job.quality = v.parse().ok().filter(|q| *q < 4).ok_or_else(bad)?,
            "bitrate" => job.mbit = Some(v.parse().map_err(|_| bad())?),
            "speed" => job.speed = serde_json::from_value(text).map_err(|_| bad())?,
            "sound" => job.sound = v.parse().map_err(|_| bad())?,
            "compressed" => job.compressed = v == "yes",
            "kind" => job.kind = serde_json::from_value(text).map_err(|_| bad())?,
            "log" => (job.log, job.format) = (serde_json::from_value(text).map_err(|_| bad())?, export::Format::Prores),
            "made" => drop(set.insert(key.into(), text)),
            "lut" => drop(set.insert("film".into(), format!("file:{v}").into())),
            "from" => from = v.parse().map_err(|_| bad())?,
            "to" => to = v.parse().map_err(|_| bad())?,
            "kelvin" | "tint" | "exposure" | "contrast" | "highlights" | "shadows" | "blacks" | "saturation" => {
                set.insert(key.into(), v.parse::<f32>().map_err(|_| bad())?.into());
            }
            _ => return Err(USAGE.into()),
        }
        i += 2;
    }
    if job.log.is_some() && job.log().is_none() {
        return Err("Only ProRes can be flat".into());
    }
    let what = args[0].as_str();
    let (path, out) = match (what, &words[..]) {
        ("info", [p]) => (*p, ""),
        ("export" | "raw", [p, o]) => (*p, *o),
        ("frame", [_, p, o]) => (*p, *o),
        _ => return Err(USAGE.into()),
    };
    let clip = Arc::new(Clip::open(Path::new(path))?);
    if what == "raw" {
        use std::io::Write;
        let f: Box<dyn Write> = match out {
            "-" => Box::new(std::io::stdout()),
            _ => Box::new(std::fs::OpenOptions::new().write(true).create_new(true).open(out).map_err(|e| format!("{out}: {e}"))?),
        };
        let mut f = std::io::BufWriter::new(f);
        let all: Vec<usize> = (0..clip.frames.len()).collect();
        for some in all.chunks(16) {
            let done: Vec<Result<Vec<u8>, String>> = std::thread::scope(|s| {
                let threads: Vec<_> = some
                    .iter()
                    .map(|&n| {
                        let clip = &clip;
                        s.spawn(move || {
                            let (mut packed, mut raw) = (vec![], vec![]);
                            clip.raw(n, &mut packed, &mut raw)?;
                            Ok(raw.iter().flat_map(|v| v.to_le_bytes()).collect())
                        })
                    })
                    .collect();
                threads.into_iter().map(|t| t.join().unwrap()).collect()
            });
            for d in done {
                f.write_all(&d?).map_err(|e| e.to_string())?;
            }
        }
        return f.flush().map_err(|e| e.to_string());
    }
    let (kelvin, tint) = develop::guess(&clip);
    let guide = color::gains(kelvin, tint);
    if what == "info" {
        println!("{} x {}, {} bits, {:.3} frames per second", clip.w, clip.h, clip.bits, clip.fps());
        println!("{} pictures, {:.2} s, {} lost", clip.timeline.len(), clip.timeline.len() as f64 / clip.fps(), clip.lost());
        println!("sound: {}", if clip.has_sound() { "yes" } else { "no" });
        if let Some(s) = clip.shot() {
            println!("set in the camera: ISO {:.0}, 1/{:.0} s, f/{:.1}", s.iso, 1.0 / s.shutter, s.fstop);
        }
        println!("light, guessed: {kelvin:.0} K, tint {tint:.0}");
        if let Some(n) = &clip.note {
            println!("{n}");
        }
        return Ok(());
    }
    set.entry("kelvin").or_insert(kelvin.into());
    set.entry("tint").or_insert(tint.into());
    job.look = serde_json::from_value(set.into()).map_err(|e| e.to_string())?;
    let to_path = Path::new(out);
    if what == "frame" {
        let n: usize = words[0].parse().map_err(|_| USAGE)?;
        let frame = *clip.timeline.get(n).ok_or("The clip has no such picture")? as usize;
        let mut b = Bench::default();
        let t = std::time::Instant::now();
        b.debayer(&clip, frame, job.debayer, guide)?;
        let d = t.elapsed();
        let mut rgb = vec![];
        develop::rgb16(&b.planes, &job.pipe()?, 65535.0, &mut rgb);
        eprintln!("unpacked and debayered in {d:.0?}, colours in {:.0?}", t.elapsed() - d);
        println!("{}", export::png(b.planes.w, b.planes.h, &rgb, to_path)?.display());
        return Ok(());
    }
    if job.debayer == Debayer::Half {
        return Err("half is only for frames".into());
    }
    job.range = Some((from, to));
    let t = std::time::Instant::now();
    let done = export::run(&clip, guide, &job, to_path, &AtomicBool::new(false), &|n, all| {
        if n % 25 == 0 || n == all {
            eprint!("\r{n} of {all}, {:.0} per second ", n as f64 / t.elapsed().as_secs_f64());
        }
    });
    eprintln!();
    println!("{}", done?.display());
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| ["info", "export", "frame", "raw", "help"].contains(&a.as_str()) || (a.starts_with('-') && a != "--measure")) {
        if let Err(e) = cli(&args) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    let measure = args.first().is_some_and(|a| a == "--measure");
    window::run(args.into_iter().filter(|a| a != "--measure").collect(), measure);
}
