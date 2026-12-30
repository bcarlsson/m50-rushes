//! The window: opens clips, hands pictures and sound to the page, runs exports.
use crate::clip::{self, Clip, Shot};
use crate::color::{self, Log, Look, Pipe};
use crate::develop::{self, Bench, Debayer, Planes};
use crate::export::{self, Format, Job};
use crate::{dng, lut};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::DialogExt;

struct Open {
    clip: Arc<Clip>,
    guide: [f32; 3],
    key: String,
}
#[derive(Serialize, Clone)]
struct Info {
    id: u32,
    name: String,
    path: String,
    w: usize,
    h: usize,
    bits: u32,
    fps: f64,
    pictures: usize,
    lost: usize,
    sound: bool,
    shot: Option<Shot>,
    note: Option<String>,
    kelvin: f32,
    tint: f32,
    /// saved adjustments
    look: Option<Look>,
}
/// Which debayered frame: clip, frame, how
type Which = (u32, u32, Debayer);
#[derive(Default)]
struct State {
    clips: Mutex<HashMap<u32, Arc<Open>>>,
    benches: Mutex<Vec<Bench>>,
    /// the frames looked at last, before the colours: a slider needs only the colours again
    seen: Mutex<VecDeque<(Which, Arc<Planes>)>>,
    queue: Mutex<VecDeque<Export>>,
    running: AtomicBool,
    stop: AtomicBool,
    start: Mutex<Vec<String>>,
    measure: AtomicBool,
}
#[derive(Deserialize, Clone)]
struct Export {
    id: u32,
    /// the page's number for this export
    job: u32,
    folder: String,
    what: Job,
}
#[derive(Serialize, Clone)]
struct Progress {
    job: u32,
    state: &'static str,
    done: usize,
    of: usize,
    text: String,
}

impl State {
    fn open(&self, id: u32) -> Option<Arc<Open>> {
        self.clips.lock().unwrap().get(&id).cloned()
    }
    fn planes(&self, id: u32, picture: usize, kind: Debayer, keep: bool) -> Result<Arc<Planes>, String> {
        let o = self.open(id).ok_or("no such clip")?;
        let frame = *o.clip.timeline.get(picture).ok_or("no such picture")?;
        let which = (id, frame, kind);
        if let Some((_, p)) = self.seen.lock().unwrap().iter().find(|(w, _)| *w == which) {
            return Ok(p.clone());
        }
        let mut b = self.benches.lock().unwrap().pop().unwrap_or_default();
        let done = b.debayer(&o.clip, frame as usize, kind, o.guide);
        let p = Arc::new(std::mem::take(&mut b.planes));
        self.benches.lock().unwrap().push(b);
        done?;
        if keep {
            let mut s = self.seen.lock().unwrap();
            s.push_front((which, p.clone()));
            s.truncate(4);
        }
        Ok(p)
    }
}

fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("m50-rushes")
}
fn look_file(key: &str) -> PathBuf {
    data_dir().join("looks").join(format!("{key}.json"))
}
/// The camera's card has Magic Lantern's folder or DCIM at its top.
fn on_card(p: &Path) -> bool {
    p.ancestors().any(|a| a.join("DCIM").is_dir() && (a.join("ML").is_dir() || a.join("autoexec.bin").is_file() || a.join("MISC").is_dir()))
}

/// Clips in what was given: files, or folders with clips in them (also DCIM's folders on a card).
fn find(paths: &[String]) -> Vec<PathBuf> {
    fn look(dir: &Path, deep: u32, to: &mut Vec<PathBuf>) {
        let Ok(all) = std::fs::read_dir(dir) else { return };
        let mut all: Vec<_> = all.flatten().map(|e| e.path()).collect();
        all.sort();
        for p in all {
            if p.is_dir() && deep > 0 {
                look(&p, deep - 1, to);
            } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mmr")) {
                to.push(p);
            }
        }
    }
    let mut found = vec![];
    for p in paths {
        let p = Path::new(p);
        if p.is_dir() { look(p, 3, &mut found) } else { found.push(p.to_path_buf()) }
    }
    let mut firsts: Vec<PathBuf> = vec![];
    for p in found {
        let first = clip::files_of(&p).swap_remove(0);
        if !firsts.contains(&first) {
            firsts.push(first);
        }
    }
    firsts
}

#[derive(Serialize)]
struct Opened {
    clips: Vec<Info>,
    /// files that aren't clips
    refused: Vec<String>,
}
#[tauri::command]
async fn open(app: tauri::AppHandle, paths: Vec<String>) -> Opened {
    static ID: AtomicU32 = AtomicU32::new(1);
    let state = app.state::<Arc<State>>().inner().clone();
    let files = find(&paths);
    let next = AtomicU32::new(0);
    let found = Mutex::new(vec![]);
    let refused = Mutex::new(vec![]);
    std::thread::scope(|s| {
        for _ in 0..4.min(files.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed) as usize;
                let Some(path) = files.get(i) else { return };
                let known = state.clips.lock().unwrap().iter().find(|(_, o)| o.clip.path == *path).map(|(&id, o)| (id, o.clone()));
                let (id, o, light) = match known {
                    Some((id, o)) => (id, o, None),
                    None => match Clip::open(path) {
                        Ok(clip) => {
                            let light = develop::guess(&clip);
                            let o = Arc::new(Open { guide: color::gains(light.0, light.1), key: clip.key(), clip: Arc::new(clip) });
                            let id = ID.fetch_add(1, Ordering::Relaxed);
                            state.clips.lock().unwrap().insert(id, o.clone());
                            (id, o, Some(light))
                        }
                        Err(e) => {
                            refused.lock().unwrap().push(format!("{}: {e}", path.file_name().unwrap_or_default().to_string_lossy()));
                            continue;
                        }
                    },
                };
                let c = &o.clip;
                let light = light.unwrap_or_else(|| develop::guess(c));
                let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                let name = if stem.len() == 7 && stem.to_ascii_uppercase().starts_with("RAW") { stem[..6].to_string() } else { stem };
                let look = std::fs::read(look_file(&o.key)).ok().and_then(|b| serde_json::from_slice(&b).ok());
                let info = Info {
                    id, name, path: path.to_string_lossy().into_owned(), w: c.w, h: c.h, bits: c.bits, fps: c.fps(), pictures: c.timeline.len(),
                    lost: c.lost(), sound: c.has_sound(), shot: c.shot(), note: c.note.clone(), kelvin: light.0, tint: light.1, look,
                };
                found.lock().unwrap().push((i, info));
            });
        }
    });
    let mut found = found.into_inner().unwrap();
    found.sort_by_key(|(i, _)| *i);
    Opened { clips: found.into_iter().map(|(_, c)| c).collect(), refused: refused.into_inner().unwrap() }
}
#[tauri::command]
async fn pick_clips(app: tauri::AppHandle) -> Vec<String> {
    let d = app.dialog().file().set_title("Open clips").add_filter("RAW clips", &["MMR", "mmr"]);
    d.blocking_pick_files().unwrap_or_default().into_iter().filter_map(|p| Some(p.into_path().ok()?.to_string_lossy().into_owned())).collect()
}
#[tauri::command]
async fn pick_folder(app: tauri::AppHandle, title: String) -> Option<String> {
    let p = app.dialog().file().set_title(title).blocking_pick_folder()?;
    Some(p.into_path().ok()?.to_string_lossy().into_owned())
}
/// The adjustments of a clip, kept beside the program's data, never beside the clip. None: as opened first.
#[tauri::command]
fn save_look(state: tauri::State<Arc<State>>, id: u32, look: Option<Look>) -> Result<(), String> {
    let f = look_file(&state.open(id).ok_or("no such clip")?.key);
    match look {
        None => Ok(drop(std::fs::remove_file(f))),
        Some(l) => {
            std::fs::create_dir_all(f.parent().unwrap()).map_err(|e| e.to_string())?;
            let part = f.with_extension("part");
            std::fs::write(&part, serde_json::to_vec(&l).unwrap()).and_then(|_| std::fs::rename(&part, &f)).map_err(|e| e.to_string())
        }
    }
}
/// The light that makes this place grey; x, y from 0 to 1.
#[tauri::command]
async fn grey(app: tauri::AppHandle, id: u32, picture: usize, x: f64, y: f64) -> Result<(f32, f32), String> {
    let p = app.state::<Arc<State>>().planes(id, picture, Debayer::Half, true)?;
    let (cx, cy) = ((x * p.w as f64) as usize, (y * p.h as f64) as usize);
    let mut sum = [0f32; 3];
    for yy in cy.saturating_sub(4)..(cy + 5).min(p.h) {
        for xx in cx.saturating_sub(4)..(cx + 5).min(p.w) {
            let v = [0, 1, 2].map(|c| p.c[c][yy * p.w + xx]);
            if v.iter().any(|&v| v > 0.95) {
                return Err("That place is too bright: its colour is lost. Pick something grey or white that is less bright".into());
            }
            for c in 0..3 {
                sum[c] += v[c];
            }
        }
    }
    if sum[1] / 81.0 < 0.002 {
        return Err("That place is too dark to say anything about the light".into());
    }
    let (k, t) = color::light_of(sum);
    Ok(((k / 10.0).round() * 10.0, t.round()))
}

/// A .cube file, tried before it is taken.
#[tauri::command]
async fn pick_lut(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let d = app.dialog().file().set_title("Choose a LUT").add_filter("LUT", &["cube", "CUBE"]);
    let Some(p) = d.blocking_pick_file().and_then(|p| p.into_path().ok()) else { return Ok(None) };
    let p = p.to_string_lossy().into_owned();
    lut::file(&p).map(|_| Some(p))
}
/// Bytes a CinemaDNG export takes, about, and bytes free there.
#[tauri::command]
fn dng_size(state: tauri::State<Arc<State>>, id: u32, compressed: bool, folder: String) -> Result<(u64, u64), String> {
    let o = state.open(id).ok_or("no such clip")?;
    Ok((dng::estimate(&o.clip, o.clip.timeline.len(), compressed), dng::free_space(Path::new(&folder))))
}
#[tauri::command]
fn default_out() -> String {
    dirs::video_dir().or_else(dirs::home_dir).unwrap_or_default().join("M50 Rushes").to_string_lossy().into_owned()
}
#[tauri::command]
fn show_folder(path: String) -> Result<(), String> {
    if !Path::new(&path).is_dir() {
        return Err("Nothing has been exported there yet".into());
    }
    std::process::Command::new("xdg-open").arg(path).spawn().map(|_| ()).map_err(|e| e.to_string())
}
/// One after the other; each uses all processors.
#[tauri::command]
fn export_clips(app: tauri::AppHandle, jobs: Vec<Export>) -> Result<(), String> {
    let state = app.state::<Arc<State>>().inner().clone();
    if jobs.iter().any(|j| on_card(Path::new(&j.folder))) {
        return Err("That folder is on the camera's card. Choose one on this computer".into());
    }
    {
        let mut q = state.queue.lock().unwrap();
        q.extend(jobs);
        if state.running.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
    }
    state.stop.store(false, Ordering::SeqCst);
    std::thread::spawn(move || loop {
        let job = {
            let mut q = state.queue.lock().unwrap();
            let Some(j) = q.pop_front() else {
                state.running.store(false, Ordering::SeqCst);
                return;
            };
            j
        };
        let send = |s, done, of, text: String| {
            let _ = app.emit("export", Progress { job: job.job, state: s, done, of, text });
        };
        let Some(o) = state.open(job.id) else { continue };
        if state.stop.load(Ordering::SeqCst) {
            send("stopped", 0, 0, String::new());
            continue;
        }
        let stem = o.clip.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let stem = if stem.len() == 7 && stem.is_ascii() { stem[..6].to_string() } else { stem };
        let to = Path::new(&job.folder).join(match job.what.format {
            Format::Dng => stem,
            Format::Prores => stem + &job.what.log().map_or(String::new(), |l| format!(" {}", l.name())) + ".mov",
            _ => stem + ".mp4",
        });
        send("working", 0, o.clip.timeline.len(), String::new());
        match export::run(&o.clip, o.guide, &job.what, &to, &state.stop, &|n, of| {
            if n % 5 == 0 || n == of {
                send("working", n, of, String::new());
            }
        }) {
            Ok(p) => send("done", 1, 1, p.to_string_lossy().into_owned()),
            Err(_) if state.stop.load(Ordering::SeqCst) => send("stopped", 0, 0, String::new()),
            Err(e) => send("failed", 0, 0, e),
        }
    });
    Ok(())
}
#[tauri::command]
fn stop_exports(state: tauri::State<Arc<State>>) {
    state.stop.store(true, Ordering::SeqCst);
}
/// What the program was started with, and whether it only measures itself.
#[tauri::command]
fn startup(state: tauri::State<Arc<State>>) -> (Vec<String>, bool) {
    (state.start.lock().unwrap().clone(), state.measure.load(Ordering::Relaxed))
}
#[tauri::command]
fn measured(app: tauri::AppHandle, text: String, end: bool) {
    println!("{text}");
    if end {
        app.exit(0);
    }
}

/// What the page wants to see of a picture
#[derive(Deserialize, Default)]
#[serde(default)]
struct View {
    look: Look,
    /// flat, as the file will be
    log: Option<Log>,
    /// also what the graphs need
    scopes: bool,
}

/// clip://localhost/frame/ID/PICTURE/KIND?VIEW (RGBA, after 8 bytes with its size; for the graphs then two floats,
/// `Pipe::marks`, and a byte per pixel, `develop::lost`) and clip://localhost/sound/ID (WAV)
fn serve(state: &State, uri: &tauri::http::Uri) -> Result<Vec<u8>, String> {
    let mut p = uri.path().split('/').skip(1);
    let mut next = || p.next().ok_or("bad address");
    let what = next()?;
    let id: u32 = next()?.parse().map_err(|_| "bad address")?;
    if what == "sound" {
        return Ok(clip::wav(&state.open(id).ok_or("no such clip")?.clip.sound()?));
    }
    let n: usize = next()?.parse().map_err(|_| "bad address")?;
    let kind = next()?;
    let view = percent_encoding::percent_decode_str(uri.query().unwrap_or("{}")).decode_utf8().map_err(|e| e.to_string())?;
    let view: View = serde_json::from_str(&view).map_err(|e| e.to_string())?;
    let planes = match kind {
        "thumb" => Arc::new(develop::smaller(&*state.planes(id, n, Debayer::Half, false)?, 4)),
        "play" => state.planes(id, n, Debayer::Half, false)?,
        k => state.planes(id, n, Debayer::named(k).ok_or("bad address")?, true)?,
    };
    let pipe = match view.log {
        Some(log) => Pipe::flat(&view.look, log),
        None => Pipe::new(&view.look)?,
    };
    let mut out = Vec::with_capacity(planes.w * planes.h * 5 + 16);
    out.extend((planes.w as u32).to_le_bytes());
    out.extend((planes.h as u32).to_le_bytes());
    let picture = develop::rgba8(&planes, &pipe);
    out.extend(&picture);
    if view.scopes {
        out.extend(pipe.marks().iter().flat_map(|v| v.to_le_bytes()));
        out.extend(develop::lost(&planes, &picture));
    }
    Ok(out)
}

pub fn run(start: Vec<String>, measure: bool) {
    let state = Arc::new(State { start: Mutex::new(start), measure: AtomicBool::new(measure), ..Default::default() });
    let for_pictures = state.clone();
    let at_end = state.clone();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(state)
        .register_asynchronous_uri_scheme_protocol("clip", move |_, req, reply| {
            let state = for_pictures.clone();
            std::thread::spawn(move || {
                let r = tauri::http::Response::builder().header("Access-Control-Allow-Origin", "*").header("Cache-Control", "no-store");
                reply.respond(match serve(&state, req.uri()) {
                    Ok(b) => r.header("Content-Type", "application/octet-stream").body(b).unwrap(),
                    Err(e) => r.status(404).header("Content-Type", "text/plain").body(e.into_bytes()).unwrap(),
                });
            });
        })
        .invoke_handler(tauri::generate_handler![open, pick_clips, pick_folder, save_look, grey, pick_lut, dng_size, default_out, show_folder, export_clips, stop_exports, startup, measured])
        .build(tauri::generate_context!())
        .expect("the window couldn't be opened")
        .run(move |_, event| {
            if let tauri::RunEvent::Exit = event {
                at_end.stop.store(true, Ordering::SeqCst);
                export::tidy();
            }
        });
}
