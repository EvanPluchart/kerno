// The command palette (⌘K): some of the app's commands (crates/kerno/src/actions.rs) in the palette's
// order, each wired to what this window does. "Open Table…" (and the toolbar's search) lists tables.
import { A, ACT, R, D, cur, live } from './core.js';
import { esc, ic } from './ui.js';

const CMDS = [
  ['New Connection', 'Connections', 'add,server,database,postgresql,mysql,mariadb', () => R.connDialog('general')], ['Import Connections…', 'Connections', 'json,file,environments,tasks,settings', 'Import reads a JSON file of connections from your disk.'],
  ['Export Connections…', 'Connections', 'json,file,backup,share,environments,tasks', 'Export writes the connections (without passwords) to a JSON file on your disk.'], ['Open Table…', 'Connections', 'quick open,go to,find table,view,jump', () => openPal('', true, 'tables')],
  ['Connect', 'Connections', 'open,login,server', () => ACT.connect()], ['Disconnect the Active Tab\'s Connection', 'Connections', 'close', () => ACT.disconnect()],
  ['Reconnect the Active Tab\'s Connection', 'Connections', 'connect again', () => ACT.reconnect()], ['Toggle Read-Only Connection', 'Connections', 'readonly,protect,writes,safe', () => ACT.readonly()],
  ['Add Column to Selected Table…', 'Navigator', 'alter,new column,table form', () => R.designSelected(true)], ['Open Structure of Selected Object', 'Navigator', 'columns,indexes,keys,constraints', () => R.designSelected(false)],
  ['New Query Tab', 'Tabs', 'sql,editor', () => ACT.newquery()], ['Close Tab', 'Tabs', 'close', () => (cur() ? R.closeTab(A.active) : R.note('No tab is open.'))], ['Close All Tabs', 'Tabs', 'close every', () => R.closeAll()],
  ['Query History', 'Query', 'past,recent,ran', () => R.queries('history')], ['Saved Queries', 'Query', 'bookmark,favourite', () => R.queries('saved')],
  ['Run Statement', 'Query', 'execute,selection,sql', () => R.inQuery('run')], ['Run All Statements', 'Query', 'execute,script,sql', () => R.inQuery('runall')],
  ['Export From Query…', 'Query', 'csv,json,file,statement,dump', () => R.inQuery('resexport')],
  ['Explain Statement', 'Query', 'plan,query plan', () => R.inQuery('explain')], ['Explain Analyze (Runs the Statement)', 'Query', 'plan,timing,slow', () => R.inQuery('analyze')],
  ['Commit Transaction', 'Query', 'end,save', () => ACT.commit()], ['Roll Back Transaction', 'Query', 'rollback,undo,abort', () => ACT.rollback()], ['Transaction Log', 'Query', 'statements,pending,transaction monitor,commit', () => ACT.txlog()],
  ['Format SQL', 'Editor', 'beautify,pretty,indent', () => R.inQuery('format')], ['Toggle Comment', 'Editor', 'comment out,uncomment,--', () => R.inQuery('comment')],
  ['Theme: Switch Light and Dark', 'View', 'appearance,toggle,dark mode,light mode,night,day', () => document.dispatchEvent(new CustomEvent('kui:theme', { cancelable: true })) && R.note('In Kerno this switches the light and dark themes. Here the page around the window sets the theme.')],
  ['Export…', 'Data', 'csv,json,ndjson,markdown,insert,write rows,dump', () => R.exportHere()], ['Import CSV…', 'Data', 'load,csv,insert rows,spreadsheet', 'Import reads a CSV file from your disk: Kerno maps its columns, previews the rows and inserts them in one transaction.'],
  ['Reset Sample Data', 'Data', 'restore,demo,original,undo all', () => R.resetData()],
  ['Back Up Database…', 'Server', 'backup,dump,pg_dump,mysqldump,save database', () => R.backup(R.targetConn())], ['Restore Database…', 'Server', 'restore,load dump,pg_restore,psql,mysql', 'Restore reads a dump file from your disk: Kerno runs pg_restore or psql on it.'],
  ['Open Dashboard', 'Server', 'admin,sessions,locks,sizes,roles', () => ACT.dashboard()], ['Session Manager', 'Server', 'sessions,pg_stat_activity,terminate,cancel', () => R.openDash(R.targetConn(), 'sessions')],
  ['Lock Manager', 'Server', 'locks,pg_locks,blocking', () => R.openDash(R.targetConn(), 'locks')],
  ['Settings', 'Kerno', 'preferences,options', 'Settings: theme, fonts, editor, grid page size, confirmations, environments, local clients, keymap.'],
  ['What Can I Do Here? (Guide to This Demo)', 'Demo', 'help,guide,tour,try,start', () => ACT.guide()],
].map(([label, group, kw, run]) => ({ label, group, kw: kw.split(','), run }));
const fold = (s) => s.toLowerCase().normalize('NFD').replace(/[̀-ͯ]/g, '').split(/\s+/).filter(Boolean).join(' ');
// The app's palette_rank (workspace.rs): the title itself, a title that starts with what is typed, the
// words in order in the title (or the text in a keyword), then every word somewhere; stable within a rank.
export function palMatches(q, list = CMDS) {
  q = fold(q); if (!q) return list;
  const words = q.split(' ');
  return list.map((c) => {
    const t = fold(c.label.replace(/…$/, ''));
    if (t === q) return [0, c];
    if (t.startsWith(q)) return [1, c];
    let rest = t;
    if (words.every((w) => { const at = rest.indexOf(w); rest = rest.slice(at + w.length); return at >= 0; }) || c.kw.some((x) => x.includes(q))) return [2, c];
    const g = fold(c.group);
    return words.every((w) => t.includes(w) || g.includes(w) || c.kw.some((x) => x.includes(w))) ? [3 + words.filter((w) => !t.includes(w)).length / 100 + t.length / 1e5, c] : null;
  }).filter(Boolean).sort((a, b) => a[0] - b[0]).map(([, c]) => c);
}
// Open Table: every table and view of the connected connections.
const tables = () => A.conns.filter((c) => c.connected).flatMap((c) => Object.entries(live(c, 'kerno').rels).map(([k, r]) => ({ label: k, group: c.name, kw: [r.kind], run: () => R.openData(c, 'kerno', k) })));

export function renderPal() {
  if (!A.pal) { D.player.innerHTML = ''; return R.inert(); }
  const p = A.pal;
  if (!D.player.firstChild) D.player.innerHTML = `<div class="k-dim" data-a="palclose"></div><div class="k-pal" role="dialog" aria-modal="true" aria-label="Command palette"><div class="k-pq">${ic('search')}`
    + '<input data-a="palq" role="combobox" aria-expanded="true" aria-controls="kui-pl" aria-autocomplete="list" aria-label="Command" spellcheck="false" autocomplete="off"></div><div class="k-pl" id="kui-pl" role="listbox" aria-label="Commands"></div></div>';
  const q = D.player.querySelector('[data-a="palq"]'); if (q.value !== p.q) q.value = p.q;
  q.placeholder = p.mode === 'tables' ? 'Type a table or view name' : 'Type a command';
  p.items = palMatches(p.q, p.mode === 'tables' ? tables() : CMDS);
  let group = '';
  D.player.querySelector('.k-pl').innerHTML = p.items.map((c, i) => {
    const head = p.q.trim() && p.mode !== 'tables' ? (i ? '' : 'Matches') : c.group !== group ? (group = c.group) : '';
    return (head ? `<div class="k-pg" role="presentation">${esc(head)}</div>` : '') + `<div class="k-po" role="option" id="kui-p${i}" aria-selected="${i === p.i}" data-a="palrun" data-v="${i}">${esc(c.label)}${p.mode === 'tables' ? `<span>${esc(c.kw[0])}</span>` : ''}</div>`;
  }).join('') || `<p class="k-pg">No ${p.mode === 'tables' ? 'table' : 'command'} matches “${esc(p.q)}”</p>`;
  q.setAttribute('aria-activedescendant', p.items.length ? `kui-p${p.i}` : '');
  R.inert();
}
export function openPal(q = '', focus = true, mode = 'commands') {
  R.closeMenu(false); R.closePop?.();
  const back = A.pal?.back ?? (D.root.contains(document.activeElement) ? document.activeElement : null);
  A.pal = { q, i: 0, mode, back }; D.player.innerHTML = ''; renderPal();
  if (focus) { const inp = D.player.querySelector('input'); inp.focus({ preventScroll: true }); inp.setSelectionRange(q.length, q.length); }
}
export function closePal(refocus) { if (!A.pal) return; const back = A.pal.back; A.pal = null; renderPal(); if (refocus && back?.isConnected) back.focus({ preventScroll: true }); }
export function palMove(d) {
  const p = A.pal; if (!p.items.length) return;
  p.i = (p.i + d + p.items.length) % p.items.length; renderPal();
  const list = D.player.querySelector('.k-pl'), o = list.querySelector(`#kui-p${p.i}`); // scrolls the list only, never the page
  if (o.offsetTop < list.scrollTop) list.scrollTop = o.offsetTop - 28; else if (o.offsetTop + o.offsetHeight > list.scrollTop + list.clientHeight) list.scrollTop = o.offsetTop + o.offsetHeight - list.clientHeight + 4;
}
export function palRun(i) {
  const c = A.pal.items[i]; if (!c) return;
  if (c.label === 'Open Table…') return openPal('', true, 'tables');
  closePal(true);
  if (typeof c.run === 'string') R.note(c.run); else c.run();
}
Object.assign(ACT, { palette: () => openPal(), search: () => openPal('', true, 'tables'), palclose: () => closePal(true), palrun: (el) => palRun(+el.dataset.v) });
