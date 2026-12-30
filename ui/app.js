const { invoke } = window.__TAURI__.core, { listen } = window.__TAURI__.event;
const $ = id => document.getElementById(id);
const NEUTRAL = { exposure: 0, contrast: 0, highlights: 0, shadows: 0, blacks: 0, saturation: 0, film: '', made: 'rec709' };
const clips = [];
let now = null, picture = 0, before = false, copied = null, playing = null, picking = false;

/* pictures */
const canvas = $('picture'), ctx = canvas.getContext('2d', { alpha: false });
const guessed = c => ({ kelvin: c.kelvin, tint: c.tint, ...NEUTRAL });
/* the log of the file that would be exported now; the window shows it too */
const logNow = () => $('format').value === 'prores' && $('log').value || null;
const viewNow = () => ({ look: before ? guessed(now) : now.look, log: before ? null : logNow(), scopes: graphsOn() });
async function get(clip, n, kind, view, signal) {
  const r = await fetch(`clip://localhost/frame/${clip.id}/${n}/${kind}?${encodeURIComponent(JSON.stringify(view))}`, { signal });
  if (!r.ok) throw new Error(await r.text());
  const b = await r.arrayBuffer(), [w, h] = new Uint32Array(b, 0, 2);
  const image = new ImageData(new Uint8ClampedArray(b, 8, w * h * 4), w, h);
  if (view.scopes) { const at = 8 + w * h * 4; image.marks = new Float32Array(b, at, 2); image.lost = new Uint8Array(b, at + 8); }
  return image;
}
function draw(image, on = canvas, c = ctx) {
  if (on.width !== image.width || on.height !== image.height) { on.width = image.width; on.height = image.height; }
  c.putImageData(image, 0, 0);
}
/* The picture and its graphs, which are counted before clipped places get their marks. */
let last = null;
function show(image) {
  last = image;
  if (image.lost) { graphs(image); if (zebra()) paint(image); }
  draw(image);
}
const graphsOn = () => $('scopes').getAttribute('aria-pressed') === 'true';
const zebra = () => $('zebra').getAttribute('aria-pressed') === 'true';
function paint({ data, lost }) {
  const p = new Uint32Array(data.buffer, data.byteOffset, lost.length); // little endian: ABGR
  for (let i = 0; i < p.length; i++) { const l = lost[i]; if (l) p[i] = l & 1 ? 0xFF2020FF : l & 2 ? 0xFF20D0FF : 0xFFFF7030; }
}
const COLS = 512, waves = new Uint32Array(COLS * 256 * 3), bins = new Uint32Array(256 * 3), waveImage = new ImageData(COLS, 256), waveCanvas = new OffscreenCanvas(COLS, 256);
function graphs({ data, lost, marks, width: w, height: h }) {
  waves.fill(0); bins.fill(0);
  const step = playing || w > 1600 ? 2 : 1, col = Uint32Array.from({ length: w }, (_, x) => Math.floor(x * COLS / w) * 768);
  for (let y = 0; y < h; y += step) for (let x = 0, i = y * w * 4; x < w; x++, i += 4) {
    const c = col[x], r = data[i] * 3, g = data[i + 1] * 3 + 1, b = data[i + 2] * 3 + 2;
    waves[c + r]++; waves[c + g]++; waves[c + b]++; bins[r]++; bins[g]++; bins[b]++;
  }
  const n = [0, 0, 0, 0, 0, 0, 0, 0];
  for (let i = 0; i < lost.length; i++) n[lost[i]]++;
  const part = (id, k) => { const v = 100 * k / lost.length; $(id).value = v === 0 ? '0 %' : v < 0.01 ? '< 0.01 %' : v.toFixed(v < 1 ? 2 : 1) + ' %'; };
  part('l1', n[1] + n[3] + n[5] + n[7]); part('l2', n[2] + n[6]); part('l4', n[4] + n[5] + n[6] + n[7]);
  // waveform
  const d = new Uint32Array(waveImage.data.buffer), k = -90 * COLS * step / (w * h), light = Array.from({ length: 1024 }, (_, i) => 235 * (1 - Math.exp(k * i)));
  for (let v = 0; v < 256; v++) for (let c = 0, o = (255 - v) * COLS, i = v * 3; c < COLS; c++, o++, i += 768)
    d[o] = 0xFF000000 | light[Math.min(1023, waves[i + 2])] << 16 | light[Math.min(1023, waves[i + 1])] << 8 | light[Math.min(1023, waves[i])];
  waveCanvas.getContext('2d').putImageData(waveImage, 0, 0);
  const [a, W, H, px] = sheet('wave');
  a.globalCompositeOperation = 'lighter'; a.drawImage(waveCanvas, 0, 0, W, H); a.globalCompositeOperation = 'source-over';
  // histogram; the ends are often high, so the rest sets the height
  const [q, HW, HH] = sheet('histo');
  let top = 1;
  for (let i = 6; i < 762; i++) top = Math.max(top, bins[i]);
  q.globalCompositeOperation = 'screen';
  ['#c83c3c', '#3ca03c', '#4664dc'].forEach((s, c) => {
    q.fillStyle = s; q.beginPath(); q.moveTo(0, HH);
    for (let v = 0; v < 256; v++) { const y = HH * (1 - 0.92 * Math.min(1, Math.sqrt(bins[v * 3 + c] / top))); q.lineTo(v / 256 * HW, y); q.lineTo((v + 1) / 256 * HW, y); }
    q.lineTo(HW, HH); q.fill();
  });
  q.globalCompositeOperation = 'source-over';
  // where the camera ends, and middle grey
  for (const [v, name, s] of [[marks[0], 'camera’s limit', '#ff6a5a'], [marks[1], 'middle grey', '#a8a8a8']]) {
    a.strokeStyle = q.strokeStyle = a.fillStyle = s; a.lineWidth = q.lineWidth = px; a.setLineDash([4 * px, 4 * px]); q.setLineDash([4 * px, 4 * px]);
    const y = Math.max(px, Math.min(H - px, H * (1 - v))), x = Math.max(px, Math.min(HW - px, HW * v));
    a.beginPath(); a.moveTo(0, y); a.lineTo(W, y); a.stroke();
    q.beginPath(); q.moveTo(x, 0); q.lineTo(x, HH); q.stroke();
    a.font = `${11 * px}px "Inter","Noto Sans",sans-serif`; a.textAlign = 'right';
    const t = a.measureText(name).width, ty = y < 16 * px ? y + 13 * px : y - 4 * px;
    a.globalAlpha = 0.7; a.fillStyle = '#0b0b0b'; a.fillRect(W - t - 10 * px, ty - 11 * px, t + 8 * px, 14 * px); a.globalAlpha = 1; a.fillStyle = s; a.fillText(name, W - 6 * px, ty);
  }
}
function sheet(id) {
  const c = $(id), px = devicePixelRatio, W = Math.round(c.clientWidth * px), H = Math.round(c.clientHeight * px), x = c.getContext('2d');
  if (c.width !== W || c.height !== H) { c.width = W; c.height = H; }
  x.setLineDash([]); x.globalAlpha = 1; x.fillStyle = '#0b0b0b'; x.fillRect(0, 0, W, H);
  x.fillStyle = '#2c2c2c';
  for (const q of [0.25, 0.5, 0.75]) id === 'wave' ? x.fillRect(0, Math.round(H * q), W, px) : x.fillRect(Math.round(W * q), 0, px, H);
  return [x, W, H, px];
}
addEventListener('resize', () => { if (last?.lost && !playing) still(); });
/* The still picture: quickly at half size while something moves, then every pixel with the debayer of the export. */
let wanted = 0, busy = false, again = false, later = 0;
async function still() {
  if (!now || playing) return;
  wanted++;
  clearTimeout(later);
  if (busy) { again = true; return; }
  busy = true;
  try {
    do { again = false; show(await get(now, picture, 'half', viewNow())); } while (again && !playing);
    say('');
  } catch (e) { say(e.message); }
  busy = false;
  const mine = wanted;
  later = setTimeout(async () => {
    try { const i = await get(now, picture, $('debayer').value, viewNow()); if (mine === wanted && !playing) show(i); } catch (e) { say(e.message); }
  }, 120);
}

/* playing: the sound is the clock; a picture that comes too late is left out */
let audio = null;
async function play() {
  if (!now || playing) return stop();
  if (picture >= now.pictures - 1) picture = 0;
  const p = playing = { clip: now, from: picture, got: new Map(), asked: picture, open: 0, stop: new AbortController(), shown: 0, start: null };
  $('playicon').setAttribute('d', 'M3 2h4v12H3zM9 2h4v12H9z'); $('play').setAttribute('aria-label', 'Pause');
  if (now.sound && !now.buffer) {
    try {
      audio ??= new AudioContext({ sampleRate: 48000 });
      const c = now, r = await fetch(`clip://localhost/sound/${c.id}`);
      c.buffer = await audio.decodeAudioData(await r.arrayBuffer());
    } catch (e) { say('This clip plays without sound: ' + e.message); }
  }
  if (playing !== p) return;
  if (!p.clip.sound || p.clip.buffer) say('');
  const ask = () => {
    while (p.open < 6 && p.asked < p.clip.pictures && p.got.size < 12) {
      const n = p.asked++;
      p.open++;
      get(p.clip, n, 'play', viewNow(), p.stop.signal).then(i => p.got.set(n, i), () => {}).finally(() => { p.open--; if (playing === p) ask(); });
    }
  };
  ask();
  while (p.got.size < Math.min(4, p.clip.pictures - p.from) && playing === p) await new Promise(r => setTimeout(r, 10));
  if (playing !== p) return;
  if (p.clip.buffer) {
    await audio.resume();
    p.source = new AudioBufferSourceNode(audio, { buffer: p.clip.buffer });
    p.source.connect(audio.destination);
    p.start = audio.currentTime + 0.05;
    p.source.start(p.start, p.from / p.clip.fps);
    p.clock = () => audio.currentTime - p.start;
  } else {
    const t = performance.now();
    p.clock = () => (performance.now() - t) / 1000;
  }
  const tick = () => {
    if (playing !== p) return;
    const due = p.from + Math.max(0, Math.floor(p.clock() * p.clip.fps + 1e-6));
    if (due >= p.clip.pictures) { picture = p.clip.pictures - 1; stop(); return; }
    let best = -1;
    for (const n of p.got.keys()) if (n <= due && n > best) best = n;
    if (best >= 0) {
      show(p.got.get(best));
      p.shown++;
      picture = best;
      for (const n of [...p.got.keys()]) if (n <= best) p.got.delete(n);
      place();
    }
    if (p.asked < due) p.asked = due + 3; // too slow for this clip: go on where the sound is
    ask();
    requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
}
function stop() {
  const p = playing;
  if (!p) return;
  playing = null;
  p.stop.abort();
  try { p.source?.stop(); } catch {}
  $('playicon').setAttribute('d', 'M4 2l10 6-10 6z'); $('play').setAttribute('aria-label', 'Play');
  place(); still();
}
const two = n => String(n).padStart(2, '0');
const time = (n, fps) => { const s = Math.floor(n / fps); return `${two(Math.floor(s / 60))}:${two(s % 60)}:${two(Math.floor(n - Math.ceil(s * fps - 1e-6)))}`; };
function place() { $('place').value = picture; $('time').value = time(picture, now.fps); }
function go(n) { const was = playing; if (was) stop(); picture = Math.max(0, Math.min(now.pictures - 1, n)); place(); still(); }

/* adjustments */
const sliders = {};
for (const d of document.querySelectorAll('#look [data-key]')) {
  const { key, name, min = -100, max = 100, step = 1 } = d.dataset;
  d.className = 'adjust';
  d.innerHTML = `<label for="s-${key}">${name}</label><input class="n" inputmode="decimal" aria-label="${name}, number"><input type="range" id="s-${key}" min="${min}" max="${max}" step="${step}" title="Double-click: back to where it was">`;
  const [n, s] = d.querySelectorAll('input');
  const put = v => { now.look[key] = v; changed(); };
  s.oninput = () => put(+s.value);
  s.ondblclick = () => put(guessed(now)[key]);
  n.onchange = () => { const v = parseFloat(n.value.replace(',', '.').replace('−', '-')); if (!Number.isNaN(v)) put(Math.max(+min, Math.min(+max, v))); showLook(); };
  n.onkeydown = e => { if (e.key === 'Enter') n.blur(); };
  sliders[key] = { d, n, s };
}
function text(key, v) {
  if (key === 'kelvin') return `${v} K`;
  return (v > 0 ? '+' : v < 0 ? '−' : '') + (key === 'exposure' ? Math.abs(v).toFixed(2) : Math.abs(v));
}
function showLook() {
  const g = guessed(now);
  for (const [k, { d, n, s }] of Object.entries(sliders)) { s.value = now.look[k]; n.value = text(k, now.look[k]); d.classList.toggle('set', now.look[k] !== g[k]); }
  const own = now.look.film.startsWith('file:');
  $('film').querySelector('.own')?.remove();
  if (own) { const o = new Option('LUT: ' + now.look.film.split('/').pop(), now.look.film); o.className = 'own'; $('film').options[0].after(o); }
  $('film').value = own ? now.look.film : ''; $('made').value = now.look.made; $('maderow').hidden = !own;
  showFlat();
}
/* a flat file takes only light and exposure along: the rest rests */
function showFlat() {
  const log = logNow();
  for (const k of ['contrast', 'highlights', 'shadows', 'blacks', 'saturation']) { sliders[k].d.classList.toggle('rests', !!log); sliders[k].n.disabled = sliders[k].s.disabled = !!log; }
  $('film').disabled = $('made').disabled = $('ownlut').disabled = !!log;
  $('flat').textContent = log && !before ? $('log').selectedOptions[0].text : '';
}
function toggle(id, then) { $(id).setAttribute('aria-pressed', $(id).getAttribute('aria-pressed') !== 'true'); then(); }
function showGraphs() { $('graphs').hidden = !now || !graphsOn(); localStorage.scopes = graphsOn(); }
function changed() {
  if (before) toggleBefore();
  showLook(); still();
  const c = now;
  clearTimeout(c.save);
  c.save = setTimeout(() => {
    const same = JSON.stringify(c.look) === JSON.stringify(guessed(c));
    invoke('save_look', { id: c.id, look: same ? null : c.look }).catch(say);
    thumb(c);
  }, 400);
}
function toggleBefore() { before = !before; $('before').setAttribute('aria-pressed', before); showFlat(); still(); }
function setPicking(on) { picking = on; $('pick').setAttribute('aria-pressed', on); $('stage').classList.toggle('picking', on); say(on ? 'Click something that is grey or white in reality' : ''); if (on && playing) stop(); }

/* clips */
const say = t => { $('say').textContent = String(t); };
async function thumb(c) { try { draw(await get(c, Math.floor(c.pictures / 3), 'thumb', { look: c.look }), c.thumb, c.thumb.getContext('2d')); } catch {} }
async function add(paths) {
  if (!paths?.length) return;
  say('Opening…');
  const { clips: found, refused } = await invoke('open', { paths });
  say(refused.length ? refused.slice(0, 3).join('. ') + (refused.length > 3 ? `, and ${refused.length - 3} more` : '') : found.length ? '' : 'There are no RAW clips (.MMR) there');
  let first = null;
  for (const c of found) {
    const old = clips.find(o => o.id === c.id);
    if (old) { first ??= old; continue; }
    c.look = { ...guessed(c), ...c.look };
    c.row = document.createElement('button');
    c.row.className = 'clip'; c.row.role = 'option';
    c.thumb = document.createElement('canvas');
    const s = document.createElement('span'), l = document.createElement('small');
    s.append(c.name, l); l.textContent = time(c.pictures, c.fps);
    c.row.append(c.thumb, s); c.row.title = c.path;
    c.row.onclick = () => select(c);
    $('clips').append(c.row); clips.push(c);
    first ??= c;
  }
  if (first) select(first);
  for (const c of found) if (c.thumb) await thumb(c);
}
function select(c) {
  if (playing) stop();
  if (now) { now.place = picture; now.buffer = null; }
  now = c; picture = c.place ?? 0; before = false; $('before').setAttribute('aria-pressed', false);
  for (const o of clips) o.row.setAttribute('aria-selected', o === c);
  c.row.scrollIntoView({ block: 'nearest' });
  $('empty').hidden = true; $('picture').hidden = $('transport').hidden = $('before').hidden = $('scopes').hidden = false; showGraphs();
  $('look').disabled = $('export').disabled = false;
  $('name').textContent = c.name;
  const f = [`${c.w} × ${c.h}`, `${+c.fps.toFixed(2)} pictures/s`, `${c.bits} bits`];
  if (c.shot) f.push(`ISO ${Math.round(c.shot.iso)}`);
  if (c.lost) f.push(`${c.lost} lost`);
  if (!c.sound) f.push('no sound');
  if (c.note) f.push(c.note);
  $('facts').textContent = f.join(', '); $('facts').title = $('facts').textContent;
  $('place').max = c.pictures - 1; $('length').textContent = time(c.pictures, c.fps);
  const wide = Math.abs(c.w / c.h * 9 / 16 - 1) < 0.02 ? 1080 : Math.round(1920 * c.h / c.w / 2) * 2;
  $('size').options[0].text = `1920 × ${wide}`; $('size').options[1].text = `${c.w} × ${c.h}, every pixel`;
  place(); showLook(); still(); settings().catch(say);
}

/* export */
let jobs = 0;
const rows = new Map();
async function exportNow() {
  const job = ++jobs, c = now, row = document.createElement('div');
  row.className = 'job'; row.innerHTML = '<span></span><progress max="1" value="0"></progress>';
  row.firstChild.textContent = `${c.name}: waiting`;
  $('jobs').prepend(row); rows.set(job, { row, name: c.name, active: true }); $('after').hidden = false; $('stop').disabled = false;
  const what = { look: c.look, range: null, quality: 2, mbit: null, compressed: $('compressed').value === 'yes', sound: +$('sound').value, kind: $('kind').value, log: $('log').value || null };
  for (const k of ['debayer', 'format', 'size', 'speed']) what[k] = $(k).value;
  if ($('quality').value === 'own') what.mbit = Math.max(0.5, Math.min(400, parseFloat($('mbit').value) || 25)); else what.quality = +$('quality').value;
  try { await invoke('export_clips', { jobs: [{ id: c.id, job, folder: outdir, what }] }); } catch (e) { finished(job, 'failed', e); }
}
function finished(job, state, t) {
  const r = rows.get(job); r.active = false;
  r.row.querySelector('progress')?.remove(); r.row.classList.toggle('failed', state === 'failed');
  r.row.firstChild.textContent = state === 'done' ? `Saved ${t.split('/').pop()}` : state === 'stopped' ? `${r.name}: stopped` : `${r.name}: ${t}`;
  $('stop').disabled = ![...rows.values()].some(r => r.active);
}
listen('export', ({ payload: p }) => {
  const r = rows.get(p.job);
  if (!r) return;
  if (p.state !== 'working') return finished(p.job, p.state, p.text);
  r.start ??= performance.now();
  const left = p.done > 20 ? Math.ceil((performance.now() - r.start) / p.done * (p.of - p.done) / 1000) : 0;
  r.row.firstChild.textContent = `${r.name}: ${Math.round(100 * p.done / p.of)} %${left ? `, ${left} s left` : ''}`;
  r.row.querySelector('progress').value = p.done / p.of;
});
let outdir = '';
/* which settings the format has, and what to know before exporting */
/* bits per pixel, finished and flat; measured with two clips, which were up to 10 % off either way */
const PRORES = { lt: [1.6, 1.45], 422: [2.3, 2.1], hq: [3.4, 3.2], 4444: [5.1, 4.5] };
const GAMUT = { logc3: 'Colours: ARRI Wide Gamut 3', clog3: 'Colours: Canon Cinema Gamut', slog3: 'Colours: S-Gamut3.Cine' };
const gb = n => n > 1e9 ? (n / 1e9).toFixed(1) + ' GB' : Math.round(n / 1e6) + ' MB';
async function settings() {
  const f = $('format').value, own = $('quality').value === 'own';
  for (const l of document.querySelectorAll('#out [data-for]')) l.hidden = !l.dataset.for.split(' ').includes(f);
  if (!own) $('mbitrow').hidden = true;
  let hint = '';
  if (now && f === 'prores') {
    const [w, h] = $('size').selectedOptions[0].text.match(/\d+/g), mbit = k => PRORES[k][$('log').value ? 1 : 0] * w * h * now.fps / 1e6;
    for (const o of $('kind').options) o.text = `${o.value === '4444' ? '' : '422 '}${o.value === '422' ? '' : o.value.toUpperCase()}`.trim() + `, ${Math.round(mbit(o.value) / 5) * 5} Mbit/s`;
    hint = `About ${gb(mbit($('kind').value) * 1e6 / 8 * now.pictures / now.fps)}.`;
    if ($('log').value) hint += ` ${GAMUT[$('log').value]}. For grading elsewhere: only the light and the exposure go along, no other adjustments and no LUT.`;
  }
  if (now && f === 'dng') {
    const c = now, [need, free] = await invoke('dng_size', { id: c.id, compressed: $('compressed').value === 'yes', folder: outdir });
    if (c !== now || $('format').value !== 'dng') return;
    hint = `About ${gb(need)}, ${gb(free)} free. For grading elsewhere: only the white balance goes along, no other adjustments and no LUT.`;
  } else if (now && own && f !== 'prores') hint = `About ${gb((parseFloat($('mbit').value) * 1e6 + $('sound').value * 1000) / 8 * now.pictures / now.fps)}`;
  $('hint').textContent = hint;
}
function setOut(p) { outdir = p; $('outdir').textContent = '\u200e' + p; $('outdir').title = p; localStorage.out = p; settings().catch(say); }

/* buttons and keys */
$('openfiles').onclick = async () => add(await invoke('pick_clips'));
$('openfolder').onclick = async () => { const p = await invoke('pick_folder', { title: 'Open a folder with clips' }); if (p) add([p]); };
$('play').onclick = play;
$('place').oninput = () => go(+$('place').value);
$('before').onclick = toggleBefore;
$('scopes').onclick = () => toggle('scopes', () => { showGraphs(); still(); });
$('zebra').onclick = () => toggle('zebra', still);
$('auto').onclick = () => { Object.assign(now.look, { kelvin: now.kelvin, tint: now.tint }); changed(); };
$('pick').onclick = () => setPicking(!picking);
$('copy').onclick = () => { copied = { ...now.look }; $('paste').disabled = false; };
$('paste').onclick = () => { Object.assign(now.look, copied); changed(); };
$('reset').onclick = () => { now.look = guessed(now); changed(); };
$('debayer').onchange = () => { localStorage.debayer = $('debayer').value; still(); };
const KEPT = ['debayer', 'format', 'size', 'quality', 'mbit', 'speed', 'sound', 'compressed', 'log', 'kind'];
for (const k of KEPT.slice(1)) $(k).addEventListener(k === 'mbit' ? 'input' : 'change', () => { localStorage[k] = $(k).value; settings().catch(say); if (now && (k === 'format' || k === 'log')) { showFlat(); still(); } });
const setFilm = key => { now.look.film = key; changed(); };
$('film').onchange = () => setFilm($('film').value);
$('made').onchange = () => { now.look.made = $('made').value; changed(); };
$('ownlut').onclick = async () => { try { const p = await invoke('pick_lut'); if (p) setFilm('file:' + p); } catch (e) { say(e); } };
$('outdir').onclick = async () => { const p = await invoke('pick_folder', { title: 'Save exports in' }); if (p) setOut(p); };
$('export').onclick = exportNow;
$('show').onclick = () => invoke('show_folder', { path: outdir }).catch(say);
$('stop').onclick = () => invoke('stop_exports');
canvas.onclick = async e => {
  const r = canvas.getBoundingClientRect(), k = Math.min(r.width / canvas.width, r.height / canvas.height);
  const x = (e.clientX - r.left - (r.width - canvas.width * k) / 2) / (canvas.width * k), y = (e.clientY - r.top - (r.height - canvas.height * k) / 2) / (canvas.height * k);
  if (picking) {
    if (x < 0 || y < 0 || x >= 1 || y >= 1) return;
    setPicking(false);
    try { const [kelvin, tint] = await invoke('grey', { id: now.id, picture, x, y }); Object.assign(now.look, { kelvin, tint }); changed(); } catch (e) { say(e); }
    return;
  }
  const near = $('stage').classList.toggle('near');
  canvas.style.width = near ? now.w / devicePixelRatio + 'px' : '';
  if (near) $('scroll').scrollTo(x * now.w / devicePixelRatio - $('stage').clientWidth / 2, y * now.h / devicePixelRatio - $('stage').clientHeight / 2);
};
addEventListener('keydown', e => {
  if (!now || e.ctrlKey || e.metaKey || e.altKey || e.target.matches('input.n,select')) return;
  const k = e.key, slider = e.target.matches('input[type=range]') && e.target !== $('place');
  if (k === ' ') play();
  else if (k === 'b' || k === 'B') toggleBefore();
  else if (k === 's' || k === 'S') $('scopes').click();
  else if ((k === 'c' || k === 'C') && graphsOn()) $('zebra').click();
  else if (k === 'Escape' && picking) setPicking(false);
  else if (!slider && k === 'ArrowLeft') go(picture - (e.shiftKey ? Math.round(now.fps) : 1));
  else if (!slider && k === 'ArrowRight') go(picture + (e.shiftKey ? Math.round(now.fps) : 1));
  else return;
  e.preventDefault();
});

/* --measure: how fast pictures come through, and whether playing keeps up */
async function measure() {
  const out = (text, end = false) => invoke('measured', { text, end });
  const sleep = ms => new Promise(r => setTimeout(r, ms));
  try {
    if (!now) return out('no clip', true);
    await sleep(1200);
    for (const kind of ['play', 'half', 'amaze', 'amaze']) {
      const t = performance.now(); let n = 0;
      while (n < 10) { const i = await get(now, kind === 'play' ? n : 0, kind, viewNow()); show(i); n++; }
      await out(`${kind}: ${((performance.now() - t) / n).toFixed(1)} ms per picture, one at a time`);
    }
    go(0); play();
    while (playing && playing.start === null && !playing.clock) await sleep(10);
    const p = playing; await sleep(5000);
    const c = p.clock(); stop();
    await out(`played ${c.toFixed(2)} s: ${p.shown} pictures shown of ${Math.floor(c * now.fps)}, sound ${p.source ? 'yes' : 'no'}`, true);
  } catch (e) { out('failed: ' + e, true); }
}

(async () => {
  $('scopes').setAttribute('aria-pressed', localStorage.scopes !== 'false');
  for (const k of KEPT) if (localStorage[k]) $(k).value = localStorage[k];
  setOut(localStorage.out || await invoke('default_out'));
  const [paths, only] = await invoke('startup');
  await add(paths);
  if (only) measure();
})().catch(say);
