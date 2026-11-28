// The structure tab of a table or view (the app's "<name> · structure"): read-only sub-tabs built from the
// live database, and "Edit table…" for the designer.
import { A, ACT, TABS, R, D, conn, live, note, openTab, findTab, cur } from './core.js';
import { esc, logo, btn } from './ui.js';
import { ddlOf, execute } from './sql.js';
import { hl, openData, openQuery } from './views.js';
import { openDesign } from './design.js';
import { copyText } from './grid.js';

const SUBS = [['columns', 'Columns'], ['indexes', 'Indexes'], ['constraints', 'Constraints'], ['fks', 'Foreign keys'], ['triggers', 'Triggers'], ['ddl', 'DDL']];
export function openStruct(c, d, k, sub) {
  let t = findTab((x) => x.kind === 'struct' && x.conn === c.id && x.rel === k);
  if (!t) t = openTab({ kind: 'struct', conn: c.id, db: d, rel: k, title: `${k.split('.')[1]} · structure`, sub: 'columns' });
  if (sub) t.sub = sub;
  A.active = t.id; R.all();
  return t;
}
// The facts of one relation, as rows of the sub-tables.
function facts(db, k) {
  const r = db.rels[k], table = r.kind === 'table';
  const cols = r.cols ?? execute(`SELECT * FROM ${k} LIMIT 0`, { db, path: ['shop', 'public'] }).cols;
  const pk = table ? r.cols.filter((c) => c.pk).map((c) => c.n) : [];
  const fkOut = db.fks.filter((f) => f.table === k), fkIn = db.fks.filter((f) => f.ref === k);
  return {
    columns: cols.map((c, i) => [i + 1, c.n, c.d ?? c.t, c.nn ? 'no' : 'yes', c.def ?? '', c.pk ? 'PK' : fkOut.some((f) => f.col === c.n) ? 'FK' : '', c.auto ? 'identity, by default' : '', c.cm ?? '']),
    indexes: table ? [...(pk.length ? [{ name: `${r.name}_pkey`, cols: pk, unique: true, con: 'primary key' }] : []), ...r.idx.map((x) => ({ ...x, con: r.uniq.some((u) => u.name === x.name) ? 'unique constraint' : '' }))]
      .map((x) => [x.name, x.cols.join(', '), x.unique ? 'yes' : 'no', 'btree', x.con]) : [],
    constraints: table ? [...(pk.length ? [[`${r.name}_pkey`, 'PRIMARY KEY', `(${pk.join(', ')})`]] : []), ...r.uniq.map((u) => [u.name, 'UNIQUE', `(${u.cols.join(', ')})`]),
      ...r.checks.map((x) => [x.name, 'CHECK', `((${x.col} ${x.op} ${x.v}))`]), ...fkOut.map((f) => [f.name, 'FOREIGN KEY', `(${f.col}) REFERENCES ${f.ref}(${f.refcol})`])] : [],
    fks: fkOut.map((f) => [f.name, f.col, `${f.ref}(${f.refcol})`, 'NO ACTION', 'NO ACTION']),
    refs: fkIn.map((f) => [f.name, f.table, f.col, f.refcol]),
    triggers: [],
  };
}
const HEAD = {
  columns: ['#', 'Name', 'Type', 'Nullable', 'Default', 'Key', 'Generated', 'Comment'], indexes: ['Name', 'Columns', 'Unique', 'Method', 'Owned by'],
  constraints: ['Name', 'Type', 'Definition'], fks: ['Name', 'Column', 'References', 'On update', 'On delete'], refs: ['Name', 'Table', 'Column', 'Referenced column'], triggers: ['Name', 'Timing', 'Events', 'Function'],
};
const EMPTY = { indexes: 'No index on this relation.', constraints: 'No constraint on this relation.', fks: 'This table holds no foreign key.', refs: 'No table refers to this one.', triggers: 'No trigger on this table. Kerno lists them here with their timing, events and function.' };
const TC = { columns: '34px 140px 190px 70px minmax(150px, 1fr) 44px 140px 110px', indexes: '210px 170px 64px 70px minmax(130px, 1fr)', constraints: '230px 110px minmax(240px, 1fr)',
  fks: '210px 110px 170px 90px minmax(90px, 1fr)', refs: '230px 150px 110px minmax(130px, 1fr)', triggers: '170px 90px 130px minmax(130px, 1fr)' };
const table = (kind, rows, label) => `<div class="k-tbl" role="table" aria-label="${esc(label)}" style="--tc:${TC[kind]}"><div class="k-sth" role="row">${HEAD[kind].map((h) => `<span role="columnheader">${h}</span>`).join('')}</div>`
  + (rows.length ? rows.map((r) => `<div class="k-str" role="row">${r.map((x, i) => `<span role="cell"${i === 0 && kind === 'columns' ? ' class="r"' : ''}>${x === '' ? '' : esc(x)}</span>`).join('')}</div>`).join('') : `<p class="k-mut k-stn">${EMPTY[kind]}</p>`) + '</div>';

function structHTML(t) {
  const c = conn(t.conn), db = c.connected ? live(c, t.db) : null, r = db?.rels[t.rel];
  const bar = (right) => `<div class="k-bar"><span class="lbl" style="flex:0 1 auto">${logo()}<span class="k-mono">${esc(t.rel)}</span>${r && r.kind !== 'table' ? `<span class="k-mut">${r.kind === 'view' ? 'view' : 'materialized view'}</span>` : ''}</span><span class="sp"></span>${right}</div>`;
  if (!c.connected) return bar('') + `<div class="k-off" role="status"><span>“${esc(c.name)}” is not connected. Connect it to read the structure of ${esc(t.rel)}.</span>${btn('k-bbtn', 'Reconnect', 'reconnect')}</div><div class="k-fill"></div>`;
  if (!r) return bar('') + `<div class="k-errbox" role="alert"><b>relation "${esc(t.rel)}" does not exist <span class="k-sqlstate">[42P01]</span></b><p>It was dropped or renamed after this tab opened.</p>${btn('k-bbtn', 'Close this tab', 'closetab', { v: t.id })}</div>`;
  const f = facts(db, t.rel), subs = SUBS.filter(([v]) => r.kind === 'table' || v === 'columns' || v === 'ddl'), sub = subs.some(([v]) => v === t.sub) ? t.sub : 'columns';
  const count = (v) => (v === 'ddl' ? '' : ` (${v === 'fks' ? f.fks.length + f.refs.length : f[v].length})`);
  const tabs = `<div class="k-stabs" role="tablist" aria-label="Structure">${subs.map(([v, l]) => `<button type="button" role="tab" id="kui-st-${v}" aria-selected="${v === sub}" tabindex="${v === sub ? 0 : -1}" data-a="stsub" data-v="${v}">${l}${count(v)}</button>`).join('')}</div>`;
  let body;
  if (sub === 'ddl') body = `<div class="k-stddl"><div class="k-row">${btn('k-gbtn', 'Copy DDL', 'stcopy')}${btn('k-gbtn', 'Open in SQL editor', 'stedit')}</div><pre class="k-src" tabindex="0" aria-label="DDL">${hl(ddlOf(db, t.rel))}</pre></div>`;
  else if (sub === 'fks') body = `<div class="k-stb"><h4>Foreign keys of this table</h4>${table('fks', f.fks, 'Foreign keys')}<h4>Referenced by</h4>${table('refs', f.refs, 'Referenced by')}</div>`;
  else body = `<div class="k-stb">${table(sub, f[sub], SUBS.find(([v]) => v === sub)[1])}</div>`;
  return bar(`${btn('k-gbtn', 'Refresh', 'strefresh', { title: 'Read the structure again' })}${btn('k-gbtn', 'Open data', 'stdata', { title: 'Open the rows of this relation' })}${r.kind === 'table' ? btn('k-gbtn', 'Edit table...', 'stedittable', { title: 'Change columns, indexes and foreign keys in the designer' }) : ''}`)
    + tabs + `<div class="k-stp" role="tabpanel" aria-labelledby="kui-st-${sub}">${body}</div>`;
}
TABS.struct = { render: structHTML };
R.openStruct = openStruct;

const tab = () => cur(), db = () => live(conn(tab().conn), tab().db);
Object.assign(ACT, {
  stsub: (el) => { tab().sub = el.dataset.v; R.view(); D.view.querySelector(`#kui-st-${el.dataset.v}`)?.focus({ preventScroll: true }); },
  strefresh: () => { R.view(); note(`Read the structure of ${tab().rel} again.`); },
  stdata: () => { const t = tab(); openData(conn(t.conn), t.db, t.rel); },
  stedittable: () => { const t = tab(); openDesign(conn(t.conn), t.db, t.rel); note('The designer: change the form, read the DDL preview, then Apply.'); },
  stcopy: () => copyText(ddlOf(db(), tab().rel), `the DDL of ${tab().rel}`),
  stedit: () => { const t = tab(); openQuery(conn(t.conn), ddlOf(db(), t.rel), { db: t.db }); },
});
