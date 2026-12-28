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

/* The first screen: graphs of some calm days, which rise under the pointer. */
{
  const hero = $('.hero'), field = $('.field'), line = $('.line'), word = $('.word span');
  const f = field.getContext('2d'), l = line.getContext('2d');
  // Where, how high, how often, how fast, how light at the ridge and below.
  const DAYS = [
    [.14, .24, 3.1, .020, 36, 27],
    [.36, .26, 4.3, -.028, 31, 20],
    [.58, .24, 3.6, .036, 38, 22],
    [.80, .20, 5.2, -.044, 29, 15],
  ];
  // The color of the wallpaper, on its way to the chosen accent.
  const hueOf = () => +getComputedStyle(root).getPropertyValue('--hue');
  let hue = hueOf(), aim = hue;
  const at = { x: .7, y: .4, to: .7, push: 0 };
  let w = 0, h = 0, marks = null, visible = true, running = false, last = 0, t = 3;

  const measure = () => {
    const s = getComputedStyle(word), row = word.parentElement;
    w = hero.clientWidth; h = hero.clientHeight;
    field.width = Math.ceil(w / 5); field.height = Math.ceil(h / 5);
    const dpr = Math.min(devicePixelRatio, 2);
    line.width = w * dpr; line.height = h * dpr;
    l.setTransform(dpr, 0, 0, dpr, 0, 0);
    // The line goes on from the bar of the T and from the top of the l.
    l.font = `${s.fontSize} ${s.fontFamily}`;
    // Without how far the scroll has moved it.
    const b = word.getBoundingClientRect(), o = row.getBoundingClientRect(), size = parseFloat(s.fontSize);
    const x = b.left - o.left + row.offsetLeft, y = b.top - o.top + row.offsetTop;
    const all = l.measureText('l'), T = l.measureText('T');
    // The baseline: the middle of the line box, moved by what is above and below the letters.
    const base = y + b.height / 2 + (all.fontBoundingBoxAscent - all.fontBoundingBoxDescent) / 2;
    marks = {
      size, thick: Math.max(1.5, size * .03),
      left: [x + size * .05, base - T.actualBoundingBoxAscent + size * .015],
      right: [x + b.width + size * .045 - all.width * .5, base - all.actualBoundingBoxAscent + size * .05],
    };
  };

  const beat = u => { // one heartbeat, u in widths of it
    const g = (c, s, a) => a * Math.exp(-((u - c) ** 2) / (2 * s * s));
    return g(-.62, .11, .13) + g(-.2, .035, -.14) + g(0, .05, 1) + g(.17, .05, -.3) + g(.66, .15, .2);
  };

  const draw = () => {
    const W = field.width, H = field.height;
    f.fillStyle = `hsl(${hue} 76% 28%)`;
    f.fillRect(0, 0, W, H);
    DAYS.forEach(([y, high, often, speed, light, dark], i) => {
      f.beginPath();
      f.moveTo(0, H);
      for (let x = 0; x <= W; x += 3) {
        const u = x / W, far = (u - at.x) * w / Math.min(w, 900);
        const up = noise(u * often + t * speed * 4 + i * 9, i) * .7 + noise(u * often * 3.4 + t * speed * 7, i + 8) * .3;
        const rise = Math.exp(-far * far * 26) * (.05 + .16 * at.push);
        f.lineTo(x, (y + high * (.55 - up) - rise) * H);
      }
      f.lineTo(W, H);
      const g = f.createLinearGradient(0, (y - high) * H, 0, (y + .34) * H);
      g.addColorStop(0, `hsl(${hue - 2} 74% ${light}%)`); g.addColorStop(1, `hsl(${hue + 6} 80% ${dark}%)`);
      f.fillStyle = g;
      f.fill();
    });

    l.clearRect(0, 0, w, h);
    const { size, thick, left, right } = marks;
    const wide = size * .62, way = w + wide * 3, head = (t * 230) % (way * 1.15) - wide;
    l.lineWidth = thick; l.lineJoin = 'round'; l.strokeStyle = '#fff';
    const trace = (from, to, y, seam) => {
      l.beginPath();
      for (let x = from; ; x = Math.min(to, x + 2)) {
        const calm = clamp(Math.abs(x - seam) / (size * .3), 0, 1); // it meets the letter without a step
        const near = Math.exp(-(((x - at.x * w) / (size * .55)) ** 2)) * at.push;
        const shake = (noise(x / size * 13 + t * 5, 21) - .5) * size * 1.1 * near;
        const up = beat((x - head) / wide) * size * .42;
        const v = y - (up + shake) * calm;
        x === from ? l.moveTo(x, v) : l.lineTo(x, v);
        if (x >= to) break;
      }
      l.stroke();
    };
    trace(-4, left[0], left[1], left[0]);
    trace(right[0], w + 4, right[1], right[0]);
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
    if (!should && marks) draw();
  };
  const start = () => { measure(); draw(); go(); };
  onAccent.push(() => { aim = hueOf(); at.push = 1; if (!running && marks) { hue = aim; draw(); } });
  onMotion.push(go);
  document.addEventListener('visibilitychange', go);
  new IntersectionObserver(([e]) => { visible = e.isIntersecting; go(); }).observe(hero);
  hero.addEventListener('pointermove', e => {
    const x = e.clientX / w;
    at.push = Math.min(1, at.push + Math.abs(x - at.to) * 5);
    at.to = x;
  });
  hero.addEventListener('pointerdown', e => { at.to = e.clientX / w; at.push = 1; });
  let wait;
  addEventListener('resize', () => { clearTimeout(wait); wait = setTimeout(() => { measure(); draw(); }, 80); });
  document.fonts.load('100px Crimson', 'Task').then(start, start);
}

/* The graph to play with: a day of a made-up PC. */
{
  const toy = $('.toy'), graph = $('.graph'), canvas = $('canvas', graph), list = $('.apps');
  const cursor = $('.cursor'), flags = $('.flags'), found = $('.found');
  const c = canvas.getContext('2d');
  // Name, color, what it uses in %, seed.
  const APPS = [['Harbor Browser', '#2f7be6', 7], ['Video Editor', '#d9466f', 3], ['Chat Room', '#2fa36b', 2.4], ['Cloud Drive', '#2396c8', 1.8], ['Music Room', '#c94bb8', 1.5], ['Code Bench', '#4458d0', 1.2], ['Update Helper', '#e8713a', .2], ['Comet Courier', '#7a4fe0', 0]];
  // App, from, to in minutes, how much. The game is busy too, but does not slow anything.
  const BUSY = [[6, 560, 607, 80], [3, 806, 852, 74], [1, 1056, 1116, 84], [7, 1190, 1340, 44]];
  const SLOW = BUSY.slice(0, 3);
  const use = t => {
    const v = APPS.map(([, , base], i) => base * (.4 + 1.5 * noise(t / 38, i + 40) + .5 * noise(t / 7, i + 60)) * (t < 420 ? .35 : 1));
    for (const [app, from, to, much] of BUSY) {
      // It takes a moment to begin and to end.
      const on = clamp(Math.min(t - from, to - t) / 9, 0, 1);
      v[app] = Math.max(v[app], much * on * (.84 + .16 * noise(t / 5, app)));
    }
    return v;
  };
  const sum = v => Math.min(100, 3 + v.reduce((a, b) => a + b));
  const STEP = 3, day = Array.from({ length: 1440 / STEP + 1 }, (_, i) => sum(use(i * STEP)));
  const clock = t => `${String(Math.floor(t / 60)).padStart(2, '0')}:${String(Math.floor(t % 60)).padStart(2, '0')}`;
  const rows = APPS.map(([name, color]) => {
    const li = document.createElement('li');
    li.innerHTML = '<i></i><span></span><div class="meter"><span></span></div><b></b>';
    li.children[0].style.background = color;
    li.children[1].textContent = name;
    list.append(li);
    return li;
  });
  let t = 720, part = 1, w = 0, h = 0;
  const got = new Set();
  const top = v => (1 - v / 100) * (h - 8) + 4;

  const paint = () => {
    const glow = getComputedStyle(root).getPropertyValue('--b').trim();
    const dpr = Math.min(devicePixelRatio, 2);
    w = graph.clientWidth; h = graph.clientHeight;
    if (!w) return;
    canvas.width = w * dpr; canvas.height = h * dpr;
    c.setTransform(dpr, 0, 0, dpr, 0, 0);
    c.strokeStyle = 'rgb(255 255 255 / .08)';
    for (const y of [0, .5, 1]) { c.beginPath(); c.moveTo(0, y * (h - 1) + .5); c.lineTo(w, y * (h - 1) + .5); c.stroke(); }
    const n = Math.max(2, Math.round((day.length - 1) * part));
    const x = i => i / (day.length - 1) * w;
    const path = () => { c.beginPath(); for (let i = 0; i <= n && i < day.length; i++) c.lineTo(x(i), top(day[i])); };
    path(); c.lineTo(x(Math.min(n, day.length - 1)), h); c.lineTo(0, h); c.closePath();
    const g = c.createLinearGradient(0, 0, 0, h);
    g.addColorStop(0, `${glow}8c`); g.addColorStop(1, `${glow}0a`);
    c.fillStyle = g; c.fill();
    path(); c.strokeStyle = glow; c.lineWidth = 1.8; c.lineJoin = 'round'; c.stroke();
  };

  const show = () => {
    const v = use(t), all = sum(v);
    const order = v.map((x, i) => i).sort((a, b) => v[b] - v[a]);
    order.forEach((i, at) => {
      const li = rows[i];
      li.style.transform = `translateY(${at * 44}px)`;
      li.style.opacity = at < 5 ? 1 : 0;
      li.ariaHidden = at >= 5;
      $('.meter span', li).style.setProperty('--v', v[i] / 100);
      li.lastElementChild.textContent = `${v[i].toFixed(1)}%`;
    });
    const name = APPS[order[0]][0], much = `${Math.round(all)}%`;
    const what = all > 40 ? `${name} used most of it at ${clock(t)}` : `Nothing unusual at ${clock(t)}`;
    $('.num').textContent = much;
    $('.who').textContent = what;
    cursor.style.transform = `translateX(${t / 1440 * w}px)`;
    cursor.style.setProperty('--y', `${top(all)}px`);
    const tag = cursor.firstElementChild, room = 24;
    tag.textContent = clock(t);
    tag.style.left = `${clamp(0, room - t / 1440 * w, w - room - t / 1440 * w)}px`;
    graph.ariaValueNow = Math.round(t);
    graph.ariaValueText = `${much}. ${what}`;
  };

  const move = to => {
    t = clamp(to, 0, 1439);
    show();
    SLOW.forEach(([app, from, till], i) => {
      if (got.has(i) || t < from + 6 || t >= till - 6) return;
      got.add(i);
      const flag = document.createElement('span');
      flag.textContent = APPS[app][0];
      flag.style.left = `${(from + till) / 28.8}%`;
      flag.style.setProperty('--i', i);
      flags.append(flag);
      if (got.size === 3) { toy.classList.add('done'); setTimeout(notify, 900); }
      found.textContent = got.size === 3 ? 'All three found' : `${got.size} of 3 found`;
    });
  };
  const point = e => { const r = graph.getBoundingClientRect(); move((e.clientX - r.left) / r.width * 1440); };
  graph.addEventListener('pointermove', point);
  graph.addEventListener('pointerdown', point);
  graph.addEventListener('keydown', e => {
    const by = { ArrowLeft: -6, ArrowDown: -6, ArrowRight: 6, ArrowUp: 6, PageDown: -60, PageUp: 60, Home: -1440, End: 1440 }[e.key];
    if (!by) return;
    e.preventDefault();
    move(t + by);
  });
  new ResizeObserver(() => { paint(); show(); }).observe(graph);
  onAccent.push(paint);

  // It draws itself once, when it is first seen.
  if (!quiet) {
    part = 0;
    new IntersectionObserver(([e], me) => {
      if (!e.isIntersecting) return;
      me.disconnect();
      const from = performance.now();
      const grow = now => {
        const x = quiet ? 1 : Math.min(1, (now - from) / 1300);
        part = 1 - (1 - x) ** 3;
        paint();
        if (x < 1) requestAnimationFrame(grow);
      };
      requestAnimationFrame(grow);
    }, { threshold: .4 }).observe(graph);
  }
}

/* A notification. It leaves by itself, but not while it is pointed at or used. */
const toast = $('.toast');
let leave;
const away = () => { clearTimeout(leave); leave = setTimeout(() => { toast.hidden = true; }, 9000); };
function notify() { toast.hidden = false; away(); }
$('button', toast).onclick = () => { toast.hidden = true; };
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
