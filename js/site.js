// Kerno landing page. Everything here is an enhancement: without this file the page reads, with
// captures of the app where the live window would be.

const still = matchMedia('(prefers-reduced-motion: reduce)').matches;
const $ = (s, el = document) => el.querySelector(s);
const $$ = (s, el = document) => [...el.querySelectorAll(s)];
const root = document.documentElement;

// ---------------------------------------------------------------- Theme
// Light by default, as the app. The switch in the navigation (and the live window's "Theme"
// command) turns the page dark; the choice is kept in this browser. Captures and the recording
// follow: each <source data-dark> is on only in the dark theme.
const themeBtn = $('.theme'), themeColor = $('meta[name="theme-color"]');
const isDark = () => root.dataset.theme === 'dark';
let onTheme = () => {};
const applyTheme = () => {
  const dark = isDark();
  $$('source[data-dark]').forEach((s) => { s.media = dark ? s.dataset.dark || 'all' : 'not all'; });
  themeBtn.setAttribute('aria-label', dark ? 'Switch to the light theme' : 'Switch to the dark theme');
  themeColor.content = dark ? '#0E1116' : '#FFFFFF';
  onTheme();
};
const toggleTheme = () => {
  if (isDark()) delete root.dataset.theme; else root.dataset.theme = 'dark';
  try { localStorage.setItem('kerno-theme', isDark() ? 'dark' : 'light'); } catch { /* private mode: the choice lasts for this page */ }
  applyTheme();
};
themeBtn.addEventListener('click', toggleTheme);
// The window's palette command: handled here, so the window does not explain it instead.
document.addEventListener('kui:theme', (e) => { e.preventDefault(); toggleTheme(); });
applyTheme();

// docs/BENCH.md: 264 ms from launch to a usable window, median of 30 cold starts.
const START_MS = 264;

// Scroll reveals: elements that enter together are staggered.
const seen = new IntersectionObserver((entries) => {
  let i = 0;
  for (const e of entries) {
    if (!e.isIntersecting) continue;
    e.target.style.setProperty('--d', `${i++ * 70}ms`);
    e.target.classList.add('in');
    seen.unobserve(e.target);
  }
});
$$('[data-r]').forEach((el) => seen.observe(el));

// A figure that counts up for the measured start-up time.
const count = (el, done) => {
  const t0 = performance.now();
  const tick = (now) => {
    const t = Math.min(START_MS, now - t0);
    el.textContent = Math.round(t);
    if (t < START_MS) requestAnimationFrame(tick); else done?.();
  };
  requestAnimationFrame(tick);
};

// ---------------------------------------------------------------- Hero: the app opens
// The stage starts with the app's icon alone; the window opens in START_MS, as the app does.
const desk = $('.desk'), deskMs = $('.desk [data-ms]');
let opening = false;
const openDesk = () => {
  if (opening) return;
  opening = true;
  desk.classList.add('closed');
  deskMs.textContent = '0';
  setTimeout(() => desk.classList.add('press'), 350);
  setTimeout(() => {
    desk.classList.remove('closed', 'press');
    count(deskMs, () => { opening = false; });
  }, 520);
};
if (still || scrollY > 200 || !matchMedia('(min-width: 1100px)').matches) desk.classList.remove('closed');
else {
  const poster = $('.poster img', desk);
  if (poster.complete) openDesk(); else { poster.addEventListener('load', openDesk, { once: true }); setTimeout(openDesk, 1500); }
}
$('.desk-again').addEventListener('click', openDesk);

// ---------------------------------------------------------------- The live window
// One interactive copy of the Kerno window (js/kui.js), on wide screens only. It lives in the
// host nearest to the middle of the screen: the hero's, the tour's (pinned beside the steps) or
// the toolbox's. Elsewhere, and until it has loaded, the hosts show captures.
const hosts = { hero: $('#host-hero'), tour: $('#host-tour'), toolbox: $('#host-toolbox') };
const steps = $$('.step'), cards = $$('.card'), tourStage = $('.tour-stage');
const wide = matchMedia('(min-width: 1100px)');
let demo = null, where = null, step = steps[0], tool = 'structure';

const stateFor = (place) => (place === 'tour' ? step.dataset.state : place === 'toolbox' ? tool : 'editor');
const mark = () => {
  steps.forEach((li) => li.classList.toggle('on', li === step));
  tourStage.classList.toggle('prod', step.dataset.state === 'production');
  cards.forEach((c) => c.classList.toggle('on', $('.pick', c).dataset.open === tool));
};
const move = (place, byVisitor = false) => {
  if (!demo) return;
  if (place !== where) { where = place; demo.mount(hosts[place]); }
  demo.show(stateFor(place), byVisitor);
};
// The host whose middle is nearest to the middle of the screen, among those on screen.
const nearest = () => {
  let best = where, dist = Infinity;
  for (const [place, el] of Object.entries(hosts)) {
    const r = el.getBoundingClientRect();
    if (r.height === 0 || r.bottom < 80 || r.top > innerHeight - 80) continue;
    const d = Math.abs((r.top + r.bottom) / 2 - innerHeight / 2);
    if (d < dist) { dist = d; best = place; }
  }
  return best;
};
let queued = false;
const follow = () => { queued = false; const place = nearest(); if (place && place !== where) move(place); };
const onScroll = () => { if (!queued) { queued = true; requestAnimationFrame(follow); } };

// Tour: the step crossing the middle of the screen sets what the window shows.
const stepWatch = new IntersectionObserver((entries) => {
  for (const e of entries) {
    if (!e.isIntersecting || e.target === step) continue;
    step = e.target;
    mark();
    if (where === 'tour') move('tour');
  }
}, { rootMargin: '-45% 0px -45% 0px' });
steps.forEach((li) => {
  li.addEventListener('click', () => { if (demo && li !== step) li.scrollIntoView({ block: 'center', behavior: still ? 'auto' : 'smooth' }); });
});
// Hero: the chips above the window are shortcuts to what it can do.
// They act once: scrolling back to the hero later brings the editor forward again.
$$('.desk-try button').forEach((chip) => chip.addEventListener('click', () => {
  if (!demo) return;
  if (where !== 'hero') { where = 'hero'; demo.mount(hosts.hero); }
  demo.show(chip.dataset.scene, true);
}));
// The page promises ⌘K: it opens the window's command palette from anywhere on the page too (the
// window handles the key itself when the focus is inside it).
addEventListener('keydown', (e) => {
  if (!demo || !where || !e.isTrusted || e.defaultPrevented || !(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey || e.key.toLowerCase() !== 'k') return;
  const r = hosts[where].getBoundingClientRect();
  if (root.classList.contains('has-demo') && r.bottom > 120 && r.top < innerHeight - 120) {
    // Hand the key to the window: its own handler opens an empty palette and takes the focus.
    e.preventDefault();
    hosts[where].querySelector('.kui')?.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', metaKey: true, bubbles: true, cancelable: true }));
  }
});
// Toolbox: a tile picks what the window shows.
cards.forEach((card) => $('.pick', card).addEventListener('click', (e) => {
  tool = e.currentTarget.dataset.open;
  mark();
  move('toolbox', true);
}));
// The visitor changed the window's state from inside it (a menu, the palette): follow along.
document.addEventListener('kui:change', (e) => {
  const name = e.detail?.name;
  if (where === 'toolbox' && cards.some((c) => $('.pick', c).dataset.open === name)) { tool = name; mark(); }
});

const startDemo = () => {
  demo = window.kernoDemo;
  if (!demo || !wide.matches) return;
  root.classList.add('has-demo');
  mark();
  steps.forEach((li) => stepWatch.observe(li));
  addEventListener('scroll', onScroll, { passive: true });
  addEventListener('resize', onScroll);
  // Layout changed (the tour became two columns): place the window once it has settled.
  requestAnimationFrame(() => move(nearest() || 'hero'));
};
const loadDemo = () => {
  if (!wide.matches || loadDemo.asked) return;
  loadDemo.asked = true;
  const sheet = Object.assign(document.createElement('link'), { rel: 'stylesheet', href: 'css/kui.css' });
  sheet.onload = () => {
    if (window.kernoDemo) startDemo(); else document.addEventListener('kui:ready', startDemo, { once: true });
    import('./kui.js').catch(() => {});
  };
  document.head.append(sheet);
};
loadDemo();
wide.addEventListener('change', () => {
  if (wide.matches) { if (demo) { root.classList.add('has-demo'); move(nearest() || 'hero'); } else loadDemo(); }
  else root.classList.remove('has-demo');
});

// ---------------------------------------------------------------- Fast
// The clock runs for the measured cold start; its bar fills in the same time.
const clock = $('.clock'), clockMs = $('.clock [data-ms]'), replay = $('.replay');
if (still) replay.hidden = true;
else {
  let busy = false;
  const play = () => {
    if (busy) return;
    busy = true;
    clock.dataset.state = 'idle';
    clockMs.textContent = '0';
    setTimeout(() => { clock.dataset.state = 'done'; count(clockMs, () => { busy = false; }); }, 600);
  };
  replay.addEventListener('click', play);
  const once = new IntersectionObserver(([e]) => { if (e.isIntersecting) { once.disconnect(); play(); } }, { threshold: 0.8 });
  once.observe(clock);
}

// The recording of the million-row scroll, in the page's theme; it plays while it is on screen.
// Without this script it is the light one; with reduced motion it keeps its controls.
const reel = $('.reel video');
onTheme = () => {
  const name = `img/video/scroll-${matchMedia('(max-width: 720px)').matches ? '' : 'wide-'}${isDark() ? 'dark' : 'light'}`;
  if (reel.getAttribute('src') === `${name}.mp4`) return;
  const playing = !reel.paused;
  reel.poster = `${name}.webp`;
  reel.src = `${name}.mp4`;
  if (playing) reel.play().catch(() => {});
};
onTheme();
if (!still) {
  reel.controls = false;
  new IntersectionObserver(([e]) => { if (e.isIntersecting) reel.play().catch(() => { reel.controls = true; }); else reel.pause(); }, { threshold: 0.5 }).observe(reel);
}

// ---------------------------------------------------------------- Download
// Lead with the visitor's system. On a phone the download is for another machine: share the page.
const ua = navigator.userAgent;
const os = /Windows/.test(ua) ? 'windows' : /Linux|X11/.test(ua) && !/Android/.test(ua) ? 'linux' : 'mac';
const label = { mac: 'Download for macOS', linux: 'Download for Linux', windows: 'Download for Windows' }[os];
$$('[data-os-label]').forEach((el) => { el.textContent = label; });
$(`.systems [data-os="${os}"]`)?.classList.add('me');
if (navigator.share && matchMedia('(max-width: 720px) and (pointer: coarse)').matches) {
  const btn = $('[data-download] .btn.primary');
  $('span', btn).textContent = 'Send it to my computer';
  btn.addEventListener('click', (e) => {
    e.preventDefault();
    navigator.share({ title: document.title, url: location.href }).catch(() => {});
  });
}

// The commands in the answers can be copied.
if (navigator.clipboard) {
  $$('.cmd').forEach((cmd) => {
    const text = cmd.textContent;
    const btn = Object.assign(document.createElement('button'), { type: 'button', textContent: 'Copy' });
    btn.addEventListener('click', () => navigator.clipboard.writeText(text).then(() => {
      btn.textContent = 'Copied';
      setTimeout(() => { btn.textContent = 'Copy'; }, 1600);
    }, () => {}));
    cmd.append(btn);
  });
}

window.kernoReady = true;
