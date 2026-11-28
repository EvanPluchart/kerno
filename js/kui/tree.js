// The navigator tree: folders and connections at the root, then databases, schemas and objects read
// from each connection's live database (so DDL shows at once). A click selects by patching classes in
// place, never by redrawing the row under the pointer: a real double-click reaches the same element.
import { A, ACT, MENUS, D, R, conn, dbs, live, connect, note, submit, isProd } from './core.js';
import { esc, ic, logo } from './ui.js';
import { lit, ddlOf, fnSource, enumSource, seqSource, execute } from './sql.js';
import { openMenu } from './menu.js';
import { openData, openQuery, openSource, openExport, copy, resetData } from './views.js';
import { openDesign } from './design.js';
import { openStruct } from './struct.js';
import { DB_SIZES } from './data.js';

const folderNode = (id, label, kids, icon = 'folder', extra = {}) => ({ id, label, icon, kind: 'group', meta: kids.filter((k) => k.kind !== 'empty').length, kids: kids.length ? kids : [{ id: `${id}|empty`, label: '(nothing here)', kind: 'empty' }], ...extra });

function tableKids(base, c, d, k, rel) {
  const db = live(c, d), at = (kind, extra) => ({ c: c.id, d, rel: k, kind, ...extra });
  const pk = rel.cols.filter((x) => x.pk).map((x) => x.n);
  return [
    folderNode(`${base}|cols`, 'Columns', rel.cols.map((x) => ({ id: `${base}|c:${x.n}`, label: x.n, icon: 'column', meta: `${x.d}${x.pk ? ' · key' : x.nn ? ' · not null' : ''}`, ...at('column', { col: x.n }) }))),
    folderNode(`${base}|con`, 'Constraints', [...(pk.length ? [{ name: `${rel.name}_pkey`, what: 'primary key' }] : []), ...rel.uniq.map((u) => ({ name: u.name, what: 'unique' })), ...rel.checks.map((x) => ({ name: x.name, what: 'check' }))]
      .map((x) => ({ id: `${base}|k:${x.name}`, label: x.name, icon: 'key', meta: x.what, ...at('constraint', { obj: x.name }) }))),
    folderNode(`${base}|fk`, 'Foreign keys', db.fks.filter((f) => f.table === k).map((f) => ({ id: `${base}|fk:${f.name}`, label: f.name, icon: 'link', meta: `→ ${f.ref.split('.')[1]}`, ...at('fk', { obj: f.name }) }))),
    folderNode(`${base}|ix`, 'Indexes', [...(pk.length ? [{ name: `${rel.name}_pkey`, cols: pk, unique: true }] : []), ...rel.idx].map((x) => ({ id: `${base}|ix:${x.name}`, label: x.name, icon: 'list', meta: x.unique ? 'unique' : x.cols.join(', '), ...at('index', { obj: x.name }) }))),
    folderNode(`${base}|rf`, 'References', db.fks.filter((f) => f.ref === k).map((f) => ({ id: `${base}|rf:${f.name}`, label: f.name, icon: 'link', meta: `← ${f.table.split('.')[1]}`, ...at('ref', { obj: f.name }) }))),
    folderNode(`${base}|tg`, 'Triggers', []),
  ];
}
function schemaKids(base, c, d, s) {
  const db = live(c, d), rels = Object.entries(db.rels).filter(([, r]) => r.schema === s).sort(([a], [b]) => (a < b ? -1 : 1));
  const of = (kind) => rels.filter(([, r]) => r.kind === kind);
  for (const [k, r] of of('matview')) if (!r.rows) try { execute(`SELECT 1 FROM ${k} LIMIT 0`, { db, path: ['shop', 'public'] }); } catch { /* shown as … */ }
  const relNode = ([k, r]) => ({ id: `${base}|r:${k}`, label: r.name, icon: r.kind === 'table' ? 'table' : 'view', kind: r.kind, c: c.id, d, rel: k,
    meta: r.kind === 'view' ? 'view' : `${r.rows ? r.rows.length : '…'} · ${r.size ?? '8 kB'}`, kids: r.kind === 'table' ? tableKids(`${base}|r:${k}`, c, d, k, r) : null });
  const folders = [
    ['Tables', 'tables', of('table').map(relNode)], ['Views', 'views', of('view').map(relNode)], ['Materialized views', 'matviews', of('matview').map(relNode)],
    ['Functions', 'fns', Object.entries(db.fns).filter(([k]) => k.startsWith(`${s}.`)).map(([k, f]) => ({ id: `${base}|fn:${k}`, label: `${k.split('.')[1]}(${f.args.map((a) => a.join(' ')).join(', ')})`, icon: 'fn', kind: 'function', c: c.id, d, obj: k }))],
    ['Sequences', 'seqs', of('table').filter(([, r]) => r.cols.some((x) => x.auto)).map(([k, r]) => ({ id: `${base}|sq:${k}`, label: `${r.name}_${r.cols.find((x) => x.auto).n}_seq`, icon: 'seq', kind: 'sequence', c: c.id, d, rel: k, meta: `last ${r.seq}` }))],
    ['Types', 'types', Object.entries(db.types).filter(([k]) => k.startsWith(`${s}.`)).map(([k, vals]) => ({ id: `${base}|ty:${k}`, label: k.split('.')[1], icon: 'type', kind: 'type', c: c.id, d, obj: k, meta: 'enum',
      kids: vals.map((v) => ({ id: `${base}|ty:${k}|${v}`, label: v, icon: 'list', kind: 'enumval', c: c.id, d, obj: k })) }))],
  ].filter(([, , kids]) => kids.length || s === 'shop');
  if (!folders.length) return [{ id: `${base}|empty`, label: '(nothing here)', kind: 'empty' }];
  return folders.map(([label, id, kids]) => folderNode(`${base}|${id}`, label, kids, 'folder', { c: c.id, d, schema: s, group: id }));
}
function connNode(c) {
  const base = `c:${c.id}`;
  const kids = c.connected ? Object.keys(dbs(c)).map((d) => ({ id: `${base}|db:${d}`, label: d, icon: 'db', kind: 'db', c: c.id, d, badge: d === 'kerno' ? 'default' : '', meta: DB_SIZES[d] ?? '',
    kids: [...dbs(c)[d].schemas.map((s) => ({ id: `${base}|db:${d}|s:${s}`, label: s, icon: 'schema', kind: 'schema', c: c.id, d, schema: s, kids: schemaKids(`${base}|db:${d}|s:${s}`, c, d, s) })),
      ...(d === 'kerno' ? [folderNode(`${base}|db:${d}|ext`, 'Extensions', [{ id: `${base}|db:${d}|ext:plpgsql`, label: 'plpgsql', icon: 'ext', kind: 'extension', c: c.id, d, meta: '1.0' }], 'ext')] : [])] })) : [];
  return { id: base, label: c.name, kind: 'conn', c: c.id, conn: true, meta: c.connected ? 'connected' : 'PostgreSQL', ok: c.connected, kids, closed: !c.connected };
}
let ROOTS = [], NODES = new Map(), ROWS = [];
function rebuild() {
  ROOTS = [...A.folders.map((f) => { const cs = A.conns.filter((c) => c.folder === f.id).map(connNode); return { id: `f:${f.id}`, label: f.name, icon: 'folder', kind: 'folder', folder: f.id, meta: cs.length, kids: cs.length ? cs : [{ id: `f:${f.id}|empty`, label: '(nothing here)', kind: 'empty' }] }; }),
    ...A.conns.filter((c) => !A.folders.some((f) => f.id === c.folder)).map(connNode)];
  NODES = new Map();
  const index = (ns, parent) => ns.forEach((n) => { n.parent = parent; NODES.set(n.id, n); if (n.kids) index(n.kids, n); });
  index(ROOTS, null);
}
export const node = (id) => NODES.get(id);
const expandable = (n) => !!n.kids?.length || n.closed;

function visible() {
  const out = [], f = A.tree.filter.toLowerCase();
  const hit = (n) => n.kind !== 'empty' && (n.label.toLowerCase().includes(f) || n.kids?.some(hit));
  const walk = (ns, d) => { for (const n of ns) { if (f && !hit(n)) continue; out.push([n, d]); if (n.kids?.length && (f || A.tree.exp.has(n.id))) walk(n.kids, d + 1); } };
  walk(ROOTS, 0); return out;
}
const rowHTML = ([n, d]) => {
  const open = expandable(n) ? !!(A.tree.filter || A.tree.exp.has(n.id)) && !n.closed : null, s = n.id === A.tree.sel;
  const c = n.conn && conn(n.c);
  return `<div class="k-ti${s ? ' sel' : ''}${n.kind === 'empty' ? ' empty' : ''}" role="treeitem" data-id="${esc(n.id)}" aria-level="${d + 1}" aria-selected="${s}"${open === null ? '' : ` aria-expanded="${open}"`} tabindex="${s ? 0 : -1}" style="--d:${d}">`
    + `<span class="k-chev"${open === null ? '' : ` data-a="toggle" data-v="${esc(n.id)}"`}>${open === null ? '' : ic(open ? 'down' : 'chev')}</span>`
    + (n.conn ? `${c?.colour ? `<i class="k-dot" style="background:${c.colour}"></i>` : ''}${logo()}` : n.kind === 'empty' ? '' : ic(n.icon)) + `<span class="k-tl">${esc(n.label)}</span>`
    + (n.badge ? `<span class="k-badge">${n.badge}</span>` : '') + (n.conn && conn(n.c)?.ro ? `<span class="k-badge">read-only</span>` : '')
    + (n.meta !== undefined && n.meta !== '' ? `<span class="k-tm${n.ok ? ' ok' : ''}">${esc(n.meta)}</span>` : '') + '</div>';
};
export function renderTree() {
  rebuild(); A.treeDirty = false;
  ROWS = visible();
  if (!ROWS.some(([n]) => n.id === A.tree.sel)) A.tree.sel = ROWS[0]?.[0].id;
  D.tree.innerHTML = ROWS.map(rowHTML).join('');
}
// Selection without redrawing: the old row and the new one change their attributes only.
export function select(id, focus = true) {
  const old = D.tree.querySelector('.k-ti.sel'), el = D.tree.querySelector(`[data-id="${CSS.escape(id)}"]`);
  if (!el) return;
  if (old && old !== el) { old.classList.remove('sel'); old.setAttribute('aria-selected', 'false'); old.tabIndex = -1; }
  el.classList.add('sel'); el.setAttribute('aria-selected', 'true'); el.tabIndex = 0;
  A.tree.sel = id;
  if (focus) el.focus({ preventScroll: true });
  R.toolbar?.();
}
export const selNode = () => node(A.tree.sel);
// The connection the tree's selection belongs to.
export const selConn = () => { let n = selNode(); while (n && !n.c) n = n.parent; return n ? conn(n.c) : null; };

export function toggle(id, open) {
  const n = node(id); if (!n || A.tree.filter) return;
  if (n.closed) { connect(conn(n.c)); A.tree.exp.add(id); return R.all(); }
  if (!n.kids?.length) return;
  const was = A.tree.exp.has(id);
  if (open === undefined ? was : !open) A.tree.exp.delete(id); else A.tree.exp.add(id);
  if (was !== A.tree.exp.has(id)) { renderTree(); D.tree.querySelector(`[data-id="${CSS.escape(id)}"]`)?.focus({ preventScroll: true }); }
}
// Expands the path down to `id` (scenes and "open" from elsewhere).
export function reveal(ids, sel) { for (const id of ids) A.tree.exp.add(id); if (sel) A.tree.sel = sel; A.treeDirty = true; }
export const relId = (c, d, k) => `c:${c}|db:${d}|s:${k.split('.')[0]}|r:${k}`;
export const revealRel = (c, d, k) => {
  const s = k.split('.')[0], kind = live(conn(c), d).rels[k]?.kind ?? 'table', group = { table: 'tables', view: 'views', matview: 'matviews' }[kind];
  reveal([`f:${conn(c).folder}`, `c:${c}`, `c:${c}|db:${d}`, `c:${c}|db:${d}|s:${s}`, `c:${c}|db:${d}|s:${s}|${group}`], relId(c, d, k));
};

// Double-click or Enter: data for tables and views, the definition for other objects, expand the rest.
export function openNode(n) {
  if (!n || n.kind === 'empty') return;
  const c = n.c && conn(n.c);
  if (['table', 'view', 'matview'].includes(n.kind)) return openData(c, n.d, n.rel);
  if (n.kind === 'conn' && !c.connected) return toggle(n.id, true);
  if (['function', 'sequence', 'type', 'enumval', 'column', 'constraint', 'fk', 'index', 'ref', 'extension'].includes(n.kind)) return openSource(c, n.d, defKey(n), defTitle(n), () => defOf(n));
  if (expandable(n)) toggle(n.id);
}
const defKey = (n) => `${n.kind}:${n.rel ?? ''}:${n.obj ?? ''}:${n.col ?? ''}`;
const defTitle = (n) => (n.kind === 'enumval' ? n.obj.split('.')[1] : n.kind === 'column' ? `${n.rel.split('.')[1]}.${n.col}` : n.label.replace(/\(.*$/, ''));
function defOf(n) {
  const c = conn(n.c), db = live(c, n.d), r = n.rel && db.rels[n.rel];
  if (n.rel && !r) return `-- ${n.rel} no longer exists.`;
  const pk = r?.cols?.filter((x) => x.pk).map((x) => x.n);
  switch (n.kind) {
    case 'function': return db.fns[n.obj] ? fnSource(db, n.obj) : '-- This function no longer exists.';
    case 'type': case 'enumval': return db.types[n.obj] ? enumSource(db, n.obj) : '-- This type no longer exists.';
    case 'sequence': return seqSource(db, n.rel);
    case 'extension': return 'CREATE EXTENSION IF NOT EXISTS plpgsql WITH SCHEMA pg_catalog;\n\nCOMMENT ON EXTENSION plpgsql IS \'PL/pgSQL procedural language\';\n';
    case 'column': { const x = r.cols.find((y) => y.n === n.col); return x ? `-- Column ${n.col} of ${n.rel}\nALTER TABLE ${n.rel}\n    ADD COLUMN ${x.n} ${x.d}${x.auto ? ' GENERATED BY DEFAULT AS IDENTITY' : ''}${x.def ? ` DEFAULT ${x.def}` : ''}${x.nn ? ' NOT NULL' : ''};\n` + (x.cm ? `\nCOMMENT ON COLUMN ${n.rel}.${x.n} IS ${lit(x.cm)};\n` : '') : '-- This column no longer exists.'; }
    case 'constraint': {
      if (n.obj === `${r.name}_pkey`) return `ALTER TABLE ONLY ${n.rel}\n    ADD CONSTRAINT ${n.obj} PRIMARY KEY (${pk.join(', ')});\n`;
      const u = r.uniq.find((x) => x.name === n.obj); if (u) return `ALTER TABLE ONLY ${n.rel}\n    ADD CONSTRAINT ${u.name} UNIQUE (${u.cols.join(', ')});\n`;
      const k = r.checks.find((x) => x.name === n.obj); return k ? `ALTER TABLE ${n.rel}\n    ADD CONSTRAINT ${k.name} CHECK ((${k.col} ${k.op} ${k.v}));\n` : '-- This constraint no longer exists.';
    }
    case 'fk': case 'ref': { const f = db.fks.find((x) => x.name === n.obj); return f ? `ALTER TABLE ONLY ${f.table}\n    ADD CONSTRAINT ${f.name} FOREIGN KEY (${f.col}) REFERENCES ${f.ref}(${f.refcol});\n` : '-- This foreign key no longer exists.'; }
    case 'index': { const x = n.obj === `${r.name}_pkey` ? { name: n.obj, cols: pk, unique: true } : r.idx.find((y) => y.name === n.obj); return x ? `CREATE ${x.unique ? 'UNIQUE ' : ''}INDEX ${x.name} ON ${n.rel} USING btree (${x.cols.join(', ')});\n` : '-- This index no longer exists.'; }
  }
  return '';
}

// ---------------------------------------------------------------- Keyboard.
export function treeKey(e, el) {
  const i = ROWS.findIndex(([n]) => n.id === el.dataset.id), [n] = ROWS[i] ?? [];
  if (!n) return;
  const open = A.tree.exp.has(n.id) && n.kids?.length && !n.closed;
  const go = (j) => ROWS[j] && select(ROWS[j][0].id);
  const act = {
    ArrowDown: () => go(i + 1), ArrowUp: () => go(i - 1), Home: () => go(0), End: () => go(ROWS.length - 1),
    ArrowRight: () => (expandable(n) ? (open ? go(i + 1) : toggle(n.id, true)) : null),
    ArrowLeft: () => (open ? toggle(n.id, false) : n.parent && select(n.parent.id)),
    Enter: () => openNode(n),
  }[e.key];
  if (act) { e.preventDefault(); act(); }
  else if ((e.key === 'F10' && e.shiftKey) || e.key === 'ContextMenu') { e.preventDefault(); nodeMenu(n, el); }
}
export function nodeMenu(n, at, quiet = false) {
  const items = (MENUS[n?.kind] ?? MENUS.blank)(n);
  if (n) select(n.id, !quiet);
  openMenu(items, at, { label: n?.label ?? 'Connections', quiet });
}

// ---------------------------------------------------------------- Context menus.
const runSql = (c, sql, d, done) => submit(c, [{ sql, start: 0 }], { origin: 'menu', db: d, path: ['shop', 'public'], done: (res, ok) => {
  const r = res.at(-1);
  if (r?.err) note(`ERROR: ${r.err.message}${r.err.code ? ` [${r.err.code}]` : ''}`); else if (r?.info) note(r.info); else done?.(r?.res);
  R.all();
} });
const q = (s) => (/^[a-z_][a-z0-9_]*$/.test(s) ? s : `"${s.replace(/"/g, '""')}"`);
const tools = (n, c) => [
  { label: 'Back up…', act: () => R.backup(c) }, { label: 'Restore…', act: () => note('Restore reads a dump file from your disk: Kerno runs pg_restore or psql on the file you choose.') },
  0, { label: 'Analyze…', act: () => runSql(c, n.rel ? `ANALYZE ${n.rel}` : 'ANALYZE', n.d, () => note(`ANALYZE done${n.rel ? ` on ${n.rel}` : ''}: there are no statistics to gather in this demo's engine.`)) },
  { label: 'Vacuum…', act: () => runSql(c, n.rel ? `VACUUM ${n.rel}` : 'VACUUM', n.d, () => note(`VACUUM done${n.rel ? ` on ${n.rel}` : ''}.`)) },
  ...(n.kind === 'table' ? [{ label: 'Truncate…', act: () => runSql(c, `TRUNCATE TABLE ${n.rel}`, n.d, () => note(`Truncated ${n.rel}.`)) }] : []),
  0, { label: 'Open dashboard', act: () => R.openDash(c) }, { label: 'Session manager', act: () => R.openDash(c, 'sessions') }, { label: 'Lock manager', act: () => R.openDash(c, 'locks') },
];
const example = (c, d, k) => { const r = live(c, d).rels[k]; return r.rows?.[0] ?? r.cols.map(() => null); };
const pkWhere = (c, d, k) => { const r = live(c, d).rels[k], i = r.cols.findIndex((x) => x.pk); return i < 0 ? '/* no primary key: write a condition */ false' : `${r.cols[i].n} = ${lit(example(c, d, k)[i], r.cols[i].t)}`; };
const gen = {
  select: (c, d, k) => { const r = live(c, d).rels[k]; return `SELECT\n    ${(r.cols ?? []).map((x) => q(x.n)).join(',\n    ') || '*'}\nFROM ${k}\nLIMIT 200;\n`; },
  insert: (c, d, k) => { const r = live(c, d).rels[k], cols = r.cols.filter((x) => !x.auto), ex = example(c, d, k); return `INSERT INTO ${k} (${cols.map((x) => q(x.n)).join(', ')})\nVALUES (${cols.map((x) => (x.def ? 'DEFAULT' : lit(ex[r.cols.indexOf(x)], x.t))).join(', ')});\n`; },
  update: (c, d, k) => { const r = live(c, d).rels[k], ex = example(c, d, k); return `UPDATE ${k}\nSET ${r.cols.filter((x) => !x.pk).map((x) => `${q(x.n)} = ${lit(ex[r.cols.indexOf(x)], x.t)}`).join(',\n    ')}\nWHERE ${pkWhere(c, d, k)};\n`; },
  delete: (c, d, k) => `DELETE FROM ${k}\nWHERE ${pkWhere(c, d, k)};\n`,
};
const relMenu = (n) => {
  const c = conn(n.c), k = n.rel, table = n.kind === 'table', name = k.split('.')[1];
  return [
    { label: 'Open data', act: () => openData(c, n.d, k) }, { label: 'Open structure', act: () => openStruct(c, n.d, k) },
    ...(table ? [{ label: 'Edit table…', act: () => openDesign(c, n.d, k) }] : []),
    { label: 'New query here', act: () => openQuery(c, '', { db: n.d, schema: k.split('.')[0] }) },
    { label: 'Read data in SQL console', act: () => openQuery(c, `SELECT * FROM ${k};\n`, { db: n.d, run: true }) }, 0,
    { label: 'Export…', act: () => openExport({ c, d: n.d, rel: k }) },
    ...(table ? [{ label: 'Import CSV…', act: () => note('Import reads a CSV file from your disk: Kerno maps its columns, previews the rows and inserts them in one transaction.') }] : []), 0,
    { label: 'Generate SELECT', act: () => openQuery(c, gen.select(c, n.d, k), { db: n.d }) },
    ...(table ? [{ label: 'Generate INSERT', act: () => openQuery(c, gen.insert(c, n.d, k), { db: n.d }) }, { label: 'Generate UPDATE', act: () => openQuery(c, gen.update(c, n.d, k), { db: n.d }) },
      { label: 'Generate DELETE', act: () => openQuery(c, gen.delete(c, n.d, k), { db: n.d }) }, 0, { label: 'Add column…', act: () => openDesign(c, n.d, k, true) }] : []),
    ...(n.kind === 'matview' ? [0, { label: 'Refresh materialized view', act: () => runSql(c, `REFRESH MATERIALIZED VIEW ${k}`, n.d, () => note(`Refreshed ${k}.`)) }] : []), 0,
    { label: 'Show DDL', act: () => openSource(c, n.d, `ddl:${k}`, name, () => ddlOf(live(c, n.d), k)) },
    { label: 'Copy name', act: () => copy(name) }, { label: 'Copy qualified name', act: () => copy(k) }, 0,
    ...(table ? [{ label: 'Rename…', act: () => R.prompt({ title: `Rename ${k}`, label: 'New name', value: name, ok: (v) => runSql(c, `ALTER TABLE ${k} RENAME TO ${q(v)}`, n.d, () => note(`Renamed ${k} to ${k.split('.')[0]}.${v}.`)) }) }] : []),
    { label: 'Drop…', act: () => runSql(c, `DROP ${{ table: 'TABLE', view: 'VIEW', matview: 'MATERIALIZED VIEW' }[n.kind]} ${k}`, n.d, () => note(`Dropped ${k}.`)) },
    { label: 'Drop with cascade…', act: () => runSql(c, `DROP ${{ table: 'TABLE', view: 'VIEW', matview: 'MATERIALIZED VIEW' }[n.kind]} ${k} CASCADE`, n.d, () => note(`Dropped ${k} and what depended on it.`)) }, 0,
    { label: 'Tools', sub: tools(n, c) },
    { label: 'Filter', sub: [{ label: `Show only “${name}”`, act: () => R.filter(name) }, { label: 'Clear the filter', dis: !A.tree.filter, act: () => R.filter('') }] }, 0,
    { label: 'Refresh', act: () => { A.treeDirty = true; R.all(); note(`Refreshed ${k}.`); } },
  ];
};
const defMenu = (n) => [{ label: n.kind === 'function' ? 'Show source' : 'Show definition', act: () => openNode(n) },
  ...(n.kind === 'function' ? [{ label: 'New query calling it', act: () => openQuery(conn(n.c), `SELECT ${n.obj}(1);\n`, { db: n.d }) }] : []),
  ...(n.rel && n.kind !== 'sequence' ? [{ label: 'Open data of the table', act: () => openData(conn(n.c), n.d, n.rel) }] : []),
  ...(n.kind === 'column' ? [0, { label: 'Rename column…', act: () => R.prompt({ title: `Rename ${n.rel}.${n.col}`, label: 'New name', value: n.col, ok: (v) => runSql(conn(n.c), `ALTER TABLE ${n.rel} RENAME COLUMN ${q(n.col)} TO ${q(v)}`, n.d, () => note(`Renamed the column to ${v}.`)) }) },
    { label: 'Drop column…', act: () => runSql(conn(n.c), `ALTER TABLE ${n.rel} DROP COLUMN ${q(n.col)}`, n.d, () => note(`Dropped ${n.rel}.${n.col}.`)) }] : []),
  0, { label: 'Copy name', act: () => copy(n.kind === 'column' ? n.col : n.label.replace(/\(.*$/, '')) }];
const connMenu = (n) => {
  const c = conn(n.c), up = c.connected;
  return [
    { label: 'Connect', dis: up, act: () => { connect(c); A.tree.exp.add(n.id); R.all(); } }, { label: 'Disconnect', dis: !up, act: () => { connect(c, false); R.all(); } },
    { label: 'Reconnect', dis: !up, act: () => ACT.reconnect(null, c) }, 0,
    { label: 'New SQL editor', act: () => openQuery(c, '') }, { label: 'Edit connection…', act: () => R.connDialog('general', c) },
    { label: 'Duplicate', act: () => ACT.duplicate(c) }, { label: 'Rename…', act: () => R.prompt({ title: `Rename “${c.name}”`, label: 'Name', value: c.name, ok: (v) => { c.name = v; A.treeDirty = true; R.all(); } }) },
    { label: 'Move to folder', sub: [...A.folders.map((f) => ({ label: f.name, check: c.folder === f.id, radio: true, act: () => { c.folder = f.id; A.treeDirty = true; R.all(); } })), { label: 'No folder', check: !A.folders.some((f) => f.id === c.folder), radio: true, act: () => { c.folder = null; A.treeDirty = true; R.all(); } }] },
    { label: 'Read-only', check: c.ro, act: () => ACT.readonly(null, c) },
    { label: 'Delete…', act: () => R.ask({ title: `Delete the connection “${c.name}”?`, text: 'Its tabs close. Its databases stay on the server; only the saved connection goes.', action: 'Delete', danger: true, go: () => ACT.deleteConn(c) }) }, 0,
    { label: 'Refresh', dis: !up, act: () => { A.treeDirty = true; R.all(); note(`Refreshed “${c.name}”.`); } }, { label: 'Copy name', act: () => copy(c.name) },
    ...(isProd(c) ? [] : [0, { label: 'Reset sample data', act: () => resetData(c) }]),
  ];
};
Object.assign(MENUS, {
  blank: () => [{ label: 'New connection', act: () => R.connDialog('general') }, { label: 'New folder…', act: () => ACT.newFolder() },
    { label: 'Import connections…', act: () => note('Import reads a JSON file of connections from your disk (without passwords).') }, 0,
    { label: 'Refresh', act: () => { A.treeDirty = true; R.all(); note('Refreshed the connections.'); } }, { label: 'Collapse all', act: () => { A.tree.exp.clear(); A.treeDirty = true; R.all(); } }],
  folder: (n) => { const f = A.folders.find((x) => x.id === n.folder); return [
    { label: 'New connection here', act: () => R.connDialog('general', null, f.id) }, { label: 'New subfolder…', act: () => ACT.newFolder() },
    { label: 'Rename…', act: () => R.prompt({ title: `Rename the folder “${f.name}”`, label: 'Name', value: f.name, ok: (v) => { f.name = v; A.treeDirty = true; R.all(); } }) },
    { label: 'Delete…', act: () => R.ask({ title: `Delete the folder “${f.name}”?`, text: 'Its connections move to the top level.', action: 'Delete', go: () => { A.folders = A.folders.filter((x) => x !== f); A.treeDirty = true; R.all(); } }) }, 0,
    { label: 'Collapse', act: () => toggle(n.id, false) }]; },
  conn: connMenu,
  db: (n) => [{ label: 'New SQL editor', act: () => openQuery(conn(n.c), '', { db: n.d }) }, { label: 'Tools', sub: tools(n, conn(n.c)) }, 0,
    { label: 'Copy name', act: () => copy(n.d) }, { label: 'Refresh', act: () => { A.treeDirty = true; R.all(); note(`Refreshed ${n.d}.`); } }],
  schema: (n) => [{ label: 'New SQL editor', act: () => openQuery(conn(n.c), '', { db: n.d, schema: n.schema }) },
    { label: 'Create table…', act: () => openQuery(conn(n.c), `CREATE TABLE ${n.schema}.new_table (\n    id bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,\n    name text NOT NULL,\n    created_at timestamptz NOT NULL DEFAULT now()\n);\n`, { db: n.d }) },
    { label: 'Tools', sub: tools(n, conn(n.c)) }, 0, { label: 'Copy name', act: () => copy(n.schema) }, { label: 'Refresh', act: () => { A.treeDirty = true; R.all(); note(`Refreshed ${n.schema}.`); } }],
  group: (n) => [...(n.group === 'tables' ? [{ label: 'Create table…', act: () => MENUS.schema({ ...n, kind: 'schema' })[1].act() }] : []),
    { label: A.tree.exp.has(n.id) ? 'Collapse' : 'Expand', act: () => toggle(n.id) }, { label: 'Refresh', act: () => { A.treeDirty = true; R.all(); note(`Refreshed ${n.label}.`); } }],
  table: relMenu, view: relMenu, matview: relMenu,
  function: defMenu, sequence: defMenu, type: defMenu, enumval: defMenu, column: defMenu, constraint: defMenu, fk: defMenu, index: defMenu, ref: defMenu, extension: defMenu,
  empty: () => [{ label: 'Refresh', act: () => { A.treeDirty = true; R.all(); note('Refreshed: still nothing here.'); } }],
});
