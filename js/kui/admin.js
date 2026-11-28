// The administration tab of a connection (the app's "<connection> · administration"): sessions, locks,
// roles, sizes and settings of the sample server. Sessions and locks are this window's own: one session
// per tab of the connection, the transaction a tab opened, the tables its writes locked. No figure here
// is a measurement: the demo has no server to measure.
import { A, ACT, TABS, R, D, conn, live, note, openTab, findTab, cur, tabOf } from './core.js';
import { esc, logo, btn } from './ui.js';
import { SERVER_VERSION, DB_SIZES } from './data.js';

const SUBS = [['sessions', 'Sessions'], ['locks', 'Locks'], ['roles', 'Roles'], ['sizes', 'Sizes'], ['settings', 'Settings']];
export function openDash(c, sub = null) {
  let t = findTab((x) => x.kind === 'dash' && x.conn === c.id);
  if (!t) t = openTab({ kind: 'dash', conn: c.id, title: `${c.name} · administration`, sub: 'sessions', q: '', idle: false, pid: null, role: null });
  if (sub) t.sub = sub;
  A.active = t.id; R.all();
  return t;
}
const pidOf = (t) => 41000 + +t.id.slice(1);
const NAV = 41000; // the navigator's own session (the tree reads the catalogs through it)
const stamp = (ms) => { const d = new Date(ms), p = (n) => String(n).padStart(2, '0'); return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`; };
const SELF_SQL = 'SELECT pid, usename, datname, application_name, client_addr, state, wait_event_type, wait_event, backend_start, xact_start, query FROM pg_catalog.pg_stat_activity';
function sessions(c, dash) {
  const tx = c.tx, owner = tx && (tabOf(tx.tab)?.conn === c.id ? tx.tab : 'nav');
  const state = (id) => (owner === id ? `idle in transaction${tx.aborted ? ' (aborted)' : ''}` : 'idle');
  const tabs = A.tabs.filter((t) => t.conn === c.id).map((t) => {
    const own = t === dash, sql = own ? SELF_SQL : t.last?.sql ?? (t.kind === 'data' ? `SELECT * FROM ${t.rel}` : t.kind === 'struct' ? `SELECT … FROM pg_catalog.pg_attribute WHERE attrelid = '${t.rel}'::regclass` : '');
    return { pid: pidOf(t), tab: t, db: t.db, app: 'Kerno', title: TABS[t.kind].title?.(t) ?? t.title, state: own ? 'active' : state(t.id), wait: own ? '' : 'Client: ClientRead', at: t.at, xact: own ? Date.now() : owner === t.id ? tx.at : null, sql, own };
  });
  return [{ pid: NAV, tab: null, db: 'kerno', app: 'Kerno · navigator', title: 'the tree', state: state('nav'), wait: 'Client: ClientRead', at: c.at ?? A.tabs[0]?.at ?? Date.now(), xact: owner === 'nav' ? tx.at : null, sql: "SELECT … FROM pg_catalog.pg_class WHERE relnamespace = 'shop'::regnamespace" }, ...tabs];
}
const ROLES = [['kerno', 1, 1, 1, 1, 1, 1], ['kerno_app', 0, 0, 0, 0, 0, 0], ['kerno_cert', 1, 0, 0, 0, 0, 0], ['kerno_readonly', 1, 0, 0, 0, 0, 0]];
function grants(db, role) {
  const tables = Object.values(db.rels).filter((r) => r.kind !== 'matview').sort((a, b) => (`${a.schema}.${a.name}` < `${b.schema}.${b.name}` ? -1 : 1));
  if (role === 'kerno_app') return tables.map((r) => [role, r.kind === 'table' ? 'table' : 'view', r.schema, r.name, r.schema === 'shop' && r.kind === 'table' ? 'SELECT, INSERT, UPDATE, DELETE' : 'SELECT', 'no']);
  if (role === 'kerno_readonly') return tables.map((r) => [role, r.kind === 'table' ? 'table' : 'view', r.schema, r.name, 'SELECT', 'no']);
  return [];
}
const SETTINGS = [['autovacuum', 'on', '', 'Autovacuum'], ['client_encoding', 'UTF8', '', 'Client Connection Defaults / Locale and Formatting'], ['DateStyle', 'ISO, MDY', '', 'Client Connection Defaults / Locale and Formatting'],
  ['default_transaction_isolation', 'read committed', '', 'Client Connection Defaults / Statement Behavior'], ['idle_in_transaction_session_timeout', '0', 'ms', 'Client Connection Defaults / Statement Behavior'],
  ['lock_timeout', '0', 'ms', 'Client Connection Defaults / Statement Behavior'], ['log_min_duration_statement', '-1', 'ms', 'Reporting and Logging / When to Log'], ['maintenance_work_mem', '65536', 'kB', 'Resource Usage / Memory'],
  ['max_connections', '100', '', 'Connections and Authentication / Connection Settings'], ['search_path', '"$user", public', '', 'Client Connection Defaults / Statement Behavior'], ['server_encoding', 'UTF8', '', 'Preset Options'],
  ['server_version', '17', '', 'Preset Options'], ['shared_buffers', '16384', '8kB', 'Resource Usage / Memory'], ['statement_timeout', '0', 'ms', 'Client Connection Defaults / Statement Behavior'],
  ['TimeZone', 'UTC', '', 'Client Connection Defaults / Locale and Formatting'], ['work_mem', '4096', 'kB', 'Resource Usage / Memory']];

const has = (q, ...xs) => !q.trim() || xs.some((x) => String(x ?? '').toLowerCase().includes(q.trim().toLowerCase()));
const cell = (x, cls = '') => `<span role="cell"${cls ? ` class="${cls}"` : ''}>${x === null || x === undefined ? '<i class="k-null">NULL</i>' : esc(x)}</span>`;
const grid = (label, heads, rows, empty, cols, extra = '') => `<div class="k-tbl k-adm" role="table" aria-label="${esc(label)}" style="--tc:${cols}"><div class="k-sth" role="row">${heads.map((h) => `<span role="columnheader">${h}</span>`).join('')}</div>`
  + (rows.length ? rows.join('') : `<p class="k-mut k-stn">${empty}</p>`) + `</div>${extra}`;
const yn = (b) => (b ? 'yes' : 'no');

function body(t, c, db) {
  if (t.sub === 'sessions') {
    const all = sessions(c, t), rows = all.filter((s) => (!t.idle || s.state !== 'idle') && has(t.q, s.pid, s.title, s.state, s.sql)), sel = all.find((s) => s.pid === t.pid);
    const tools = `<div class="k-row k-admt"><input class="k-in" data-m="q" value="${esc(t.q)}" placeholder="Filter sessions" aria-label="Filter sessions" style="width:220px"><label class="k-ck"><input type="checkbox" data-m="idle"${t.idle ? ' checked' : ''}>Hide idle</label>`
      + `${btn('k-bbtn', 'Cancel query', 'sesscancel', { dis: !sel || sel.own, title: sel?.own ? 'This is the dashboard’s own session' : 'pg_cancel_backend: stop the query this session runs' })}${btn('k-bbtn', 'Terminate session', 'sessterm', { dis: !sel || sel.own, title: sel?.own ? 'This is the dashboard’s own session' : 'pg_terminate_backend: end this session' })}`
      + `<span class="k-mut">One session per tab of “${esc(c.name)}”, as Kerno opens them. Select one to act on it.</span></div>`;
    return tools + grid('Sessions', ['Pid', 'User', 'Database', 'Application', 'Tab', 'State', 'Waiting on', 'Connected at', 'Transaction start', 'Query'],
      rows.map((s) => `<div class="k-str k-srow${s.pid === t.pid ? ' on' : ''}" role="row" tabindex="0" aria-selected="${s.pid === t.pid}" data-a="sesspick" data-v="${s.pid}" title="Select session ${s.pid}">${cell(s.pid, 'r')}${cell('kerno')}${cell(s.db)}${cell(s.app)}${cell(s.title)}${cell(s.state, s.state.startsWith('idle in') ? 'warn' : s.state === 'active' ? 'ok' : '')}${cell(s.wait)}${cell(stamp(s.at))}${cell(s.xact ? stamp(s.xact) : null)}${cell(s.sql.replace(/\s+/g, ' '), 'k-mono')}</div>`),
      'No session matches the filter.', '62px 64px 70px 130px 120px 140px 130px 150px 150px minmax(260px, 1fr)');
  }
  if (t.sub === 'locks') {
    const tx = c.tx, owner = tx && (tabOf(tx.tab)?.conn === c.id ? tabOf(tx.tab) : null), pid = owner ? pidOf(owner) : NAV;
    const rows = tx ? [...Object.entries(tx.locks).map(([rel, mode]) => [pid, 'relation', rel, mode]), ...(Object.keys(tx.locks).length ? [[pid, 'transactionid', null, 'ExclusiveLock']] : []), [pid, 'virtualxid', null, 'ExclusiveLock']] : [];
    const empty = `No lock is held: no transaction is open on “${esc(c.name)}”. Switch it to Manual commit (the toolbar’s Auto ▾), change a row, and the locks of that transaction show here.`;
    return `<p class="k-admp">${tx ? `A transaction is open in ${owner ? `the tab “${esc(owner.title)}”` : 'the navigator'} (session ${pid}). Commit or Rollback releases these locks.` : 'Locks held by the sessions of this connection.'}</p>`
      + grid('Locks', ['Pid', 'Lock type', 'Relation', 'Mode', 'Granted', 'Waiting'], rows.map((r) => `<div class="k-str" role="row">${cell(r[0], 'r')}${cell(r[1])}${cell(r[2])}${cell(r[3])}${cell('yes')}${cell('no')}</div>`), empty, '62px 110px 180px 170px 70px minmax(70px, 1fr)');
  }
  if (t.sub === 'roles') {
    const g = t.role ? grants(db, t.role) : [];
    return grid('Roles', ['Role', 'Can login', 'Superuser', 'Create database', 'Create role', 'Replication', 'Bypass RLS', 'Connection limit'],
      ROLES.map(([n, ...f]) => `<div class="k-str k-srow${n === t.role ? ' on' : ''}" role="row" tabindex="0" aria-selected="${n === t.role}" data-a="rolepick" data-v="${n}" title="Show what ${n} was granted">${cell(n)}${f.map((x) => cell(x ? 'true' : 'false')).join('')}${cell('no limit')}</div>`), '', '150px repeat(6, minmax(76px, 110px)) minmax(90px, 1fr)')
      + `<h4 class="k-admh">Grants${t.role ? ` of ${esc(t.role)}` : ''}</h4>`
      + grid('Grants', ['Grantee', 'Kind', 'Schema', 'Object', 'Privileges', 'With grant option'], g.map((r) => `<div class="k-str" role="row">${r.map((x) => cell(x)).join('')}</div>`),
        !t.role ? 'Select a role above to see what it was granted.' : t.role === 'kerno' ? 'kerno owns every object of this database: an owner holds every privilege without a grant.' : `No grant: ${esc(t.role)} can log in and read nothing yet.`, '130px 70px 90px 140px minmax(170px, 1fr) 120px');
  }
  if (t.sub === 'sizes') {
    const rels = Object.values(db.rels).filter((r) => r.kind !== 'view' && has(t.q, r.schema, r.name)).sort((a, b) => (`${a.schema}.${a.name}` < `${b.schema}.${b.name}` ? -1 : 1));
    return `<div class="k-row k-admt"><input class="k-in" data-m="q" value="${esc(t.q)}" placeholder="Filter databases and tables" aria-label="Filter databases and tables" style="width:240px"></div>`
      + `<h4 class="k-admh">Databases</h4>${grid('Databases', ['Database', 'Owner', 'Encoding', 'Size'], Object.keys(c.dbs).filter((d) => has(t.q, d)).map((d) => `<div class="k-str" role="row">${cell(d)}${cell('kerno')}${cell('UTF8')}${cell(DB_SIZES[d], 'r')}</div>`), 'No database matches.', '140px 90px 90px 90px')}`
      + `<h4 class="k-admh">Tables of ${esc(t.db)}</h4>${grid('Tables', ['Schema', 'Table', 'Rows', 'Total size'], rels.map((r) => `<div class="k-str" role="row">${cell(r.schema)}${cell(r.name)}${cell(r.rows ? r.rows.length : null, 'r')}${cell(r.size ?? '8 kB', 'r')}</div>`), 'No table matches.', '110px 160px 70px 90px')}`;
  }
  return `<div class="k-row k-admt"><input class="k-in" data-m="q" value="${esc(t.q)}" placeholder="Filter settings" aria-label="Filter settings" style="width:220px"><span class="k-mut">PostgreSQL 17’s defaults. Kerno reads them from pg_settings; this demo has no server, so these are all there is.</span></div>`
    + grid('Settings', ['Name', 'Value', 'Unit', 'Category'], SETTINGS.filter((s) => has(t.q, ...s)).map((s) => `<div class="k-str" role="row">${s.map((x) => cell(x)).join('')}</div>`), 'No setting matches.', '240px 160px 60px minmax(200px, 1fr)');
}
function dashHTML(t) {
  const c = conn(t.conn);
  const head = `<div class="k-bar"><span class="lbl" style="flex:0 1 auto">${logo()}<b>${esc(c.name)}</b><span class="k-mut k-ver">${esc(SERVER_VERSION)}</span></span><span class="sp"></span>${btn('k-gbtn', 'Refresh', 'dashrefresh', { title: 'Read the server again' })}</div>`;
  if (!c.connected) return head + `<div class="k-off" role="status"><span>“${esc(c.name)}” is not connected. Connect it to see its sessions, locks, roles and sizes.</span>${btn('k-bbtn', 'Reconnect', 'reconnect')}</div><div class="k-fill"></div>`;
  const db = live(c, 'kerno'), n = { sessions: sessions(c, t).length, roles: ROLES.length, sizes: Object.keys(c.dbs).length, settings: SETTINGS.length };
  const tabs = `<div class="k-stabs" role="tablist" aria-label="Administration">${SUBS.map(([v, l]) => `<button type="button" role="tab" id="kui-ad-${v}" aria-selected="${v === t.sub}" tabindex="${v === t.sub ? 0 : -1}" data-a="dashsub" data-v="${v}">${l}${n[v] ? ` (${n[v]})` : ''}</button>`).join('')}</div>`;
  return head + tabs + `<div class="k-stp k-adp" role="tabpanel" aria-labelledby="kui-ad-${t.sub}">${body(t, c, db)}</div>`;
}
// The filter boxes redraw the panel under them, keeping the caret.
R.openDash = openDash;
TABS.dash = { render: dashHTML, input: () => R.keep(() => { const p = D.view.querySelector('.k-adp'), t = cur(); p.innerHTML = body(t, conn(t.conn), live(conn(t.conn), 'kerno')); }) };

const tab = () => cur();
Object.assign(ACT, {
  dashboard: () => openDash(R.targetConn()),
  dashsub: (el) => { const t = tab(); t.sub = el.dataset.v; t.q = ''; R.view(); D.view.querySelector(`#kui-ad-${t.sub}`)?.focus({ preventScroll: true }); },
  dashrefresh: () => { R.view(); note(`Read “${conn(tab().conn).name}” again.`); },
  sesspick: (el) => { const t = tab(); t.pid = +el.dataset.v; R.view(); D.view.querySelector(`[data-a="sesspick"][data-v="${t.pid}"]`)?.focus({ preventScroll: true }); },
  rolepick: (el) => { const t = tab(); t.role = el.dataset.v; R.view(); D.view.querySelector(`[data-a="rolepick"][data-v="${t.role}"]`)?.focus({ preventScroll: true }); },
  sesscancel: () => {
    const t = tab(), c = conn(t.conn), s = sessions(c, t).find((x) => x.pid === t.pid); if (!s) return;
    R.ask({ title: `Cancel the query of session ${s.pid}?`, text: `Kerno runs SELECT pg_cancel_backend(${s.pid});`, action: 'Cancel query',
      go: () => { R.all(); note(`Session ${s.pid} (${s.title}) is ${s.state}: no query was running, so there was nothing to cancel.`); } });
  },
  sessterm: () => {
    const t = tab(), c = conn(t.conn), s = sessions(c, t).find((x) => x.pid === t.pid); if (!s) return;
    const tx = s.state.startsWith('idle in');
    R.ask({ title: `Terminate session ${s.pid}?`, danger: true, action: 'Terminate session',
      text: `Kerno runs SELECT pg_terminate_backend(${s.pid});${s.tab ? ` Here it closes the tab “${s.title}”` : ' Here it ends the navigator’s session; the tree opens a new one when it next reads the server'}${tx ? ', and its open transaction is rolled back' : ''}.`,
      go: () => {
        if (tx) { c.tx = null; A.treeDirty = true; }
        t.pid = null;
        if (s.tab) R.closeTab(s.tab.id); else R.all();
        A.active = t.id; R.all();
        note(`Terminated session ${s.pid}${s.tab ? `: the tab “${s.title}” closed` : ''}${tx ? ' and its transaction was rolled back' : ''}.`);
      } });
  },
});
