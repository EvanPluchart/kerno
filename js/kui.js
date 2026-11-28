// An interactive copy of the Kerno window: a small database client over an in-memory sample database.
// Nothing here touches the network or storage. Contract with the page:
//   window.kernoDemo = { mount(el), show(name, byVisitor), current(), states }
// mount() builds the window once and moves it into `el`, which it fills. show(name) arranges one of the
// scenes below; before the visitor has acted, it rebuilds the window as the scene's caption promises,
// after that it only brings the scene's tab (and dialog) to the front, keeping the visitor's tabs.
// 'kui:change' ({ detail: { name } }) fires when the visitor's actions put another scene in front;
// 'kui:ready' fires once the module has run.
// Modules (js/kui/): data.js sample database · sql.js engine · core.js model and registries ·
// menu.js popup menus · tree.js navigator · views.js query, data and source tabs · grid.js grids ·
// format.js editor text tools · struct.js structure tab · design.js table designer · admin.js dashboard ·
// dialogs.js dialogs · guide.js the demo's guide · palette.js command palette · shell.js frame, drawing and events.
import { A, R, D, conn, resetConns, stopRefresh, isProd } from './kui/core.js';
import { selfCheck as sqlCheck, classify, parse, execute } from './kui/sql.js';
import { selfCheck as formatCheck } from './kui/format.js';
import { build, fit, renderAll } from './kui/shell.js';
import { revealRel, relId, nodeMenu, node } from './kui/tree.js';
import { openQuery, openData, runTab, complete, ta, Q1, QX, Q2, QDEL, QDOOMED, pendCount } from './kui/views.js';
import { openDesign, addColumn } from './kui/design.js';
import { closeMenu } from './kui/menu.js';
import { openPal, closePal, palMatches } from './kui/palette.js';
import { focusDlg } from './kui/dialogs.js';

const demo = () => conn('demo'), prod = () => conn('prod');
const q1 = (sql = Q1, activate = false) => { const t = openQuery(demo(), sql, { activate }); runTab(t, 'all', false); return t; };
const TREE0 = ['f:local', 'c:demo', 'c:demo|db:kerno', 'c:demo|db:kerno|s:shop', 'c:demo|db:kerno|s:shop|tables'];

// Scenes: `main(pristine)` opens (or re-opens) the scene's tab; `dlg()` its dialog; `pose()` what the
// caption promises on top (a menu, the completion list, a confirmation), only while pristine.
const SC = {
  navigator: { main: () => openData(demo(), 'kerno', 'shop.customers', { activate: false }), sel: 'shop.customers',
    pose() { const el = D.tree.querySelector('.k-ti.sel'); if (el) { const r = el.getBoundingClientRect(), edge = D.root.querySelector('.k-side').getBoundingClientRect().right; nodeMenu(node(el.dataset.id), D.local(edge - 4, r.top - 4), true); } } },
  editor: { first: true, main: () => q1(Q1),
    pose() { const t = ta(), at = t ? t.value.indexOf('o.status') + 3 : 0; if (at > 2) { t.setSelectionRange(at, at); complete(true); } } },
  edits: { main: (p) => { const t = openData(demo(), 'kerno', 'shop.products', { activate: false }); if (p) t.pend = { '3|stock': 24 }; return t; }, sel: 'shop.products' },
  explain: { main: () => { const t = openQuery(demo(), QX, { activate: false }); t.results = [{ label: 'Plan 1', sql: QX, plan: true, capture: true }]; return t; } },
  structure: { main: (p) => { const t = openDesign(demo(), 'kerno', 'shop.products', false, { activate: false }); if (p) addColumn(t, 'weight_kg', 'numeric(6,2)'); return t; }, sel: 'shop.products' },
  export: { main: () => openData(demo(), 'kerno', 'shop.orders', { activate: false }), sel: 'shop.orders', dlg: () => { A.dlg = R.exportModel({ c: demo(), d: 'kerno', rel: 'shop.orders' }); } },
  backup: { first: true, main: () => q1(Q2), dlg: () => { A.dlg = R.backupModel(demo()); } },
  ssh: { first: true, main: () => q1(Q2), dlg: () => { A.dlg = R.connModel('ssh'); } },
  production: {
    main: () => {
      const c = prod(); c.connected = true; A.treeDirty = true;
      const t = openQuery(c, QDEL, { activate: false });
      const r = execute(QDOOMED, { db: c.dbs.kerno, path: ['shop', 'public'] });
      t.results = [{ label: 'Result 1', sql: QDOOMED, cols: r.cols, rows: r.rows, ast: parse(QDOOMED), where: '', sort: null }];
      return t;
    },
    tree: () => ['f:prod', 'c:prod', 'c:prod|db:kerno', 'c:prod|db:kerno|s:shop', 'c:prod|db:kerno|s:shop|tables'], selId: 'c:prod|db:kerno|s:shop|tables',
    pose: () => { R.posing = true; runTab(A.tabs.find((t) => t.id === A.active), 'stmt', false); R.posing = false; }, // asks without taking the focus
  },
  palette: { first: true, main: () => q1(Q1), pose: () => openPal('exp', false), visit: () => openPal('exp', true) },
};
const STATES = Object.keys(SC);
let cur = 'navigator', shown = false;
const sceneTab = {};

function resetModel() {
  for (const t of A.tabs) stopRefresh(t);
  if (A.dlg?.kind === 'backup') A.dlg.running = false;
  Object.assign(A, { tabs: [], active: null, dlg: null, pal: null, history: [], treeDirty: true });
  A.tree.exp = new Set(TREE0); A.tree.filter = ''; A.tree.sel = relId('demo', 'kerno', 'shop.customers');
  const f = D.root.querySelector('[data-a="filter"]'); if (f) f.value = '';
  resetConns();
}
let bare = false; // test hook: a scene without its posed overlay
function show(name, byVisitor) {
  const s = SC[name];
  cur = name; shown = true; closeMenu(false); closePal(false);
  if (A.dlg?.kind === 'backup') A.dlg.running = false;
  if (!A.touched) {
    resetModel();
    const main = s.first ? s.main(true) : (q1(), s.main(true));
    A.active = main.id; sceneTab[name] = main; s.dlg?.();
  } else {
    A.dlg = null;
    if (!conn('demo') || (name === 'production' && !conn('prod'))) resetConns();
    let t = sceneTab[name];
    // A scene whose point is a dialog or the palette keeps the tab in front, when there is one.
    if ((!t || !A.tabs.includes(t)) && s.first && name !== 'editor' && A.active) t = A.tabs.find((x) => x.id === A.active);
    if (!t || !A.tabs.includes(t)) t = sceneTab[name] = s.main(false);
    if (name === 'production') prod().connected = true;
    A.active = t.id;
    if (byVisitor) (s.visit ?? s.dlg)?.(); // a tile the visitor picks opens its dialog or the palette; a scroll does not
  }
  for (const id of s.tree?.() ?? []) A.tree.exp.add(id);
  if (s.sel) { revealRel('demo', 'kerno', s.sel); A.tree.sel = relId('demo', 'kerno', s.sel); }
  if (s.selId) A.tree.sel = s.selId;
  A.treeDirty = true;
  renderAll();
  if (!A.touched) D.tree.scrollTop = 0; // a fresh window starts at the top of its tree
  const sel = D.tree.querySelector('.k-ti.sel'); // the tree shows its selection (it scrolls, the page does not)
  if (sel && (sel.offsetTop < D.tree.scrollTop || sel.offsetTop + sel.offsetHeight > D.tree.scrollTop + D.tree.clientHeight)) D.tree.scrollTop = sel.offsetTop - D.tree.clientHeight / 2;
  if (byVisitor && A.dlg) focusDlg();
  if (!A.touched && !bare) requestAnimationFrame(() => { if (cur === name && !A.touched) s.pose?.(); });
}

// The scene that best matches what is in front, after the visitor acted.
function sceneOf() {
  if (A.pal) return 'palette';
  const d = A.dlg?.kind;
  if (d === 'export' || d === 'backup') return d;
  if (d === 'conn') return 'ssh';
  const t = A.tabs.find((x) => x.id === A.active); if (!t) return cur;
  if (isProd(conn(t.conn))) return 'production';
  if (t.kind === 'design') return 'structure';
  if (t.kind === 'data') return pendCount(t) ? 'edits' : 'navigator';
  if (t.kind === 'query') return t.results[t.ri]?.plan ? 'explain' : 'editor';
  return cur;
}
R.follow = () => { if (!A.touched) return; const n = sceneOf(); if (n !== cur) { cur = n; document.dispatchEvent(new CustomEvent('kui:change', { detail: { name: n } })); } };

// Moves the window into `host` (built on the first call) and keeps it fitted to that host only.
let ro;
function mount(host) {
  if (!D.root) { build(); resetConns(); }
  if (D.root.parentNode !== host) host.append(D.root);
  ro?.disconnect(); ro = new ResizeObserver(() => { fit(host); repose(); }); ro.observe(host);
  fit(host);
  if (!shown) show(cur, false);
}
// Overlays placed for the old size (the posed menu) are placed again for the new one.
const repose = () => requestAnimationFrame(() => { if (shown && !A.touched && A.menu) { closeMenu(false); SC[cur].pose?.(); } });

export function selfCheck() {
  sqlCheck(); formatCheck();
  const exp = palMatches('exp').map((c) => c.label).join(' | '), want = 'Export Connections… | Export From Query… | Explain Statement | Explain Analyze (Runs the Statement) | Export…';
  if (exp !== want) throw new Error(`kui self-check: the palette lists "${exp}" for exp`);
  if (palMatches('back up')[0]?.label !== 'Back Up Database…' || palMatches('zzz').length) throw new Error('kui self-check: palette ranking');
  const k = classify(parse(QDEL)); if (!k.writes || k.destructive) throw new Error('kui self-check: the production DELETE is a write with a WHERE');
  console.log('kui self-check ok');
}
if (new URLSearchParams(location.search).has('kui-check')) selfCheck();

window.kernoDemo = {
  mount,
  show(name, byVisitor = false) { if (!SC[name]) return; if (!D.root) { cur = name; return; } if (name !== cur || !shown) show(name, byVisitor); else if (byVisitor && (SC[name].dlg || SC[name].visit) && !A.dlg && !A.pal) show(name, true); },
  current: () => cur,
  states: STATES,
};
// Test hook for the harness and the audit (not part of the page's contract): back to a pristine window.
Object.defineProperty(window.kernoDemo, '_reset', { value: (name = cur, noPose = false) => { A.touched = false; bare = noPose; show(name, false); bare = false; } });
document.dispatchEvent(new CustomEvent('kui:ready'));
