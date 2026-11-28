// The dialogs of the window. One at a time in A.dlg = { kind, … }; DIALOGS[kind](model) draws it.
import { A, ACT, R, D, conn, live, note, cur, isProd, ENV, endTx, connect } from './core.js';
import { esc, ic, logo, btn, pad, still, ENGINE_LOGO } from './ui.js';
import { fmt, lit, execute } from './sql.js';
import { stmts, pendCount, openQuery } from './views.js';

export const DIALOGS = {};
const chips = (name, path, value, opts, cls = '', dis = false) => `<div class="k-chips ${cls}" role="radiogroup" aria-label="${name}">${opts.map(([v, l]) => `<label class="k-chip"><input type="radio" name="kui-${path}" data-m="${path}" value="${v}"${v === value ? ' checked' : ''}${dis ? ' disabled' : ''}><span>${l}</span></label>`).join('')}</div>`;
const field = (path, value, label, extra = '') => `<input class="k-in" data-m="${path}" value="${esc(value)}" aria-label="${label}" ${extra}>`;
const ckb = (path, on, label, extra = '') => `<label class="k-ck"><input type="checkbox" data-m="${path}"${on ? ' checked' : ''}${extra}>${label}</label>`;
const dlg = (id, title, body, w) => `<div class="k-dim"></div><div class="k-dlg" role="dialog" aria-modal="true" aria-labelledby="${id}" style="width:${w}px"><button type="button" class="k-close" data-a="close" aria-label="Close">${ic('x')}</button><h3 id="${id}">${esc(title)}</h3>${body}</div>`;
const fileNote = (what) => btn('k-btn2', what, 'filenote', { extra: ' style="align-self:end"' });

export function renderLayer() {
  const d = A.dlg;
  D.layer.innerHTML = d ? DIALOGS[d.kind](d) : '';
  const log = D.layer.querySelector('.k-log.out'); if (log) log.scrollTop = log.scrollHeight;
  R.inert();
}
export function focusDlg() { (D.layer.querySelector('.k-dlg [data-first]') || D.layer.querySelector('.k-dlg .k-dbody input:not(:disabled), .k-dlg .k-wbody input:not(:disabled)') || D.layer.querySelector('.k-dlg [data-a]:not(.k-close)'))?.focus({ preventScroll: true }); }
export function closeDlg() {
  const d = A.dlg; if (!d) return;
  if (d.kind === 'backup') { clearTimeout(replay); d.running = false; }
  A.dlg = d.kind === 'review' || d.back ? d.back ?? null : null;
  renderLayer();
  if (A.dlg) return focusDlg();
  (D.view.querySelector('[data-a="review"], .k-ta') || D.tree.querySelector('[tabindex="0"]'))?.focus({ preventScroll: true });
}
const show = (m) => { A.dlg = m; renderLayer(); focusDlg(); };

// ---------------------------------------------------------------- Confirmations (query/tab.rs, sql_confirm.rs).
R.confirm = (m) => { A.dlg = { kind: 'confirm', armed: false, ...m, prod: isProd(m.c) }; renderLayer(); if (!R.posing) D.layer.querySelector('[data-a="confirm"]').focus({ preventScroll: true }); };
DIALOGS.confirm = (m) => {
  const why = m.destructive ? 'It removes data or objects for good (a DROP, a TRUNCATE, an ALTER that drops, a MERGE that deletes, or a DELETE or UPDATE without a WHERE). This cannot be undone.'
    : m.writes ? 'It changes the database.' : "This connection's environment asks before every statement runs.";
  const name = m.c.name, env = ENV[m.c.env];
  const title = m.prod ? `Run ${m.n === 1 ? 'this statement' : `these ${m.n} statements`} on ${env}: ${name}?` : m.title ?? (m.n === 1 ? 'Run this statement?' : `Run these ${m.n} statements?`);
  const twice = m.armed ? `“${name}” is a ${env} connection. Click again to run this on ${env}.` : `“${name}” is a ${env} connection: you will be asked twice.`;
  return dlg('kui-cf', title, `<div class="k-cf">${m.prod ? `<div class="k-band">${env} · ${esc(name)}</div>` : ''}<p>${esc(why)}</p><pre class="k-stmt">${esc(m.sql)}</pre>`
    + (m.prod && m.writes ? `<p class="k-twice${m.armed ? ' armed' : ''}" aria-live="polite">${esc(twice)}</p>` : '')
    + `</div><div class="k-dfoot"><span class="sp"></span>${btn('k-btn3', 'Cancel', 'close')}${btn(`k-btn${m.destructive || m.armed ? ' dan' : ''}`, m.armed ? `Run on ${env}` : m.action ?? 'Run', 'confirm')}</div>`, 557);
};
ACT.confirm = () => {
  const d = A.dlg;
  if (d.prod && d.writes && !d.armed) { d.armed = true; renderLayer(); return D.layer.querySelector('[data-a="confirm"]').focus({ preventScroll: true }); }
  A.dlg = null; renderLayer(); d.go();
};
R.ask = (m) => show({ kind: 'ask', ...m });
DIALOGS.ask = (m) => dlg('kui-ak', m.title, `<div class="k-cf"><p>${esc(m.text)}</p></div><div class="k-dfoot"><span class="sp"></span>${btn('k-btn3', 'Cancel', 'close')}${btn(`k-btn${m.danger ? ' dan' : ''}`, m.action, 'askok', { extra: ' data-first' })}</div>`, 480);
ACT.askok = () => { const d = A.dlg; A.dlg = null; renderLayer(); d.go(); };
R.prompt = (m) => show({ kind: 'prompt', v: m.value ?? '', ...m });
DIALOGS.prompt = (m) => dlg('kui-pr', m.title, `<div class="k-dbody"><label class="k-fl" for="kui-pv">${esc(m.label)}</label><input class="k-in" id="kui-pv" data-m="v" value="${esc(m.v)}" data-first></div><div class="k-dfoot"><span class="sp"></span>${btn('k-btn3', 'Cancel', 'close')}${btn('k-btn', 'OK', 'promptok')}</div>`, 420);
ACT.promptok = () => { const d = A.dlg, v = D.layer.querySelector('#kui-pv').value.trim(); if (!v) return note('Type a name.'); A.dlg = null; renderLayer(); d.ok(v); };

// ---------------------------------------------------------------- Query parameters (the app's Parameters dialog).
R.params = (names, prev, ok) => show({ kind: 'params', names, vals: Object.fromEntries(names.map((n) => [n, prev[n] ?? ''])), nul: Object.fromEntries(names.map((n) => [n, prev[n] === null])), ok });
DIALOGS.params = (m) => dlg('kui-pa', 'Parameters', '<p>A number or true/false is written as it is; anything else becomes a string. Tick NULL for no value.</p>'
  + `<div class="k-dbody k-nofade"><div class="k-form" style="grid-template-columns:minmax(80px, 30%) minmax(0, 1fr) auto;gap:8px 10px">${m.names.map((n, i) => `<label class="k-mono" for="kui-pa${i}">${esc(n)}</label>`
    + `<input class="k-in" id="kui-pa${i}" data-m="vals.${esc(n)}" value="${esc(m.vals[n])}"${m.nul[n] ? ' disabled' : ''}${i ? '' : ' data-first'}>${ckb(`nul.${esc(n)}`, m.nul[n], 'NULL')}`).join('')}</div></div>`
  + `<div class="k-dfoot"><span class="sp"></span>${btn('k-btn3', 'Cancel', 'close')}${btn('k-btn', 'Run', 'paramsok')}</div>`, 540);
ACT.paramsok = () => { const m = A.dlg, vals = Object.fromEntries(m.names.map((n) => [n, m.nul[n] ? null : m.vals[n]])); A.dlg = null; renderLayer(); m.ok(vals); };

// ---------------------------------------------------------------- Review the pending edits of a data tab.
DIALOGS.review = () => {
  const t = cur(), n = pendCount(t);
  return dlg('kui-rt', `Apply ${n} change${n === 1 ? '' : 's'} to ${t.rel.split('.')[1]}`, `<p>These statements run in one transaction: all of them take effect, or none does.</p><div class="k-dbody"><pre class="k-log" style="margin:0">${esc(stmts(t).join('\n'))}</pre></div>`
    + `<div class="k-dfoot"><span class="sp"></span>${btn('k-btn3', 'Cancel', 'close')}${btn('k-btn', 'Apply', 'apply')}</div>`, 620);
};
ACT.review = () => { A.dlg = { kind: 'review' }; renderLayer(); D.layer.querySelector('[data-a="apply"]').focus({ preventScroll: true }); };

// ---------------------------------------------------------------- Queries: history and saved queries.
R.queries = (tab) => show({ kind: 'queries', tab, q: '', only: true });
const ago = (ms) => { const s = Math.round((Date.now() - ms) / 1000); return s < 60 ? `${s} s ago` : `${Math.round(s / 60)} min ago`; };
DIALOGS.queries = (m) => {
  const t = cur(), q = m.q.toLowerCase();
  const tabs = [['history', 'History'], ['saved', 'Saved queries']].map(([v, l]) => `<button type="button" role="tab" id="kui-qt-${v}" aria-selected="${m.tab === v}" tabindex="${m.tab === v ? 0 : -1}" data-a="qtab" data-v="${v}">${l}</button>`).join('');
  let list;
  if (m.tab === 'history') {
    const h = A.history.map((x, i) => [x, i]).filter(([x]) => (!m.only || !t || x.conn === t.conn) && x.sql.toLowerCase().includes(q));
    list = h.length ? h.map(([x, i]) => `<button type="button" class="k-qi" data-a="qpick" data-v="h${i}"><i class="k-qd${x.ok ? '' : ' bad'}"></i><span class="k-qs">${esc(x.sql.replace(/\s+/g, ' '))}</span><span class="k-qm">${x.ok ? 'ok' : 'error'}${x.rows != null ? ` · ${x.rows} row${x.rows === 1 ? '' : 's'}` : ''} · ${ago(x.at)} · ${esc(conn(x.conn)?.name ?? '')}</span></button>`).join('')
      : `<p class="k-mut">${A.history.length ? 'No statement matches.' : 'Nothing ran yet in this window. Statements you run show here, newest first.'}</p>`;
  } else {
    const s = A.saved.map((x, i) => [x, i]).filter(([x]) => `${x.name} ${x.sql}`.toLowerCase().includes(q));
    list = s.length ? s.map(([x, i]) => `<button type="button" class="k-qi" data-a="qpick" data-v="s${i}"><span class="k-qs"><b>${esc(x.name)}</b></span><span class="k-qm k-mono">${esc(x.sql.replace(/\s+/g, ' '))}</span></button>`).join('') : '<p class="k-mut">No saved query matches.</p>';
  }
  return dlg('kui-qq', 'Queries', `<div class="k-dbody"><div class="k-dtabs" role="tablist" aria-label="Queries">${tabs}</div>`
    + `<div class="k-row"><input class="k-in grow" data-m="q" value="${esc(m.q)}" placeholder="${m.tab === 'history' ? 'Search the statements' : 'Search the saved queries'}" aria-label="Search" data-first>${m.tab === 'history' ? ckb('only', m.only, 'This tab\'s connection only') : ''}</div>`
    + `<div class="k-ql" role="list">${list}</div></div><div class="k-dfoot">${m.tab === 'history' ? btn('k-btn3', 'Clear history', 'qclear', { dis: !A.history.length }) : btn('k-btn2', 'Save current query…', 'qsave', { dis: cur()?.kind !== 'query' })}<span class="sp"></span>${btn('k-btn2', 'Close', 'close')}</div>`, 700);
};
Object.assign(ACT, {
  history: () => R.queries('history'), saved: () => R.queries('saved'),
  qtab: (el) => { A.dlg.tab = el.dataset.v; renderLayer(); D.layer.querySelector(`#kui-qt-${el.dataset.v}`).focus({ preventScroll: true }); },
  qclear: () => { A.history = []; renderLayer(); note('Cleared the query history.'); },
  qsave: () => { const t = cur(); R.prompt({ title: 'Save the query', label: 'Name', value: t.sql.trim().split('\n')[0].slice(0, 40), back: A.dlg, ok: (v) => { A.saved.push({ name: v, sql: t.sql }); A.dlg = { kind: 'queries', tab: 'saved', q: '', only: true }; renderLayer(); note(`Saved “${v}”.`); } }); },
  qpick: (el) => {
    const v = el.dataset.v, sql = v[0] === 'h' ? A.history[+v.slice(1)].sql : A.saved[+v.slice(1)].sql;
    A.dlg = null; renderLayer();
    const t = cur();
    if (t?.kind === 'query') { t.sql = sql; t.errPos = null; R.view(); D.view.querySelector('.k-ta')?.focus({ preventScroll: true }); note('Put the statement in the editor: Run runs it.'); }
    else openQuery(t ? conn(t.conn) : R.targetConn(), sql);
  },
});

// ---------------------------------------------------------------- Transaction log.
DIALOGS.txlog = () => {
  const c = cur() ? conn(cur().conn) : R.targetConn(), log = c.tx?.log ?? [];
  return dlg('kui-tl', `Transaction log · ${c.name}`, `<p>${c.tx ? `A transaction is open${c.tx.aborted ? ' and failed: only Rollback ends it' : ''}. These statements changed data in it; Commit applies them, Rollback undoes them.` : 'No transaction is open on this connection.'}</p>`
    + `<div class="k-dbody">${log.length ? `<pre class="k-log" style="margin:0">${esc(log.join(';\n'))};</pre>` : '<p class="k-mut">Nothing yet.</p>'}</div>`
    + `<div class="k-dfoot"><span class="sp"></span>${btn('k-btn2', 'Rollback', 'rollback', { dis: !c.tx })}${btn('k-btn2', 'Commit', 'commit', { dis: !c.tx })}${btn('k-btn', 'Close', 'close')}</div>`, 600);
};

// ---------------------------------------------------------------- Export: format and options, with a preview of the first lines.
R.exportModel = (src) => ({ kind: 'export', src, fmt: 'csv', delim: ',', nul: '', header: true, eol: 'lf', enc: 'utf8', note: '' });
function exportData(m) {
  const s = m.src;
  if (s.rel) { try { const r = execute(`SELECT * FROM ${s.rel}`, { db: live(s.c, s.d), path: ['shop', 'public'] }); return { cols: r.cols, rows: r.rows, name: s.rel }; } catch { return { cols: [], rows: [], name: s.rel }; } }
  return { cols: s.cols, rows: s.rows, name: s.rel ?? 'result' };
}
function exportText(m) {
  const { cols, rows: all, name } = exportData(m), rows = all.slice(0, 3), names = cols.map((c) => c.n), eol = '\n';
  const cell = (v, c) => (v === null ? m.nul : fmt(v, c.t));
  const json = (r) => JSON.stringify(Object.fromEntries(cols.map((c, i) => [c.n, r[i]])));
  if (m.fmt === 'csv' || m.fmt === 'tsv') {
    const d = m.fmt === 'tsv' ? '\t' : m.delim || ',', q = (s) => (s.includes(d) || /["\n\r]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s);
    return (m.header ? [names.join(d)] : []).concat(rows.map((r) => r.map((v, i) => q(cell(v, cols[i]))).join(d))).join(eol) + `${eol}…`;
  }
  if (m.fmt === 'json') return `[${eol}${rows.map((r) => `  ${json(r)}`).join(`,${eol}`)},${eol}  …${eol}]`;
  if (m.fmt === 'ndjson') return rows.map(json).join(eol) + `${eol}…`;
  if (m.fmt === 'sql') return rows.map((r) => `INSERT INTO ${name} (${names.join(', ')}) VALUES (${r.map((v, i) => lit(v, cols[i].t)).join(', ')});`).join(eol) + `${eol}…`;
  return [`| ${names.join(' | ')} |`, `|${names.map(() => ' --- ').join('|')}|`, ...rows.map((r) => `| ${r.map((v, i) => cell(v, cols[i]).replace(/\|/g, '\\|')).join(' | ')} |`)].join(eol) + `${eol}…`;
}
DIALOGS.export = (m) => {
  const csv = m.fmt === 'csv', { rows, name } = exportData(m), what = m.src.rel ? `All rows of ${name}` : `The ${rows.length} rows of ${m.src.title}`;
  return dlg('kui-dt', `Export ${m.src.rel ? name.split('.')[1] : m.src.title}`, `<p>${esc(what)}.</p><div class="k-dbody"><div class="k-form">`
    + `<span>Format</span>${chips('Format', 'fmt', m.fmt, [['csv', 'CSV'], ['tsv', 'TSV'], ['json', 'JSON array'], ['ndjson', 'NDJSON'], ['sql', 'SQL INSERT'], ['md', 'Markdown']])}`
    + `<span>Delimiter</span><div>${field('delim', csv ? m.delim : m.fmt === 'tsv' ? 'tab' : '', 'Delimiter', `style="width:200px"${csv ? '' : ' disabled'}`)}</div>`
    + `<span>NULL as</span><div>${field('nul', m.nul, 'NULL as', 'style="width:200px" placeholder="empty"')}</div>`
    + `<span>Lines</span><div class="k-chips">${ckb('header', m.header, 'Header with the column names', /csv|tsv/.test(m.fmt) ? '' : ' disabled')}${chips('Line ending', 'eol', m.eol, [['lf', 'LF'], ['crlf', 'CRLF']], 'sm')}</div>`
    + `<span>Encoding</span>${chips('Encoding', 'enc', m.enc, [['utf8', 'UTF-8'], ['bom', 'UTF-8 with BOM'], ['utf16', 'UTF-16 LE'], ['latin1', 'Latin-1']], 'sm')}`
    + `<span class="k-cap" style="align-self:start;padding-top:8px">Preview</span><pre class="k-prev" aria-label="Preview of the first lines">${esc(exportText(m))}</pre></div></div>`
    + `<div class="k-dfoot"><span class="k-note2" aria-live="polite">${esc(m.note)}</span>${btn('k-btn3', 'Cancel', 'close')}${btn('k-btn2', 'Copy preview', 'copyprev')}${btn('k-btn', 'Choose file...', 'choosefile')}</div>`, 640);
};
export const exportPreview = (m) => { D.layer.querySelector('.k-prev').textContent = exportText(m); };

// ---------------------------------------------------------------- Backup wizard: objects, settings, then a replay of pg_dump's log.
const PGDUMP = '/opt/homebrew/Cellar/libpq/18.6_2/bin/pg_dump';
R.backupModel = (c) => {
  const db = live(c, 'kerno'), tables = Object.values(db.rels); // views too: "Show views" lists them
  return { kind: 'backup', c: c.id, step: 1, complete: false, views: false, schemas: Object.fromEntries(db.schemas.map((s) => [s, s === 'shop'])),
    tables: Object.fromEntries(tables.map((r) => [`${r.schema}.${r.name}`, true])), fmt: 'c', compress: '', enc: '', content: 'all',
    o: { inserts: false, nopriv: false, noowner: false, clean: false, ifexists: false, create: false },
    folder: '/Users/Shared/kerno-demo/out', pattern: '${database}-${timestamp}', extra: '', log: [], running: false, done: false, note: '' };
};
R.backup = (c) => { A.dlg = R.backupModel(c); renderLayer(); focusDlg(); };
const backupTables = (m) => { const db = live(conn(m.c), 'kerno'); return Object.values(db.rels).filter((r) => m.schemas[r.schema] && (r.kind !== 'view' || m.views)).map((r) => `${r.schema}.${r.name}`).sort(); };
export function backupPath(m) {
  const d = new Date(), ts = `${d.getFullYear()}${pad(d.getMonth() + 1)}${pad(d.getDate())}${pad(d.getHours())}${pad(d.getMinutes())}`;
  const vars = { database: 'kerno', schema: Object.keys(m.schemas).find((s) => m.schemas[s]) || 'kerno', table: (backupTables(m).find((t) => m.tables[t]) || '').split('.')[1] ?? '', host: '127.0.0.1', timestamp: ts, date: ts.slice(0, 8), year: ts.slice(0, 4), month: ts.slice(4, 6), day: ts.slice(6, 8), hour: ts.slice(8, 10), minute: ts.slice(10), 'connection.type': conn(m.c).env };
  return `${m.folder.replace(/\/$/, '')}/${m.pattern.replace(/\$\{([\w.]+)\}/g, (s, v) => vars[v] ?? s)}${{ p: '.sql', c: '.dump', d: '', t: '.tar' }[m.fmt]}`;
}
function backupCmd(m) {
  const args = [`PGSSLMODE=disable PGPASSWORD=••• ${PGDUMP} --no-password --host=127.0.0.1`, '--port=55432 --username=kerno --verbose --dbname=kerno', `--file=${backupPath(m)}`, `--format=${m.fmt}`];
  if (m.compress) args.push(`--compress=${m.compress}`); if (m.enc) args.push(`--encoding=${m.enc}`);
  if (m.content !== 'all') args.push(m.content === 'schema' ? '--schema-only' : '--data-only');
  [['inserts', '--inserts'], ['nopriv', '--no-privileges'], ['noowner', '--no-owner'], ['clean', '--clean'], ['ifexists', '--if-exists'], ['create', '--create']].forEach(([o, a]) => m.o[o] && (o !== 'ifexists' || m.o.clean) && args.push(a));
  if (!m.complete) {
    args.push('--strict-names');
    for (const s of Object.keys(m.schemas).filter((s) => m.schemas[s])) {
      const all = backupTables(m).filter((t) => t.startsWith(`${s}.`));
      if (all.every((t) => m.tables[t] !== false)) args.push(`'--schema="${s}"'`); else all.filter((t) => m.tables[t] !== false).forEach((t) => args.push(`'--table="${s}"."${t.split('.')[1]}"'`));
    }
  }
  if (m.extra.trim()) args.push(m.extra.trim());
  return args.join(' ');
}
DIALOGS.backup = (m) => {
  const steps = ['1. Objects', '2. Settings', '3. Progress'].map((s, i) => `<li${m.step === i + 1 ? ' aria-current="step"' : ''}>${s}</li>`).join('');
  const client = btn('k-btn2', 'Local client...', 'bnote', { v: 'client' }), gb = (l, a, dis, v) => btn('k-gbtn', l, a, { dis, v });
  let body, foot;
  if (m.step === 1) {
    const ts = backupTables(m);
    body = `<div class="k-chips" style="gap:18px">${ckb('complete', m.complete, 'Complete backup (the whole database)')}${ckb('views', m.views, 'Show views')}</div>
      <div class="k-cols2"><div><div class="k-lh">Schemas<span class="sp"></span>${gb('All', 'allschemas', m.complete, 1)}${gb('None', 'allschemas', m.complete, 0)}</div><div class="k-box" role="group" aria-label="Schemas">${Object.keys(m.schemas).map((s) => ckb(`schemas.${s}`, m.complete || m.schemas[s], s, m.complete ? ' disabled' : '')).join('')}</div></div>
      <div><div class="k-lh">Tables<span class="sp"></span>${gb('All', 'alltables', m.complete, 1)}${gb('None', 'alltables', m.complete, 0)}</div><div class="k-box" role="group" aria-label="Tables">${ts.length ? ts.map((t) => ckb(`tables.${t}`, m.complete || m.tables[t] !== false, t.split('.')[1], m.complete ? ' disabled' : '')).join('') : '<p class="k-mut" style="margin:4px">Check a schema to list its tables.</p>'}</div></div></div>`;
    foot = `${client}<span class="k-note2" aria-live="polite">${esc(m.note)}</span>${btn('k-btn3', 'Cancel', 'close')}${btn('k-btn2', 'Back', 'step', { v: 1, dis: true })}${btn('k-btn', 'Next', 'step', { v: 2 })}`;
  } else if (m.step === 2) {
    body = `<div class="k-form" style="grid-template-columns:clamp(96px, 22%, 150px) minmax(0, 1fr)"><span>Client</span><span>PostgreSQL 18.6 · Homebrew · ${PGDUMP}</span>
      <b class="full">Settings</b><span>Format</span>${chips('Format', 'fmt', m.fmt, [['p', 'Plain SQL'], ['c', 'Custom'], ['d', 'Directory'], ['t', 'Tar']])}
      <span>Compression</span><div class="k-row">${field('compress', m.compress, 'Compression', 'placeholder="default" style="width:110px"')}<span style="margin-left:10px">Encoding</span>${field('enc', m.enc, 'Encoding', 'placeholder="the server\'s" style="width:170px"')}</div>
      <span>Content</span>${chips('Content', 'content', m.content, [['all', 'Definitions and data'], ['schema', 'Definitions only'], ['data', 'Data only']])}
      <div class="full" style="display:grid;gap:7px">${ckb('o.inserts', m.o.inserts, 'Use SQL INSERT instead of COPY')}${ckb('o.nopriv', m.o.nopriv, 'Do not back up privileges (GRANT / REVOKE)')}${ckb('o.noowner', m.o.noowner, 'Discard objects owner')}${ckb('o.clean', m.o.clean, 'Add DROP statements before each CREATE (clean)')}<span style="padding-left:22px">${ckb('o.ifexists', m.o.ifexists, '... with IF EXISTS', m.o.clean ? '' : ' disabled')}</span>${ckb('o.create', m.o.create, 'Add the CREATE DATABASE statement')}</div>
      <b class="full">Output</b><span>Folder</span><div class="k-row">${field('folder', m.folder, 'Output folder', 'style="flex:1"')}${btn('k-btn2', 'Choose...', 'bnote', { v: 'folder' })}</div>
      <span>File name</span>${field('pattern', m.pattern, 'File name pattern')}<span></span><span class="k-cap">Variables: \${database} \${schema} \${table} \${host} \${timestamp} \${date} \${year} \${month} \${day} \${hour} \${minute} \${connection.type}. The format's extension is added.</span>
      <span>Writes</span><span class="k-mono" data-writes>${esc(backupPath(m))}</span>
      <b class="full">Advanced</b><span>Extra arguments</span>${field('extra', m.extra, 'Extra arguments', 'placeholder="--name=value ..."')}</div>`;
    foot = `${client}<span class="k-note2" aria-live="polite">${esc(m.note)}</span>${btn('k-btn3', 'Cancel', 'close')}${btn('k-btn2', 'Back', 'step', { v: 1 })}${btn('k-btn2', 'Save as task...', 'bnote', { v: 'task' })}${btn('k-btn', 'Start', 'startbackup')}`;
  } else {
    body = `${m.done ? `<p class="k-ok" style="margin:0">${m.done === 'cancel' ? 'Cancelled.' : `Demo run finished: nothing was written. In Kerno, pg_dump writes ${esc(backupPath(m))} and its exit status, size and time show here.`}</p>` : ''}
      <pre class="k-log">${esc(backupCmd(m))}</pre><pre class="k-log out" aria-live="polite" aria-label="pg_dump log">${esc(m.log.join('\n'))}</pre>`;
    foot = `<span class="k-note2" aria-live="polite">${esc(m.note)}</span>${m.running ? btn('k-btn2', 'Cancel', 'cancelbackup') : `${btn('k-btn2', 'Copy output', 'copylog')}${btn('k-btn2', 'Show in Finder', 'bnote', { v: 'finder' })}${btn('k-btn2', 'Back', 'step', { v: 2 })}${btn('k-btn', 'Close', 'close')}`}`;
  }
  return dlg('kui-bt', 'Back up kerno', `<p>Back up the database “kerno” of “${esc(conn(m.c).name)}” with the engine's dump tool, run on this computer.</p><div class="k-wiz"><ol class="k-steps">${steps}</ol><div class="k-wbody">${body}</div></div><div class="k-dfoot">${foot}</div>`, 860);
};
let replay;
function startBackup(m) {
  m.step = 3; m.running = true; m.done = false;
  const picked = m.content === 'schema' ? [] : backupTables(m).filter((t) => m.complete || m.tables[t] !== false);
  const lines = ['-- Demo run: nothing is dumped. These lines replay the log of a real pg_dump run.', 'pg_dump: reading subscriptions', 'pg_dump: reading subscription membership of tables', 'pg_dump: reading dependency data', 'pg_dump: saving encoding = UTF8',
    'pg_dump: saving "standard_conforming_strings = on"', 'pg_dump: saving "search_path = "', 'pg_dump: saving database definition', ...picked.map((t) => `pg_dump: dumping contents of table "${t}"`)];
  m.log = [];
  const tick = () => {
    if (!m.running) return;
    m.log.push(lines[m.log.length]);
    if (m.log.length >= lines.length) { m.running = false; m.done = 'ok'; }
    if (A.dlg === m) R.keep(renderLayer);
    if (m.running) replay = setTimeout(tick, 160);
  };
  if (still) { m.log = lines; m.running = false; m.done = 'ok'; R.keep(renderLayer); } else tick();
}
const BNOTE = { client: 'Lists every pg_dump found on this computer (Homebrew, Postgres.app, PATH) with its version, and remembers the pick for this connection.',
  folder: 'Opens the system’s folder picker.', task: 'Saves these settings as a named task, listed in the Tasks view to run again.', finder: 'Shows the written file in Finder.' };

// ---------------------------------------------------------------- New connection (and Edit connection).
const SSL_TXT = { disable: 'Never use TLS.', prefer: 'Use TLS when the server offers it. The certificate is not checked.', require: 'Require TLS. The certificate is not checked.', 'verify-ca': 'Require TLS and a certificate signed by a trusted authority.', 'verify-full': 'As verify-ca, and the certificate must match the host name.' };
const COLOURS = ['transparent', '#E5484D', '#F2994A', '#E2B93B', '#4CC38A', '#3DB9A8', '#5AA9F0', '#9B7CF2', '#E879B6'];
R.connModel = (tab, c = null, folder = 'none', engine = 'pg') => ({ kind: 'conn', tab, engine, search: '', note: '', edit: c?.id ?? null,
  g: { url: '', name: c?.name ?? '', folder: c?.folder ?? folder, colour: Math.max(0, COLOURS.indexOf(c?.colour ?? 'transparent')), env: c?.env ?? 'local', host: c ? '127.0.0.1' : 'localhost', port: c ? '55432' : '5432', user: c ? 'kerno' : 'postgres', password: '', show: false, remember: true, db: c ? 'kerno' : '', ro: c?.ro ?? false, file: '' },
  ssl: { mode: 'prefer', ca: '', cert: '', key: '' },
  ssh: { on: !c && tab === 'ssh', host: c ? '' : 'bastion.example.com', port: '22', user: '', auth: 'agent', socket: '', password: '', key: '', pass: '', keep: '30' },
  adv: { opts: '', timeout: '10' } });
R.connDialog = (tab = 'general', c = null, folder, engine) => { A.dlg = R.connModel(tab, c, folder, engine); renderLayer(); focusDlg(); };
DIALOGS.conn = (m) => {
  const row = (...x) => `<div class="k-row">${x.join('')}</div>`;
  const inp = (path, v, ph = '', ex = '') => `<input class="k-in" data-m="${path}" value="${esc(v)}" placeholder="${esc(ph)}" ${ex}>`;
  const L = (t, path, v, ph, ex = '', cls = 'grow') => `<div class="${cls}"><label class="k-fl" for="kui-${path}">${t}</label>${inp(path, v, ph, `id="kui-${path}" ${ex}`)}</div>`;
  const radios = (path, v, opts, dis = '') => `<div class="k-chips" role="radiogroup" style="gap:14px">${opts.map(([x, l]) => `<label class="k-ck"><input type="radio" name="kui-${path}" data-m="${path}" value="${x}"${x === v ? ' checked' : ''}${dis}>${l}</label>`).join('')}</div>`;
  const s = m.ssh, off = s.on ? '' : ' disabled', g = m.g, file = m.engine === 'sqlite';
  const fileRow = row(L('Database file', 'g.file', g.file), fileNote('Choose…'), fileNote('New file…'));
  const panes = {
    general: (file ? '' : row(L('Fill from a connection URL', 'g.url', g.url, 'postgres://user:password@host:5432/database'), btn('k-btn2', 'Fill', 'fillurl', { extra: ' style="align-self:end"' })))
      + row(L('Name', 'g.name', g.name, 'A name for the sidebar'), `<div style="width:300px"><label class="k-fl" for="kui-folder">Folder</label><select class="k-in" id="kui-folder" data-m="g.folder"><option value="none">No folder</option>${A.folders.map((f) => `<option value="${f.id}"${g.folder === f.id ? ' selected' : ''}>${esc(f.name)}</option>`).join('')}</select></div>`)
      + row(`<div><span class="k-fl">Colour</span><div class="k-chips" role="radiogroup" aria-label="Colour" style="gap:7px">${COLOURS.map((c, i) => `<input type="radio" class="k-swatch" name="kui-colour" data-m="g.colour" value="${i}" style="--c:${i ? c : 'var(--k-bg)'};${i ? '' : 'border-color:var(--k-ibd)'}" aria-label="${i ? `Colour ${i}` : 'No colour'}"${+g.colour === i ? ' checked' : ''}>`).join('')}</div></div>`,
        `<div style="margin-left:24px"><span class="k-fl">Environment</span>${chips('Environment', 'g.env', g.env, [['local', 'Local'], ['staging', 'Staging'], ['production', 'Production']])}</div>`)
      + (file ? fileRow : row(L('Host', 'g.host', g.host), L('Port', 'g.port', g.port, '', 'inputmode="numeric"', '" style="width:180px'))
      + row(L('User', 'g.user', g.user), `<div class="grow"><label class="k-fl" for="kui-pw">Password</label><div class="k-row"><input class="k-in grow" id="kui-pw" type="${g.show ? 'text' : 'password'}" data-m="g.password" value="${esc(g.password)}">${btn('k-btn3', ic('eye'), 'showpw', { pressed: g.show, label: 'Show password' })}</div></div>`)
      + `<div style="margin-top:10px">${ckb('g.remember', g.remember, 'Save passwords in the system keychain')}</div>`
      + row(L('Database', 'g.db', g.db, "the server's default (often postgres)"), btn('k-btn2', 'List...', 'listdbs', { extra: ' style="align-self:end"' })))
      + `<label class="k-ck" style="margin-top:12px"><input type="checkbox" class="k-sw" data-m="g.ro"${g.ro ? ' checked' : ''}>Read-only: block writes here and open sessions read-only on the server</label>`,
    ssl: `<span class="k-fl">Mode</span>${radios('ssl.mode', m.ssl.mode, Object.keys(SSL_TXT).map((x) => [x, x]))}<p style="margin:10px 0 0">${SSL_TXT[m.ssl.mode]}</p>`
      + ['CA certificate:ca:System trust store when empty', 'Client certificate:cert:Client certificate (optional)', 'Client key:key:Client key (optional)'].map((x) => { const [t, f, ph] = x.split(':'); return row(L(t, `ssl.${f}`, m.ssl[f], ph), fileNote('Browse...')); }).join(''),
    ssh: `<label class="k-ck"><input type="checkbox" class="k-sw" data-m="ssh.on"${s.on ? ' checked' : ''}>Reach the database through an SSH server</label>`
      + row(L('SSH host', 'ssh.host', s.host, 'bastion.example.com', off), L('Port', 'ssh.port', s.port, '', `inputmode="numeric"${off}`, '" style="width:180px'))
      + L('SSH user', 'ssh.user', s.user, 'User on the SSH server', off, '')
      + `<span class="k-fl">Authentication</span>${radios('ssh.auth', s.auth, [['agent', 'SSH agent'], ['password', 'Password'], ['key', 'Key file']], off)}`
      + (s.auth === 'agent' ? L('Agent socket', 'ssh.socket', s.socket, 'SSH_AUTH_SOCK when empty', off, '')
        : s.auth === 'password' ? L('SSH password', 'ssh.password', s.password, '', `type="password"${off}`, '')
          : row(L('Private key file', 'ssh.key', s.key, '~/.ssh/id_ed25519', off), fileNote('Browse...')) + L('Key passphrase', 'ssh.pass', s.pass, 'Asked at connect time when empty', `type="password"${off}`, ''))
      + L('Keep-alive (seconds, 0 for none)', 'ssh.keep', s.keep, '', `inputmode="numeric" style="width:240px"${off}`, ''),
    adv: L('Extra driver options', 'adv.opts', m.adv.opts, 'application_name=kerno', '', '') + L('Connect timeout (seconds)', 'adv.timeout', m.adv.timeout, '', 'inputmode="numeric" style="width:240px"', ''),
  };
  const engines = [['pg', 'PostgreSQL'], ['mysql', 'MySQL'], ['mariadb', 'MariaDB'], ['sqlite', 'SQLite']].filter(([, n]) => n.toLowerCase().includes(m.search.toLowerCase()));
  const tabs = [['general', 'General'], ['ssl', 'SSL / TLS'], ['ssh', 'SSH tunnel'], ['adv', 'Advanced']].filter(([v]) => !file || v === 'general' || v === 'adv');
  return dlg('kui-ct', m.edit ? `Edit connection “${conn(m.edit)?.name}”` : 'New connection', `<div class="k-dbody k-cn">${m.edit ? '' : `<input class="k-in" data-m="search" value="${esc(m.search)}" placeholder="Search engines" aria-label="Search engines" style="height:24px">`
    + `<div class="k-eng" role="radiogroup" aria-label="Engine">${engines.map(([v, n]) => `<label><input type="radio" name="kui-engine" data-m="engine" value="${v}"${m.engine === v ? ' checked' : ''}>${v === 'pg' ? logo('') : `<img class="k-eng-${v}" src="${ENGINE_LOGO[v]}" alt="" aria-hidden="true">`}${n}</label>`).join('') || '<p class="k-mut">No engine matches.</p>'}</div>`}`
    + `<div class="k-dtabs" role="tablist" aria-label="Connection settings">${tabs.map(([v, l]) => `<button type="button" role="tab" id="kui-tab-${v}" aria-controls="kui-pane" aria-selected="${m.tab === v}" tabindex="${m.tab === v ? 0 : -1}" data-a="ctab" data-v="${v}">${l}</button>`).join('')}</div>`
    + `<div id="kui-pane" role="tabpanel" aria-labelledby="kui-tab-${m.tab}">${panes[m.tab]}</div></div>`
    + `<div class="k-dfoot">${btn('k-btn2', 'Test connection', 'testconn')}<span class="k-note2" aria-live="polite">${esc(m.note)}</span>${btn('k-btn3', 'Cancel', 'close')}${btn('k-btn2', 'Save', 'saveconn')}${btn('k-btn', 'Save and connect', 'saveconn', { v: 1 })}</div>`, 720);
};

// ---------------------------------------------------------------- Actions.
const say = (m, text) => { m.note = text; R.keep(renderLayer); };
Object.assign(ACT, {
  close: () => closeDlg(),
  filenote: () => say(A.dlg, 'In Kerno this opens the system’s file picker: a web page cannot read your files.'),
  choosefile: () => say(A.dlg, 'In Kerno this opens a save dialog, then streams every row to the file you choose, with a progress bar and Cancel.'),
  copyprev: () => { const t = D.layer.querySelector('.k-prev').textContent; navigator.clipboard?.writeText(t).then(() => say(A.dlg, 'Copied the preview.'), () => say(A.dlg, 'The browser did not allow copying.')); },
  step: (el) => { const m = A.dlg; m.step = +el.dataset.v; m.note = ''; renderLayer(); D.layer.querySelector('.k-dlg .k-btn, .k-dlg [data-a="step"]')?.focus({ preventScroll: true }); },
  bnote: (el) => say(A.dlg, `In Kerno: ${BNOTE[el.dataset.v]}`),
  allschemas: (el) => { const m = A.dlg; for (const s in m.schemas) m.schemas[s] = el.dataset.v === '1'; R.keep(renderLayer); },
  alltables: (el) => { const m = A.dlg; for (const t of backupTables(m)) m.tables[t] = el.dataset.v === '1'; R.keep(renderLayer); },
  startbackup: () => { startBackup(A.dlg); D.layer.querySelector('.k-dlg [data-a="cancelbackup"], .k-dlg .k-btn')?.focus({ preventScroll: true }); },
  cancelbackup: () => { const m = A.dlg; clearTimeout(replay); m.running = false; m.done = 'cancel'; renderLayer(); D.layer.querySelector('.k-dlg .k-btn').focus({ preventScroll: true }); },
  copylog: () => { const m = A.dlg, s = [backupCmd(m), ...m.log].join('\n'); navigator.clipboard?.writeText(s).then(() => say(m, 'Copied the command and its output.'), () => say(m, 'The browser did not allow copying.')); },
  ctab: (el) => { A.dlg.tab = el.dataset.v; R.keep(renderLayer); D.layer.querySelector(`#kui-tab-${el.dataset.v}`).focus({ preventScroll: true }); },
  testconn: () => { const m = A.dlg; say(m, m.edit && conn(m.edit) ? `Connected: ${conn(m.edit).name} answers, the sample database in this page.` : 'This demo window cannot reach a server: it runs in your browser. Kerno connects here and shows the server version.'); },
  listdbs: () => { const m = A.dlg; say(m, m.edit && conn(m.edit) ? `The server has: ${Object.keys(conn(m.edit).dbs).join(', ')}.` : 'Kerno lists the server’s databases here once the fields allow a test.'); },
  showpw: () => { const g = A.dlg.g; g.show = !g.show; R.keep(renderLayer); },
  saveconn: (el) => {
    const m = A.dlg, c = m.edit && conn(m.edit);
    if (!c) return say(m, 'This demo window cannot reach a server, so it does not keep new connections. Kerno saves it, and the password in your keychain.');
    Object.assign(c, { name: m.g.name.trim() || c.name, env: m.g.env, ro: m.g.ro, colour: +m.g.colour ? COLOURS[+m.g.colour] : null, folder: m.g.folder === 'none' ? null : m.g.folder });
    if (el.dataset.v) connect(c);
    A.dlg = null; A.treeDirty = true; R.all(); note(`Saved “${c.name}”.`);
  },
  fillurl: () => {
    const g = A.dlg.g, m = /^postgres(?:ql)?:\/\/(?:([^:@/]*)(?::([^@/]*))?@)?([^:/?]+)?(?::(\d+))?(?:\/([^?]*))?/.exec(g.url.trim());
    if (!m) A.dlg.note = 'That is not a postgres:// URL.';
    else { Object.assign(g, { user: m[1] ? decodeURIComponent(m[1]) : g.user, password: m[2] ? decodeURIComponent(m[2]) : g.password, host: m[3] || g.host, port: m[4] || g.port, db: m[5] ? decodeURIComponent(m[5]) : g.db }); A.dlg.note = 'Filled from the URL.'; }
    R.keep(renderLayer);
  },
  commit: () => txEnd(true), rollback: () => txEnd(false),
  txlog: () => show({ kind: 'txlog' }),
});
function txEnd(commit) {
  const c = cur() ? conn(cur().conn) : R.targetConn();
  if (!c.tx) return note('No transaction is open.');
  const n = c.tx.log.length, r = endTx(c, commit);
  if (A.dlg?.kind === 'txlog') A.dlg = null;
  R.all();
  note(r === 'COMMIT' ? `Committed ${n} statement${n === 1 ? '' : 's'}.` : commit ? 'The transaction had failed: COMMIT rolled it back.' : `Rolled back ${n} statement${n === 1 ? '' : 's'}.`);
}
