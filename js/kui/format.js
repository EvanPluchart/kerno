// Editor text tools, without DOM (node checks them): Format SQL, Toggle comment, query parameters.
import { parse, split, SqlErr } from './sql.js';

// Tokens with their text as written; comments kept, `gap` when whitespace came before.
const TOK = /(\s+)|(--[^\n]*|\/\*[\s\S]*?(?:\*\/|$))|('(?:[^']|'')*'?|"(?:[^"]|"")*"?)|(\d+\.?\d*(?:e[-+]?\d+)?|\.\d+)|([A-Za-z_][\w$]*)|(::|:[A-Za-z_]\w*|\$\d+|<>|!=|<=|>=|\|\||->>|->|.)/gi;
function tokens(s) {
  const out = []; let gap = false;
  for (const m of s.matchAll(TOK)) {
    if (m[1]) { gap = true; continue; }
    out.push({ s: m[0], k: m[2] ? 'cm' : m[3] ? 'str' : m[4] ? 'num' : m[5] ? 'id' : 'op', l: m[5] ? m[0].toLowerCase() : m[0], gap });
    gap = false;
  }
  return out;
}
// What the text means for the server: every token but whitespace and semicolons, unquoted names folded.
const meaning = (s) => tokens(s).filter((t) => t.s !== ';').map((t) => t.l).join('\u0001');

const KW = new Set(('select from where group by having order limit offset join inner left right full outer cross natural on using and or not null is in like ilike between as '
  + 'distinct union intersect except all case when then else end returning set values into with recursive over partition filter window asc desc nulls first last true false '
  + 'insert update delete exists interval any some create table drop alter add column rename to truncate primary key references default unique constraint index if cascade view '
  + 'materialized explain analyze begin commit rollback cast').split(' '));
const CLAUSE = new Set(['select', 'from', 'where', 'group', 'having', 'order', 'limit', 'offset', 'union', 'intersect', 'except', 'returning', 'values', 'set', 'with', 'insert', 'update', 'delete']);
const JOINS = new Set(['join', 'inner', 'left', 'right', 'full', 'cross', 'natural']);

function formatOne(sql) {
  const T = tokens(sql), lines = [], lv = [{ depth: 0, base: 0 }];
  let line = '', ind = 0, depth = 0, inList = false, prev = null, upd = false;
  const nl = (n) => { if (line.trim()) lines.push(line.trimEnd()); line = ' '.repeat(n); ind = n; };
  T.forEach((t, i) => {
    const L = lv.at(-1), next = T[i + 1], atLevel = depth === L.depth;
    // A keyword written as a function name (left(…), right(…), replace(…)) stays as written.
    const kw = t.k === 'id' && KW.has(t.l) && !(next?.s === '(' && !next.gap && !OPEN.has(t.l)) ? t.l : '';
    if (kw === 'update') upd = true;
    if (t.s === ')' && lv.length > 1 && depth === L.depth) { lv.pop(); depth--; inList = L.inList; nl(L.at); line += ')'; prev = t; return; }
    if (atLevel && i && kw && ((CLAUSE.has(kw) && !(kw === 'set' && !upd) && !(kw === 'from' && prev?.l === 'delete')) || (JOINS.has(kw) && !JOINS.has(prev?.l) && prev?.l !== 'outer'))) { inList = false; nl(L.base); }
    const tight = !line.trim() || TIGHT_BEFORE.has(t.s) || TIGHT_AFTER.has(prev?.s) || prev?.unary || (t.s === '(' && !t.gap && prev?.k === 'id' && !prev.kw);
    line += (tight ? '' : ' ') + (kw ? t.s.toUpperCase() : t.s);
    t.kw = !!kw; t.unary = t.s === '-' && (!prev || (prev.k === 'op' && prev.s !== ')') || prev.kw);
    if (t.k === 'cm' && t.s.startsWith('--')) nl(inList ? L.base + 4 : L.base);
    if (t.s === '(') {
      depth++;
      if (next?.l === 'select' || next?.l === 'with') { lv.push({ depth, base: ind + 4, at: ind, inList }); inList = false; nl(ind + 4); }
    } else if (t.s === ')') depth--;
    if (atLevel && kw === 'select') { inList = true; if (next?.l !== 'distinct') nl(L.base + 4); }
    if (atLevel && kw === 'distinct' && prev?.l === 'select') nl(L.base + 4);
    if (atLevel && t.s === ',' && inList) nl(L.base + 4);
    prev = t;
  });
  nl(0);
  return lines.join('\n');
}
const OPEN = new Set(['exists', 'in', 'values', 'over', 'filter', 'as', 'on', 'any', 'all', 'some', 'not', 'and', 'or', 'using', 'cast', 'from', 'join', 'where', 'select']);
const TIGHT_BEFORE = new Set([',', ')', '.', '::', ']', ';', '->', '->>']), TIGHT_AFTER = new Set(['(', '.', '::', '[', '->', '->>']);
// Format SQL: keywords in capitals, one clause per line, the select list one item per line. It never
// changes the meaning: the statements must parse, and the result must hold the same tokens.
export function formatSql(src) {
  const stmts = split(src);
  if (!stmts.length) return { text: src, msg: 'Nothing to format: the editor is empty.' };
  for (const [i, s] of stmts.entries()) {
    try { parse(bindParams(s.sql, Object.fromEntries(scanParams(s.sql).map((n) => [n, null])))); } catch (e) { if (!(e instanceof SqlErr)) throw e; return { text: src, msg: `Left the SQL as it is: this demo's engine cannot read statement ${i + 1} (${e.message.replace(/\.$/, '')}).` }; }
  }
  const text = `${stmts.map((s) => { const f = formatOne(s.sql); return f + (tokens(s.sql).at(-1)?.s.startsWith('--') ? '\n;' : ';'); }).join('\n\n')}\n`;
  if (meaning(text) !== meaning(src)) return { text: src, msg: 'Left the SQL as it is: formatting it would have changed it (a comment or a quote it could not place).' };
  return { text, msg: text === src ? 'The SQL was already formatted.' : 'Formatted the SQL.' };
}

// Toggle comment on the lines the selection touches: "-- " added, or removed when every line has one.
export function toggleComment(text, s0, s1) {
  const a = text.lastIndexOf('\n', s0 - 1) + 1, e0 = text.indexOf('\n', s1 > s0 && text[s1 - 1] === '\n' ? s1 - 1 : s1), b = e0 < 0 ? text.length : e0;
  const lines = text.slice(a, b).split('\n'), full = lines.filter((l) => l.trim());
  const off = full.length && full.every((l) => /^\s*--/.test(l));
  const at = Math.min(...full.map((l) => l.length - l.trimStart().length), Infinity);
  const out = lines.map((l) => (!l.trim() ? l : off ? l.replace(/^(\s*)-- ?/, '$1') : `${l.slice(0, at)}-- ${l.slice(at)}`)).join('\n');
  return { from: a, to: b, text: out };
}

// Query parameters (:name, $1, ?) outside strings, quoted names, comments and :: casts.
const PARAM = /'(?:[^']|'')*'?|"(?:[^"]|"")*"?|--[^\n]*|\/\*[\s\S]*?(?:\*\/|$)|::|(?<![:\w]):([A-Za-z_]\w*)|\$(\d+)|\?/g;
export function scanParams(sql) {
  const out = []; let q = 0;
  for (const m of sql.matchAll(PARAM)) {
    const name = m[1] ? `:${m[1]}` : m[2] ? `$${m[2]}` : m[0] === '?' ? `?${++q}` : null;
    if (name && !out.includes(name)) out.push(name);
  }
  return out;
}
// The app's rule: a number or true/false is written as it is; anything else becomes a string; null is NULL.
export const paramLit = (v) => (v === null ? 'NULL' : /^-?\d+(\.\d+)?$/.test(v.trim()) || /^(true|false)$/i.test(v.trim()) ? v.trim() : `'${v.replace(/'/g, "''")}'`);
export function bindParams(sql, vals) {
  let q = 0;
  return sql.replace(PARAM, (x, n, d) => { const name = n ? `:${n}` : d ? `$${d}` : x === '?' ? `?${++q}` : null; return name && name in vals ? paramLit(vals[name]) : x; });
}

export function selfCheck() {
  const eq = (got, want, what) => { if (got !== want) throw new Error(`kui format check: ${what}:\n${got}\n---expected---\n${want}`); };
  eq(formatSql("select o.id, c.full_name, count(*) from shop.orders o join shop.customers c on c.id = o.customer_id where o.status = 'paid and shipped' group by 1, 2 order by 3 desc limit 5").text,
    "SELECT\n    o.id,\n    c.full_name,\n    count(*)\nFROM shop.orders o\nJOIN shop.customers c ON c.id = o.customer_id\nWHERE o.status = 'paid and shipped'\nGROUP BY 1, 2\nORDER BY 3 DESC\nLIMIT 5;\n", 'select with join');
  eq(formatSql('select id from shop.customers c where exists (select 1 from shop.orders o where o.customer_id = c.id) -- vip\n').text,
    'SELECT\n    id\nFROM shop.customers c\nWHERE EXISTS (\n    SELECT\n        1\n    FROM shop.orders o\n    WHERE o.customer_id = c.id\n) -- vip\n;\n', 'subquery and a trailing comment');
  eq(formatSql('select left(name, 3), -1, a::text from shop.products').text, 'SELECT\n    left(name, 3),\n    -1,\n    a::text\nFROM shop.products;\n', 'functions named as keywords, unary minus, casts');
  eq(formatSql('select from where').text, 'select from where', 'unreadable SQL is left as it is');
  eq(formatSql('select * from shop.orders where status = :a and total > $1 and id::text <> ?').text, 'SELECT\n    *\nFROM shop.orders\nWHERE status = :a AND total > $1 AND id::text <> ?;\n', 'parameters stay whole');
  eq(formatSql("update shop.products set stock = 1 where id = 3; delete from shop.orders where id = 1").text, 'UPDATE shop.products\nSET stock = 1\nWHERE id = 3;\n\nDELETE FROM shop.orders\nWHERE id = 1;\n', 'writes');
  const tc = toggleComment('select 1\nfrom x', 0, 10); eq(tc.text, '-- select 1\n-- from x', 'comment two lines');
  eq(toggleComment('  -- a\n  -- b', 0, 13).text, '  a\n  b', 'uncomment');
  eq(scanParams("select * from t where a = :status and b > $1 and c::text = '?' and d = ? -- :no").join(','), ':status,$1,?1', 'parameters found');
  eq(bindParams('select :a, :a, $1, ?', { ':a': "O'Hara", $1: '10', '?1': null }), "select 'O''Hara', 'O''Hara', 10, NULL", 'parameters bound');
  return 'kui format check ok';
}
