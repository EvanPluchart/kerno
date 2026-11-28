// The app model of the demo window: connections, tabs, the registries the views plug into, and the
// one path every statement takes (read-only check, confirmation, execution, transaction).
//
// Extension points (Part B plugs in here, no rewrite needed):
//   TABS[kind] = { title(tab), render(tab) -> html, after?(tab), onClose?(tab), status?(tab) -> [html] }
//   ACT[name]  = (el, event) => …   every [data-a="name"] control of the window calls it on click
//   MENUS[kind] = (node) => items   context menus of the tree's node kinds (see menu.js for items)
//   R.*        = render hooks set by shell.js (R.all, R.view, R.tree, R.layer, R.status, R.note …)
import { pristine } from './data.js';
import { parse, classify, execute, SqlErr } from './sql.js';

export const A = {
  conns: [], folders: [], tabs: [], active: null, dlg: null, pal: null, menu: null,
  tree: { exp: new Set(), sel: null, filter: '' },
  saved: [], history: [], seq: 0, touched: false, treeDirty: true,
};
export const ACT = {}, TABS = {}, MENUS = {}, R = {}, D = {};

// ---------------------------------------------------------------- Connections.
const CONN0 = [
  { id: 'demo', name: 'Shop (demo)', env: 'local', folder: 'local', colour: '#4CC38A', mode: 'auto', up: true },
  { id: 'prod', name: 'Shop (production)', env: 'production', folder: 'prod', colour: null, mode: 'manual', up: false },
];
export const ENV = { local: 'Local', staging: 'Staging', production: 'Production' };
export const freshConn = (c) => ({ id: c.id, name: c.name, env: c.env, folder: c.folder, colour: c.colour, connected: c.up, at: Date.now(), ro: false, mode: c.mode, iso: 'read committed', dbs: pristine(), tx: null });
export function resetConns() {
  A.conns = CONN0.map(freshConn);
  A.folders = [{ id: 'local', name: 'Local' }, { id: 'prod', name: 'Production' }];
}
export const conn = (id) => A.conns.find((c) => c.id === id);
// The databases this connection's session sees: its open transaction's copy, or the committed one.
export const dbs = (c) => c.tx?.dbs ?? c.dbs;
export const live = (c, db = 'kerno') => dbs(c)[db] ?? dbs(c).kerno;
export const isProd = (c) => c?.env === 'production';
export const PROD_NOTE = 'Nothing ran: this demo window never changes the production copy. Kerno would run it on Production now.';

export function connect(c, on = true) {
  if (!c || c.connected === on) return;
  if (!on && c.tx) { c.tx = null; note(`Disconnected “${c.name}”: its open transaction was rolled back.`); }
  c.connected = on; A.treeDirty = true;
  if (!on) for (const t of A.tabs) if (t.conn === c.id && t.timer) stopRefresh(t);
}

// ---------------------------------------------------------------- Tabs.
export const tabOf = (id) => A.tabs.find((t) => t.id === id);
export const cur = () => tabOf(A.active);
export const curConn = () => conn(cur()?.conn) ?? null;
export function openTab(t, activate = true) {
  t.id = `t${++A.seq}`; t.db ??= 'kerno'; t.schema ??= null; t.at = Date.now();
  A.tabs.push(t); if (activate) A.active = t.id;
  return t;
}
export function closeTab(id) {
  const i = A.tabs.findIndex((t) => t.id === id); if (i < 0) return;
  const t = A.tabs[i]; stopRefresh(t); TABS[t.kind]?.onClose?.(t);
  A.tabs.splice(i, 1);
  if (A.active === id) A.active = (A.tabs[i] ?? A.tabs[i - 1])?.id ?? null;
}
export const findTab = (pred) => A.tabs.find(pred);
// The search path of a tab: its default schema, or the database's (shop, public).
export const pathOf = (t) => (t?.schema ? [t.schema] : ['shop', 'public']);
export function stopRefresh(t) { if (t.timer) clearInterval(t.timer); t.timer = null; t.refresh = 0; }

export function note(msg) { R.note?.(msg); }

// ---------------------------------------------------------------- Running statements.
const readOnlyErr = (c) => new SqlErr(`“${c.name}” is a read-only connection: this statement would change the database and was not run.`, null, { hint: 'Untick “Read-only” in the connection\'s settings to allow changes.' });
const notConnectedErr = (c) => new SqlErr(`“${c.name}” is not connected. Connect it to run statements.`, null);
const abortedErr = () => new SqlErr('current transaction is aborted, commands ignored until end of transaction block', '25P02');

// A transaction remembers the tab (the session) that opened it and the tables its writes locked.
function openTx(c, explicit, tab) { c.tx = { dbs: structuredClone(c.dbs), log: [], aborted: false, explicit, tab, at: Date.now(), locks: {} }; }
const LOCK = { insert: 'RowExclusiveLock', update: 'RowExclusiveLock', delete: 'RowExclusiveLock', createindex: 'ShareLock' };
function lockRels(c, ast, path, db) {
  for (const q of ast.rels ?? (ast.rel ? [ast.rel] : [])) {
    const k = q.schema ? `${q.schema}.${q.name}` : path.map((s) => `${s}.${q.name}`).find((x) => db.rels[x]) ?? `${path[0]}.${q.name}`;
    const m = LOCK[ast.type] ?? 'AccessExclusiveLock';
    if (c.tx.locks[k] !== 'AccessExclusiveLock') c.tx.locks[k] = m;
  }
}
export function endTx(c, commit) {
  if (!c.tx) return false;
  const applied = commit && !c.tx.aborted;
  if (applied) c.dbs = c.tx.dbs;
  c.tx = null; A.treeDirty = true;
  return applied ? 'COMMIT' : 'ROLLBACK';
}

// Runs statements on a connection as the app does: (1) the read-only check, (2) their classes,
// (3) the confirmation (destructive or ALTER here; every statement on Production, writes twice),
// (4) execution, stopping at the first error. `o`: { origin, db, path, atomic, confirm, done(results, ok) }.
// Each result is { sql, start, res } or { sql, start, err } or { sql, start, info }.
export function submit(c, stmts, o) {
  if (!c.connected) return o.done([{ ...stmts[0], err: notConnectedErr(c) }], false);
  const parsed = stmts.map((s) => { try { return { ...s, ast: parse(s.sql) }; } catch (e) { if (!(e instanceof SqlErr)) throw e; return { ...s, perr: e }; } });
  const cls = parsed.map((p) => (p.ast ? classify(p.ast) : { writes: false, destructive: false }));
  const blocked = cls.findIndex((k) => k.writes);
  if (c.ro && blocked >= 0) return o.done([{ ...parsed[blocked], err: readOnlyErr(c) }], false);
  const prod = isProd(c);
  const asked = parsed.filter((p, i) => p.ast && p.ast.type !== 'tx' && (prod || o.confirm || cls[i].destructive || p.ast.type === 'alter'));
  const go = () => run(c, parsed, cls, o);
  if (!asked.length) return go();
  const k = asked.map((p) => classify(p.ast));
  R.confirm({ c, sql: asked.map((p) => p.sql).join(';\n\n'), n: asked.length, writes: k.some((x) => x.writes), destructive: k.some((x) => x.destructive), go, title: o.title, action: o.action });
}
function run(c, parsed, cls, o) {
  const out = [], dbname = o.db ?? 'kerno', prod = isProd(c);
  const snap = o.atomic ? structuredClone(dbs(c)) : null, hadTx = !!c.tx;
  let ok = true, wrote = false;
  for (let i = 0; i < parsed.length; i++) {
    const p = parsed[i], k = cls[i];
    const fail = (err) => { out.push({ sql: p.sql, start: p.start, err }); ok = false; if (c.tx) c.tx.aborted = true; };
    if (p.perr) { fail(p.perr); break; }
    if (p.ast.type === 'tx') {
      const t = p.ast.tx;
      if (t === 'begin') { if (c.tx) out.push({ ...p, res: { tag: 'BEGIN', notices: ['WARNING: there is already a transaction in progress'] } }); else { openTx(c, true, o.tab); out.push({ ...p, res: { tag: 'BEGIN' } }); } }
      else if (!c.tx) out.push({ ...p, res: { tag: t.toUpperCase(), notices: ['WARNING: there is no transaction in progress'] } });
      else { const tag = endTx(c, t === 'commit'); wrote = true; out.push({ ...p, res: { tag } }); }
      continue;
    }
    if (prod && k.writes) { out.push({ ...p, info: PROD_NOTE }); continue; }
    if (c.tx?.aborted) { fail(abortedErr()); break; }
    if (k.writes && c.mode === 'manual' && !c.tx) openTx(c, false, o.tab);
    try {
      const res = execute(p.ast, { db: live(c, dbname), path: o.path ?? ['shop', 'public'], database: dbname, isolation: c.iso });
      out.push({ ...p, res });
      if (k.writes) { wrote = true; if (c.tx) { c.tx.log.push(p.sql); lockRels(c, p.ast, o.path ?? ['shop', 'public'], live(c, dbname)); } }
    } catch (e) { if (!(e instanceof SqlErr)) throw e; fail(e); break; }
  }
  // A failed atomic apply leaves things as they were: a transaction it opened closes again.
  if (!ok && snap) { if (c.tx && hadTx) { c.tx.dbs = snap; c.tx.aborted = false; } else { c.tx = null; c.dbs = snap; } }
  const tab = tabOf(o.tab); if (tab && out.length) tab.last = { sql: out.at(-1).sql, at: Date.now() };
  for (const r of out) A.history.unshift({ sql: r.sql, conn: c.id, ok: !r.err, rows: r.res?.rows ? r.res.rows.length : r.res?.affected ?? null, at: Date.now() });
  if (wrote) A.treeDirty = true;
  o.done(out, ok);
}
