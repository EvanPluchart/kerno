// The results grid and the data grid: drawing, selection, the cell and header menus, copying, the value
// panel, the record view and the foreign-key jumps. A grid's view state lives on its target `g`: the data
// tab itself, or the query result shown. g.sel = { a, b } (anchor and end, [row, column]), g.hide (Set of
// column indices), g.w (widths), g.view (value panel: { ri, ci, mode }), g.rec / g.recRow (record view).
// Selection patches classes in place, never redraws the cell under the pointer: a real double-click
// reaches the same element.
import { A, ACT, TABS, R, D, note, cur } from './core.js';
import { esc, ic, btn } from './ui.js';
import { fmt, lit, NUM } from './sql.js';
import { openMenu } from './menu.js';
import { gridModel, openData, startEdit, putValue, rerun } from './views.js';

export const gridOf = (t) => (t?.kind === 'data' ? t : t?.kind === 'query' ? t.results[t.ri] ?? null : null);
export const fmtCell = (v, t) => (v && typeof v === 'object' && v.def ? '<span class="k-null">default</span>' : v === null ? '<span class="k-null">NULL</span>' : v === undefined ? '<span class="k-null">default</span>'
  : t === 'bool' ? `<span class="k-bool">${v}</span>` : esc(fmt(v, t)));
const qi = (s) => (/^[a-z_][a-z0-9_]*$/.test(s) ? s : `"${s.replace(/"/g, '""')}"`);
const plain = (v, t) => (v === null || v === undefined || typeof v === 'object' ? '' : fmt(v, t));
const visOf = (cols, g) => cols.map((_, i) => i).filter((i) => !g.hide?.has(i));
// The selection as [first row, last row, first visible position, last visible position].
function range(g, vis) {
  if (!g.sel) return null;
  const { a, b } = g.sel, p = (ci) => Math.max(0, vis.indexOf(ci));
  return [Math.min(a[0], b[0]), Math.max(a[0], b[0]), Math.min(p(a[1]), p(b[1])), Math.max(p(a[1]), p(b[1]))];
}
// Foreign keys of a result column that comes from a table: the one it holds, and the ones pointing at it.
export const fkOut = (db, col) => col?.src && db.fks.find((f) => f.table === col.src.rel && f.col === col.src.col);
const fkIn = (db, col) => (col?.src ? db.fks.filter((f) => f.ref === col.src.rel && f.refcol === col.src.col) : []);

// ---------------------------------------------------------------- Drawing.
export function gridHTML(cols, rows, { ed, label, sort, g = {}, db } = {}) {
  const vis = visOf(cols, g), rg = range(g, vis), focus = g.sel?.b ?? [0, vis[0]];
  const w = Object.fromEntries(vis.map((ci) => [ci, g.w?.[ci] ?? Math.round(Math.min(300, Math.max(cols[ci].n.length * 7.4 + cols[ci].t.length * 6.4 + 40, ...rows.slice(0, 30).map((r) => fmt(r.v[ci], cols[ci].t).length * 7.55 + 12))))]));
  const fks = db ? cols.map((c) => fkOut(db, c)) : [];
  const head = vis.map((ci) => {
    const c = cols[ci], s = sort?.[0] === ci ? (sort[1] ? 'descending' : 'ascending') : 'none';
    return `<div role="columnheader" aria-sort="${s}" data-ci="${ci}"><button type="button" data-a="sort" data-v="${ci}" tabindex="-1" title="Sort by ${esc(c.n)} (right-click for more)"><span>${esc(c.n)}</span><small>${esc(c.t)}</small>${ic('sort')}</button><span class="k-rs" data-rs="${ci}" title="Drag to resize"></span></div>`;
  }).join('');
  const body = rows.map((r, ri) => {
    const rowOn = rg && ri >= rg[0] && ri <= rg[1] && rg[2] === 0 && rg[3] === vis.length - 1;
    return `<div class="k-gr${r.del ? ' del' : r.isNew ? ' new' : ''}" role="row"><div class="k-rn${rowOn ? ' sel' : ''}" role="rowheader" data-a="rowsel" data-v="${ri}" title="Select row ${ri + 1}">${r.isNew ? '+' : ri + 1}</div>` + vis.map((ci, vp) => {
      const c = cols[ci], v = r.v[ci], on = !!rg && ri >= rg[0] && ri <= rg[1] && vp >= rg[2] && vp <= rg[3], f = fks[ci];
      const jump = jumpHTML(f, c, r, ri, ci);
      return `<div role="gridcell" tabindex="${ri === focus[0] && ci === focus[1] ? 0 : -1}" data-cell="${ri}:${ci}" aria-selected="${on}" class="${NUM.has(c.t) ? 'r' : ''}${r.mod?.has(ci) ? ' mod' : ''}${on ? ' sel' : ''}${jump ? ' fk' : ''}"${ed ? ' aria-readonly="false"' : ''}>${fmtCell(r.v[ci], c.t)}${jump}</div>`;
    }).join('') + '<div></div></div>';
  }).join('');
  return `<div class="k-grid${ed ? ' ed' : ''}" role="grid" aria-multiselectable="true" aria-label="${esc(label)}" aria-rowcount="${rows.length + 1}" data-vis="${vis.join(',')}" data-ws="${vis.map((ci) => w[ci]).join(',')}" style="--cols:44px ${vis.map((ci) => `${w[ci]}px`).join(' ')} minmax(0,1fr)">`
    + `<div class="k-gr k-gh" role="row"><div></div>${head}<div></div></div>${body}${rows.length ? '' : '<div class="k-gnone">No rows.</div>'}</div>`;
}
const jumpHTML = (f, c, r, ri, ci) => { const v = r.v[ci]; return f && v !== null && v !== undefined && typeof v !== 'object' && !r.isNew ? btn('k-fk', ic('jump'), 'fkgo', { v: `${ri}:${ci}`, title: `Go to ${f.ref} (${f.refcol} = ${fmt(v, c.t)})`, label: `Go to the ${f.ref.split('.')[1]} row ${fmt(v, c.t)}`, extra: ' tabindex="-1"' }) : ''; };
// After an edit, the cell and the tab's bar are patched in place, never redrawn: the click that ended the
// edit (on another cell, or on Set NULL) still lands on the element it pressed.
export function patchCell(t, cell) {
  const m = gridModel(t), [ri, ci] = cell.dataset.cell.split(':').map(Number), r = m.rows[ri], c = m.cols[ci]; if (!r) return;
  const jump = jumpHTML(fkOut(m.db, c), c, r, ri, ci);
  cell.innerHTML = fmtCell(r.v[ci], c.t) + jump; cell.classList.toggle('mod', !!r.mod?.has(ci)); cell.classList.toggle('fk', !!jump);
  patchBar(t); R.status(); R.tabs();
}
// The bar's controls that did not change stay the same elements.
export function patchBar(t) {
  const bar = D.view.querySelector('.k-bar'), tmp = document.createElement('div'); tmp.innerHTML = TABS[t.kind].render(t);
  const now = tmp.querySelector('.k-bar'); if (!bar || !now) return;
  const a = [...bar.children], b = [...now.children];
  if (a.length !== b.length) return bar.replaceWith(now);
  a.forEach((x, i) => { if (x.outerHTML !== b[i].outerHTML) x.replaceWith(b[i]); });
}
// Rows that moved (sort, filter, refresh) leave no selection or value panel on a row position.
export const unselect = (g) => { if (g) { g.sel = null; g.view = null; } };
// The grid of a tab, with its value panel, or its record view.
export function gridArea(t, m, label) {
  const g = gridOf(t);
  if (g.rec) return recordHTML(m, g);
  return `<div class="k-gw">${gridHTML(m.cols, m.rows, { ed: m.ed, label, sort: g.sort, g, db: m.db })}${panelHTML(m, g)}</div>`;
}

// ---------------------------------------------------------------- Value panel.
const isJson = (v, t) => t === 'json' || t === 'jsonb' || (typeof v === 'string' && /^\s*[[{]/.test(v) && (() => { try { JSON.parse(v); return true; } catch { return false; } })());
const bytes = (s) => new TextEncoder().encode(s);
function hexDump(s) {
  const b = bytes(s), out = [];
  for (let i = 0; i < b.length; i += 16) {
    const row = [...b.slice(i, i + 16)];
    out.push(`${i.toString(16).padStart(4, '0')}  ${row.map((x) => x.toString(16).padStart(2, '0')).join(' ').padEnd(47)}  ${row.map((x) => (x >= 32 && x < 127 ? String.fromCharCode(x) : '.')).join('')}`);
  }
  return out.join('\n');
}
function panelText(m, g) {
  const { ri, ci } = g.view, c = m.cols[ci], v = m.rows[ri]?.v[ci] ?? null, json = isJson(v, c.t);
  const mode = g.view.mode === 'json' && !json ? 'text' : g.view.mode ?? (json ? 'json' : 'text');
  const s = plain(v, c.t);
  return { c, v, json, mode, text: v === null || v === undefined || typeof v === 'object' ? null : mode === 'json' ? JSON.stringify(JSON.parse(s), null, 2) : mode === 'hex' ? hexDump(s) : s, size: bytes(s).length };
}
function panelHTML(m, g) {
  if (!g.view || !m.rows[g.view.ri]) return '';
  const p = panelText(m, g), modes = [...(p.json ? [['json', 'JSON']] : []), ['text', 'Text'], ['hex', 'Hex']];
  return `<aside class="k-vp" aria-label="Value of ${esc(p.c.n)}, row ${g.view.ri + 1}"><div class="k-vph"><b>${esc(p.c.n)}</b><small>${esc(p.c.t)} · row ${g.view.ri + 1}</small><span class="sp"></span>`
    + `${btn('k-x', ic('x'), 'vpclose', { title: 'Close the value panel (Esc)', label: 'Close the value panel' })}</div>`
    + `<div class="k-seg" role="group" aria-label="Show the value as">${modes.map(([v, l]) => btn('', l, 'vpmode', { v, pressed: p.mode === v })).join('')}</div>`
    + `<pre class="k-vpb${p.mode === 'text' ? ' wrap' : ''}" tabindex="0" aria-label="Value">${p.text === null ? '<span class="k-null">NULL</span>' : esc(p.text)}</pre>`
    + `<div class="k-vpf"><span class="k-mut">${p.text === null ? 'NULL' : `${p.size} B`}</span><span class="sp"></span>${btn('k-bbtn', 'Copy', 'vpcopy', { dis: p.text === null })}</div></aside>`;
}
const regrid = () => { if (cur()?.kind === 'data') R.view(); else R.res(); R.status(); };
function patchPanel() {
  const vp = D.view.querySelector('.k-vp'), t = cur(), g = gridOf(t);
  if (vp && g?.view) R.keep(() => { vp.outerHTML = panelHTML(gridModel(t), g); });
}
export function openValue(at) {
  const t = cur(), g = gridOf(t), [ri, ci] = at ?? g.sel?.b ?? [0, 0];
  g.view = { ri, ci, mode: g.view?.mode ?? null }; g.rec = false; regrid();
  const cell = D.view.querySelector(`[data-cell="${ri}:${ci}"]`); if (cell) { cell.focus({ preventScroll: true }); keepInView(cell.closest('.k-grid'), cell); }
  note(`The value panel shows ${gridModel(t).cols[ci].n} of row ${ri + 1}; selecting another cell shows its value. Esc closes it.`);
}
export const closeValue = () => { const g = gridOf(cur()); if (!g?.view) return false; g.view = null; regrid(); D.view.querySelector('[data-cell][tabindex="0"]')?.focus({ preventScroll: true }); return true; };

// ---------------------------------------------------------------- Record view.
function recordHTML(m, g) {
  const n = m.rows.length, ri = Math.max(0, Math.min(g.recRow ?? 0, n - 1)), r = m.rows[ri];
  if (!r) return '<div class="k-msg k-mut">No row to show. Record shows the selected row as a form, one field per column.</div>';
  const fields = visOf(m.cols, g).map((ci) => {
    const c = m.cols[ci], v = r.v[ci], edit = m.ed && !r.del && !(v && typeof v === 'object');
    return `<div class="k-recr${r.mod?.has(ci) ? ' mod' : ''}">${edit ? `<label class="n" for="kui-rec-${ci}">${esc(c.n)}</label>` : `<span class="n">${esc(c.n)}</span>`}<span class="t">${esc(c.t)}</span>`
      + (edit ? `<input class="k-in k-mono" id="kui-rec-${ci}" data-recv="${ri}:${ci}" value="${v === null || v === undefined ? '' : esc(fmt(v, c.t))}" placeholder="${v === null ? 'NULL' : ''}">` : `<span class="v" id="kui-rec-${ci}">${fmtCell(v, c.t)}</span>`) + '</div>';
  }).join('');
  return `<div class="k-rec" role="group" aria-label="Row ${ri + 1} of ${n}"><div class="k-rech">${btn('k-gbtn', 'Previous row', 'recmove', { v: -1, dis: ri <= 0 })}${btn('k-gbtn', 'Next row', 'recmove', { v: 1, dis: ri >= n - 1 })}`
    + `<span class="k-mut">Row ${ri + 1} of ${n}${r.del ? ' · marked for deletion' : r.isNew ? ' · new row' : ''}${m.ed && !r.del ? ' · a change waits as a pending edit until Apply' : ''}</span></div><div class="k-recl">${fields}</div></div>`;
}

// ---------------------------------------------------------------- Selection and keys.
function paint(grid, g) {
  const vis = grid.dataset.vis.split(',').map(Number), rg = range(g, vis);
  grid.querySelectorAll('[data-cell]').forEach((el) => {
    const [ri, ci] = el.dataset.cell.split(':').map(Number), vp = vis.indexOf(ci), on = !!rg && ri >= rg[0] && ri <= rg[1] && vp >= rg[2] && vp <= rg[3];
    el.classList.toggle('sel', on); el.setAttribute('aria-selected', on);
  });
  grid.querySelectorAll('.k-rn').forEach((el) => { const ri = +el.dataset.v; el.classList.toggle('sel', !!rg && ri >= rg[0] && ri <= rg[1] && rg[2] === 0 && rg[3] === vis.length - 1); });
}
export function selectCell(cell, extend = false, focus = true) {
  const g = gridOf(cur()), grid = cell.closest('.k-grid'); if (!g || !grid) return;
  const at = cell.dataset.cell.split(':').map(Number);
  g.sel = extend && g.sel ? { a: g.sel.a, b: at } : { a: at, b: at };
  paint(grid, g);
  grid.querySelector('[data-cell][tabindex="0"]')?.setAttribute('tabindex', '-1'); cell.tabIndex = 0;
  if (focus) { cell.focus({ preventScroll: true }); keepInView(grid, cell); }
  if (g.view) { g.view = { ...g.view, ri: at[0], ci: at[1] }; patchPanel(); }
}
function keepInView(grid, cell) { // scrolls the grid only, never the page
  const top = cell.offsetTop - 26, left = cell.offsetLeft - 44;
  if (top < grid.scrollTop) grid.scrollTop = top; else if (cell.offsetTop + cell.offsetHeight > grid.scrollTop + grid.clientHeight) grid.scrollTop = cell.offsetTop + cell.offsetHeight - grid.clientHeight;
  if (left < grid.scrollLeft) grid.scrollLeft = left; else if (cell.offsetLeft + cell.offsetWidth > grid.scrollLeft + grid.clientWidth) grid.scrollLeft = cell.offsetLeft + cell.offsetWidth - grid.clientWidth;
}
export function gridKey(e, el) {
  const mod = e.metaKey || e.ctrlKey, grid = el.closest('.k-grid'), row = el.parentNode, k = e.key;
  const step = { ArrowDown: 1, ArrowUp: -1 }[k], side = { ArrowRight: 1, ArrowLeft: -1 }[k];
  let to = null;
  if (step) { const cells = [...row.querySelectorAll('[data-cell]')], r = step > 0 ? row.nextElementSibling : row.previousElementSibling; to = r?.matches('.k-gr:not(.k-gh)') ? r.querySelectorAll('[data-cell]')[cells.indexOf(el)] : null; }
  else if (side) { to = side > 0 ? el.nextElementSibling : el.previousElementSibling; if (!to?.dataset.cell) to = null; }
  if (step || side) { e.preventDefault(); if (to) selectCell(to, e.shiftKey); return; }
  const g = gridOf(cur()), ed = grid.classList.contains('ed');
  if (mod && k.toLowerCase() === 'c') { e.preventDefault(); return copySel('tsv'); }
  if (mod && k.toLowerCase() === 'a') { e.preventDefault(); const cells = grid.querySelectorAll('[data-cell]'); selectCell(cells[0], false, false); selectCell(cells[cells.length - 1], true, false); el.focus({ preventScroll: true }); return note('Selected every cell: ⌘C or Ctrl+C copies them.'); }
  if ((k === 'Enter' || k === 'F2') && ed) { e.preventDefault(); return startEdit(el); }
  if (k === 'Enter' || k === ' ') { e.preventDefault(); return openValue(el.dataset.cell.split(':').map(Number)); }
  if (k === 'Escape' && g?.view) { e.preventDefault(); e.stopPropagation(); return closeValue(); }
  if ((k === 'F10' && e.shiftKey) || k === 'ContextMenu') { e.preventDefault(); return cellMenu(el, el); }
}
// Drag the right edge of a column header to resize it.
export function startResize(e) {
  const h = e.target, grid = h.closest('.k-grid'), ci = +h.dataset.rs, g = gridOf(cur());
  const vis = grid.dataset.vis.split(',').map(Number), ws = grid.dataset.ws.split(',').map(Number), at = vis.indexOf(ci), x0 = D.local(e.clientX, 0)[0], w0 = ws[at];
  e.preventDefault(); h.setPointerCapture(e.pointerId);
  const move = (ev) => { ws[at] = Math.round(Math.max(40, w0 + D.local(ev.clientX, 0)[0] - x0)); grid.style.setProperty('--cols', `44px ${ws.map((x) => `${x}px`).join(' ')} minmax(0,1fr)`); };
  const up = () => { h.removeEventListener('pointermove', move); g.w = { ...g.w, [ci]: ws[at] }; grid.dataset.ws = ws.join(','); };
  h.addEventListener('pointermove', move); h.addEventListener('pointerup', up, { once: true });
}

// ---------------------------------------------------------------- Copy and paste.
const FMT = { tsv: 'TSV', tsvh: 'TSV with column names', csv: 'CSV', json: 'JSON', md: 'Markdown', sql: 'SQL INSERT' };
function selection(m, g) {
  const vis = visOf(m.cols, g), rg = range(g, vis) ?? [0, 0, 0, 0];
  return { rows: m.rows.slice(rg[0], rg[1] + 1), cis: vis.slice(rg[2], rg[3] + 1) };
}
function asFormat(f, m, rows, cis) {
  const cols = cis.map((ci) => m.cols[ci]), names = cols.map((c) => c.n), cell = (r, j) => plain(r.v[cis[j]], cols[j].t);
  if (f === 'tsv' || f === 'tsvh') return (f === 'tsvh' ? [names.join('\t')] : []).concat(rows.map((r) => cis.map((_, j) => cell(r, j)).join('\t'))).join('\n');
  if (f === 'csv') { const q = (s) => (/[",\n\r]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s); return [names.map(q).join(','), ...rows.map((r) => cis.map((_, j) => q(cell(r, j))).join(','))].join('\n'); }
  if (f === 'json') return JSON.stringify(rows.map((r) => Object.fromEntries(cis.map((ci, j) => { const v = r.v[ci]; return [names[j], v && typeof v === 'object' ? null : cols[j].t === 'jsonb' && v !== null ? JSON.parse(v) : v]; }))), null, 2);
  if (f === 'md') return [`| ${names.join(' | ')} |`, `|${names.map((n, j) => (NUM.has(cols[j].t) ? ' ---: ' : ' --- ')).join('|')}|`, ...rows.map((r) => `| ${cis.map((_, j) => cell(r, j).replace(/\|/g, '\\|').replace(/\n/g, ' ')).join(' | ')} |`)].join('\n');
  const table = m.rel ?? (new Set(cols.map((c) => c.src?.rel)).size === 1 && cols[0].src?.rel) ?? 'result';
  return rows.map((r) => `INSERT INTO ${table} (${names.map(qi).join(', ')}) VALUES (${cis.map((ci, j) => (r.v[ci] && typeof r.v[ci] === 'object' ? 'DEFAULT' : lit(r.v[ci], cols[j].t))).join(', ')});`).join('\n');
}
export function copyText(s, what) {
  if (!navigator.clipboard?.writeText) return note(`This browser does not let the page copy: ${what} was not copied.`);
  navigator.clipboard.writeText(s).then(() => note(`Copied ${what}.`), () => note(`The browser did not allow copying ${what}.`));
}
function copySel(f) {
  const t = cur(), m = gridModel(t), { rows, cis } = selection(m, gridOf(t));
  const what = rows.length === 1 && cis.length === 1 && f === 'tsv' ? `the value of ${m.cols[cis[0]].n}` : `${rows.length} row${rows.length === 1 ? '' : 's'} × ${cis.length} column${cis.length === 1 ? '' : 's'} as ${FMT[f]}`;
  copyText(asFormat(f, m, rows, cis), what);
}
function paste() {
  const t = cur(), g = gridOf(t);
  if (!navigator.clipboard?.readText) return note('This browser does not let a page read the clipboard. Double-click a cell and paste into it instead.');
  navigator.clipboard.readText().then((txt) => {
    const m = gridModel(t), vis = visOf(m.cols, g), rg = range(g, vis) ?? [0, 0, 0, 0], lines = txt.replace(/\r?\n$/, '').split(/\r?\n/).map((l) => l.split('\t'));
    let n = 0;
    lines.forEach((l, i) => l.forEach((x, j) => { const ci = vis[rg[2] + j], ri = rg[0] + i; if (ci !== undefined && m.rows[ri]) { putValue(t, m.state, ri, ci, x); n++; } }));
    regrid(); R.tabs(); note(n ? `Pasted ${n} value${n === 1 ? '' : 's'}: they wait as pending changes until Apply.` : 'The clipboard is empty.');
  }, () => note('The browser did not allow reading the clipboard.'));
}

// ---------------------------------------------------------------- Menus.
function filterBy(not) {
  const t = cur(), g = gridOf(t), m = gridModel(t), [ri, ci] = g.sel.b, c = m.cols[ci], v = m.rows[ri].v[ci];
  if (v && typeof v === 'object') return note('This cell is not saved yet: there is no value to filter on.');
  const cond = v === null ? `${qi(c.n)} IS ${not ? 'NOT ' : ''}NULL` : `${qi(c.n)} ${not ? '<>' : '='} ${lit(v, c.t)}`;
  unselect(g);
  if (t.kind === 'data') {
    t.where = t.where.trim() ? `${t.where.trim()} AND ${cond}` : cond; if (!t.whist.includes(t.where)) t.whist.unshift(t.where);
    R.view(); R.status(); return note(`Filtered the rows: WHERE ${t.where}`);
  }
  if (!g.ast) return note('Only the result of a SELECT can be filtered.');
  g.where = g.where?.trim() ? `${g.where.trim()} AND ${cond}` : cond; if (!t.rwhist?.includes(g.where)) (t.rwhist ??= []).unshift(g.where);
  rerun(t, g); R.res(); R.status(); note(`Filtered the result: WHERE ${g.where}`);
}
function sortBy(ci, dir) {
  const t = cur(), g = gridOf(t); g.sort = dir === null ? null : [ci, dir]; unselect(g);
  regrid(); note(dir === null ? 'Back to the order the rows came in.' : `Sorted by ${gridModel(t).cols[ci].n}, ${dir ? 'descending' : 'ascending'}, in this grid.`);
}
function hide(ci) {
  const t = cur(), g = gridOf(t), m = gridModel(t);
  if (visOf(m.cols, g).length < 2) return note('The last column cannot be hidden.');
  g.hide = new Set([...(g.hide ?? []), ci]); if (g.view?.ci === ci) g.view = null; g.sel = null;
  regrid(); note(`Hid ${m.cols[ci].n}. “Show all columns” brings it back.`);
}
const showAll = () => { const g = gridOf(cur()); g.hide = new Set(); regrid(); note('Every column is shown again.'); };
export function openFiltered(c, d, rel, where, msg) {
  const t = openData(c, d, rel, { activate: false });
  t.where = where; if (!t.whist.includes(where)) t.whist.unshift(where);
  t.sort = null; t.sel = null; A.active = t.id; R.all(); note(msg);
}
function fkGo(ri, ci) {
  const m = gridModel(cur()), c = m.cols[ci], v = m.rows[ri].v[ci], f = fkOut(m.db, c);
  openFiltered(m.c, m.d, f.ref, `${f.refcol} = ${lit(v, c.t)}`, `Opened ${f.ref} on the row ${c.n} = ${fmt(v, c.t)} points to (foreign key ${f.name}).`);
}
function refItems(m, r) {
  return m.cols.flatMap((c, ci) => fkIn(m.db, c).map((f) => {
    const v = r.v[ci], rel = m.db.rels[f.table], i = rel?.cols.findIndex((x) => x.n === f.col), n = rel ? rel.rows.filter((x) => x[i] !== null && fmt(x[i]) === fmt(v)).length : 0;
    return { label: `${f.table.split('.')[1]} (${n})`, title: `${f.table} where ${f.col} = ${fmt(v, c.t)}`, act: () => openFiltered(m.c, m.d, f.table, `${f.col} = ${lit(v, c.t)}`, `Opened ${f.table}: the ${n} row${n === 1 ? '' : 's'} whose ${f.col} is ${fmt(v, c.t)}.`) };
  }));
}
export function cellMenu(cell, at) {
  const t = cur(), g = gridOf(t), m = gridModel(t), [ri, ci] = cell.dataset.cell.split(':').map(Number), rg = range(g, visOf(m.cols, g));
  if (!rg || ri < rg[0] || ri > rg[1] || !g.sel || !visOf(m.cols, g).slice(rg[2], rg[3] + 1).includes(ci)) selectCell(cell);
  else { g.sel = { a: g.sel.a, b: [ri, ci] }; }
  const c = m.cols[ci], r = m.rows[ri], v = r.v[ci], f = fkOut(m.db, c), refs = r.isNew ? [] : refItems(m, r), data = t.kind === 'data';
  const nn = c.src && m.db.rels[c.src.rel]?.cols?.find((x) => x.n === c.src.col)?.nn;
  openMenu([
    { label: 'Copy', kbd: '⌘C', act: () => copySel('tsv') }, { label: 'Copy as', sub: Object.entries(FMT).filter(([k]) => k !== 'tsv').map(([k, l]) => ({ label: l, act: () => copySel(k) })) },
    { label: 'Copy column name', act: () => copyText(c.n, `the column name ${c.n}`) },
    { label: m.ed ? 'Paste' : 'Paste (read-only grid)', dis: !m.ed, act: paste }, 0,
    { label: 'Filter by this value', act: () => filterBy(false) }, { label: 'Exclude this value', act: () => filterBy(true) },
    { label: 'Order by this column', sub: [{ label: 'Ascending', check: g.sort?.[0] === ci && !g.sort[1], radio: true, act: () => sortBy(ci, 0) }, { label: 'Descending', check: g.sort?.[0] === ci && !!g.sort[1], radio: true, act: () => sortBy(ci, 1) }, { label: 'As the rows came', check: !g.sort, radio: true, act: () => sortBy(ci, null) }] }, 0,
    ...(f && v !== null && v !== undefined && typeof v !== 'object' ? [{ label: `Go to ${f.ref.split('.')[1]} (${c.n} = ${fmt(v, c.t)})`, act: () => fkGo(ri, ci) }] : []),
    ...(refs.length ? [{ label: 'Rows referencing this one', sub: refs }] : []), ...(f || refs.length ? [0] : []),
    { label: 'View value', kbd: m.ed ? '' : 'Space', act: () => openValue([ri, ci]) },
    ...(data ? [{ label: 'Edit cell', kbd: '↵', dis: !m.ed || r.del, act: () => startEdit(D.view.querySelector(`[data-cell="${ri}:${ci}"]`)) },
      { label: nn ? 'Set NULL (NOT NULL)' : 'Set NULL', dis: !m.ed || nn, act: () => ACT.setnull() }, { label: 'Set default', dis: !m.ed, act: () => ACT.setdefault() }] : []), 0,
    { label: 'Hide column', act: () => hide(ci) }, { label: 'Show all columns', dis: !g.hide?.size, act: showAll },
    { label: g.rec ? 'Back to the grid' : 'Record view', act: () => ACT.record() }, 0,
    { label: 'Export…', act: () => R.exportHere() },
  ], at, { label: `Cell ${c.n}, row ${ri + 1}` });
}
export function headMenu(ci, at) {
  const t = cur(), g = gridOf(t), m = gridModel(t), c = m.cols[ci];
  openMenu([{ label: 'Sort ascending', check: g.sort?.[0] === ci && !g.sort[1], radio: true, act: () => sortBy(ci, 0) }, { label: 'Sort descending', check: g.sort?.[0] === ci && !!g.sort[1], radio: true, act: () => sortBy(ci, 1) },
    { label: 'Clear the sort', dis: !g.sort, act: () => sortBy(ci, null) }, 0,
    { label: `Filter on ${c.n}…`, act: () => { const box = D.view.querySelector(t.kind === 'data' ? '[data-a="where"]' : '[data-a="rwhere"]'); if (!box) return note('Only the result of a SELECT can be filtered.'); const w = box.value.trim(); box.value = `${w ? `${w} AND ` : ''}${qi(c.n)} = `; box.focus({ preventScroll: true }); box.setSelectionRange(box.value.length, box.value.length); note('Type the value, then Enter filters.'); } }, 0,
    { label: 'Hide column', act: () => hide(ci) }, { label: 'Show all columns', dis: !g.hide?.size, act: showAll }, 0,
    { label: 'Copy column name', act: () => copyText(c.n, `the column name ${c.n}`) }], at, { label: `Column ${c.n}` });
}

Object.assign(ACT, {
  rowsel: (el, e) => { const g = gridOf(cur()), grid = el.closest('.k-grid'), vis = grid.dataset.vis.split(',').map(Number), ri = +el.dataset.v, a = e?.shiftKey && g.sel ? g.sel.a[0] : ri;
    g.sel = { a: [a, vis[0]], b: [ri, vis.at(-1)] }; paint(grid, g); grid.querySelector(`[data-cell="${ri}:${vis[0]}"]`)?.focus({ preventScroll: true }); },
  fkgo: (el) => { const [ri, ci] = el.dataset.v.split(':').map(Number); fkGo(ri, ci); },
  vpmode: (el) => { gridOf(cur()).view.mode = el.dataset.v; patchPanel(); },
  vpclose: () => closeValue(),
  vpcopy: () => { const p = panelText(gridModel(cur()), gridOf(cur())); copyText(p.text, `the value of ${p.c.n}${p.mode === 'text' ? '' : ` as ${p.mode === 'json' ? 'JSON' : 'hex'}`}`); },
  record: () => {
    const t = cur(), g = gridOf(t); if (!g?.cols && t.kind === 'query') return note('Run a SELECT first: Record shows one of its rows as a form.');
    g.rec = !g.rec; g.recRow = g.sel?.b[0] ?? 0; if (g.rec) g.view = null; regrid();
    note(g.rec ? 'Record view: the selected row as a form, one field per column. Record again goes back to the grid.' : 'Back to the grid.');
  },
  recmove: (el) => { const g = gridOf(cur()); g.recRow = (g.recRow ?? 0) + +el.dataset.v; g.sel = { a: [g.recRow, g.sel?.a[1] ?? 0], b: [g.recRow, g.sel?.a[1] ?? 0] }; regrid(); D.view.querySelector(`[data-a="recmove"][data-v="${el.dataset.v}"]:not(:disabled)`)?.focus({ preventScroll: true }); },
});
// A value typed in the record view: a pending change, as in the grid. On Enter the form is drawn again;
// on leaving the field only the field and the tab's bar are patched, so the click that left it still lands.
export function recordInput(el, redraw) {
  const t = cur(), [ri, ci] = el.dataset.recv.split(':').map(Number);
  putValue(t, gridModel(t).state, ri, ci, el.value); R.status(); R.tabs();
  if (redraw) { R.view(); D.view.querySelector(`#kui-rec-${ci}`)?.focus({ preventScroll: true }); return; }
  const m = gridModel(t), r = m.rows[ri]; el.closest('.k-recr').classList.toggle('mod', !!r?.mod?.has(ci));
  patchBar(t);
}
