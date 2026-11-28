// The tab kinds of the window (TABS in core.js) and the openers the tree, menus and palette use.
// Each tab keeps its own state; a view is redrawn from it, so switching tabs loses nothing.
import { A, ACT, TABS, R, D, conn, live, submit, note, openTab, findTab, cur, pathOf, isProd, stopRefresh, PROD_NOTE } from './core.js';
import { esc, ic, logo, btn, MARK } from './ui.js';
import { parse, split, execute, wrapSelect, fmt, lit, NUM, cmp, SqlErr } from './sql.js';
import { pristine } from './data.js';
import { openMenu } from './menu.js';
import { gridHTML, gridArea, patchCell, unselect } from './grid.js';
import { scanParams, bindParams } from './format.js';

// ---------------------------------------------------------------- Sample queries.
export const Q1 = 'SELECT\n    o.id,\n    c.full_name,\n    c.email,\n    o.status,\n    o.total,\n    o.currency,\n    o.placed_at\nFROM shop.orders o\nJOIN shop.customers c ON c.id = o.customer_id\nORDER BY o.placed_at DESC\nLIMIT 50\n';
export const QX = 'SELECT\n    c.full_name,\n    count(*) AS orders,\n    sum(o.total) AS revenue\nFROM shop.orders o\nJOIN shop.customers c ON c.id = o.customer_id\nJOIN shop.order_items i ON i.order_id = o.id\nGROUP BY c.full_name\nORDER BY revenue DESC\nLIMIT 20\n';
export const Q2 = 'select id, full_name, email, tags from shop.customers limit 20\n';
export const QDEL = "DELETE FROM shop.orders WHERE status = 'cancelled'";
export const QDOOMED = "SELECT id, customer_id, status, total, placed_at FROM shop.orders WHERE status = 'cancelled' ORDER BY placed_at DESC LIMIT 50";
export const SAVED0 = [
  ['Revenue per customer', QX], ['Orders by status', 'SELECT status, count(*) AS orders, sum(total) AS amount\nFROM shop.orders\nGROUP BY status\nORDER BY 2 DESC;\n'],
  ['Low stock', 'SELECT sku, name, stock\nFROM shop.products\nWHERE is_active AND stock < 10\nORDER BY stock;\n'],
  ['Customers without orders', 'SELECT c.id, c.full_name, c.email\nFROM shop.customers c\nLEFT JOIN shop.orders o ON o.customer_id = c.id\nWHERE o.id IS NULL;\n'],
  ['Lifetime value, top 5', 'SELECT id, full_name, shop.customer_lifetime_value(id) AS value\nFROM shop.customers\nORDER BY value DESC\nLIMIT 5;\n'],
].map(([name, sql]) => ({ name, sql }));
const norm = (s) => s.replace(/\s+/g, ' ').trim().replace(/;$/, '').toLowerCase();

// ---------------------------------------------------------------- Openers.
// Query tabs are numbered by whatever opens them, with the lowest number no open tab holds: names stay
// unique, a tab keeps its name, and a window with no tab starts again at Query 1.
const nextQuery = () => { const used = new Set(A.tabs.map((t) => /^Query (\d+)$/.exec(t.title)?.[1]).filter(Boolean).map(Number)); let n = 1; while (used.has(n)) n++; return `Query ${n}`; };
export function openQuery(c, sql = '', { db = 'kerno', schema = null, run = false, title, scene, activate = true } = {}) {
  const t = openTab({ kind: 'query', conn: c.id, db, schema, sql, title: title ?? nextQuery(), results: [], ri: 0, shut: new Set(), raw: false, refresh: 0, scene }, activate);
  if (run) runTab(t, 'all', false);
  if (activate) { R.all(); D.view.querySelector('.k-ta')?.focus({ preventScroll: true }); }
  return t;
}
export function openData(c, d, k, { scene, activate = true } = {}) {
  let t = findTab((x) => x.kind === 'data' && x.conn === c.id && x.db === d && x.rel === k);
  if (!t) t = openTab({ kind: 'data', conn: c.id, db: d, rel: k, title: k.split('.')[1], pend: {}, del: [], add: [], where: '', whist: [], sort: null, scene }, activate);
  else if (activate) A.active = t.id;
  if (activate) R.all();
  return t;
}
export function openSource(c, d, key, title, text) {
  let t = findTab((x) => x.kind === 'source' && x.conn === c.id && x.key === key);
  if (!t) t = openTab({ kind: 'source', conn: c.id, db: d, key, title: `${title} · source`, gen: text });
  A.active = t.id; t.text = text(); R.all();
  return t;
}
export function openExport(src) { A.dlg = R.exportModel(src); R.all(); R.focusDlg(); }
export function copy(s) {
  const done = () => note(`Copied “${s.length > 60 ? `${s.slice(0, 60)}…` : s}”.`);
  if (navigator.clipboard?.writeText) navigator.clipboard.writeText(s).then(done, () => note(`The browser did not allow copying. The text was: ${s}`));
  else note(`The browser did not allow copying. The text was: ${s}`);
}
export function resetData(c) {
  c.dbs = pristine(); c.tx = null; A.treeDirty = true;
  for (const t of A.tabs) if (t.conn === c.id && t.kind === 'data') { t.pend = {}; t.del = []; t.add = []; }
  R.all(); note(`Reset the sample data of “${c.name}”.`);
}

// ---------------------------------------------------------------- Shared pieces.
const bar = (left, right = '', cls = '') => `<div class="k-bar${cls}"><span class="grp">${left}</span><span class="sp"></span>${right}</div>`;
const gb = (label, a, o = {}) => btn('k-gbtn', label, a, o);
const pick = (label, a, o = {}) => btn('k-pick', `${label}${ic('down', 's')}`, a, o);
// The grid of the tab in front, as the grid module reads it.
export function gridModel(t) {
  if (t.kind === 'data') { const s = dataState(t); return { cols: s.cols ?? [], rows: s.rows ?? [], ed: !s.ro, c: s.c, d: t.db, db: live(s.c, t.db), rel: t.rel, state: s }; }
  const r = t.results[t.ri], c = conn(t.conn);
  return { cols: r?.cols ?? [], rows: r?.rows ? sorted(r.rows.map((v) => ({ v })), r.sort) : [], ed: false, c, d: t.db, db: live(c, t.db), rel: null };
}
const sorted = (rows, sort) => (!sort ? rows : [...rows].sort((a, b) => { const x = a.v[sort[0]], y = b.v[sort[0]]; const d = x === y ? 0 : x === null ? 1 : y === null ? -1 : cmp(x, y); return sort[1] ? -d : d; }));
const offline = (c, what) => `<div class="k-off" role="status">${ic('unplug')}<span>“${esc(c.name)}” is not connected. Connect it to ${what}.</span>${btn('k-bbtn', 'Reconnect', 'reconnect')}</div>`;

// ---------------------------------------------------------------- Empty state.
export const emptyHTML = () => `<div class="k-empty"><img class="dk" src="${MARK.dark}" alt="" aria-hidden="true"><img class="lt" src="${MARK.light}" alt="" aria-hidden="true"><h3>No tab open</h3><p>Double-click a table in the tree to read its rows, or open a query tab to write SQL.</p><div class="k-row">${btn('k-btn', 'New Query Tab', 'newquery', { v: 'empty' })}${btn('k-btn2', 'What can I do here?', 'guide', { v: 'empty' })}</div></div>`;

// ---------------------------------------------------------------- Query tab.
function queryHTML(t) {
  const c = conn(t.conn), manual = c.mode === 'manual';
  return `<div class="k-bar"><span class="grp">${pick(`${logo()}${esc(c.name)}`, 'tabconn', { title: 'Connection of this tab' })}${pick(esc(t.db), 'tabdb', { title: 'Database of this tab' })}${pick(esc(t.schema ?? 'default schema'), 'tabschema', { title: 'Default schema of this tab' })}`
    + `${pick(manual ? 'Manual commit' : 'Auto-commit', 'tabmode', { title: 'Commit mode (⌃⌥A)' })}${manual ? `${btn('k-bbtn', 'Commit', 'commit', { dis: !c.tx })}${btn('k-bbtn', 'Rollback', 'rollback', { dis: !c.tx })}` : ''}</span><span class="sp"></span>`
    + `${btn('k-pick', ic('clock'), 'history', { title: 'Query history', label: 'Query history' })}${btn('k-pick', ic('mark'), 'saved', { title: 'Saved queries', label: 'Saved queries' })}`
    + `${gb(`Explain${ic('down', 's')}`, 'explainmenu', { title: 'Explain the statement' })}${gb('Run all', 'runall', { title: 'Run all statements (⌘⇧↵ or Ctrl+Shift+Enter)' })}`
    + `${btn('k-run', 'Run', 'run', { title: 'Run the statement (⌘↵ or Ctrl+Enter)' })}${btn('k-pick', ic('down', 's'), 'runmenu', { title: 'More ways to run', label: 'More ways to run' })}</div>`
    + (c.connected ? '' : offline(c, 'run statements'))
    + `<div class="k-ed${t.results[t.ri]?.plan ? ' short' : ''}"><div class="k-gut" aria-hidden="true"></div><div class="k-code"><div class="k-al"></div><pre class="k-hl" aria-hidden="true"></pre>`
    + `<textarea class="k-ta" spellcheck="false" autocapitalize="off" autocomplete="off" aria-label="SQL editor. Ctrl+Enter or Command+Enter runs the statement; add Shift to run them all." aria-autocomplete="list" aria-controls="kui-pop">${esc(t.sql)}</textarea>`
    + '<ul class="k-pop" id="kui-pop" role="listbox" aria-label="Completions" hidden></ul></div></div>'
    + `<div class="k-res">${resHTML(t)}</div>`;
}
export function resHTML(t) {
  const rs = t.results;
  if (!rs.length) return '<div class="k-msg k-mut">Run a statement to see its result here: ⌘↵ or Ctrl+Enter runs the one at the cursor.</div>';
  const r = rs[t.ri] ?? rs[0];
  const tabs = `<div class="k-rt" role="tablist" aria-label="Results">${rs.map((x, i) => `<button type="button" role="tab" class="${x.err ? 'bad' : ''}" aria-selected="${i === t.ri}" tabindex="${i === t.ri ? 0 : -1}" data-a="rtab" data-v="${i}">${esc(x.label)}</button>`).join('')}</div>`;
  const foot = (left) => `<div class="k-foot">${left}<span class="sql">${esc(r.sql.replace(/\s+/g, ' ').trim())}</span></div>`;
  const notices = r.notices?.length ? `<div class="k-notices" role="log">${r.notices.map((n) => `<div>${esc(/^(WARNING|NOTICE)/.test(n) ? n : `NOTICE: ${n}`)}</div>`).join('')}</div>` : '';
  if (r.err) return tabs + `<div class="k-errbox" role="alert"><b>${esc(r.err.message)}${r.err.code ? ` <span class="k-sqlstate">[${r.err.code}]</span>` : ''}</b>${r.err.detail ? `<p>${esc(r.err.detail).replace(/\n/g, '<br>')}</p>` : ''}${r.err.hint ? `<p class="k-mut">Hint: ${esc(r.err.hint)}</p>` : ''}${r.err.pos != null ? '<p class="k-mut">The place is underlined in the editor.</p>' : ''}</div>` + foot('');
  if (r.plan) return tabs + planHTML(t, r);
  if (r.msg || r.info) return tabs + notices + `<div class="k-msg${r.info ? ' k-warn' : ''}">${esc(r.msg || r.info)}</div>` + (r.cols ? gridHTML(r.cols, gridModel(t).rows, { label: 'Returned rows', g: r, sort: r.sort, db: gridModel(t).db }) : '<div class="k-fill"></div>') + foot('');
  const m = gridModel(t), rows = m.rows;
  return tabs + `<div class="k-filter"><span class="w">WHERE</span><input data-a="rwhere" value="${esc(r.where ?? '')}" placeholder="Filter the result on the server: a SQL condition, for example total > 100" aria-label="Filter the result: a SQL condition, Enter runs it">`
    + `${gb(`History${ic('down', 's')}`, 'rwhist', { title: 'Conditions used before' })}${btn('k-bbtn', 'Filter', 'refilter')}</div>` + notices
    + gridArea(t, m, 'Query result')
    + foot(`<span>${rows.length} row${rows.length === 1 ? '' : 's'}</span>${gb('Count', 'count', { title: 'Count every row of the statement, without its LIMIT' })}${gb(`Auto-refresh${t.refresh ? ` · ${t.refresh} s` : ''}${ic('down', 's')}`, 'autorefresh', { title: 'Read the result again every few seconds' })}${gb('Record', 'record', { pressed: !!r.rec, title: 'Show the selected row as a form' })}${gb('Export...', 'resexport', { title: 'Export these rows to a file' })}${r.multi ? '<span class="k-mut">Read-only result: its columns come from several tables.</span>' : ''}`);
}

// Plans. The sample aggregate query shows the plan Kerno drew for it (reference capture explain-plan);
// any other SELECT shows the steps this demo's engine took, with the rows each one returned, and no
// cost or time: those would be invented.
const PLAN = [
  [0, 'Limit', '', 648.4, 20, 20, 0.03, 16.3, ''],
  [1, 'Sort', '', 648.6, 100, 20, 0.08, 16.2, 'Sort Key: (sum(o.total)) DESC · Sort Method: top-N heapsort · Sort Space Type: Memory · Sort Space Used: 27'],
  [2, 'Aggregate', '', 645.7, 100, 100, 3.71, 16.2, 'Strategy: Hashed · Group Key: c.full_name · HashAgg Batches: 1 · Partial Mode: Simple'],
  [3, 'Hash Join', '', 550.7, 12500, 12500, 2.62, 12.5, 'Join Type: Inner · Hash Cond: (o.customer_id = c.id)'],
  [4, 'Hash Join', '', 490.3, 12500, 12500, 3.57, 9.41, 'Join Type: Inner · Hash Cond: (i.order_id = o.id)'],
  [5, 'Seq Scan', 'order_items', 230, 12500, 12500, 3.11, 3.11, 'Alias: i'],
  [5, 'Hash', '', 165, 5000, 5000, 0.82, 2.74, 'Hash Batches: 1 · Hash Buckets: 8192 · Original Hash Batches: 1 · Original Hash Buckets: 8192'],
  [6, 'Seq Scan', 'orders', 165, 5000, 5000, 1.92, 1.92, 'Alias: o'],
  [4, 'Hash', '', 21, 500, 500, 0.09, 0.42, 'Hash Batches: 1 · Hash Buckets: 1024 · Original Hash Batches: 1 · Original Hash Buckets: 1024'],
  [5, 'Seq Scan', 'customers', 21, 500, 500, 0.33, 0.33, 'Alias: c'],
];
const SLOW = PLAN.reduce((m, r, i) => (r[6] > PLAN[m][6] ? i : m), 0);
const kidsOf = (rows, i) => { const out = []; for (let j = i + 1; j < rows.length && rows[j][0] > rows[i][0]; j++) if (rows[j][0] === rows[i][0] + 1) out.push(j); return out; };
const rawCapture = (i = 0) => { const [, step, rel, cost, est, rows, , total] = PLAN[i], k = kidsOf(PLAN, i); return { 'Node Type': step, ...(rel && { 'Relation Name': rel }), 'Total Cost': cost, 'Plan Rows': est, 'Actual Rows': rows, 'Actual Total Time': total, ...(k.length && { Plans: k.map(rawCapture) }) }; };
const flat = (n, d = 0, out = []) => { out.push([d, n.n, n.rel ? `${n.rel}${n.alias && n.alias !== n.rel.split('.')[1] ? ` ${n.alias}` : ''}` : '', n.rows, n.det || '']); (n.kids || []).forEach((k) => k && flat(k, d + 1, out)); return out; };
const rawEngine = (n) => ({ 'Node Type': n.n, ...(n.rel && { 'Relation Name': n.rel }), ...(n.alias && { Alias: n.alias }), 'Rows Returned': n.rows, ...(n.det && { Detail: n.det }), ...(n.kids?.length && { Plans: n.kids.filter(Boolean).map(rawEngine) }) });
function planHTML(t, r) {
  const seg = `<div class="k-seg" role="group" aria-label="Plan view">${btn('', 'Plan', 'raw', { v: 0, pressed: !t.raw })}${btn('', 'Raw output', 'raw', { v: 1, pressed: t.raw })}</div>`;
  const fold = (rows, i, d, step) => (kidsOf(rows, i).length ? `<button type="button" data-a="fold" data-v="${i}" aria-expanded="${!t.shut.has(i)}" aria-label="${t.shut.has(i) ? 'Expand' : 'Collapse'} ${step}">${ic(t.shut.has(i) ? 'chev' : 'down')}</button>` : '');
  const sqlFoot = `<div class="k-foot"><span class="sql">${esc(r.sql.replace(/\s+/g, ' ').trim())}</span></div>`;
  if (r.capture) {
    if (t.raw) return seg + `<pre class="k-praw">${esc(JSON.stringify([{ Plan: rawCapture(), 'Planning Time': 1.42, 'Execution Time': 16.3 }], null, 2))}</pre>` + sqlFoot;
    const hidden = new Set(), exec = 16.3;
    const rows = PLAN.map((p, i) => {
      if (hidden.has(i)) return '';
      const [d, step, rel, cost, est, n, own, total, det] = p;
      if (t.shut.has(i)) for (let j = i + 1; j < PLAN.length && PLAN[j][0] > d; j++) hidden.add(j);
      return `<div class="k-pr${i === SLOW ? ' slow' : ''}" style="--d:${d}" role="row"><span class="st" role="cell">${fold(PLAN, i, d, step)}<span>${step}</span>${rel ? `<code>${rel}</code>` : ''}${i === SLOW ? '<em>slowest step</em>' : ''}</span>`
        + [cost, est.toLocaleString('en-US'), n.toLocaleString('en-US'), `${own} ms`, `${total} ms`].map((x) => `<span role="cell">${x}</span>`).join('')
        + `<span class="bar" role="cell" aria-label="${Math.round((own / exec) * 100)}% of the execution time"><i style="width:${(own / exec) * 100}%"></i></span>` + (det ? `<span class="det" role="cell">${esc(det)}</span>` : '') + '</div>';
    }).join('');
    return seg + `<div class="k-plan" role="table" aria-label="Query plan"><div class="k-ph" role="row"><span role="columnheader">Step</span><span role="columnheader">Est. cost</span><span role="columnheader">Est. rows</span><span role="columnheader">Rows</span><span role="columnheader">Own time</span><span role="columnheader">Total time</span><span></span></div>${rows}</div>`
      + '<div class="k-ptot">planning 1.42 ms · execution 16.3 ms · the plan Kerno showed for this query on PostgreSQL, on a copy of this sample with 5,000 orders</div>' + sqlFoot;
  }
  if (t.raw) return seg + `<pre class="k-praw">${esc(JSON.stringify([{ Plan: rawEngine(r.plan) }], null, 2))}</pre>` + sqlFoot;
  const P = flat(r.plan), hidden = new Set();
  const rows = P.map((p, i) => {
    if (hidden.has(i)) return '';
    const [d, step, rel, n, det] = p;
    if (t.shut.has(i)) for (let j = i + 1; j < P.length && P[j][0] > d; j++) hidden.add(j);
    return `<div class="k-pr k-pr2" style="--d:${d}" role="row"><span class="st" role="cell">${fold(P, i, d, step)}<span>${esc(step)}</span>${rel ? `<code>${esc(rel)}</code>` : ''}</span><span role="cell">${n.toLocaleString('en-US')}</span>${det ? `<span class="det" role="cell">${esc(det)}</span>` : ''}</div>`;
  }).join('');
  return seg + `<div class="k-plan" role="table" aria-label="Query plan"><div class="k-ph k-pr2" role="row"><span role="columnheader">Step</span><span role="columnheader">Rows</span></div>${rows}</div>`
    + '<div class="k-ptot">The steps this demo\'s engine took in your browser, with the rows each returned. No cost or time is shown: Kerno shows PostgreSQL\'s own plan here, with both.</div>' + sqlFoot;
}

// Runs the tab's SQL: 'stmt' (at the cursor, or the selection), 'all', 'sel', 'explain', 'analyze'.
export function runTab(t, how, fromEditor = true) {
  const ta = fromEditor && t.id === A.active ? D.view.querySelector('.k-ta') : null;
  if (ta) t.sql = ta.value;
  const [s0, s1] = ta ? [ta.selectionStart, ta.selectionEnd] : [0, 0];
  const all = split(t.sql);
  let stmts;
  if (how === 'all') stmts = all;
  else if ((how === 'sel' || how === 'stmt' || how.startsWith('explain') || how === 'analyze') && s1 > s0 && t.sql.slice(s0, s1).trim()) stmts = split(t.sql.slice(s0, s1)).map((x) => ({ ...x, start: x.start + s0 })).slice(0, how === 'sel' ? undefined : 1);
  else { const at = all.find((x) => s0 >= x.start && s0 <= x.end + 1) ?? [...all].reverse().find((x) => x.start <= s0) ?? all[0]; stmts = at ? [at] : []; }
  t.errPos = null; t.shut = new Set(); stopRefresh(t);
  if (!stmts.length) { t.results = [{ label: 'Result 1', sql: '', info: 'Nothing to run: the editor is empty.' }]; t.ri = 0; return R.view(); }
  const names = [...new Set(stmts.flatMap((x) => scanParams(x.sql)))];
  if (names.length && !t.bound) return R.params(names, t.pvals ?? {}, (vals) => { t.pvals = vals; t.bound = stmts.map((x) => ({ ...x, sql: bindParams(x.sql, vals), bound: true })); try { runTab(t, how, false); } finally { t.bound = null; } });
  if (t.bound) stmts = t.bound;
  const explain = how === 'explain' || how === 'analyze';
  if (explain && norm(stmts[0].sql) === norm(QX)) {
    t.results = [{ label: 'Plan 1', sql: stmts[0].sql, plan: true, capture: true }]; t.ri = 0; return R.view();
  }
  if (explain) stmts = [{ ...stmts[0], sql: `EXPLAIN ${how === 'analyze' ? 'ANALYZE ' : ''}${stmts[0].sql}`, start: stmts[0].start - (how === 'analyze' ? 16 : 8) }];
  const c = conn(t.conn);
  submit(c, stmts, { origin: 'editor', tab: t.id, db: t.db, path: pathOf(t), done: (res) => {
    t.results = res.map((x, i) => toResult(x, i, c));
    const bad = t.results.findIndex((x) => x.err);
    t.ri = bad >= 0 ? bad : 0;
    const e = res[bad]?.err; if (e?.pos != null && !stmts[bad]?.bound) t.errPos = res[bad].start + e.pos;
    R.all();
  } });
}
const selectAst = (sql) => { const a = parse(sql); return a.type === 'select' ? a : null; };
function toResult(x, i, c) {
  const n = i + 1, base = { sql: x.sql, start: x.start };
  if (x.err) return { ...base, label: `Error ${n}`, err: x.err };
  if (x.info) return { ...base, label: `Result ${n}`, info: x.info };
  const r = x.res;
  if (r.explain) return { ...base, label: `Plan ${n}`, plan: r.plan };
  if (r.rows && !r.tag) return { ...base, label: `Result ${n}`, cols: r.cols, rows: r.rows, ast: selectAst(x.sql), where: '', sort: null, multi: new Set(r.sources.filter(Boolean)).size > 1, notices: r.notices };
  const msg = r.affected !== undefined ? `Done. ${r.affected === 1 ? '1 row' : `${r.affected} rows`} affected.` : r.tx ? `${r.tag}.` : `Done: ${r.tag}.`;
  const open = c.tx && !r.tx ? ' The transaction is open: Commit applies it, Rollback undoes it.' : '';
  return { ...base, label: `Result ${n}`, msg: msg + open, cols: r.cols, rows: r.rows, notices: r.notices };
}
// Re-reads the shown result: its WHERE box, auto-refresh. A read, so it is not asked again.
export function rerun(t, r) {
  const c = conn(t.conn);
  if (!c.connected) { note(`“${c.name}” is not connected.`); return false; }
  try {
    const res = execute(r.where?.trim() ? wrapSelect(r.ast, { where: r.where }) : r.ast, { db: live(c, t.db), path: pathOf(t), database: t.db });
    Object.assign(r, { cols: res.cols, rows: res.rows, rerr: null });
  } catch (e) { if (!(e instanceof SqlErr)) throw e; note(`ERROR: ${e.message}${e.code ? ` [${e.code}]` : ''}`); return false; }
  return true;
}
const curRes = () => { const t = cur(); return t?.kind === 'query' ? [t, t.results[t.ri]] : [t, null]; };

// ---------------------------------------------------------------- Editor: highlight and completion.
const KW = new Set('select from where join inner left right outer full cross on and or not null is in like ilike between order by group having limit offset as distinct case when then else end union all exists true false insert into values update set delete returning with create table drop alter add column rename to truncate primary key references default explain analyze begin commit rollback cascade view comment intersect except over partition filter interval recursive nulls first last index unique constraint foreign materialized'.split(' '));
const FNS = ['count', 'sum', 'avg', 'min', 'max', 'string_agg', 'bool_and', 'bool_or', 'coalesce', 'nullif', 'greatest', 'least', 'concat', 'lower', 'upper', 'length', 'trim', 'substr', 'replace', 'round', 'abs', 'now', 'date_trunc', 'date_part', 'extract', 'row_number', 'rank', 'dense_rank', 'version', 'current_date', 'current_database'];
export function hl(src, errAt = null) {
  let out = '';
  for (const m of src.matchAll(/--[^\n]*|\/\*[\s\S]*?(?:\*\/|$)|'(?:[^']|'')*'?|\d+(?:\.\d+)?|[A-Za-z_]\w*|[^A-Za-z_\d'/-]+|./g)) {
    const s = m[0], i = m.index, l = s.toLowerCase(); let c = '';
    if (s.startsWith('--') || s.startsWith('/*')) c = 'cm';
    else if (s[0] === "'") c = 'st';
    else if (/^\d/.test(s)) c = 'nu';
    else if (/^[A-Za-z_]/.test(s)) {
      if (l === 'asc' || l === 'desc') c = 'ty';
      else if (l === 'true' || l === 'false') c = 'nu';
      else if (KW.has(l)) c = 'kw';
      else if (/^\s*\(/.test(src.slice(i + s.length))) c = 'fn';
      else if ((src[i + s.length] === '.' && !/^(shop|public|analytics)$/.test(l)) || /(shop|public|analytics)\.$/i.test(src.slice(Math.max(0, i - 10), i))) c = 'ty';
    }
    let h = c ? `<span class="k-${c}">${esc(s)}</span>` : esc(s);
    if (errAt !== null && errAt >= i && errAt < i + Math.max(1, s.trim() ? s.length : 1) && s.trim()) h = `<span class="k-errpos">${h}</span>`;
    out += h;
  }
  return out + '\n'; // keeps the height of a last empty line
}
export const ta = () => D.view.querySelector('.k-ta');
export function syncEditor() {
  const t = ta(); if (!t) return;
  D.view.querySelector('.k-hl').innerHTML = hl(t.value, cur()?.errPos ?? null);
  const lines = t.value.split('\n').length, line = t.value.slice(0, t.selectionStart).split('\n').length - 1;
  const gut = D.view.querySelector('.k-gut');
  if (gut.childElementCount !== lines || gut.dataset.on !== String(line)) { gut.innerHTML = Array.from({ length: lines }, (_, i) => `<div${i === line ? ' class="on"' : ''}>${i + 1}</div>`).join(''); gut.dataset.on = line; }
  scrollSync();
}
export function scrollSync() {
  const t = ta(); if (!t) return;
  const h = D.view.querySelector('.k-hl'); h.scrollTop = t.scrollTop; h.scrollLeft = t.scrollLeft;
  D.view.querySelector('.k-gut').style.transform = `translateY(${-t.scrollTop}px)`;
  D.view.querySelector('.k-al').style.top = `${6 + (+D.view.querySelector('.k-gut').dataset.on || 0) * 19 - t.scrollTop}px`;
  const pop = D.view.querySelector('.k-pop'); if (!pop.hidden) place(pop);
}
let comp = { items: [], i: 0, from: 0 };
function bindings(sql, db) { // alias -> relation key, from the FROM and JOIN clauses
  const b = {}, keys = Object.keys(db.rels), find = (s, n) => (s ? db.rels[`${s}.${n}`] && `${s}.${n}` : keys.find((k) => k.endsWith(`.${n}`)));
  for (const m of sql.matchAll(/\b(?:from|join|update|into)\s+(?:([a-z_]\w*)\.)?([a-z_]\w*)(?:\s+(?:as\s+)?([a-z_]\w*))?/gi)) {
    const k = find(m[1]?.toLowerCase(), m[2].toLowerCase()); if (!k) continue;
    b[m[2].toLowerCase()] = k; if (m[3] && !KW.has(m[3].toLowerCase())) b[m[3].toLowerCase()] = k;
  }
  return b;
}
const colsOf = (db, k) => db.rels[k]?.cols ?? (db.rels[k] ? (() => { try { return execute(`select * from ${k} limit 0`, { db, path: ['shop', 'public'] }).cols; } catch { return []; } })() : []);
export function complete(force) {
  const t = ta(), pop = D.view.querySelector('.k-pop'), tab = cur(), db = live(conn(tab.conn), tab.db), before = t.value.slice(0, t.selectionStart);
  const m = /(?:([A-Za-z_]\w*)\.)?([A-Za-z_]\w*)?$/.exec(before), j = /\bjoin\s+((?:[A-Za-z_]\w*\.)?\w*)$/i.exec(before);
  let q = m[1]?.toLowerCase(), pre = m[2] || '';
  if (!force && !q && !pre && !j) return closePop();
  const b = bindings(t.value, db);
  let items;
  // After JOIN: the joins the foreign keys allow from the tables already there, then the tables.
  if (j) {
    pre = j[1]; q = null;
    const used = new Set(Object.keys(b)), alias = (k) => { const n = k.split('.')[1], base = n.split('_').map((w) => w[0]).join(''); let a = base, i = 2; while (used.has(a)) a = `${base}${i++}`; return a; };
    const joins = Object.entries(b).filter(([a, k]) => a !== k.split('.')[1] || !Object.entries(b).some(([x, y]) => y === k && x !== a)).flatMap(([a, k]) => db.fks.flatMap((f) => (f.table === k ? [[f.ref, (x) => `${x}.${f.refcol} = ${a}.${f.col}`]] : f.ref === k ? [[f.table, (x) => `${x}.${f.col} = ${a}.${f.refcol}`]] : [])))
      .map(([k, on]) => { const x = alias(k); return [`${k} ${x} ON ${on(x)}`, 'join on a foreign key']; });
    items = joins.concat(Object.keys(db.rels).map((k) => [k, db.rels[k].kind === 'table' ? 'table' : 'view']));
  } else if (q && db.schemas.includes(q)) items = Object.keys(db.rels).filter((k) => k.startsWith(`${q}.`)).map((k) => [k.split('.')[1], db.rels[k].kind === 'table' ? 'table' : 'view']).concat(Object.keys(db.fns).filter((k) => k.startsWith(`${q}.`)).map((k) => [k.split('.')[1], 'function']));
  else if (q) items = b[q] ? colsOf(db, b[q]).map((c) => [c.n, c.t]) : [];
  else {
    const up = /^[A-Z]/.test(pre);
    items = [...new Set(Object.values(b))].flatMap((k) => colsOf(db, k).map((c) => [c.n, `${k.split('.')[1]}.${c.t}`]))
      .concat(db.schemas.map((s) => [s, 'schema']), Object.keys(db.rels).map((k) => [k.split('.')[1], `${db.rels[k].kind === 'table' ? 'table' : 'view'} in ${k.split('.')[0]}`]),
        FNS.map((f) => [f, 'function']), [...KW].map((w) => [up ? w.toUpperCase() : w, 'keyword']));
  }
  const lp = pre.toLowerCase();
  items = items.filter(([n]) => n.toLowerCase().startsWith(lp) && n.toLowerCase() !== lp).filter((x, i, a) => a.findIndex((y) => y[0] === x[0]) === i).slice(0, 40);
  if (!items.length) return closePop();
  comp = { items, i: 0, from: t.selectionStart - pre.length };
  pop.innerHTML = items.map(([n, d], i) => `<li role="option" id="kui-o${i}" aria-selected="${i === 0}" data-a="pick" data-v="${i}">${esc(n)}<span>${esc(d)}</span></li>`).join('');
  pop.hidden = false; t.setAttribute('aria-expanded', 'true'); t.setAttribute('aria-activedescendant', 'kui-o0');
  place(pop);
}
function place(pop) { // monospace: the caret's column and line give the popup's place
  const t = ta(), before = t.value.slice(0, comp.from), line = before.split('\n').length - 1, colN = before.length - before.lastIndexOf('\n') - 1;
  pop.style.left = `calc(${colN}ch + ${9 - t.scrollLeft}px)`;
  pop.style.top = `${6 + (line + 1) * 19 - t.scrollTop + 2}px`;
}
export function closePop() { const pop = D.view.querySelector('.k-pop'); if (pop) pop.hidden = true; ta()?.setAttribute('aria-expanded', 'false'); ta()?.removeAttribute('aria-activedescendant'); }
export const popOpen = () => D.view.querySelector('.k-pop')?.hidden === false;
export function pickComp(i = comp.i) { const t = ta(); t.focus({ preventScroll: true }); t.setRangeText(comp.items[i][0], comp.from, t.selectionStart, 'end'); closePop(); edited(); }
export function moveComp(d) {
  const pop = D.view.querySelector('.k-pop'); comp.i = (comp.i + d + comp.items.length) % comp.items.length;
  pop.querySelectorAll('li').forEach((li, j) => li.setAttribute('aria-selected', j === comp.i));
  const li = pop.children[comp.i]; if (li.offsetTop < pop.scrollTop) pop.scrollTop = li.offsetTop; else if (li.offsetTop + li.offsetHeight > pop.scrollTop + pop.clientHeight) pop.scrollTop = li.offsetTop + li.offsetHeight - pop.clientHeight;
  ta().setAttribute('aria-activedescendant', `kui-o${comp.i}`);
}
export function edited() { const t = cur(); t.sql = ta().value; if (t.errPos !== null) t.errPos = null; syncEditor(); }

// ---------------------------------------------------------------- Data tab.
const pkOf = (rel) => { const p = rel.cols.map((c, i) => (c.pk ? i : -1)).filter((i) => i >= 0); return p.length === 1 ? p[0] : -1; };
export function dataState(t) {
  const c = conn(t.conn), rel = c.connected ? live(c, t.db).rels[t.rel] : null;
  if (!rel) return { c, rel };
  let base, cols = rel.cols, err = '';
  const sql = `SELECT * FROM ${t.rel}${t.where.trim() ? ` WHERE ${t.where}` : ''}`;
  const ctx = { db: live(c, t.db), path: ['shop', 'public'] };
  try { const r = execute(sql, ctx); base = r.rows; cols = r.cols; } catch (e) { if (!(e instanceof SqlErr)) throw e; err = e.message + (e.code ? ` [${e.code}]` : ''); const r = execute(`SELECT * FROM ${t.rel}`, ctx); base = r.rows; cols = r.cols; }
  const pi = rel.kind === 'table' ? pkOf(rel) : -1;
  const ro = c.ro ? `“${c.name}” is a read-only connection.` : rel.kind !== 'table' ? 'The rows of a view are read-only here.' : pi < 0 ? 'Read-only: this table has no primary key and no unique index on NOT NULL columns, so a row cannot be told from another.' : '';
  // Pending edits whose row is gone (deleted elsewhere) are dropped.
  if (pi >= 0) { const ids = new Set(base.map((r) => r[pi])); for (const k of Object.keys(t.pend)) if (!ids.has(JSON.parse(k.split('|')[0]))) delete t.pend[k]; t.del = t.del.filter((id) => ids.has(id)); }
  let rows = base.map((r) => {
    const id = pi >= 0 ? r[pi] : null, v = [...r], mod = new Set();
    cols.forEach((col, ci) => { const k = `${JSON.stringify(id)}|${col.n}`; if (k in t.pend) { v[ci] = t.pend[k]; mod.add(ci); } });
    return { id, v, mod, del: t.del.includes(id) };
  });
  rows = sorted(rows, t.sort).concat(t.add.map((a, i) => ({ id: `n${i}`, isNew: true, v: cols.map((col) => (col.n in a ? a[col.n] : undefined)), mod: new Set(Object.keys(a).map((n) => cols.findIndex((x) => x.n === n))) })));
  return { c, rel, cols, rows, err, ro, pi, sql };
}
export const pendCount = (t) => Object.keys(t.pend).length + t.del.length + t.add.length;
function dataHTML(t) {
  const s = dataState(t), name = `${t.rel}`;
  if (!s.c.connected) return bar(`<span class="lbl">${logo()}<span class="k-mono">${esc(name)}</span></span>`) + offline(s.c, `read the rows of ${t.rel}`) + '<div class="k-fill"></div>';
  if (!s.rel) return bar(`<span class="lbl">${logo()}<span class="k-mono">${esc(name)}</span></span>`) + `<div class="k-errbox" role="alert"><b>relation "${esc(t.rel)}" does not exist <span class="k-sqlstate">[42P01]</span></b><p>It was dropped or renamed after this tab opened.</p>${btn('k-bbtn', 'Close this tab', 'closetab', { v: t.id })}</div>`;
  const n = pendCount(t), ed = !s.ro;
  return bar(`<span class="lbl">${logo()}<span class="k-mono">${esc(name)}</span></span>${gb('Refresh', 'drefresh', { title: 'Read the rows again' })}${gb('Add row', 'addrow', { dis: !ed, title: 'Add an empty row at the end' })}${gb('Duplicate', 'duprow', { dis: !ed, title: 'Copy the selected row into a new one' })}${gb('Delete', 'delrow', { dis: !ed, title: 'Mark the selected row for deletion' })}${gb('Set NULL', 'setnull', { dis: !ed, title: 'Set the selected cell to NULL' })}${gb('Set default', 'setdefault', { dis: !ed, title: 'Set the selected cell to its DEFAULT' })}${gb('Structure', 'structure', { title: 'Columns, indexes, keys and DDL of this table' })}`,
    n ? `<span class="k-pend">${n} pending change${n > 1 ? 's' : ''}</span>${gb('Discard', 'discard')}${gb('Review SQL', 'review')}${btn('k-run', 'Apply', 'apply', { title: 'Apply the changes in one transaction' })}` : '')
    + `<div class="k-filter">${gb('Add filter', 'addfilter', { title: 'Build a condition: column, operator, value' })}<span class="w">WHERE</span><input data-a="where" value="${esc(t.where)}" placeholder="SQL condition, for example: stock > 10 AND is_active = true" aria-label="Filter rows: a SQL condition">${gb(`History${ic('down', 's')}`, 'whist', { title: 'Conditions used before' })}${btn('k-bbtn', 'Filter', 'filterrun')}</div>`
    + (s.ro ? `<div class="k-ro">${esc(s.ro)}</div>` : '')
    + gridArea(t, gridModel(t), `${t.rel}${ed ? ', editable' : ''}`)
    + `<div class="k-foot"><span>Rows 1–${s.rows.length} of ${s.rows.length}</span>${gb('Record', 'record', { pressed: !!t.rec, title: 'Show the selected row as a form' })}${s.err ? `<span class="k-bad">${esc(s.err)}</span>` : `<span class="k-mut">${t.rec ? 'Record view: Previous and Next move through the rows.' : ed ? 'Double-click a cell to edit it; right-click for more.' : 'Double-click a cell to see its value; right-click for more.'}</span>`}<span class="sp" style="flex:1"></span>${gb('Export...', 'dexport', { title: 'Export the rows of this table to a file' })}</div>`;
}
export function startEdit(cell) {
  const t = cur(), s = dataState(t); if (s.ro || !s.rel) return;
  const [ri, ci] = cell.dataset.cell.split(':').map(Number), r = s.rows[ri], c = s.cols[ci];
  if (r.del) return note('This row is marked for deletion.');
  const val = r.v[ci];
  cell.innerHTML = `<input value="${val === null || val === undefined || typeof val === 'object' ? '' : esc(fmt(val, c.t))}" aria-label="${esc(c.n)}, row ${ri + 1}" data-edit="${ri}:${ci}">`;
  const inp = cell.firstChild; inp.focus({ preventScroll: true }); inp.select();
}
// A value typed into a cell (or the record view, or pasted): a pending change, dropped when it is the original.
export function putValue(t, s, ri, ci, x) {
  const r = s.rows[ri], c = s.cols[ci]; if (!r || r.del) return;
  if (typeof x === 'string' && NUM.has(c.t) && /^-?\d+(\.\d+)?$/.test(x.trim())) x = +x;
  else if (typeof x === 'string' && c.t === 'bool' && /^(true|false)$/i.test(x.trim())) x = x.trim().toLowerCase() === 'true';
  if (r.isNew) { t.add[+r.id.slice(1)][c.n] = x; return; }
  const key = `${JSON.stringify(r.id)}|${c.n}`, orig = live(s.c, t.db).rels[t.rel].rows.find((o) => o[s.pi] === r.id)[ci];
  if (x === orig || (fmt(x, c.t) === fmt(orig, c.t) && typeof x === typeof orig)) delete t.pend[key]; else t.pend[key] = x;
}
export function commitEdit(inp, save, next = null) {
  const t = cur(), s = dataState(t), [ri, ci] = inp.dataset.edit.split(':').map(Number), cell = inp.closest('[data-cell]');
  inp.removeAttribute('data-edit');
  if (save) putValue(t, s, ri, ci, inp.value);
  patchCell(t, cell);
  if (!next || !D.root.contains(next)) cell.focus({ preventScroll: true });
}
const val = (v, t) => (v && typeof v === 'object' && v.def ? 'DEFAULT' : lit(v, t));
export function stmts(t) {
  const rel = live(conn(t.conn), t.db).rels[t.rel], ty = (n) => rel.cols.find((c) => c.n === n).t, pk = rel.cols[pkOf(rel)], out = [], rows = {};
  for (const [k, v] of Object.entries(t.pend)) { const i = k.indexOf('|'), id = k.slice(0, i), c = k.slice(i + 1); if (!t.del.includes(JSON.parse(id))) (rows[id] ??= []).push(`${c} = ${val(v, ty(c))}`); }
  for (const [id, sets] of Object.entries(rows)) out.push(`UPDATE ${t.rel} SET ${sets.join(', ')} WHERE ${pk.n} = ${lit(JSON.parse(id), pk.t)};`);
  for (const id of t.del) out.push(`DELETE FROM ${t.rel} WHERE ${pk.n} = ${lit(id, pk.t)};`);
  for (const a of t.add) { const ks = Object.keys(a).filter((k) => !(a[k] && typeof a[k] === 'object')); out.push(ks.length ? `INSERT INTO ${t.rel} (${ks.join(', ')}) VALUES (${ks.map((c) => lit(a[c], ty(c))).join(', ')});` : `INSERT INTO ${t.rel} DEFAULT VALUES;`); }
  return out;
}
export function applyEdits(t, then) {
  const c = conn(t.conn), list = stmts(t), n = pendCount(t);
  submit(c, list.map((sql) => ({ sql, start: 0 })), { origin: 'data', tab: t.id, db: t.db, atomic: true, title: `Apply ${n} change${n === 1 ? '' : 's'} to ${t.rel}?`, action: 'Apply', confirm: isProd(c), done: (res, ok) => {
    const bad = res.find((r) => r.err);
    if (isProd(c)) note(PROD_NOTE);
    else if (!ok) note(`Nothing was applied: ${bad.err.message}${bad.err.code ? ` [${bad.err.code}]` : ''}. The pending changes are kept.`);
    else { t.pend = {}; t.del = []; t.add = []; note(`Applied ${n} change${n > 1 ? 's' : ''} in one transaction${c.tx ? ', inside the open transaction: Commit applies it' : ''}.`); }
    then?.(); R.all();
  } });
}

// ---------------------------------------------------------------- Source tab.
function sourceHTML(t) {
  const c = conn(t.conn);
  return bar(`<span class="lbl">${logo()}<span class="k-mono">${esc(t.title.replace(/ · source$/, ''))}</span><span class="k-mut">read-only</span></span>${gb('Refresh', 'srcrefresh')}${gb('Copy', 'srccopy')}${gb('Open in SQL editor', 'srcedit')}`)
    + (c.connected ? '' : offline(c, 'read its definition again'))
    + `<pre class="k-src" tabindex="0" aria-label="Definition">${hl(t.text)}</pre>`;
}

// ---------------------------------------------------------------- Registry.
Object.assign(TABS, {
  query: { render: queryHTML, after: () => syncEditor(), onClose: () => {} },
  data: { render: dataHTML, title: (t) => t.title + (pendCount(t) ? ' •' : '') },
  source: { render: sourceHTML },
});

// ---------------------------------------------------------------- Actions of these views.
const tab = () => cur();
Object.assign(ACT, {
  newquery: () => { const t = cur(), c = conn(t?.conn) ?? R.targetConn(); openQuery(c, '', { db: t?.db ?? 'kerno' }); },
  run: () => runTab(tab(), 'stmt'), runall: () => runTab(tab(), 'all'),
  runmenu: (el) => openMenu([{ label: 'Run statement', kbd: '⌘↵', act: () => runTab(tab(), 'stmt') }, { label: 'Run script', kbd: '⌘⇧↵', act: () => runTab(tab(), 'all') }, { label: 'Run selection', act: () => runTab(tab(), 'sel') }, 0,
    { label: 'Explain', act: () => runTab(tab(), 'explain') }, { label: 'Explain analyze', act: () => runTab(tab(), 'analyze') }], el, { label: 'Run' }),
  explainmenu: (el) => openMenu([{ label: 'Explain', act: () => runTab(tab(), 'explain') }, { label: 'Explain analyze (runs the statement)', act: () => runTab(tab(), 'analyze') }], el, { label: 'Explain' }),
  rtab: (el) => { const t = tab(); t.ri = +el.dataset.v; t.shut = new Set(); R.view(); R.status(); D.view.querySelector(`[data-a="rtab"][data-v="${t.ri}"]`)?.focus({ preventScroll: true }); },
  raw: (el) => { tab().raw = el.dataset.v === '1'; R.res(); },
  fold: (el) => { const t = tab(), i = +el.dataset.v; t.shut.has(i) ? t.shut.delete(i) : t.shut.add(i); R.res(); },
  pick: (el) => pickComp(+el.dataset.v),
  sort: (el) => {
    const t = tab(), c = +el.dataset.v, target = t.kind === 'data' ? t : t.results[t.ri];
    target.sort = target.sort?.[0] === c ? (target.sort[1] ? null : [c, 1]) : [c, 0]; unselect(target);
    if (t.kind === 'data') R.view(); else R.res();
    D.view.querySelector(`[data-a="sort"][data-v="${c}"]`)?.focus({ preventScroll: true });
  },
  refilter: () => { const [t, r] = curRes(); if (!r) return; if (!r.ast) return note('Only the result of a SELECT can be filtered.'); unselect(r); r.where = D.view.querySelector('[data-a="rwhere"]').value; if (r.where.trim() && !t.rwhist?.includes(r.where)) (t.rwhist ??= []).unshift(r.where); rerun(t, r); R.res(); R.status(); },
  rwhist: (el) => { const [t] = curRes(); const h = t.rwhist ?? []; openMenu(h.length ? h.map((w) => ({ label: w, act: () => { D.view.querySelector('[data-a="rwhere"]').value = w; ACT.refilter(); } })) : [{ label: 'No condition used yet in this tab', dis: true }], el, { label: 'Conditions used before' }); },
  count: () => { const [t, r] = curRes(); if (!r?.ast) return note('Count works on the result of a SELECT.'); const c = conn(t.conn); try { const n = execute(wrapSelect(r.ast, { where: r.where ?? '', count: true }), { db: live(c, t.db), path: pathOf(t) }).rows[0][0]; note(`${n} row${n === 1 ? '' : 's'} in all, without the statement's LIMIT.`); } catch (e) { note(`ERROR: ${e.message}`); } },
  autorefresh: (el) => {
    const [t, r] = curRes(), set = (s) => {
      stopRefresh(t); t.refresh = s;
      if (s) t.timer = setInterval(() => { if (!A.tabs.includes(t)) return stopRefresh(t); const x = t.results[t.ri]; if (x?.ast && rerun(t, x) && A.active === t.id) { R.res(); R.status(); } else if (!x?.ast) stopRefresh(t); }, s * 1000);
      R.res(); note(s ? `The result is read again every ${s} seconds.` : 'Auto-refresh is off.');
    };
    openMenu([['Off', 0], ['Every 5 seconds', 5], ['Every 10 seconds', 10]].map(([label, s]) => ({ label, check: t.refresh === s, radio: true, dis: !r?.ast && s > 0, act: () => set(s) })), el, { label: 'Auto-refresh' });
  },
  resexport: () => { const [t, r] = curRes(); openExport({ c: conn(t.conn), d: t.db, cols: r.cols, rows: r.rows, title: r.label }); },
  // Data tab.
  drefresh: () => { unselect(tab()); R.view(); note(`Read ${tab().rel} again.`); },
  addrow: () => { const t = tab(); t.add.push({}); R.view(); R.status(); R.tabs(); const s = dataState(t); D.view.querySelector(`[data-cell="${s.rows.length - 1}:${Math.min(1, s.cols.length - 1)}"]`)?.focus({ preventScroll: true }); },
  duprow: () => { const t = tab(), at = cellAt(); if (!at) return note('Select a cell of the row to duplicate.'); const s = dataState(t), r = s.rows[at[0]]; t.add.push(Object.fromEntries(s.cols.map((c, i) => [c.n, r.v[i]]).filter(([n, v], i) => !s.cols[i].auto && v !== undefined && !(v && typeof v === 'object')))); R.view(); R.status(); R.tabs(); },
  delrow: () => { const t = tab(), at = cellAt(); if (!at) return note('Select a cell of the row to delete.'); const r = dataState(t).rows[at[0]]; if (r.isNew) t.add.splice(+r.id.slice(1), 1); else t.del = t.del.includes(r.id) ? t.del.filter((x) => x !== r.id) : [...t.del, r.id]; R.view(); R.status(); R.tabs(); refocus(at); },
  setnull: () => setCell(null), setdefault: () => setCell({ def: true }),
  discard: () => { const t = tab(); t.pend = {}; t.del = []; t.add = []; R.view(); R.status(); R.tabs(); note('Discarded the pending changes.'); },
  apply: () => { A.dlg = null; applyEdits(tab()); },
  filterrun: () => { const t = tab(); unselect(t); t.where = D.view.querySelector('[data-a="where"]').value; if (t.where.trim() && !t.whist.includes(t.where)) t.whist.unshift(t.where); R.view(); R.status(); },
  whist: (el) => { const t = tab(); openMenu(t.whist.length ? t.whist.map((w) => ({ label: w, act: () => { t.where = w; unselect(t); R.view(); R.status(); } })) : [{ label: 'No condition used yet in this tab', dis: true }], el, { label: 'Conditions used before' }); },
  // Add filter: column, then operator; the condition lands in the WHERE box, ready for its value.
  addfilter: (el) => {
    const t = tab(), s = dataState(t), box = () => D.view.querySelector('[data-a="where"]');
    const add = (c, op) => {
      const w = `${t.where.trim() ? `${t.where.trim()} AND ` : ''}${c.n} ${op}`;
      if (/NULL$/.test(op)) { t.where = w; t.whist.unshift(w); R.view(); R.status(); return; }
      const b = box(); b.value = `${w} `; b.focus({ preventScroll: true }); b.setSelectionRange(b.value.length, b.value.length);
      note('Type the value, then Enter filters.');
    };
    openMenu((s.cols ?? []).map((c) => ({ label: `${c.n}  ${c.t}`, sub: ['=', '<>', '>', '<', 'LIKE', 'IS NULL', 'IS NOT NULL'].map((op) => ({ label: op, act: () => add(c, op) })) })), el, { label: 'Add filter' });
  },
  dexport: () => { const t = tab(); openExport({ c: conn(t.conn), d: t.db, rel: t.rel }); },
  structure: () => { const t = tab(), c = conn(t.conn); if (!c.connected) return note(`“${c.name}” is not connected.`); R.openStruct(c, t.db, t.rel); },
  // Source tab.
  srcrefresh: () => { const t = tab(); t.text = t.gen(); R.view(); note('Read the definition again.'); },
  srccopy: () => copy(tab().text),
  srcedit: () => { const t = tab(); openQuery(conn(t.conn), t.text, { db: t.db }); },
  reconnect: (el, x) => { const c = x?.dbs ? x : cur() ? conn(cur().conn) : R.targetConn(); if (c.tx) c.tx = null; c.connected = true; A.treeDirty = true; R.all(); note(`Reconnected “${c.name}”.`); },
  closetab: (el) => { R.closeTab(el.dataset.v); },
});
const cellAt = () => { const c = D.view.querySelector('[data-cell]:focus, [data-cell][tabindex="0"]'); return c && c.dataset.cell.split(':').map(Number); };
const refocus = (at) => D.view.querySelector(`[data-cell="${at.join(':')}"]`)?.focus({ preventScroll: true });
function setCell(v) {
  const t = tab(), at = cellAt(); if (!at) return note('Select a cell first.');
  const s = dataState(t), r = s.rows[at[0]], col = s.rel.cols.find((x) => x.n === s.cols[at[1]].n); // the table's column: NOT NULL, DEFAULT
  if (v === null && col.nn) return note(`${col.n} is NOT NULL.`);
  if (v && !col.def && !col.auto) return note(`${col.n} has no default: DEFAULT would be NULL.`);
  if (r.isNew) t.add[+r.id.slice(1)][col.n] = v; else t.pend[`${JSON.stringify(r.id)}|${col.n}`] = v;
  R.view(); R.status(); R.tabs(); refocus(at);
}
