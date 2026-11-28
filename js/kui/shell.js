// The window's frame: title bar, main toolbar, tab strip, status bar; drawing and event wiring.
// Only the region that changed is redrawn; the tree is redrawn only when its content changed.
import { A, ACT, TABS, R, D, conn, live, note, cur, closeTab, connect, isProd, submit, ENV, endTx } from './core.js';
import { esc, ic, logo, btn } from './ui.js';
import { openMenu, closeMenu, menuKey, menuHover, menuOpen } from './menu.js';
import { renderTree, select, toggle, openNode, nodeMenu, node, selConn, treeKey } from './tree.js';
import { emptyHTML, resHTML, runTab, syncEditor, scrollSync, complete, closePop, popOpen, pickComp, moveComp, edited, startEdit, commitEdit, openQuery, openData, resetData, SAVED0, ta, pendCount, dataState } from './views.js';
import { openDesign, designInput } from './design.js';
import { renderLayer, closeDlg, focusDlg, exportPreview, backupPath } from './dialogs.js';
import { renderPal, openPal, closePal, palMove, palRun } from './palette.js';
import { selectCell, gridKey, cellMenu, headMenu, openValue, closeValue, startResize, recordInput, copyText } from './grid.js';
import { formatSql, toggleComment } from './format.js';
import './struct.js';
import './admin.js';
import './guide.js';

// ---------------------------------------------------------------- Build and fit.
export function build() {
  const root = document.createElement('div');
  root.className = 'kui'; root.dataset.ui = '';
  root.setAttribute('role', 'region'); root.setAttribute('aria-label', 'Interactive demo of the Kerno window, with sample data');
  root.innerHTML = `<div class="k-win"><div class="k-title" aria-hidden="true"><i></i><i></i><i></i><span>Kerno</span></div>
    <div class="k-tool" role="toolbar" aria-label="Main toolbar"></div>
    <div class="k-body"><aside class="k-side" aria-label="Connections"><div class="k-sh">CONNECTIONS${btn('', ic('plus'), 'newconn', { title: 'New connection (⌘N)', label: 'New connection' })}</div>
      <div class="k-search">${ic('search')}<input type="search" data-a="filter" placeholder="Filter connections and objects" aria-label="Filter connections and objects"></div>
      <div class="k-tree" role="tree" aria-label="Connections"></div></aside>
      <div class="k-main"><div class="k-tabs"><div class="k-tabl" role="tablist" aria-label="Open tabs"></div>${btn('k-tadd', ic('plus'), 'newquery', { v: 'strip', title: 'New query tab (⌘T)', label: 'New query tab' })}</div><div class="k-view" role="tabpanel"></div></div></div>
    <div class="k-status"></div></div><div class="k-layer"></div><div class="k-layer k-mlayer"></div><div class="k-layer k-player"></div>`;
  Object.assign(D, { root, win: root.querySelector('.k-win'), tool: root.querySelector('.k-tool'), tree: root.querySelector('.k-tree'), tabs: root.querySelector('.k-tabl'), view: root.querySelector('.k-view'),
    status: root.querySelector('.k-status'), layer: root.querySelector('.k-layer'), mlayer: root.querySelector('.k-mlayer'), player: root.querySelector('.k-player') });
  D.local = (x, y) => { const r = root.getBoundingClientRect(), s = r.width / parseFloat(root.style.width); return [(x - r.left) / s, (y - r.top) / s]; };
  A.saved = SAVED0.map((s) => ({ ...s }));
  wire();
  return root;
}
// One zoom factor fits the window in its box while it is drawn at the app's real sizes.
export function fit(host) {
  const w = host.clientWidth, h = host.clientHeight; if (!w) return;
  const k = Math.min(1, Math.max(0.8, w / 1012));
  Object.assign(D.root.style, { zoom: k, width: `${w / k}px`, height: `${h / k}px` });
}

// ---------------------------------------------------------------- Drawing.
export const targetConn = () => (cur() ? conn(cur().conn) : selConn() ?? A.conns[0]);
const tabConn = () => (cur() ? conn(cur().conn) : null);
function toolbarHTML() {
  const t = cur(), tc = tabConn(), sc = selConn(), cc = sc ?? tc ?? A.conns[0], dc = tc ?? sc, mc = tc ?? sc ?? A.conns[0];
  const tb = (inner, a, title, o = {}) => btn(`k-tb${o.cls ? ` ${o.cls}` : ''}`, inner, a, { title, label: o.label ?? title.replace(/ \(.*\)$/, ''), dis: o.dis, pressed: o.pressed });
  const chev = ic('down', 's');
  return tb(ic('dbadd'), 'newconn', 'New database connection (⌘N)') + tb(chev, 'newconnmenu', 'New connection of an engine', { cls: 'k-tbc' })
    + tb(ic('plug'), 'connect', `Connect to the server${cc ? `: ${cc.name}` : ''}`, { cls: 'g', dis: !cc || cc.connected, label: 'Connect' })
    + tb(ic('refresh'), 'reconnect', 'Reconnect to the server', { dis: !dc?.connected }) + tb(ic('unplug'), 'disconnect', 'Disconnect from the server', { dis: !dc?.connected })
    + tb(ic('file'), 'newquery', 'Open a SQL editor (⌘T)', { cls: 'g' }) + tb(chev, 'neweditormenu', 'Recent SQL scripts', { cls: 'k-tbc' })
    + tb(ic('check'), 'commit', 'Commit the transaction (⌃⌥⇧K)', { cls: 'g', dis: !tc?.tx }) + tb(ic('undo'), 'rollback', 'Roll back the transaction (⌃⌥⇧R)', { dis: !tc?.tx })
    + tb(`${mc.mode === 'manual' ? 'Manual' : 'Auto'}${chev}`, 'modemenu', `Transaction mode: ${mc.mode === 'manual' ? `manual commit (${mc.iso})` : 'auto-commit'} (⌃⌥A)`, { cls: `k-tbt${mc.tx ? ' txo' : ''}`, label: 'Transaction mode' })
    + tb(ic('log'), 'txlog', 'Show the transaction log', { cls: 'g' }) + tb(ic(mc.ro ? 'locked' : 'lock'), 'readonly', `Read-only connection: ${mc.ro ? 'on' : 'off'}`, { pressed: mc.ro, label: 'Read-only connection' })
    + btn('k-tb cx g', `${tc ? logo() : ''}<span class="t">${esc(tc?.name ?? 'No connection')}</span>${chev}`, 'connpicker', { title: 'Choose the active connection' })
    + btn('k-tb cx', `<span class="t">${t ? esc(`${t.schema ?? t.db}@${tc.name}`) : 'No database'}</span>${chev}`, 'dbpicker', { title: 'Choose the active database and schema' })
    + tb(ic('dash'), 'dashboard', 'Open the dashboard (⌃⌥⇧B)', { cls: 'g' }) + tb(`${ic('wrench')}${chev}`, 'tools', 'Database tools', { label: 'Tools' }) + tb(ic('search'), 'search', 'Find a table to open (⌘P)', { label: 'Find a table to open' })
    + tb(ic('help'), 'guide', 'What can I do here? A guide to this demo window, not part of Kerno', { cls: 'g k-help', label: 'What can I do here? (guide to this demo)' });
}
export function renderToolbar() { R.keep(() => { D.tool.innerHTML = toolbarHTML(); }); }
function tabsHTML() {
  return A.tabs.map((t) => {
    const c = conn(t.conn), on = t.id === A.active, title = TABS[t.kind].title?.(t) ?? t.title;
    return `<div class="k-tab${on ? ' on' : ''}${isProd(c) ? ' env' : ''}" role="tab" aria-selected="${on}" tabindex="${on ? 0 : -1}" data-tab="${t.id}" title="${esc(`${title} · ${c.name}`)}">`
      + `${c.colour ? `<i class="k-dot" style="background:${c.colour}"></i>` : ''}${logo()}<b>${esc(title)}</b><span class="x" data-a="tabclose" data-v="${t.id}" title="Close" aria-hidden="true">${ic('x')}</span></div>`;
  }).join('');
}
export function renderTabs() {
  R.keep(() => { D.tabs.innerHTML = tabsHTML(); });
  const on = D.tabs.querySelector('.k-tab.on'); // scrolls the strip only, never the page
  if (on) { const s = D.tabs; if (on.offsetLeft < s.scrollLeft) s.scrollLeft = on.offsetLeft; else if (on.offsetLeft + on.offsetWidth > s.scrollLeft + s.clientWidth) s.scrollLeft = on.offsetLeft + on.offsetWidth - s.clientWidth; }
}
export function renderView() {
  const t = cur(), same = D.view.dataset.tab === t?.id;
  D.view.dataset.tab = t?.id ?? '';
  (same ? gridScroll : (f) => f())(() => R.keep(() => {
    D.view.innerHTML = t ? TABS[t.kind].render(t) : emptyHTML();
    if (t) D.view.setAttribute('aria-label', TABS[t.kind].title?.(t) ?? t.title); else D.view.removeAttribute('aria-label');
    TABS[t?.kind]?.after?.(t);
  }));
  if (!same) restoreScroll(t);
}
// A grid redrawn in place keeps its scroll.
const gridScroll = (fn) => { const g = D.view.querySelector('.k-grid'), at = g && [g.scrollTop, g.scrollLeft]; fn(); const h = D.view.querySelector('.k-grid'); if (at && h) [h.scrollTop, h.scrollLeft] = at; };
export function renderRes() { const t = cur(); gridScroll(() => R.keep(() => { D.view.querySelector('.k-res').innerHTML = resHTML(t); })); }
let noteTimer;
export function noteFn(msg) {
  const n = D.status.querySelector('.k-note'); if (!n) return;
  n.textContent = msg; clearTimeout(noteTimer); noteTimer = setTimeout(() => { const x = D.status.querySelector('.k-note'); if (x) x.textContent = ''; }, 7000);
}
export function renderStatus() {
  const t = cur(), c = tabConn(), items = [];
  if (c) {
    items.push(btn('k-sb', `${c.colour ? `<i class="k-dot" style="background:${c.colour}"></i>` : ''}${logo()}${esc(c.name)}${c.connected ? '' : ' · not connected'}`, 'connpicker', { title: `Connection: ${c.name} (${ENV[c.env]})` }));
    items.push(btn('k-sb', esc(t.schema ? `${t.db} · ${t.schema}` : t.db), 'dbpicker', { title: 'Database and schema' }));
    if (c.tx) items.push(btn('k-sb warn', c.tx.aborted ? 'transaction failed' : 'transaction open', 'txlog', { title: 'Show the transaction log' }));
    if (c.ro) items.push('<span>read-only</span>');
    if (t.kind === 'data' && c.connected) { const s = dataState(t), n = pendCount(t); if (n) items.push(`<span class="warn">${n} pending change${n > 1 ? 's' : ''}</span>`); if (s.rows) items.push(`<span>${s.rows.length} rows</span>`); }
    if (t.kind === 'query') { const r = t.results[t.ri]; if (r?.rows && !r.plan) items.push(`<span>${r.rows.length} row${r.rows.length === 1 ? '' : 's'}</span>`); }
  } else items.push(`<span>${A.conns.filter((x) => x.connected).length} connection${A.conns.filter((x) => x.connected).length === 1 ? '' : 's'} open</span>`);
  const kept = D.status.querySelector('.k-note')?.textContent || ''; // a note just written outlives the redraw
  R.keep(() => { D.status.innerHTML = `${items.join('')}<span class="k-note" aria-live="polite">${esc(kept)}</span>`; });
}
const inertFn = () => { D.win.inert = !!A.dlg || !!A.pal; D.layer.inert = !!A.pal; };
export function renderAll() {
  const t = cur(), c = t && conn(t.conn);
  D.root.classList.toggle('env-prod', isProd(c)); D.root.classList.toggle('env-staging', c?.env === 'staging');
  if (A.treeDirty) renderTree();
  renderToolbar(); renderTabs(); renderView(); renderStatus(); renderLayer(); renderPal();
}
// Re-render while keeping focus and caret on the "same" control.
function keep(fn) {
  const a = document.activeElement, key = D.root.contains(a) && keyOf(a);
  const range = a && typeof a.selectionStart === 'number' ? [a.selectionStart, a.selectionEnd] : null;
  fn();
  const b = key && D.root.querySelector(key);
  if (b && b !== document.activeElement && !b.disabled) { b.focus({ preventScroll: true }); if (range) try { b.setSelectionRange(...range); } catch { /* not a text field */ } }
}
const keyOf = (el) => {
  const d = el.dataset, q = (v) => CSS.escape(v);
  if (d.m) return `[data-m="${q(d.m)}"]${el.type === 'radio' ? `[value="${q(el.value)}"]` : ''}`;
  if (d.tab) return `[data-tab="${q(d.tab)}"]`;
  if (d.a) return `[data-a="${q(d.a)}"]${d.v ? `[data-v="${q(d.v)}"]` : ''}`;
  if (d.id) return `[data-id="${q(d.id)}"]`;
  if (d.cell) return `[data-cell="${d.cell}"]`;
  return el.classList.contains('k-ta') ? '.k-ta' : null;
};

// Each tab keeps the scroll of its grid and editor, and its caret.
function saveScroll() {
  const t = cur(); if (!t) return;
  const g = D.view.querySelector('.k-grid'), e = ta();
  t.scroll = { g: g ? [g.scrollTop, g.scrollLeft] : null, e: e ? [e.scrollTop, e.selectionStart, e.selectionEnd] : null };
}
function restoreScroll(t) {
  if (!t?.scroll) return;
  const g = D.view.querySelector('.k-grid'), e = ta();
  if (g && t.scroll.g) [g.scrollTop, g.scrollLeft] = t.scroll.g;
  if (e && t.scroll.e) { e.scrollTop = t.scroll.e[0]; e.setSelectionRange(t.scroll.e[1], t.scroll.e[2]); syncEditor(); }
}
export function activate(id, focus = true) {
  if (id === A.active) return;
  saveScroll(); closePop(); A.active = id; renderAll();
  if (focus) D.tabs.querySelector('.k-tab.on')?.focus({ preventScroll: true });
}
function closeTabFn(id) {
  const was = A.active === id; if (was) saveScroll();
  closeTab(id); renderAll();
  if (was) (D.tabs.querySelector('.k-tab.on') || D.view.querySelector('[data-a="newquery"]'))?.focus({ preventScroll: true });
}
const closeMany = (ids) => { ids.forEach((id) => closeTab(id)); renderAll(); };

// ---------------------------------------------------------------- Toolbar, pickers, tab menu.
const pickConn = (c) => {
  const t = cur();
  if (!c.connected) connect(c);
  if (t?.kind === 'query') { t.conn = c.id; t.results = []; t.ri = 0; renderAll(); note(`This tab now runs on “${c.name}”.`); }
  else openQuery(c, '');
};
const connItems = () => A.conns.map((c) => ({ label: `${c.name}${c.connected ? '' : ' (not connected)'}`, check: tabConn() === c, radio: true, act: () => pickConn(c) }));
function dbItems() {
  const t = cur(); if (!t) return [{ label: 'Open a tab first', dis: true }];
  const c = conn(t.conn), q = t.kind === 'query';
  if (!c.connected) return [{ label: 'Connect to list the databases', dis: true }];
  const set = (db, schema) => { if (!q) return note('A table tab keeps its own database and schema: pick them in a query tab.'); t.db = db; t.schema = schema; t.results = []; renderAll(); note(`This tab now runs on ${db}${schema ? `, schema ${schema}` : ''}.`); };
  return [{ head: 'Database' }, ...Object.keys(c.dbs).map((d) => ({ label: d, check: t.db === d, radio: true, act: () => set(d, null) })),
    { head: 'Schema' }, { label: 'default schema (shop, public)', check: !t.schema, radio: true, act: () => set(t.db, null) },
    ...live(c, t.db).schemas.map((s) => ({ label: s, check: t.schema === s, radio: true, act: () => set(t.db, s) }))];
}
function modeItems(c) {
  const setMode = (m) => {
    if (m === c.mode) return note(`“${c.name}” is already in ${m === 'manual' ? 'manual commit' : 'auto-commit'}.`);
    let msg = `“${c.name}” is in ${m === 'manual' ? 'manual commit: changes wait for Commit' : 'auto-commit: each statement is applied at once'}.`;
    if (m === 'auto' && c.tx) msg = `${endTx(c, true) === 'COMMIT' ? 'Committed the open transaction' : 'The open transaction had failed and was rolled back'}; ${msg}`;
    c.mode = m; renderAll(); note(msg);
  };
  const iso = (l) => { c.iso = l; renderAll(); note(`Isolation level: ${l}. This demo runs one session at a time, so every level reads the same rows here.`); };
  return [{ label: 'Auto-commit', check: c.mode === 'auto', radio: true, act: () => setMode('auto') }, { label: 'Manual commit', check: c.mode === 'manual', radio: true, act: () => setMode('manual') }, 0,
    { head: 'Isolation level' }, ...['read committed', 'repeatable read', 'serializable'].map((l) => ({ label: l[0].toUpperCase() + l.slice(1), check: c.iso === l, radio: true, act: () => iso(l) }))];
}
const maint = (what) => {
  const c = targetConn(); submit(c, [{ sql: what, start: 0 }], { origin: 'menu', done: (res) => { const r = res[0]; note(r.err ? `ERROR: ${r.err.message}` : r.info ?? `${what} done on ${c.name}: there are no statistics to gather in this demo's engine.`); renderAll(); } });
};
const toolsItems = () => [{ label: 'Back up…', act: () => R.backup(targetConn()) }, { label: 'Global backup…', act: () => note('Global backup runs pg_dumpall: roles and tablespaces too, into one file on your disk.') },
  { label: 'Restore…', act: () => note('Restore reads a dump file from your disk: Kerno runs pg_restore or psql on it.') }, { label: 'Execute script…', act: () => note('Execute script runs psql on a .sql file from your disk, with its log here.') }, 0,
  { label: 'Analyze…', act: () => maint('ANALYZE') }, { label: 'Vacuum…', act: () => maint('VACUUM') }, 0,
  { label: 'Open dashboard', act: () => R.openDash(targetConn()) }, { label: 'Session manager', act: () => R.openDash(targetConn(), 'sessions') }, { label: 'Lock manager', act: () => R.openDash(targetConn(), 'locks') }, 0,
  { label: 'Create new task…', act: () => note('A task keeps a tool’s settings under a name, to run again from the Tasks view.') }, { label: 'Tasks', act: () => note('The Tasks view lists saved tasks with their last run and log.') }, 0,
  { label: 'Reset sample data', act: () => resetData(targetConn()) }, 0, { label: 'What can I do here? (guide to this demo)', act: () => ACT.guide() }];
const tabMenu = (t, at) => openMenu([{ label: 'Close', act: () => closeTabFn(t.id) }, { label: 'Close others', dis: A.tabs.length < 2, act: () => closeMany(A.tabs.filter((x) => x !== t).map((x) => x.id)) },
  { label: 'Close to the right', dis: A.tabs.at(-1) === t, act: () => closeMany(A.tabs.slice(A.tabs.indexOf(t) + 1).map((x) => x.id)) }, { label: 'Close all', act: () => closeMany(A.tabs.map((x) => x.id)) }, 0,
  { label: 'Rename…', act: () => R.prompt({ title: 'Rename the tab', label: 'Name', value: t.title, ok: (v) => { t.title = v; renderTabs(); } }) }], at, { label: 'Tab' });

Object.assign(ACT, {
  newconn: () => R.connDialog('general'),
  newconnmenu: (el) => openMenu([['pg', 'PostgreSQL'], ['mysql', 'MySQL'], ['mariadb', 'MariaDB'], ['sqlite', 'SQLite']].map(([e, l]) => ({ label: l, act: () => R.connDialog('general', null, 'none', e) })), el, { label: 'New connection of an engine' }),
  connect: () => { const c = selConn() ?? targetConn(); connect(c); A.tree.exp.add(`c:${c.id}`); renderAll(); note(`Connected “${c.name}”.`); },
  disconnect: () => { const c = tabConn() ?? selConn(); connect(c, false); renderAll(); if (!D.status.querySelector('.k-note').textContent) note(`Disconnected “${c.name}”.`); },
  neweditormenu: (el) => openMenu([{ head: 'Recent SQL scripts' }, ...A.saved.slice(0, 5).map((s) => ({ label: `${s.name.toLowerCase().replace(/[^a-z0-9]+/g, '-')}.sql`, act: () => openQuery(targetConn(), s.sql, { title: s.name }) })), 0,
    { label: 'Open SQL file…', act: () => note('Opens a .sql file from your disk in a new query tab.') }], el, { label: 'Recent SQL scripts' }),
  modemenu: (el) => openMenu(modeItems(tabConn() ?? selConn() ?? A.conns[0]), el, { label: 'Transaction mode' }),
  tabmode: (el) => openMenu(modeItems(tabConn()), el, { label: 'Commit mode' }),
  readonly: (el, x) => { const c = x?.dbs ? x : tabConn() ?? selConn() ?? A.conns[0]; c.ro = !c.ro; A.treeDirty = true; renderAll(); note(c.ro ? `“${c.name}” is read-only: Kerno blocks every write here.` : `“${c.name}” takes writes again.`); },
  connpicker: (el) => openMenu(connItems(), el, { label: 'Active connection' }), tabconn: (el) => openMenu(connItems(), el, { label: 'Connection of this tab' }),
  editormenu: (el) => editorMenu(el),
  dbpicker: (el) => openMenu(dbItems(), el, { label: 'Database and schema' }), tabdb: (el) => openMenu(dbItems(), el, { label: 'Database' }), tabschema: (el) => openMenu(dbItems(), el, { label: 'Schema' }),
  tools: (el) => openMenu(toolsItems(), el, { label: 'Database tools' }),
  tabclose: (el) => closeTabFn(el.dataset.v),
  duplicate: (c) => { const n = { ...c, id: `c${++A.seq}`, name: `${c.name} (copy)`, connected: false, tx: null, dbs: structuredClone(c.dbs) }; A.conns.push(n); A.treeDirty = true; renderAll(); note(`Duplicated “${c.name}”, without its password.`); },
  deleteConn: (c) => { closeMany(A.tabs.filter((t) => t.conn === c.id).map((t) => t.id)); A.conns = A.conns.filter((x) => x !== c); A.treeDirty = true; renderAll(); note(`Deleted the connection “${c.name}”.`); },
  newFolder: () => R.prompt({ title: 'New folder', label: 'Name', value: 'New folder', ok: (v) => { A.folders.push({ id: `f${++A.seq}`, name: v }); A.treeDirty = true; renderAll(); } }),
  toggle: (el) => toggle(el.dataset.v),
});
// Commands that act in a query tab: a palette entry from elsewhere says so.
R.inQuery = (what) => {
  const t = cur(); if (t?.kind !== 'query') return note('This command acts in a query tab: open one with “New Query Tab”.');
  if (what === 'format') return formatEditor();
  if (what === 'comment') return commentEditor();
  if (what === 'explain' || what === 'analyze') return runTab(t, what);
  if (what === 'resexport' && !t.results[t.ri]?.rows) return note('Run a SELECT first: its result is what gets exported.');
  ACT[what]();
};
// Editor edits go through insertText, so the browser's undo keeps them.
function replaceText(t, from, to, text) {
  t.focus({ preventScroll: true }); t.setSelectionRange(from, to);
  if (!document.execCommand?.('insertText', false, text)) t.setRangeText(text, from, to, 'end');
  edited();
}
function formatEditor() {
  const t = ta(), r = formatSql(t.value);
  if (r.text !== t.value) { replaceText(t, 0, t.value.length, r.text); t.setSelectionRange(0, 0); t.scrollTop = 0; syncEditor(); }
  note(r.msg);
}
function commentEditor() {
  const t = ta(), r = toggleComment(t.value, t.selectionStart, t.selectionEnd);
  replaceText(t, r.from, r.to, r.text); t.setSelectionRange(r.from, r.from + r.text.length); syncEditor();
}
// The editor's right-click menu (the app's Editor menu).
function editorMenu(at) {
  const t = ta(), sel = t.value.slice(t.selectionStart, t.selectionEnd), tab = cur();
  const clip = (cut) => { if (!sel) return note('Select some text first.'); copyText(sel, cut ? 'the selection (cut)' : 'the selection'); if (cut) replaceText(t, t.selectionStart, t.selectionEnd, ''); };
  openMenu([{ label: 'Run statement', kbd: '⌘↵', act: () => runTab(tab, 'stmt') }, { label: 'Run script', kbd: '⌘⇧↵', act: () => runTab(tab, 'all') }, { label: 'Explain', act: () => runTab(tab, 'explain') }, 0,
    { label: 'Format SQL', kbd: '⌘⇧F', act: formatEditor }, { label: 'Toggle comment', kbd: '⌘/', act: commentEditor }, 0,
    { label: 'Cut', kbd: '⌘X', dis: !sel, act: () => clip(true) }, { label: 'Copy', kbd: '⌘C', dis: !sel, act: () => clip(false) },
    { label: 'Paste', kbd: '⌘V', act: () => { if (!navigator.clipboard?.readText) return note('This browser does not let a page read the clipboard: press ⌘V or Ctrl+V in the editor.'); navigator.clipboard.readText().then((x) => replaceText(t, t.selectionStart, t.selectionEnd, x), () => note('The browser did not allow reading the clipboard: press ⌘V or Ctrl+V in the editor.')); } }, 0,
    { label: 'Save as saved query…', act: () => ACT.qsave() }], at, { label: 'Editor' });
}
R.exportHere = () => { const t = cur(); if (t?.kind === 'data') return ACT.dexport(); if (t?.kind === 'query' && t.results[t.ri]?.rows) return ACT.resexport(); note('Open a table or run a SELECT first: Export writes its rows.'); };
R.designSelected = (add) => {
  const n = node(A.tree.sel), t = cur(), rel = n?.rel ? [conn(n.c), n.d, n.rel, n.kind] : t?.rel ? [conn(t.conn), t.db, t.rel, live(conn(t.conn), t.db).rels[t.rel]?.kind] : null;
  if (!rel || (add && rel[3] !== 'table')) return note(add ? 'Select a table in the tree first.' : 'Select a table or a view in the tree first.');
  return add ? openDesign(rel[0], rel[1], rel[2], true) : R.openStruct(rel[0], rel[1], rel[2]);
};
R.resetData = () => resetData(targetConn());

// ---------------------------------------------------------------- Events.
let closedFor = null; // the dropdown button whose menu a press just closed: its click must not reopen it
export function wire() {
  const root = D.root;
  ['pointerdown', 'keydown', 'input'].forEach((ev) => root.addEventListener(ev, () => { A.touched = true; }, true));
  root.addEventListener('pointerdown', (e) => {
    closedFor = null;
    if (!e.target.closest('.k-menu') && menuOpen()) { closedFor = e.target.closest('[data-a]'); closeMenu(false); }
  });
  root.addEventListener('mousedown', (e) => { if (e.target.closest('.k-pop')) e.preventDefault(); if (e.button === 1 && e.target.closest('.k-tab')) e.preventDefault(); });
  D.mlayer.addEventListener('mouseover', menuHover);
  root.addEventListener('click', (e) => {
    const a = e.target.closest('[data-a]');
    if (a && a === closedFor && a.closest('.k-tool, .k-bar, .k-status, .k-foot, .k-filter')) { closedFor = null; return; }
    if (a && a.tagName !== 'INPUT' && !a.disabled && a.getAttribute('aria-disabled') !== 'true' && ACT[a.dataset.a]) { ACT[a.dataset.a](a, e); return after(); }
    const cell = e.target.closest('.k-grid [data-cell]'); if (cell && !e.target.closest('input')) { selectCell(cell, e.shiftKey); return after(); }
    const tab = e.target.closest('.k-tab'); if (tab) { activate(tab.dataset.tab); return after(); }
    const ti = e.target.closest('[role="treeitem"]'); if (ti) { select(ti.dataset.id); return after(); }
  });
  root.addEventListener('auxclick', (e) => { const tab = e.target.closest('.k-tab'); if (e.button === 1 && tab) { closeTabFn(tab.dataset.tab); after(); } });
  root.addEventListener('dblclick', (e) => {
    const ti = e.target.closest('[role="treeitem"]'); if (ti && !e.target.closest('[data-a]')) { openNode(node(ti.dataset.id)); return after(); }
    const cell = e.target.closest('[data-cell]');
    if (cell && !cell.querySelector('input') && !e.target.closest('[data-a]')) { if (cell.closest('.k-grid.ed')) startEdit(cell); else openValue(cell.dataset.cell.split(':').map(Number)); return after(); }
    if (e.target.closest('.k-tabs') && !e.target.closest('.k-tab')) { ACT.newquery(); after(); }
  });
  root.addEventListener('contextmenu', (e) => {
    const ti = e.target.closest('[role="treeitem"]');
    if (ti) { e.preventDefault(); nodeMenu(node(ti.dataset.id), D.local(e.clientX, e.clientY)); return after(); }
    if (e.target.closest('.k-tree') || e.target.closest('.k-side') && !e.target.closest('input')) { e.preventDefault(); nodeMenu(null, D.local(e.clientX, e.clientY)); return; }
    const tab = e.target.closest('.k-tab'); if (tab) { e.preventDefault(); tabMenu(A.tabs.find((t) => t.id === tab.dataset.tab), D.local(e.clientX, e.clientY)); return; }
    const xy = D.local(e.clientX, e.clientY), cell = e.target.closest('.k-grid [data-cell]'), hd = e.target.closest('.k-gh [data-ci]'), rn = e.target.closest('.k-grid .k-rn');
    if (cell && !e.target.closest('input')) { e.preventDefault(); cellMenu(cell, xy); return after(); }
    if (hd) { e.preventDefault(); headMenu(+hd.dataset.ci, xy); return after(); }
    if (rn) { e.preventDefault(); ACT.rowsel(rn, e); cellMenu(rn.parentNode.querySelector('[data-cell]'), xy); return after(); }
    if (e.target.classList.contains('k-ta')) { e.preventDefault(); editorMenu(xy); return after(); }
  });
  root.addEventListener('pointerdown', (e) => { if (e.target.dataset?.rs) startResize(e); });
  root.addEventListener('input', (e) => {
    const el = e.target;
    if (el.classList.contains('k-ta')) { edited(); complete(false); return; }
    if (el.dataset.a === 'palq') { A.pal.q = el.value; A.pal.i = 0; renderPal(); return; }
    if (el.dataset.a === 'filter') { A.tree.filter = el.value; renderTree(); return; }
    if (el.dataset.m && el.type !== 'checkbox' && el.type !== 'radio' && el.tagName !== 'SELECT') bound(el);
  });
  root.addEventListener('change', (e) => { const el = e.target; if (el.dataset.recv) return recordInput(el, false); if (el.dataset.m && (el.type === 'checkbox' || el.type === 'radio' || el.tagName === 'SELECT')) bound(el); });
  root.addEventListener('scroll', (e) => { if (e.target.classList?.contains('k-ta')) scrollSync(); }, true);
  root.addEventListener('focusout', (e) => {
    if (e.target.dataset?.edit) commitEdit(e.target, true, e.relatedTarget);
    if (e.target.classList?.contains('k-ta') && !e.relatedTarget?.closest?.('.k-pop')) setTimeout(() => { if (document.activeElement !== ta()) closePop(); }, 0);
  });
  ['keyup', 'click'].forEach((ev) => root.addEventListener(ev, (e) => { if (e.target.classList?.contains('k-ta')) syncEditor(); }));
  root.addEventListener('keydown', onKey);
}
// After a visitor's action: the page hears when the window now shows another of its scenes.
function after() { R.follow?.(); }

// A model path such as "g.name" or "tables.shop.customers": a key may itself hold a dot (schema.table).
function setPath(o, path, v) { const ks = path.split('.'); while (ks.length > 1 && o[ks[0]] && typeof o[ks[0]] === 'object' && !(ks.join('.') in o)) o = o[ks.shift()]; o[ks.join('.')] = v; }
function bound(el) { // a data-m control changed: write the model, then refresh what depends on it
  const inDlg = !!el.closest('.k-dlg'), m = inDlg ? A.dlg : cur();
  let v = el.type === 'checkbox' ? el.checked : el.value;
  if (el.type === 'radio' && el.name === 'kui-colour') v = +v;
  setPath(m, el.dataset.m, v);
  if (m.kind === 'backup' && /^schemas\./.test(el.dataset.m) && v) for (const t of Object.keys(m.tables)) if (m.tables[t] === undefined) m.tables[t] = true;
  if (m.kind === 'conn' && m.engine === 'sqlite' && (m.tab === 'ssl' || m.tab === 'ssh')) m.tab = 'general'; // a file has no TLS or tunnel
  const text = el.type !== 'checkbox' && el.type !== 'radio' && el.tagName !== 'SELECT';
  if (!text) return keep(inDlg ? renderLayer : renderView);
  if (m.kind === 'design') designInput(m);
  if (m.kind === 'export') exportPreview(m);
  if (m.kind === 'backup') { const w = D.layer.querySelector('[data-writes]'); if (w) w.textContent = backupPath(m); }
  if (!inDlg) TABS[m.kind]?.input?.(m);
  if ((m.kind === 'conn' && el.dataset.m === 'search') || m.kind === 'queries') keep(renderLayer);
}

function onKey(e) {
  const el = e.target, mod = e.metaKey || e.ctrlKey;
  if (mod && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'k') { e.preventDefault(); return A.pal ? closePal(true) : openPal(); }
  if (el.dataset.a === 'palq') {
    const act = { ArrowDown: () => palMove(1), ArrowUp: () => palMove(-1), Enter: () => palRun(A.pal.i), Escape: () => closePal(true) }[e.key];
    if (act) { e.preventDefault(); e.stopPropagation(); act(); after(); }
    return;
  }
  if (el.closest?.('.k-menu')) { menuKey(e); return; }
  if (el.classList.contains('k-ta')) {
    const open = popOpen();
    if (mod && e.key === 'Enter') { e.preventDefault(); closePop(); runTab(cur(), e.shiftKey ? 'all' : 'stmt'); }
    else if (mod && e.shiftKey && e.key.toLowerCase() === 'f') { e.preventDefault(); closePop(); formatEditor(); }
    else if (mod && (e.key === '/' || e.code === 'Slash')) { e.preventDefault(); closePop(); commentEditor(); }
    else if ((e.key === 'F10' && e.shiftKey) || e.key === 'ContextMenu') { e.preventDefault(); closePop(); const r = el.getBoundingClientRect(); editorMenu(D.local(r.left + 40, r.top + 30)); }
    else if (e.ctrlKey && e.key === ' ') { e.preventDefault(); complete(true); }
    else if (open && (e.key === 'ArrowDown' || e.key === 'ArrowUp')) { e.preventDefault(); moveComp(e.key === 'ArrowDown' ? 1 : -1); }
    else if (open && (e.key === 'Enter' || e.key === 'Tab')) { e.preventDefault(); pickComp(); }
    else if (open && e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); closePop(); }
    return;
  }
  if (el.dataset.edit) { if (e.key === 'Enter') { e.preventDefault(); el.blur(); } else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); commitEdit(el, false); } return; }
  if (e.key === 'Enter' && (el.dataset.a === 'where' || el.dataset.a === 'rwhere')) { e.preventDefault(); return el.dataset.a === 'where' ? ACT.filterrun() : ACT.refilter(); }
  if (e.key === 'Enter' && el.id === 'kui-pv') { e.preventDefault(); return ACT.promptok(); }
  if (e.key === 'Enter' && A.dlg?.kind === 'params' && el.tagName === 'INPUT' && el.type !== 'checkbox') { e.preventDefault(); return ACT.paramsok(); }
  if (el.dataset.recv && e.key === 'Enter') { e.preventDefault(); return recordInput(el, true); }
  if (e.key === 'Escape' && !A.dlg && el.closest?.('.k-vp') && closeValue()) { e.preventDefault(); return; }
  // Rows that act on click (the dashboard's) answer Enter and Space as buttons do.
  if ((e.key === 'Enter' || e.key === ' ') && el.dataset.a && !/^(BUTTON|INPUT|TEXTAREA|SELECT)$/.test(el.tagName) && ACT[el.dataset.a]) { e.preventDefault(); ACT[el.dataset.a](el, e); return after(); }
  if (e.key === 'Escape' && A.dlg) { e.preventDefault(); return closeDlg(); }
  if (el.getAttribute('role') === 'treeitem') { treeKey(e, el); return after(); }
  if (el.classList.contains('k-tab')) {
    const i = A.tabs.findIndex((t) => t.id === el.dataset.tab), d = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
    if (d) { e.preventDefault(); activate(A.tabs[(i + d + A.tabs.length) % A.tabs.length].id); }
    else if (e.key === 'Home' || e.key === 'End') { e.preventDefault(); activate(A.tabs[e.key === 'Home' ? 0 : A.tabs.length - 1].id); }
    else if (e.key === 'Delete' || e.key === 'Backspace') { e.preventDefault(); closeTabFn(el.dataset.tab); }
    else if ((e.key === 'F10' && e.shiftKey) || e.key === 'ContextMenu') { e.preventDefault(); tabMenu(A.tabs[i], el); }
    return after();
  }
  if (el.getAttribute('role') === 'tab') {
    const tabs = [...el.parentNode.querySelectorAll('[role="tab"]')], i = tabs.indexOf(el), d = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
    if (d) { e.preventDefault(); const n = tabs[(i + d + tabs.length) % tabs.length]; ACT[n.dataset.a](n); }
    return;
  }
  if (el.dataset.cell) { gridKey(e, el); return after(); }
}

Object.assign(R, {
  all: renderAll, view: renderView, res: renderRes, tabs: renderTabs, status: renderStatus, toolbar: renderToolbar, tree: renderTree, note: noteFn, inert: inertFn, keep,
  layer: renderLayer, focusDlg, closeTab: closeTabFn, closeAll: () => closeMany(A.tabs.map((t) => t.id)), targetConn, openData, openDesign, closeMenu, closePop,
  filter: (v) => { A.tree.filter = v; D.root.querySelector('[data-a="filter"]').value = v; renderTree(); },
});
