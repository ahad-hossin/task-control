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
    v.classList.toggle('seen', isIntersecting);
    if (isIntersecting) { seen.add(v); if (!quiet) play(v); } else { seen.delete(v); v.pause(); }
  }
}, { threshold: .15 });
const poster = v => { if (v.dataset.poster) { v.poster = v.dataset.poster; delete v.dataset.poster; } };
const close = new IntersectionObserver(all => {
  for (const { target: v, isIntersecting } of all) if (isIntersecting) { poster(v); close.unobserve(v); }
}, { rootMargin: '1000px' });
$$('video[data-poster]').forEach(v => close.observe(v));
$$('.clip video, .view video').forEach(v => watch.observe(v));

const box = $('.big-clip'), big = $('video', box);
const enlarge = small => {
  poster(small);
  big.poster = small.poster;
  big.src = small.currentSrc || small.src || $('source:last-child', small).src;
  big.currentTime = small.currentTime;
  box.showModal();
  box.focus(); // not the button, which would look chosen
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

/* What is chosen on the cards goes for this page, and is remembered. */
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

/* The app itself. It is loaded when it comes near. */
{
  const frame = $('.app-window'), canvas = $('canvas', frame), told = $('.try .sr');
  const names = $$('button[data-accent]').map(b => b.dataset.accent), night = matchMedia('(prefers-color-scheme: dark)');
  const dark = () => ({ light: false, dark: true })[root.dataset.theme] ?? night.matches;
  const accent = () => Math.max(0, names.indexOf(root.dataset.accent));
  const begin = async () => {
    const { start } = await import('./app.js');
    canvas.hidden = false;
    frame.classList.toggle('light', !dark());
    const app = await start(canvas, {
      dark: dark(), accent: accent(), still: quiet,
      on: {
        say: text => { told.textContent = text; },
        look: (now, n) => {
          if (now !== dark()) choose('theme', now ? 'dark' : 'light', true);
          if (n !== accent()) choose('accent', names[n], true);
        },
        window: what => {
          if (what !== 'maximize') notify('It stays open here', 'On your PC it closes, and goes on recording next to the clock.');
          else if (document.fullscreenElement) document.exitFullscreen();
          else frame.requestFullscreen?.().catch(() => {});
        },
      },
    });
    frame.classList.add('on');
    const look = () => { frame.classList.toggle('light', !dark()); app.look(dark(), accent()); };
    onAccent.push(look);
    night.addEventListener('change', look);
    return app;
  };
  const near = new IntersectionObserver(([e]) => {
    if (!e.isIntersecting) return;
    near.disconnect();
    begin().then(app => { app.press('CPU'); window.app = app; }, error => { canvas.hidden = true; console.error(error); });
  }, { rootMargin: '600px' });
  near.observe(frame);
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
  const q = $('#q'), out = $('.find output'), items = $$('.index li'), groups = $$('.index details');
  const text = items.map(li => `${li.firstChild.textContent} ${li.lastChild.textContent} ${$('summary b', li.closest('details')).textContent}`.toLowerCase());
  let searched = false;
  const look = () => {
    const words = q.value.toLowerCase().split(/\s+/).filter(Boolean);
    let n = 0;
    items.forEach((li, i) => { li.hidden = !words.every(w => text[i].includes(w)); n += !li.hidden; });
    // While searching, all that has a match is open. Else one at a time.
    groups.forEach(g => {
      g.hidden = !$('li:not([hidden])', g);
      words.length ? g.removeAttribute('name') : g.name = 'things';
      if (words.length || searched) g.open = words.length > 0 && !g.hidden;
    });
    searched = words.length > 0;
    $('.none').hidden = n > 0;
    out.textContent = words.length ? `${n} of ${items.length}` : '';
  };
  q.oninput = look;
  q.onkeydown = e => { if (e.key === 'Escape') { q.value = ''; look(); } };
  look();
}

if (quiet) setQuiet(true);
