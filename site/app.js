// The real Task Control in a web page: its own code, built from `src` by web/build.py, with a PC
// that is made up. Here is only what Windows does for it elsewhere: drawing, fonts, time and input.

const ROBOTO = { ascent: 1900 / 2048, line: 2400 / 2048 }; // as DirectWrite reads the font
// It is never laid out for less, in DIPs. Below it gets smaller.
const LEAST = { w: 520, h: 480 };
// All other functions of Windows find nothing. Most of them say so with 0, but not these.
const NONE = [
  [/^Reg|Table$|^GetSecurityInfo$/, 2], [/^Nt/, 0xC0000034 | 0], [/^GetErrorInfo$/, 1],
  [/^CoCreateInstance|^RoGet|^SHGet|^SHEvaluate|^CoIncrement/, 0x80004005 | 0],
];
const utf8 = new TextDecoder(), utf16 = new TextDecoder('utf-16le');

/** Starts it in `canvas`. `on` gets what it wants from the page. */
export async function start(canvas, { dark, accent, still, on }) {
  const css = new Map(), widths = new Map(), icons = new Map(), made = new Map();

  // --- Drawing. `ctx` is what is drawn in, `inside` says whether an item has its clip and place. ---

  const screen = canvas.getContext('2d');
  const ruler = document.createElement('canvas').getContext('2d');
  let ctx = screen, inside = false;

  const color = c => {
    c >>>= 0;
    let s = css.get(c);
    if (!s) css.set(c, s = `rgb(${c >> 16 & 255} ${c >> 8 & 255} ${c & 255} / ${(c >>> 24) / 255})`);
    return s;
  };
  const font = (to, size, weight) => {
    to.font = `${weight} ${size}px "Roboto App"`;
    to.textRendering = 'geometricPrecision';
    to.fontKerning = 'normal';
  };
  const words = (p, n) => utf16.decode(new Uint8Array(memory.buffer, p, n * 2));
  const widthOf = (s, size, weight) => {
    const key = `${weight} ${size} ${s}`;
    let w = widths.get(key);
    if (w === undefined) {
      font(ruler, size, weight);
      if (widths.size > 6000) widths.clear();
      widths.set(key, w = ruler.measureText(s).width);
    }
    return w;
  };
  /** A line of text, its foot on a whole pixel as in Windows. */
  const write = (s, x, y) => {
    const { d, f } = ctx.getTransform();
    ctx.fillText(s, x, d ? (Math.round(y * d + f) - f) / d : y);
  };
  const box = (x, y, w, h, r) => {
    ctx.beginPath();
    ctx.roundRect(x, y, w, h, Math.max(0, Math.min(r, w / 2, h / 2)));
  };
  /** Where a long paragraph breaks: at spaces, and inside of a word that is longer than a line. */
  const wrap = (s, w, size, weight) => {
    const out = [];
    for (const all of s.split('\n')) {
      let line = '';
      for (let word of all.split(/(?<= )/)) {
        if (widthOf((line + word).trimEnd(), size, weight) <= w) { line += word; continue; }
        if (line) out.push(line);
        while (widthOf(word.trimEnd(), size, weight) > w && word.length > 1) {
          let n = word.length - 1;
          while (n > 1 && widthOf(word.slice(0, n), size, weight) > w) n--;
          out.push(word.slice(0, n));
          word = word.slice(n);
        }
        line = word;
      }
      out.push(line);
    }
    return out;
  };
  const sheet = (w, h) => Object.assign(document.createElement('canvas'), { width: w, height: h });

  const paint = {
    target(id, w, h) {
      if (!id) { ctx = screen; return; }
      if (!made.has(id)) made.set(id, { at: sheet(w, h) });
      ctx = made.get(id).at.getContext('2d', { willReadFrequently: true });
    },
    part(x, y, w, h, back) {
      ctx.save();
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.beginPath();
      ctx.rect(x, y, w, h);
      ctx.clip();
      ctx.clearRect(x, y, w, h);
      if (back >>> 24) { ctx.fillStyle = color(back); ctx.fillRect(x, y, w, h); }
    },
    part_end() {
      if (inside) ctx.restore();
      inside = false;
      ctx.restore();
    },
    item(zoom, x, y, l, t, r, b, alpha) {
      if (inside) ctx.restore();
      inside = true;
      ctx.save();
      ctx.lineCap = ctx.lineJoin = 'round';
      if (l > -1e5) {
        ctx.beginPath();
        ctx.rect(l, t, Math.max(0, r - l), Math.max(0, b - t));
        ctx.clip();
      }
      ctx.setTransform(zoom, 0, 0, zoom, x, y);
      ctx.globalAlpha = alpha;
    },
    round(x, y, w, h, r, c, width) {
      box(x, y, w, h, r);
      if (width) { ctx.lineWidth = width; ctx.strokeStyle = color(c); ctx.stroke(); }
      else { ctx.fillStyle = color(c); ctx.fill(); }
    },
    shaded(x, y, w, h, r, a, b, c, d) {
      const fade = (from, to) => {
        const g = ctx.createLinearGradient(0, y, 0, y + h);
        g.addColorStop(0, color(from));
        g.addColorStop(1, color(to));
        return g;
      };
      box(x, y, w, h, r);
      ctx.fillStyle = fade(a, b);
      ctx.fill();
      box(x + .5, y + .5, Math.max(0, w - 1), Math.max(0, h - 1), r - .5);
      ctx.lineWidth = 1;
      ctx.strokeStyle = fade(c, d);
      ctx.stroke();
    },
    line(x0, y0, x1, y1, c, width, dotted) {
      if (dotted) ctx.setLineDash([0, 3 * width]);
      ctx.lineWidth = width;
      ctx.strokeStyle = color(c);
      ctx.beginPath();
      ctx.moveTo(x0, y0);
      ctx.lineTo(x1, y1);
      ctx.stroke();
      if (dotted) ctx.setLineDash([]);
    },
    path(p, n, s, m, y0, y1, width) {
      const pts = new Float32Array(memory.buffer, p, n * 2);
      const at = new Float32Array(memory.buffer, s, m * 2), stops = new Uint32Array(memory.buffer, s, m * 2);
      let ink = color(stops[1]);
      if (m > 1) {
        ink = ctx.createLinearGradient(0, y0, 0, y1);
        for (let i = 0; i < m; i++) ink.addColorStop(at[i * 2], color(stops[i * 2 + 1]));
      }
      ctx.beginPath();
      ctx.moveTo(pts[0], pts[1]);
      for (let i = 2; i < n * 2; i += 2) ctx.lineTo(pts[i], pts[i + 1]);
      if (width) { ctx.lineWidth = width; ctx.strokeStyle = ink; ctx.stroke(); }
      else { ctx.fillStyle = ink; ctx.fill(); }
    },
    has_icon: i => icons.has(i),
    new_icon(i, d, n, width, fill, even) {
      const path = new Path2D(utf8.decode(new Uint8Array(memory.buffer, d, n)));
      icons.set(i, [...icons.get(i) ?? [], { path, width, fill, rule: even ? 'evenodd' : 'nonzero' }]);
    },
    icon(i, x, y, by, c) {
      ctx.translate(x, y);
      ctx.scale(by, by);
      ctx.fillStyle = ctx.strokeStyle = color(c);
      for (const { path, width, fill, rule } of icons.get(i)) {
        if (fill) ctx.fill(path, rule);
        if (width) { ctx.lineWidth = width; ctx.stroke(path); }
      }
    },
    text(p, n, x, y, w, h, size, weight, c, align) {
      let s = words(p, n), mine = widthOf(s, size, weight);
      ctx.beginPath();
      ctx.rect(x, y, w, h);
      ctx.clip();
      if (mine > w) {
        const end = widthOf('…', size, weight);
        let from = 0, to = s.length;
        while (from < to) {
          const mid = from + to + 1 >> 1;
          if (widthOf(s.slice(0, mid), size, weight) + end <= w) from = mid; else to = mid - 1;
        }
        s = s.slice(0, from) + '…';
        mine = widthOf(s, size, weight);
      }
      font(ctx, size, weight);
      ctx.fillStyle = color(c);
      const top = y + (h - ROBOTO.line * size) / 2;
      write(s, x + [0, (w - mine) / 2, w - mine][align], top + ROBOTO.ascent * size);
    },
    text_width: (p, n, size, weight) => widthOf(words(p, n), size, weight),
    lines(p, n, x, y, w, size, weight, line, base, c) {
      const all = wrap(words(p, n), w, size, weight);
      if (c) {
        font(ctx, size, weight);
        ctx.fillStyle = color(c);
        all.forEach((s, i) => write(s, x, y + i * line + base));
      }
      return all.length * line;
    },
    picture(id, p, w, h) {
      const from = new Uint8Array(memory.buffer, p, w * h * 4), to = new ImageData(w, h);
      for (let i = 0; i < from.length; i += 4) {
        const a = from[i + 3], by = a ? 255 / a : 0;
        to.data[i] = from[i + 2] * by;
        to.data[i + 1] = from[i + 1] * by;
        to.data[i + 2] = from[i] * by;
        to.data[i + 3] = a;
      }
      const at = sheet(w, h);
      at.getContext('2d').putImageData(to, 0, 0);
      made.set(id, { at });
    },
    forget(id) { made.delete(id); },
    read(id, p, w, h) {
      const from = made.get(id).at.getContext('2d').getImageData(0, 0, w, h).data;
      const to = new Uint8Array(memory.buffer, p, w * h * 4);
      for (let i = 0; i < from.length; i += 4) {
        const by = from[i + 3] / 255;
        to[i] = from[i + 2] * by;
        to[i + 1] = from[i + 1] * by;
        to[i + 2] = from[i] * by;
        to[i + 3] = from[i + 3];
      }
    },
    bitmap(id, sx, sy, sw, sh, x, y, w, h, smooth) {
      ctx.imageSmoothingEnabled = !!smooth;
      ctx.imageSmoothingQuality = 'high';
      ctx.drawImage(made.get(id).at, sx, sy, sw, sh, x, y, w, h);
    },
    glass(id, x, y, w, h, r, size) {
      const pic = made.get(id);
      if (!pic.wide) {
        // Its edge once more around it, so that nothing shines through at the edge of the window.
        const { at } = pic, more = pic.wide = sheet(at.width + 2, at.height + 2), to = more.getContext('2d');
        to.imageSmoothingEnabled = false;
        to.drawImage(at, 0, 0, more.width, more.height);
        to.drawImage(at, 1, 1);
      }
      const pattern = ctx.createPattern(pic.wide, 'no-repeat');
      // It lies still behind what moves.
      const m = ctx.getTransform(), by = size * zoom;
      pattern.setTransform(m.inverse().multiply(new DOMMatrix([by, 0, 0, by, -by, -by])));
      ctx.imageSmoothingEnabled = true;
      box(x, y, w, h, r);
      ctx.fillStyle = pattern;
      ctx.fill();
    },
  };

  // --- What it asks Windows for ---

  const held = new Set();
  const date = (p, at) => {
    const v = new Uint16Array(memory.buffer, p, 8);
    v.set(at);
  };
  const put = (s, p, n) => {
    if (s.length < n) new Uint16Array(memory.buffer, p, s.length + 1).set([...s, '\0'].map(c => c.charCodeAt(0)));
    return s.length;
  };
  const windows = {
    // SYSTEMTIME: year, month, day of the week, day, hour, minute, second, millisecond.
    SystemTimeToTzSpecificLocalTimeEx(_, from, to) {
      const [y, m, , d, h, min, s, ms] = new Uint16Array(memory.buffer, from, 8);
      const t = new Date(Date.UTC(y, m - 1, d, h, min, s, ms));
      date(to, [t.getFullYear(), t.getMonth() + 1, t.getDay(), t.getDate(), t.getHours(), t.getMinutes(), t.getSeconds(), ms]);
      return 1;
    },
    TzSpecificLocalTimeToSystemTimeEx(_, from, to) {
      const [y, m, , d, h, min, s, ms] = new Uint16Array(memory.buffer, from, 8);
      const t = new Date(y, m - 1, d, h, min, s, ms);
      date(to, [t.getUTCFullYear(), t.getUTCMonth() + 1, t.getUTCDay(), t.getUTCDate(), t.getUTCHours(), t.getUTCMinutes(), t.getUTCSeconds(), ms]);
      return 1;
    },
    RtlUpcaseUnicodeChar(c) {
      const up = String.fromCharCode(c).toUpperCase();
      return up.length === 1 ? up.charCodeAt(0) : c;
    },
    wcslen(p) {
      const all = new Uint16Array(memory.buffer, p);
      let n = 0;
      while (all[n]) n++;
      return n;
    },
    GetSystemWindowsDirectoryW: (p, n) => put('C:\\Windows', p, n),
    GetSystemDirectoryW: (p, n) => put('C:\\Windows\\System32', p, n),
    GetKeyState: vk => held.has(vk) ? -32768 : 0,
    GetDoubleClickTime: () => 500,
    PostMessageW(_, what, w) {
      const WM_SYSCOMMAND = 0x112;
      if (what === WM_SYSCOMMAND) on.window({ 0xF020: 'minimize', 0xF030: 'maximize', 0xF060: 'close' }[w]);
      return 1;
    },
  };

  const web = {
    clock: () => performance.now(),
    unix: () => Date.now(),
    fail: (p, n) => { throw new Error(utf8.decode(new Uint8Array(memory.buffer, p, n))); },
    say: (p, n) => on.say(utf8.decode(new Uint8Array(memory.buffer, p, n))),
  };

  // --- Start ---

  const FONTS = [400, 500, 700].map(w => new FontFace('Roboto App', `url(${new URL(`fonts/app-${w}.woff`, import.meta.url)})`, { weight: `${w}` }));
  // Packed by the build, since not every server packs it.
  const wasm = fetch(new URL('app.wasm.gz', import.meta.url)).then(r => {
    if (!r.ok) throw new Error(`app.wasm.gz: ${r.status}`);
    return new Response(r.body.pipeThrough(new DecompressionStream('gzip')), { headers: { 'Content-Type': 'application/wasm' } });
  });
  const [module] = await Promise.all([
    WebAssembly.compileStreaming(wasm),
    ...FONTS.map(f => f.load().then(f => document.fonts.add(f))),
  ]);
  const imports = { env: {}, canvas: {}, web: {} };
  for (const { module: from, name } of WebAssembly.Module.imports(module)) {
    const f = { canvas: paint, web, env: windows }[from][name];
    imports[from][name] = f ?? (() => NONE.find(([like]) => like.test(name))?.[1] ?? 0);
  }
  const { exports: app } = await WebAssembly.instantiate(module, imports);
  const { memory } = app;

  // It is never smaller than its window can be, so on a small screen everything gets smaller.
  let zoom = 1, wide = 0, high = 0;
  const measure = () => {
    const w = canvas.clientWidth, h = canvas.clientHeight;
    zoom = devicePixelRatio * Math.min(1, w / LEAST.w, h / LEAST.h);
    wide = Math.max(1, Math.round(w * devicePixelRatio));
    high = Math.max(1, Math.round(h * devicePixelRatio));
  };
  measure();
  canvas.width = wide;
  canvas.height = high;
  app.open(wide, high, zoom, dark, accent, !still);
  app.frame();

  // --- Frames, only while it can be seen ---

  let seen = false, asked = 0, later = 0;
  const frame = () => {
    asked = 0;
    const moves = app.frame();
    if (!seen || document.hidden) return;
    if (moves) wake();
    else later = setTimeout(wake, 120); // a second may have passed, or a mark in a text box blinks
  };
  const wake = () => {
    clearTimeout(later);
    if (!asked && seen && !document.hidden) asked = requestAnimationFrame(frame);
  };
  new IntersectionObserver(([e]) => { seen = e.isIntersecting; wake(); }).observe(canvas);
  document.addEventListener('visibilitychange', wake);
  new ResizeObserver(() => {
    measure();
    if (canvas.width === wide && canvas.height === high) return;
    canvas.width = wide;
    canvas.height = high;
    app.size(wide, high, zoom);
    app.frame();
    wake();
  }).observe(canvas);

  // --- Input ---

  const did = () => {
    canvas.style.cursor = app.cursor() === 2 ? 'text' : 'default';
    const now = app.look();
    if (now !== look) { look = now; on.look(now >= 16, now % 16); }
    wake();
  };
  let look = app.look();
  const place = e => {
    const r = canvas.getBoundingClientRect(), by = devicePixelRatio / zoom;
    return [(e.clientX - r.left) * by, (e.clientY - r.top) * by];
  };
  const point = (what, e) => { app.pointer(what, ...place(e)); did(); };
  const mouse = f => e => { if (e.pointerType !== 'touch') f(e); };
  const keys = e => {
    for (const [vk, down] of [[16, e.shiftKey], [17, e.ctrlKey || e.metaKey], [18, e.altKey]]) down ? held.add(vk) : held.delete(vk);
  };
  canvas.addEventListener('pointermove', mouse(e => point(0, e)));
  canvas.addEventListener('pointerdown', mouse(e => {
    keys(e);
    if (e.button) return;
    canvas.setPointerCapture(e.pointerId);
    point(1, e);
  }));
  canvas.addEventListener('pointerup', mouse(e => { if (!e.button) point(2, e); }));
  canvas.addEventListener('pointerleave', mouse(e => point(3, e)));
  canvas.addEventListener('contextmenu', e => { e.preventDefault(); point(4, e); });

  // Its other languages, as soon as somebody uses it.
  canvas.addEventListener('pointerdown', () => ['de', 'es'].forEach(async (name, i) => {
    const text = new Uint8Array(await (await fetch(new URL(`lang-${name}.txt`, import.meta.url))).arrayBuffer());
    const p = app.malloc(text.length);
    new Uint8Array(memory.buffer).set(text, p);
    app.language(i, p, text.length);
    app.free(p);
    wake();
  }), { once: true });

  // A finger taps, moves a list, or moves along a graph. What the window cannot use moves the page.
  let finger = null;
  canvas.addEventListener('touchstart', e => {
    finger = e.touches.length === 1 ? { at: e.touches[0], how: '' } : null;
  }, { passive: true });
  canvas.addEventListener('touchmove', e => {
    if (!finger || finger.how === 'page') return;
    const t = e.touches[0], dx = t.clientX - finger.at.clientX, dy = t.clientY - finger.at.clientY;
    if (!finger.how) {
      if (Math.abs(dx) > Math.abs(dy)) { finger.how = 'drag'; point(1, finger.at); }
      else finger.how = app.wheel(...place(finger.at), dy / 100 * devicePixelRatio / zoom) ? 'list' : 'page';
    } else if (finger.how === 'list') app.wheel(...place(t), dy / 100 * devicePixelRatio / zoom);
    if (finger.how === 'drag') point(0, t);
    if (finger.how !== 'page') e.preventDefault();
    finger.at = t;
    wake();
  }, { passive: false });
  const lift = e => {
    if (finger?.how === 'drag') { point(2, finger.at); point(3, finger.at); }
    if (finger?.how) finger = null;
  };
  canvas.addEventListener('touchend', lift);
  canvas.addEventListener('touchcancel', lift);
  canvas.addEventListener('click', e => {
    if (!finger) return;
    finger = null;
    for (const what of [0, 1, 2]) app.pointer(what, ...place(e));
    if (app.cursor() === 2) type.focus({ preventScroll: true });
    else app.pointer(3, 0, 0);
    did();
  });

  // Who scrolls the page past the window does not get stuck in one of its lists.
  let page = 0;
  addEventListener('wheel', e => { if (!e.defaultPrevented) page = e.timeStamp; }, { passive: true });
  canvas.addEventListener('wheel', e => {
    if (e.ctrlKey || e.timeStamp - page < 250) return;
    const by = [1, 33, 400][e.deltaMode];
    if (app.wheel(...place(e), -e.deltaY * by / 100)) e.preventDefault();
    did();
  }, { passive: false });

  const down = e => {
    if (e.isComposing || e.keyCode === 229) return;
    keys(e);
    const vk = e.keyCode, ctrl = (e.ctrlKey || e.metaKey) && !e.altKey;
    if (vk > 111 && vk < 124) return; // F1 to F12 stay with the browser
    if (!app.key(vk, ctrl, e.shiftKey, e.repeat)) { did(); return; }
    if (!ctrl && e.key.length <= 2 && e.key.charCodeAt(0) > 31) for (let i = 0; i < e.key.length; i++) app.char(e.key.charCodeAt(i));
    if (!ctrl || 'af'.includes(e.key)) e.preventDefault();
    app.speak();
    did();
  };
  // On a phone the keyboard only comes to a real text box.
  const type = Object.assign(document.createElement('input'), { className: 'app-type', tabIndex: -1, ariaHidden: 'true', autocomplete: 'off' });
  canvas.after(type);
  type.addEventListener('beforeinput', e => {
    e.preventDefault();
    if (e.inputType.startsWith('delete')) app.key(8, false, false, false);
    else for (let i = 0; i < (e.data?.length ?? 0); i++) app.char(e.data.charCodeAt(i));
    did();
  });
  for (const at of [canvas, type]) {
    at.addEventListener('keydown', down);
    at.addEventListener('keyup', e => { keys(e); app.key_up(e.keyCode); did(); });
    at.addEventListener('blur', () => held.clear());
  }

  const named = s => new TextEncoder().encodeInto(s, new Uint8Array(memory.buffer, app.room(), 256)).written;

  return {
    /** The page has another theme or accent. */
    look(dark, accent) { app.set_look(dark, accent); look = app.look(); wake(); },
    /** Presses what is called like this. */
    press(name) { const found = app.press(named(name)); did(); return !!found; },
    /** Whether something is called like this. */
    has: name => !!app.has(named(name)),
    app,
  };
}
