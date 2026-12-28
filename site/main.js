'use strict';
const $ = (q, from = document) => from.querySelector(q);
const $$ = (q, from = document) => [...from.querySelectorAll(q)];
const root = document.documentElement;
const less = matchMedia('(prefers-reduced-motion: reduce)');
const clamp = (v, a, b) => Math.min(b, Math.max(a, v));

// From 0 to 1 without jumps, the same each time.
const hash = (i, seed) => { const s = Math.sin(i * 127.1 + seed * 311.7) * 43758.5453; return s - Math.floor(s); };
const noise = (x, seed) => {
  const i = Math.floor(x), f = x - i, k = f * f * (3 - 2 * f);
  return hash(i, seed) * (1 - k) + hash(i + 1, seed) * k;
};

/* Motion: one switch for all of it. Whoever asked their system for less starts with it off. */
let quiet = less.matches;
const seen = new Set();
const onMotion = [], onAccent = [];
const play = v => { v.preload = 'auto'; v.play().catch(() => {}); };
const setQuiet = on => {
  quiet = on;
  root.classList.toggle('quiet', on);
  $('.motion').setAttribute('aria-pressed', on);
  for (const v of seen) on ? v.pause() : play(v);
  for (const f of onMotion) f();
};
$('.motion').onclick = () => setQuiet(!quiet);
less.onchange = () => setQuiet(less.matches);

/* Clips run only while they can be seen. */
const watch = new IntersectionObserver(all => {
  for (const { target: v, isIntersecting } of all) {
    if (isIntersecting) { seen.add(v); if (!quiet) play(v); } else { seen.delete(v); v.pause(); }
  }
}, { threshold: .15 });
$$('.clip video, .view video').forEach(v => watch.observe(v));

const box = $('.big-clip'), big = $('video', box);
const enlarge = small => {
  big.poster = small.poster;
  big.src = small.src;
  big.currentTime = small.currentTime;
  box.showModal();
  play(big);
};
document.addEventListener('click', e => {
  const on = e.target.closest('.clip, .view, .max');
  if (on) enlarge($('video', on.classList.contains('max') ? on.closest('.card') : on));
  else if (e.target === box) box.close();
});
box.onclose = () => { big.pause(); big.removeAttribute('src'); big.load(); };

/* The three steps: the list follows the scroll, and its line follows the clip. */
const figs = $$('.step'), rail = $$('.rail li');
// The sections, and which button of the taskbar stands for them.
const parts = [['top'], ['features'], ['try'], ['more', 'features'], ['all'], ['privacy']]
  .map(([id, as = id]) => ({ at: document.getElementById(id), link: $(`.app[data-for=${as}]`) }));
let step = 0;
const follow = () => {
  const middle = innerHeight * .5;
  const far = figs.map(f => { const r = f.getBoundingClientRect(); return Math.abs((r.top + r.bottom) / 2 - middle); });
  step = far.indexOf(Math.min(...far));
  rail.forEach((li, i) => li.classList.toggle('on', i === step));
  // In the taskbar: where you are, and where you have been.
  const here = parts.findLast(p => p.at.getBoundingClientRect().top < middle)?.link ?? parts[0].link;
  for (const { link } of parts) link.classList.toggle('on', link === here);
  here.classList.add('been');
};
addEventListener('scroll', follow, { passive: true });
addEventListener('resize', follow);
follow();
rail.forEach((li, i) => {
  const b = $('button', li);
  b.onclick = () => figs[i].scrollIntoView({ block: 'center', behavior: quiet ? 'auto' : 'smooth' });
});
figs.forEach((f, i) => {
  const v = $('video', f);
  v.ontimeupdate = () => rail[i].firstElementChild.style.setProperty('--p', v.duration ? v.currentTime / v.duration : 0);
});

/* The first screen: the wallpaper, and over it a graph that rises under the pointer and goes on behind the window. */
{
  const hero = $('.hero'), field = $('.field'), line = $('.line'), stage = $('.stage');
  const f = field.getContext('2d'), l = line.getContext('2d');
  // Bands of light: where at the left and at the right, how much they swing, how fast, turn of the hue, how light.
  const BANDS = [
    [.34, .10, .16, .11, 34, 30], [.52, .22, .20, -.09, 20, 36], [.44, .52, .22, .13, 6, 40], [.78, .46, .18, -.12, -8, 34], [.86, .80, .14, .10, 12, 22],
  ];
  // The color of the wallpaper, on its way to the chosen accent.
  const hueOf = () => +getComputedStyle(root).getPropertyValue('--hue');
  let hue = hueOf(), aim = hue, side = 1;
  const at = { x: .9, to: .9, push: 0 };
  let w = 0, h = 0, base = 0, visible = true, running = false, last = 0, t = 3;

  const measure = () => {
    side = +getComputedStyle(root).getPropertyValue('--turn');
    w = hero.clientWidth; h = hero.clientHeight;
    field.width = Math.ceil(w / 5); field.height = Math.ceil(h / 5);
    const dpr = Math.min(devicePixelRatio, 2);
    line.width = w * dpr; line.height = h * dpr;
    l.setTransform(dpr, 0, 0, dpr, 0, 0);
    base = stage.offsetTop + Math.min(stage.offsetHeight * .42, innerHeight * .3);
  };

  const beat = u => { // one heartbeat, u in widths of it
    const g = (c, s, a) => a * Math.exp(-((u - c) ** 2) / (2 * s * s));
    return g(-.62, .11, .13) + g(-.2, .035, -.14) + g(0, .05, 1) + g(.17, .05, -.3) + g(.66, .15, .2);
  };

  const draw = () => {
    const W = field.width, H = field.height;
    const sky = f.createLinearGradient(0, 0, 0, H);
    sky.addColorStop(0, `hsl(${hue + 42 * side} 62% 13%)`); sky.addColorStop(.6, `hsl(${hue + 14 * side} 74% 22%)`); sky.addColorStop(1, `hsl(${hue} 78% 13%)`);
    f.fillStyle = sky;
    f.fillRect(0, 0, W, H);
    BANDS.forEach(([left, right, swing, speed, turn, light], i) => {
      const y = u => {
        const far = (u - at.x) * w / Math.min(w, 900), up = noise(u * 1.7 + t * speed + i * 9, i) - .5;
        return (left + (right - left) * u - swing * up * 2 - Math.exp(-far * far * 14) * .07 * at.push) * H;
      };
      f.beginPath(); f.moveTo(0, H);
      for (let x = 0; x <= W + 4; x += 4) f.lineTo(x, y(x / W));
      f.lineTo(W, H);
      const top = Math.min(left, right) - swing, g = f.createLinearGradient(W * .3, top * H, W * .5, (top + .75) * H);
      g.addColorStop(0, `hsl(${hue + turn * side} 78% ${light + 10}% / .85)`); g.addColorStop(.45, `hsl(${hue + (turn + 8) * side} 76% ${light * .6}% / .7)`); g.addColorStop(1, `hsl(${hue + turn * side} 70% 10% / .5)`);
      f.fillStyle = g; f.fill();
      f.strokeStyle = `hsl(${hue + turn * side} 85% ${light + 34}% / .5)`; f.lineWidth = 1; f.stroke();
    });
    // Darker where the text is, so that it can be read whatever moves behind it.
    const tall = stage.offsetTop / h * H, rx = Math.min(W * .62, 150);
    f.save(); f.translate(W / 2, tall * .5); f.scale(rx, tall * .72);
    const shade = f.createRadialGradient(0, 0, 0, 0, 0, 1);
    shade.addColorStop(0, `hsl(${hue + 40 * side} 60% 9% / .78)`); shade.addColorStop(.6, `hsl(${hue + 40 * side} 60% 9% / .6)`); shade.addColorStop(1, `hsl(${hue + 40 * side} 60% 9% / 0)`);
    f.fillStyle = shade; f.fillRect(-1, -1, 2, 2); f.restore();

    l.clearRect(0, 0, w, h);
    const size = clamp(w * .16, 110, 230), wide = size * .62, way = w + wide * 3, head = (t * 230) % (way * 1.15) - wide;
    const path = new Path2D();
    for (let x = -6; x <= w + 6; x += 2) {
      const near = Math.exp(-(((x - at.x * w) / (size * .55)) ** 2)) * at.push;
      const up = beat((x - head) / wide) * size * .5 + (noise(x / size * 13 + t * 5, 21) - .3) * size * 1.1 * near + noise(x / size * 6 + t * .6, 4) * size * .06;
      path.lineTo(x, base - up);
    }
    const area = new Path2D(path), fill = l.createLinearGradient(0, base - size * .5, 0, base + size * 1.4);
    area.lineTo(w + 6, h); area.lineTo(-6, h);
    fill.addColorStop(0, 'rgb(255 255 255 / .16)'); fill.addColorStop(1, 'rgb(255 255 255 / 0)');
    l.fillStyle = fill; l.fill(area);
    l.lineWidth = 2; l.lineJoin = 'round'; l.strokeStyle = '#fff'; l.stroke(path);
  };

  const loop = now => {
    if (!running) return;
    requestAnimationFrame(loop);
    if (now - last < 15) return;
    const dt = Math.min(.05, (now - last) / 1000);
    last = now; t += dt;
    at.x += (at.to - at.x) * Math.min(1, dt * 7);
    at.push *= Math.exp(-dt * 1.5);
    hue += ((aim - hue + 540) % 360 - 180) * Math.min(1, dt * 5);
    draw();
  };
  const go = () => {
    const should = visible && !quiet && !document.hidden;
    if (should && !running) { running = true; last = performance.now(); requestAnimationFrame(loop); }
    running = should;
    if (!should && w) draw();
  };
  onAccent.push(() => { aim = hueOf(); side = +getComputedStyle(root).getPropertyValue('--turn'); at.push = 1; if (!running) { hue = aim; draw(); } });
  onMotion.push(go);
  document.addEventListener('visibilitychange', go);
  new IntersectionObserver(([e]) => { visible = e.isIntersecting; go(); }).observe(hero);
  new ResizeObserver(() => { measure(); draw(); }).observe(hero);
  hero.addEventListener('pointermove', e => {
    const x = e.clientX / w;
    at.push = Math.min(1, at.push + Math.abs(x - at.to) * 5);
    at.to = x;
  });
  hero.addEventListener('pointerdown', e => { at.to = e.clientX / w; at.push = 1; });
}

/* A working copy of the Monitor page: the last day of a made-up PC. Times are minutes before now. */
{
  const tc = $('.tc'), graph = $('.graph'), canvas = $('canvas', graph), list = $('.apps'), tip = $('.tc-tip'), look = $('.look'), pin = $('.pin');
  const icon = name => `<svg aria-hidden="true"><use href="#i-${name}"/></svg>`;
  // Name, icon, color, then the everyday use: CPU and GPU in %, memory in MB, disk and network in KB/s.
  const APPS = [
    ['Harbor Browser', 'global', '#2f7be6', 3.1, 1.4, 2900, 260, 340], ['Update Helper', 'refresh', '#e8713a', 0, 0, 118, 0, 0],
    ['Comet Courier', 'play', '#7a4fe0', 0, 0, 0, 0, 0], ['Video Editor', 'camera', '#d9466f', 1.2, .9, 3300, 900, 0],
    ['Chat Room', 'user', '#2fa36b', .95, .4, 640, 20, 60], ['Cloud Drive', 'server_minimalistic', '#2396c8', .7, 0, 380, 700, 420],
    ['Music Room', 'microphone', '#c94bb8', .6, .1, 410, 90, 40], ['Mail Room', 'bell', '#d39a1e', .25, 0, 360, 12, 9],
    ['Code Bench', 'file', '#4458d0', .45, .2, 980, 40, 2], ['Plain Notes', 'check', '#5b8c2a', .12, 0, 140, 4, 0],
    ['Backup', 'database', '#5f6f86', 0, 0, 41, 0, 0], ['Keyboard Lights', 'keyboard', '#1f9c93', .08, 0, 60, 0, 0],
    // Those of Windows, which the list leaves out at first.
    ['System', '', '', .7, 0, 200, 160, 0], ['Memory Compression', '', '', .1, 0, 900, 0, 0], ['Desktop Window Manager', '', '', .85, 2.1, 190, 0, 0],
    ['Audio Engine', '', '', .3, 0, 28, 0, 0], ['Search Indexer', '', '', .15, 0, 95, 60, 0], ['Shell', '', '', .45, .3, 310, 12, 0],
  ];
  const OWN = 12, OFF = [-1080, -660], ON = 1440 - (OFF[1] - OFF[0]), BREAK = 28;
  // App, from, to, then what it uses: CPU, GPU, memory, disk, network. The first three slow the PC down.
  const BUSY = [
    [5, -1272, -1246, 91, 0, 700, 98e3, 9200], [1, -532, -506, 88, 0, 640, 61e3, 0], [0, -302, -274, 90, 6, 7400, 1800, 700],
    [8, -1396, -1362, 52, 0, 1900, 2400, 0], [3, -1168, -1118, 50, 34, 5200, 5100, 0], [0, -628, -596, 48, 9, 3300, 900, 1500],
    [8, -468, -412, 53, 0, 2100, 2900, 0], [2, -208, -128, 49, 88, 6100, 1400, 90], [3, -62, -34, 51, 41, 5000, 4300, 0],
  ];
  const SLOW = BUSY.slice(0, 3);
  // What each app uses of one thing. It takes a moment to begin and to end.
  const use = (t, what) => {
    const v = APPS.map((a, i) => a[3 + what] * (what === 2 ? .97 + .06 * noise(t / 90, i) : .6 + .5 * noise(t / 21, i * 7 + what) + .4 * noise(t / 2.7, i * 5 + what)));
    for (const [app, from, to, ...much] of BUSY) {
      if (t <= from || t >= to) continue;
      const slow = much[0] > 80, on = clamp(Math.min(t - from, to - t) / (slow ? 3 : 1), 0, 1);
      v[app] = Math.max(v[app], much[what] * on * (slow || what === 2 ? .97 + .06 * noise(t / 4, app) : .62 + .5 * noise(t / 2.9, from)));
    }
    return v;
  };
  const sum = v => v.reduce((a, b) => a + b, 0);
  const KB = v => {
    let i = 0;
    for (; v >= 1000 && i < 2; i++) v /= 1024;
    return `${v < 9.95 ? v.toFixed(1) : Math.round(v)} ${['KB', 'MB', 'GB'][i]}`;
  };
  const pct = v => `${v.toFixed(1)}%`, rate = v => (v < .5 ? '0' : `${KB(v)}/s`), size = v => KB(v * 1024), deg = v => `${Math.round(v)} °C`;
  const heatOf = (t, of) => 45.5 + .37 * Math.min(100, sum(use(t, of))) + 2 * noise(t / 25, 90 + of);
  // One tab each. `worth` is from where on it is said who it was; `high` is what makes a number stand out.
  const TABS = {
    Processes: { wide: 81, all: () => 164, text: v => v, hint: 'In the app, this shows how many processes ran at any time.' },
    CPU: { wide: 62, of: 0, all: t => Math.min(100, sum(use(t, 0))), text: pct, top: 100, ends: ['100%', '0%'], share: 100, worth: 15, high: [5, 20], heat: 1 },
    Memory: { wide: 70, room: 55, of: 2, all: t => sum(use(t, 2)) + 3100, text: size, top: 24576, ends: ['24 GB', '0 GB'], share: 32768, high: [300, 1024] },
    Disk: { wide: 82, room: 67, of: 3, all: t => sum(use(t, 3)), text: rate, top: 102400, mid: 10240, ends: ['100 MB/s', '0', '10 MB/s'], worth: 5120, high: [1024, 10240] },
    GPU: { wide: 61, of: 1, all: t => Math.min(100, sum(use(t, 1))), text: pct, top: 100, ends: ['100%', '0%'], share: 100, worth: 15, high: [5, 20], heat: 1 },
    Net: { wide: 82, room: 67, of: 4, all: t => sum(use(t, 4)), text: rate, top: 10240, mid: 2048, ends: ['10 MB/s', '0', '2.0 MB/s'], worth: 500, high: [1024, 10240] },
    Temp: { wide: 57, of: 0, all: t => heatOf(t, 0), text: deg, top: 100, ends: ['100 °C', '0 °C'], share: 100, high: [5, 20] },
    Power: { wide: 75, all: t => 62 + 1.35 * Math.min(100, sum(use(t, 0))) + 1.9 * sum(use(t, 1)), text: v => `~${Math.round(v)} W`, clip: 'power' },
  };
  const now = new Date(), two = n => String(n).padStart(2, '0');
  const dateAt = t => new Date(+now + t * 6e4);
  const clock = t => { const d = dateAt(t); return `${two(d.getHours())}:${two(d.getMinutes())}`; };
  const dayOf = t => dateAt(t).toLocaleDateString('en-US', { month: 'short', day: 'numeric' });

  let tab = 'CPU', pinned = null, live = 0, search = '', hide = true, part = 1, u = 1, plot = { x: 0, w: 1 };
  const onX = t => plot.x + (t <= OFF[0] ? t + 1440 : t >= OFF[1] ? t + ON : OFF[0] + 1440) / ON * (plot.w - BREAK) + (t >= OFF[1] ? BREAK : t > OFF[0] ? BREAK / 2 : 0);
  const atX = x => {
    const k = ON / (plot.w - BREAK), left = clamp((x - plot.x) * k - 1440, -1440, 0);
    if (left < OFF[0]) return left;
    const right = (x - plot.x - BREAK) * k - ON;
    return right > OFF[1] ? Math.min(0, right) : x - plot.x - (OFF[0] + 1440) / k < BREAK / 2 ? OFF[0] - 1 : OFF[1] + 1;
  };

  // The colors of a temperature: cool up to 40 °C, red from 95 °C on.
  const HEAT = [[40, [108, 178, 255]], [67.5, [240, 196, 82]], [95, [255, 107, 107]]];
  const tone = v => {
    const [a, b] = v < 67.5 ? HEAT : HEAT.slice(1), k = clamp((v - a[0]) / (b[0] - a[0]), 0, 1);
    return `rgb(${a[1].map((c, i) => Math.round(c + (b[1][i] - c) * k))})`;
  };
  const DIM = '#c1bfcc', STEP = 3, TOP = 8, HIGH = 119, BASE = TOP + HIGH;
  const heightOf = ({ top, mid }) => v => BASE - HIGH * clamp(mid ? (v < mid ? v / mid / 2 : .5 + (v - mid) / (top - mid) / 2) : v / top, 0, 1);

  // One line in steps for each stretch without a gap, as the app draws it.
  const steps = f => [[-1440, OFF[0]], [OFF[1], 0]].map(([from, to]) => {
    const out = [];
    for (let t = from; t < Math.min(to, -1440 + part * 1440); t += STEP) out.push([onX(t + (t === from) * .01), onX(Math.min(to - .01, t + STEP)), f(t + STEP / 2)]);
    return out;
  }).filter(s => s.length);
  const trace = (c, run, y, first) => {
    if (first) c.moveTo(run[0][0], y(run[0][2]));
    run.forEach(([a, b, v], i) => {
      const at = y(v), before = i ? y(run[i - 1][2]) : at, after = i + 1 < run.length ? y(run[i + 1][2]) : at;
      const r = Math.min(3, (b - a) / 2);
      c.arcTo(a, at, b, at, Math.min(r, Math.abs(at - before) / 2));
      c.arcTo(b, at, b, after, Math.min(r, Math.abs(after - at) / 2));
      c.lineTo(b, i + 1 < run.length ? (at + after) / 2 : at);
    });
  };
  const down = (c, stops, y0 = TOP, y1 = BASE) => {
    const g = c.createLinearGradient(0, y0, 0, y1);
    stops.forEach(([at, color]) => g.addColorStop(at, color));
    return g;
  };
  const stroke = (c, color, width, path) => { c.beginPath(); path(); c.strokeStyle = color; c.lineWidth = width; c.stroke(); };
  const area = (c, runs, y, fill, base = BASE) => {
    for (const run of runs) {
      c.beginPath(); c.moveTo(run[0][0], base); c.lineTo(run[0][0], y(run[0][2])); trace(c, run, y);
      c.lineTo(run.at(-1)[1], base); c.closePath(); c.fillStyle = fill; c.fill();
    }
  };
  const sized = (el, w, h) => {
    const dpr = Math.min(devicePixelRatio, 2) * u, c = el.getContext('2d');
    el.width = Math.round(w * dpr); el.height = Math.round(h * dpr);
    c.setTransform(dpr, 0, 0, dpr, 0, 0);
    c.lineJoin = c.lineCap = 'round';
    return c;
  };

  const paint = () => {
    u = graph.clientHeight / 153;
    if (!u) return;
    const glow = getComputedStyle(root).getPropertyValue('--b').trim(), W = graph.clientWidth / u, small = W < 560;
    const T = TABS[tab], y = heightOf(T), c = sized(canvas, W, 153);
    plot = { x: T.heat ? (small ? 38 : 44) : 0 }; plot.w = W - plot.x - (small ? 46 : 68);
    c.font = '12px Roboto, "Segoe UI", sans-serif';
    c.textBaseline = 'middle';
    const say = (text, x, at, align, color = DIM) => { c.textAlign = align; c.fillStyle = color; c.fillText(text, x, at); };
    say(T.ends[0], W, TOP, 'right'); say(T.ends[1], W, BASE, 'right');
    if (T.mid) {
      say(T.ends[2], W, TOP + HIGH / 2, 'right');
      c.setLineDash([1, 3]); stroke(c, DIM, 1, () => { c.moveTo(plot.x, TOP + HIGH / 2); c.lineTo(plot.x + plot.w, TOP + HIGH / 2); }); c.setLineDash([]);
    }
    // Where the PC was off.
    const off = onX((OFF[0] + OFF[1]) / 2);
    c.setLineDash([1, 3]); stroke(c, DIM, 1, () => { for (const x of [-14, 11]) { c.moveTo(off + x, BASE); c.lineTo(off + x + 3, BASE); } }); c.setLineDash([]);
    c.save(); c.translate(off - 7, BASE - 7); c.scale(14 / 24, 14 / 24); c.strokeStyle = DIM; c.lineWidth = 1.5; c.stroke(PLUG); c.restore();

    const hot = [100, 95, 67.5, 40, tab === 'Temp' ? 0 : 20], all = tab === 'Net' ? t => T.all(t) * .9 : T.all, runs = steps(all);
    const warm = low => down(c, hot.map(v => [(100 - v) / (100 - low), tone(v)]));
    const line = tab === 'Temp' ? warm(0) : glow;
    // How high it went within each step, then the area, then the line.
    if (tab !== 'Memory') {
      c.fillStyle = tab === 'Temp' ? 'rgb(240 196 82 / .19)' : `${glow}30`;
      for (const run of runs) for (const [a, b, v] of run) { const high = y(v * (1 + (tab === 'Temp' ? .04 : .2) * hash(Math.round(a * 9), 5))); c.fillRect(a, high, b - a, y(v) - high); }
    }
    area(c, runs, y, down(c, tab === 'Temp' ? [[0, 'rgb(255 107 107 / .35)'], [.35, 'rgb(240 196 82 / .2)'], [1, 'rgb(108 178 255 / .03)']] : [[0, `${glow}58`], [1, `${glow}08`]]));
    for (const run of runs) stroke(c, line, 1, () => trace(c, run, y, true));
    if (tab === 'Net') for (const run of steps(t => all(t) * .11)) stroke(c, '#f0c452', 1, () => trace(c, run, y, true));
    if (T.heat) {
      const yOf = v => BASE - HIGH * (v - 20) / 80, warmth = warm(20);
      for (const run of steps(t => heatOf(t, T.of))) {
        const path = () => { c.moveTo(run[0][0], yOf(run[0][2])); for (const [a, b, v] of run) c.lineTo((a + b) / 2, yOf(v)); c.lineTo(run.at(-1)[1], yOf(run.at(-1)[2])); };
        stroke(c, '#121318', 3.5, path); stroke(c, warmth, 1.5, path);
      }
      const v = heatOf(0, T.of), at = clamp(yOf(v), TOP + 16, BASE - 16);
      say('100 °C', 0, TOP, 'left'); say('20 °C', 0, BASE, 'left'); say(deg(v), W, at, 'right', tone(v));
    }
    if (part === 1) { c.fillStyle = tab === 'Temp' ? tone(all(0)) : glow; c.beginPath(); c.arc(plot.x + plot.w, y(all(0)), 2.5, 0, 7); c.fill(); }
    // What was found is an event of the app now.
    for (const i of got) { c.fillStyle = DIM; c.beginPath(); c.arc(onX((SLOW[i][1] + SLOW[i][2]) / 2), BASE, 3, 0, 7); c.fill(); }
    // Every second hour, as far as there is room. The date stands where a new one begins.
    let end = plot.x - 20, day = dayOf(-1440);
    for (let t = -1440 + (60 - dateAt(-1440).getMinutes()) % 60; t <= 0; t += 60) {
      if (dateAt(t).getHours() % 2 || t > OFF[0] - 10 && t < OFF[1] + 10) continue;
      const x = onX(t), text = dayOf(t) === day ? clock(t) : `${dayOf(t)} ${clock(t)}`, wide = c.measureText(text).width / 2;
      if (x - wide < end + 26 || x + wide > W) continue;
      say(text, x, BASE + 17, 'center');
      end = x + wide; day = dayOf(t);
    }

    const mini = $('.tc-over canvas'), mw = mini.clientWidth / u, mh = mini.clientHeight / u;
    if (!mw) return;
    const m = sized(mini, mw, mh), was = plot, flat = v => mh - 3 - (mh - 9) * (BASE - y(v)) / HIGH;
    plot = { x: 0, w: mw };
    const pale = steps(all);
    area(m, pale, flat, down(m, [[0, `${glow}40`], [1, `${glow}08`]], 0, mh), mh - 3);
    for (const run of pale) stroke(m, `${glow}80`, 1, () => trace(m, run, flat, true));
    plot = was;
  };
  const PLUG = new Path2D('M12 14.875V19.539C12 20.569 11.163 21.423 10.162 21.22C5.934 20.36 2.75 16.593 2.75 12.077C2.75 6.926 6.891 2.75 12 2.75C17.109 2.75 21.25 6.926 21.25 12.077C21.25 15.769 19.123 18.96 16.037 20.471M9.225 11.815C9.225 11.406 9.556 11.075 9.965 11.075H14.035C14.444 11.075 14.775 11.406 14.775 11.815V12C14.775 13.533 13.533 14.775 12 14.775C10.467 14.775 9.225 13.533 9.225 12V11.815ZM13.388 11.075V9.225M10.613 11.075V9.225');

  [$('.tc-over').firstElementChild, $('.tc-over').lastElementChild].forEach((s, i) => { const t = i ? 0 : -1440; s.textContent = `${dayOf(t)} ${clock(t)}`; });

  const tabs = Object.entries(TABS).map(([name, T]) => {
    const b = document.createElement('button');
    b.type = 'button';
    b.innerHTML = `<span>${name}</span><i></i>`;
    b.style.setProperty('--wide', T.wide);
    b.lastChild.style.fontStyle = 'normal';
    if (T.hint) b.dataset.hint = T.hint;
    else if (T.clip) b.dataset.clip = T.clip;
    else b.onclick = () => { tab = name; paint(); show(); };
    $('.tc-tabs').append(b);
    return b;
  });
  const tile = ([, name, color]) => (name ? `<div class="tile" style="--c:${color}">${icon(name)}</div>` : '<div class="tile" style="--c:#3a3c4a"></div>');
  const rows = APPS.map(app => {
    const li = document.createElement('li');
    li.dataset.hint = 'In the app, a click on an app lets you end it, suspend it or keep it in check, and shows its details.';
    li.innerHTML = `${tile(app)}<span>${app[0]}</span><div class="meter"><span></span></div><b></b>`;
    list.append(li);
    return li;
  });
  const none = document.createElement('li');
  none.className = 'empty';
  none.textContent = 'No app has this name';
  list.append(none);

  const got = new Set(), slots = $$('.hunt button'), clue = $('.clue');
  const best = v => v.map((_, i) => i).sort((a, b) => v[b] - v[a]);
  const sentence = (t, v, all) => {
    const T = TABS[tab], past = pinned !== null, [first] = best(v), when = past ? ` at ${clock(t)}:00` : '', name = APPS[first][0];
    if (tab === 'Memory') return `of 32 GB, ${name} ${past ? 'held' : 'holds'} the most${when}`;
    if (!T.worth || all < T.worth) return `Nothing unusual${when}`;
    return v[first] >= sum(v) / 2 ? `${name} ${past ? 'used' : 'uses'} most of it${when}` : `Several apps ${past ? 'used' : 'use'} it, ${name} the most${when}`;
  };
  const show = () => {
    const T = TABS[tab], t = pinned ?? live, v = use(t, T.of), all = T.all(t), text = T.text(all), what = sentence(t, v, all);
    tabs.forEach((b, i) => {
      const [name, { all, text }] = Object.entries(TABS)[i];
      b.lastChild.textContent = text(all(live));
      b.setAttribute('aria-pressed', name === tab);
    });
    if (tab === 'Net') $('.num').innerHTML = `<span><svg viewBox="0 0 24 24" style="color:#f0c452"><path d="M12 20V4M5 11l7-7 7 7"/></svg>${rate(all * .1)}</span><span><svg viewBox="0 0 24 24" style="color:var(--glow)"><path d="M12 4v16M5 13l7 7 7-7"/></svg>${rate(all * .9)}</span>`;
    else $('.num').textContent = text;
    $('.who').textContent = what;
    $('.tc-main').hidden = pinned === null;
    $('.tc-head .tc-pill').hidden = tab !== 'CPU';
    pin.hidden = pinned === null;
    pin.style.transform = `translateX(${onX(t) * u}px)`;
    $('.by').textContent = tab === 'Temp' ? 'CPU' : tab;

    const key = `<i style="width:calc(12*var(--u));height:calc(3*var(--u));background:`, dot = `<i style="width:calc(8*var(--u));height:calc(8*var(--u));background:`;
    const fact = (name, value) => `<span>${name} <b>${value}</b></span>`, warm = T.heat ? heatOf(live, T.of) : 0;
    $('.facts').innerHTML = (warm ? `<span>${key}${tone(warm)}"></i><b>${deg(warm)}</b></span>` : '') + {
      CPU: fact('Processes', 164) + fact('Threads', 2480 + Math.round(6 * noise(live, 3))) + fact('Handles', 81200 + Math.round(90 * noise(live, 4))),
      Memory: fact('Promised to apps', '21 GB') + fact('Cached', '9.0 GB') + fact('Hardware reserved', '300 MB'),
      Disk: fact('Read', rate(TABS.Disk.all(live) * .75)) + fact('Write', rate(TABS.Disk.all(live) * .25)) + fact('Active', '0.8%'),
      GPU: fact('Graphics memory', '2.1 GB of 16 GB') + '<span><b>Graphics card</b></span>',
      Net: `<span>${dot}#f0c452"></i>Sent</span><span>${dot}var(--glow)"></i>Received</span>`,
      Temp: '<span>Apps by CPU use</span>',
    }[tab];

    list.style.setProperty('--room', T.room ?? 45);
    let at = 0;
    for (const i of best(v)) {
      const li = rows[i], on = (i < OWN || !hide || search) && APPS[i][0].toLowerCase().includes(search) && (v[i] >= .05 || search);
      li.style.opacity = +!!on;
      li.style.pointerEvents = on ? '' : 'none';
      li.ariaHidden = !on;
      if (!on) continue;
      li.style.transform = `translateY(${at++ * 100}%)`;
      li.style.setProperty('--w', v[i] >= T.high[1] ? 700 : v[i] >= T.high[0] ? 500 : 400);
      $('.meter span', li).style.setProperty('--v', v[i] / (T.share ?? all));
      li.lastElementChild.textContent = (tab === 'Temp' ? pct : T.text)(v[i]);
    }
    none.hidden = at > 0;
    graph.ariaValueNow = Math.round(Math.min(0, t));
    graph.ariaValueText = `${pinned === null ? 'Now' : clock(t)}: ${text}. ${what}`;
  };

  // What is under the pointer, beside its line.
  const hover = (t, x) => {
    look.style.opacity = 1;
    look.style.transform = `translateX(${x * u}px)`;
    const T = TABS[tab], v = use(t, T.of), order = best(v), text = tab === 'Temp' ? pct : T.text, rest = order.slice(5).filter(i => v[i] >= .05);
    const p = (a, b, how = '') => `<p class="${how}"><span>${a}</span>${b}</p>`;
    tip.innerHTML = p(`${dayOf(t)} ${clock(t)}`, T.text(T.all(t)), 's') + (T.heat ? p(`${tab} temperature`, deg(heatOf(t, T.of)), 's') : '')
      + order.slice(0, 5).map(i => p(APPS[i][0], text(v[i]))).join('') + p(`Click graph to see ${rest.length} others`, text(sum(rest.map(i => v[i]))), 's end');
    tip.hidden = false;
    const side = graph.offsetLeft / u, wide = graph.clientWidth / u;
    tip.style.left = `${(x > 340 || x > wide / 2 ? side + x - 325 : side + x + 16) * u}px`;
  };
  const leave = () => { look.style.opacity = 0; tip.hidden = true; };

  const go = to => {
    pinned = to;
    const i = to === null ? -1 : SLOW.findIndex(([, a, b]) => to > a - 5 && to < b + 5);
    if (i >= 0) {
      if (Math.min(100, sum(use(to, 0))) < 85) pinned = (SLOW[i][1] + SLOW[i][2]) / 2;
      const [app] = SLOW[i], first = !got.has(i);
      got.add(i);
      if (first) {
        const b = slots[got.size - 1], mid = (SLOW[i][1] + SLOW[i][2]) / 2;
        b.innerHTML = `${tile(APPS[app])}${APPS[app][0]}, ${clock(mid)}`;
        b.disabled = false;
        b.onclick = () => { tab = 'CPU'; go(mid); };
        if (got.size === 3) setTimeout(notify, 900, 'You found all three', 'On your own PC you do not have to look. Task Control writes down each slowdown, with the name of the app.');
      }
      clue.textContent = got.size === 3 ? `All three found. The last one was ${APPS[app][0]}.` : `Yes, that was ${APPS[app][0]}. ${3 - got.size === 1 ? 'One' : 'Two'} left.`;
    } else if (to !== null && got.size < 3) {
      clue.textContent = sum(use(to, 0)) > 25 ? 'Busy, but nothing had to wait. A slow moment reaches the top.' : 'All calm here. A slow moment reaches the top.';
    }
    paint(); show();
  };
  const under = e => { const x = (Math.floor(e.clientX) - graph.getBoundingClientRect().left) / u; return [x, atX(x)]; };
  graph.addEventListener('pointermove', e => {
    const [x, t] = under(e);
    if (e.pointerType !== 'mouse') { if (e.isPrimary) go(t); } else if (x >= plot.x && x <= plot.x + plot.w) hover(t, x); else leave();
  });
  graph.addEventListener('pointerleave', leave);
  graph.addEventListener('click', e => go(under(e)[1]));
  graph.addEventListener('blur', leave);
  graph.addEventListener('keydown', e => {
    const by = { ArrowLeft: -6, ArrowDown: -6, ArrowRight: 6, ArrowUp: 6, PageDown: -60, PageUp: 60, Home: -1440, End: 1440 }[e.key];
    if (!by) return;
    e.preventDefault();
    let to = clamp((pinned ?? 0) + by, -1440, 0);
    if (to > OFF[0] && to < OFF[1]) to = by < 0 ? OFF[0] - 1 : OFF[1] + 1;
    go(to === 0 ? null : to);
  });
  $('.tc-main').onclick = () => { go(null); graph.focus({ preventScroll: true }); };
  $('.seek input').oninput = e => { search = e.target.value.trim().toLowerCase(); show(); };
  $('.hide input').onchange = e => { hide = e.target.checked; show(); };

  new ResizeObserver(() => { paint(); show(); }).observe(graph);
  document.fonts.load('12px Roboto').then(paint);
  onAccent.push(paint);

  // While it can be seen, it goes on: the values of now change each second. First it draws itself once.
  let near = false, drawn = quiet;
  if (!quiet) part = 0;
  new IntersectionObserver(([e]) => {
    near = e.isIntersecting;
    if (!near || drawn) return;
    drawn = true;
    const from = performance.now();
    const grow = time => {
      const x = quiet ? 1 : Math.min(1, (time - from) / 1300);
      part = 1 - (1 - x) ** 3;
      paint();
      if (x < 1) requestAnimationFrame(grow);
    };
    requestAnimationFrame(grow);
  }, { threshold: .3 }).observe(graph);
  setInterval(() => { if (near && !quiet && !document.hidden) { live += .7; show(); } }, 1000);
}

// A phone cannot run it, but it can send the link to the PC.
const phone = /Android|iPhone|iPad/.test(navigator.userAgent) || navigator.maxTouchPoints > 1 && /Mac/.test(navigator.platform);
if (phone) $$('.get .label').forEach(l => { l.textContent = l.closest('.taskbar') ? 'Send to PC' : 'Send to my PC'; l.nextElementSibling?.remove(); });

/* Buttons that lead to a clip, and those that only the app has. */
document.addEventListener('click', e => {
  const b = e.target.closest('[data-clip], [data-hint]');
  if (b?.dataset.clip) enlarge($(`video[src$="/${b.dataset.clip}.mp4"]`));
  else if (b) notify($('span', b)?.textContent.replace(/:.*/, '') || b.textContent.trim(), b.dataset.hint);
  else if (phone && e.target.closest('.taskbar .get, .large.get')) {
    e.preventDefault();
    const link = location.href.split('#')[0];
    if (navigator.share) navigator.share({ title: document.title, url: link }).catch(() => {});
    else navigator.clipboard?.writeText(link).then(() => notify('Link copied', 'Task Control runs on Windows 11. Open the link there to download it.', true));
  } else if (e.target.closest('a[href$="taskcontrol.exe"]')) notify('Your download starts', 'Open taskcontrol.exe when it is there. Windows may say that it does not know the app yet. Then choose More info and Run anyway.', true);
});

/* A notification. It leaves by itself, but not while it is pointed at or used. */
const toast = $('.toast');
let leave;
const away = () => { clearTimeout(leave); leave = setTimeout(() => { toast.hidden = true; }, 9000); };
function notify(title, text, plain) {
  $('p b', toast).textContent = title;
  $('p span', toast).textContent = text;
  $('.get', toast).hidden = !!plain;
  toast.hidden = false;
  away();
}
$('header button', toast).onclick = () => { toast.hidden = true; };
toast.onpointerenter = toast.onfocusin = () => clearTimeout(leave);
toast.onpointerleave = toast.onfocusout = away;

/* What is chosen on the cards goes for this page, and is remembered. */
{
  const keep = (k, v) => { try { v === undefined || localStorage.setItem(k, v); return localStorage.getItem(k); } catch { return null; } };
  const choose = (what, value, save) => {
    const all = $$(`[data-${what}]`).filter(b => b.tagName === 'BUTTON');
    if (!all.some(b => b.dataset[what] === value)) return;
    all.forEach(b => b.setAttribute('aria-pressed', b.dataset[what] === value));
    root.dataset[what] = value;
    if (save) keep(what, value);
    onAccent.forEach(f => f());
  };
  for (const what of ['accent', 'theme']) {
    choose(what, keep(what));
    $$(`button[data-${what}]`).forEach(b => { b.onclick = () => choose(what, b.dataset[what], true); });
  }
}

/* The three keys, with the mouse, or the real ones. */
{
  const caps = $$('.caps button');
  const set = (b, on) => {
    b.setAttribute('aria-pressed', on);
    if (!caps.every(c => c.getAttribute('aria-pressed') === 'true')) return;
    setTimeout(() => {
      caps.forEach(c => c.setAttribute('aria-pressed', false));
      if (!box.open) enlarge($('.stage video'));
    }, 380);
  };
  caps.forEach(b => { b.onclick = () => set(b, b.getAttribute('aria-pressed') !== 'true'); });
  const real = down => e => { const b = caps.find(c => c.dataset.key === e.key); if (b && !e.repeat && !box.open) set(b, down); };
  addEventListener('keydown', real(true));
  addEventListener('keyup', real(false));
  addEventListener('blur', () => caps.forEach(c => c.setAttribute('aria-pressed', false)));
}

/* The privacy switches say what they would change. */
{
  const say = $('.leaves'), all = $$('.switch'), on = k => $(`[data-switch=${k}]`).getAttribute('aria-checked') === 'true';
  all.forEach(b => {
    b.onclick = () => {
      b.setAttribute('aria-checked', b.getAttribute('aria-checked') !== 'true');
      const out = [];
      if (on('updates')) out.push('Once a day Task Control asks GitHub for a new version. GitHub sees your internet address, nothing else.');
      if (on('ai')) out.push('What your AI reads goes to the company that runs it. Your user name is taken out of paths.');
      if (!out.length) out.push('With these settings, nothing leaves this PC.');
      if (!on('ask')) out.push('Apps are ended without a question.');
      say.textContent = out.join(' ');
    };
  });
}

/* The taskbar: the time, and how smoothly this page runs. */
{
  const [time, date] = $$('.clock span');
  const tick = () => {
    const now = new Date();
    time.textContent = now.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
    date.textContent = now.toLocaleDateString();
  };
  tick();
  setInterval(tick, 5000);

  const fps = $('.fps'), canvas = $('.meter-app canvas'), c = canvas.getContext('2d'), past = Array(16).fill(0);
  let frames = 0, from = 0, running = false;
  const count = now => {
    if (!running) return;
    requestAnimationFrame(count);
    if (!from) { from = now; frames = 0; return; }
    frames++;
    if (now - from < 500) return;
    const v = Math.round(frames * 1000 / (now - from));
    from = now; frames = 0;
    past.push(v); past.shift();
    fps.textContent = v;
    const most = Math.max(60, ...past), { width: w, height: h } = canvas;
    c.clearRect(0, 0, w, h);
    c.beginPath();
    past.forEach((p, i) => c.lineTo(i / (past.length - 1) * w, h - 4 - p / most * (h - 10)));
    c.strokeStyle = getComputedStyle($('.taskbar .get')).backgroundColor;
    c.lineWidth = 3; c.lineJoin = 'round'; c.stroke();
  };
  const go = () => {
    const should = !quiet && !document.hidden && canvas.offsetParent !== null;
    if (should && !running) { from = 0; running = true; requestAnimationFrame(count); }
    running = should;
  };
  onMotion.push(go);
  addEventListener('resize', go);
  document.addEventListener('visibilitychange', go);
  go();
}

/* Search in the features. */
{
  const q = $('#q'), out = $('.find output'), items = $$('.index li'), groups = $$('.index section');
  const text = items.map(li => `${li.textContent} ${li.closest('section').firstElementChild.textContent}`.toLowerCase());
  const look = () => {
    const words = q.value.toLowerCase().split(/\s+/).filter(Boolean);
    let n = 0;
    items.forEach((li, i) => { li.hidden = !words.every(w => text[i].includes(w)); n += !li.hidden; });
    groups.forEach(g => { g.hidden = !$('li:not([hidden])', g); });
    $('.none').hidden = n > 0;
    out.textContent = words.length ? `${n} of ${items.length}` : '';
  };
  q.oninput = look;
  q.onkeydown = e => { if (e.key === 'Escape') { q.value = ''; look(); } };
  look();
}

if (quiet) setQuiet(true);
