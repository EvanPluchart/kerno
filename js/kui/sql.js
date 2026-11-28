// The demo window's SQL engine: a small PostgreSQL-flavoured interpreter over the sample database
// of data.js, in memory. No DOM here (node runs selfCheck()). What it does not support it says,
// in one line; it never pretends.
//   parse(sql) -> statement AST          split(script) -> [{ sql, start, end }]
//   classify(ast) -> { kind, writes, destructive }
//   execute(ast, ctx) -> result, where ctx = { db, path: ['shop', 'public'] } and db is one database
//     of data.js (it is changed in place; a statement that fails leaves it as it was).
// Results: { cols, rows, plan } for a SELECT; { tag, affected, cols?, rows? } for a write;
// { plan, explain } for EXPLAIN; { tx } for BEGIN / COMMIT / ROLLBACK. Each may carry `notices`.
import { pristine, SERVER_VERSION } from './data.js';

export class SqlErr extends Error {
  constructor(msg, code = null, extra = {}) { super(msg); Object.assign(this, { code, pos: null, hint: null, detail: null }, extra); }
}
const nope = (what, pos = null) => new SqlErr(`This demo's engine does not support ${what}.`, null, { pos });

// ---------------------------------------------------------------- Values.
export const NUM = new Set(['int2', 'int4', 'int8', 'numeric', 'float4', 'float8']);
const INT = new Set(['int2', 'int4', 'int8']);
export const fmt = (v, t) => {
  if (v === null || v === undefined) return 'NULL';
  if (typeof v === 'number' && t === 'numeric') return Number.isInteger(Math.round(v * 100 * 1e6) / 1e6) ? v.toFixed(2) : String(+v.toFixed(10));
  return String(v);
};
export const lit = (v, t) => (v === null ? 'NULL' : typeof v === 'number' || typeof v === 'boolean' ? fmt(v, t) : `'${String(v).replace(/'/g, "''")}'`);
const isNumStr = (s) => typeof s === 'string' && /^\s*[-+]?(\d+\.?\d*|\.\d+)(e[-+]?\d+)?\s*$/i.test(s);
const toBool = (s) => { const x = String(s).trim().toLowerCase(); return ['t', 'true', 'yes', 'y', 'on', '1'].includes(x) ? true : ['f', 'false', 'no', 'n', 'off', '0'].includes(x) ? false : undefined; };
export function cmp(a, b) {
  if (typeof a === 'number' && isNumStr(b)) b = +b;
  if (typeof b === 'number' && isNumStr(a)) a = +a;
  if (typeof a === 'boolean' && typeof b === 'string' && toBool(b) !== undefined) b = toBool(b);
  if (typeof b === 'boolean' && typeof a === 'string' && toBool(a) !== undefined) a = toBool(a);
  if (typeof a === 'number' && typeof b === 'number') return a - b;
  if (typeof a === 'boolean' && typeof b === 'boolean') return a - b;
  a = String(a); b = String(b); return a < b ? -1 : a > b ? 1 : 0;
}
const key = (v) => (typeof v === 'number' ? `n${v}` : JSON.stringify(v)); // grouping and DISTINCT keys
const pad2 = (n) => String(n).padStart(2, '0');
const nowStamp = () => { const d = new Date(); return `${d.getUTCFullYear()}-${pad2(d.getUTCMonth() + 1)}-${pad2(d.getUTCDate())} ${pad2(d.getUTCHours())}:${pad2(d.getUTCMinutes())}:${pad2(d.getUTCSeconds())}+00`; };

// ---------------------------------------------------------------- Lexer.
const RESERVED = new Set(('select from where group having order limit offset join inner left right full outer cross natural on using and or not null is in like ilike between as '
  + 'distinct union intersect except case when then else end returning set values into with window over asc desc nulls true false all primary references default check '
  + 'unique constraint create table drop alter by fetch for lateral').split(' '));
const UNSUP = { window: 'WINDOW', recursive: 'WITH RECURSIVE',
  lateral: 'LATERAL', merge: 'MERGE', copy: 'COPY', grant: 'GRANT', revoke: 'REVOKE', do: 'DO blocks', call: 'CALL', using: 'USING', right: 'RIGHT JOIN', full: 'FULL JOIN',
  natural: 'NATURAL JOIN', fetch: 'FETCH', for: 'FOR UPDATE / FOR SHARE', savepoint: 'SAVEPOINT', set: 'SET', values: 'VALUES lists outside INSERT',
  prepare: 'PREPARE', execute: 'EXECUTE', listen: 'LISTEN', notify: 'NOTIFY', reindex: 'REINDEX', cluster: 'CLUSTER', import: 'IMPORT', security: 'row security', policy: 'policies' };

function lex(s) {
  const out = [], re = /\s+|--[^\n]*|\/\*[\s\S]*?(?:\*\/|$)|'((?:[^']|'')*)'|"((?:[^"]|"")*)"|(\d+\.?\d*(?:e[-+]?\d+)?|\.\d+)|([A-Za-z_][\w$]*)|(::|<>|!=|<=|>=|\|\||->>|->|[(),.*=<>;+\-/%[\]])|(.)/giy;
  for (let m; (m = re.exec(s));) {
    const p = m.index;
    if (m[1] !== undefined) out.push({ k: 'str', v: m[1].replace(/''/g, "'"), p, raw: m[0] });
    else if (m[2] !== undefined) out.push({ k: 'qid', v: m[2].replace(/""/g, '"'), p, raw: m[0] });
    else if (m[3]) out.push({ k: 'num', v: +m[3], p, raw: m[3] });
    else if (m[4]) out.push({ k: 'id', v: m[4].toLowerCase(), p, raw: m[4] });
    else if (m[5]) out.push({ k: 'op', v: m[5], p, raw: m[5] });
    else if (m[6]) {
      if (m[6] === "'") throw new SqlErr(`unterminated quoted string at or near "${s.slice(p, p + 20)}"`, '42601', { pos: p });
      throw (m[6] === '$' || m[6] === '?' || m[6] === ':' ? nope('query parameters ($1, ? or :name)', p) : new SqlErr(`syntax error at or near "${m[6]}"`, '42601', { pos: p }));
    }
  }
  out.push({ k: 'eof', v: '', p: s.length, raw: '' });
  return out;
}

// ---------------------------------------------------------------- Parser.
const CMP = new Set(['=', '<>', '!=', '<', '<=', '>', '>=']);
const AGG = new Set(['count', 'sum', 'avg', 'min', 'max', 'string_agg', 'bool_and', 'bool_or']);
class Parser {
  constructor(sql) { this.s = sql; this.t = lex(sql); this.i = 0; }
  get cur() { return this.t[this.i]; }
  is(v, o = 0) { const t = this.t[this.i + o]; return t?.k === 'id' && t.v === v; }
  isSel() { return this.is('select') || this.is('with'); }
  isOp(v, o = 0) { const t = this.t[this.i + o]; return t?.k === 'op' && t.v === v; }
  eat(v) { return this.is(v) ? !!++this.i : false; }
  eatOp(v) { return this.isOp(v) ? !!++this.i : false; }
  need(v) { if (!this.eat(v)) this.fail(); }
  needOp(v) { if (!this.eatOp(v)) this.fail(); }
  fail(t = this.cur) {
    if (t.k === 'eof') throw new SqlErr('syntax error at end of input', '42601', { pos: t.p });
    if (t.k === 'id' && UNSUP[t.v]) throw nope(UNSUP[t.v], t.p);
    throw new SqlErr(`This demo's engine cannot read this statement at “${t.raw}”: a syntax error, or something it does not support.`, null, { pos: t.p });
  }
  free(o = 0) { const t = this.t[this.i + o]; return t.k === 'qid' || (t.k === 'id' && !RESERVED.has(t.v)); }
  ident() { if (!this.free()) this.fail(); return this.t[this.i++].v; }
  qname() { const p = this.cur.p, a = this.ident(); return this.eatOp('.') ? { schema: a, name: this.ident(), p } : { schema: null, name: a, p }; }
  num() { if (this.cur.k !== 'num') this.fail(); return this.t[this.i++].v; }
  end() { this.eatOp(';'); if (this.cur.k !== 'eof') this.fail(); }

  statement() {
    const t = this.cur, w = t.k === 'id' ? t.v : '';
    const st = ({
      select: () => this.select(), with: () => this.select(), insert: () => this.insert(), update: () => this.update(), delete: () => this.delete(),
      truncate: () => this.truncate(), drop: () => this.drop(), alter: () => this.alter(), create: () => this.create(), comment: () => this.comment(),
      explain: () => this.explain(), show: () => { this.i++; return { type: 'show', what: this.ident() }; },
      begin: () => { this.i++; this.eat('transaction') || this.eat('work'); return { type: 'tx', tx: 'begin' }; },
      start: () => { this.i++; this.need('transaction'); return { type: 'tx', tx: 'begin' }; },
      commit: () => { this.i++; this.eat('transaction') || this.eat('work'); return { type: 'tx', tx: 'commit' }; },
      end: () => { this.i++; this.eat('transaction') || this.eat('work'); return { type: 'tx', tx: 'commit' }; },
      rollback: () => { this.i++; if (this.is('to')) this.fail(this.t[this.i]); this.eat('transaction') || this.eat('work'); return { type: 'tx', tx: 'rollback' }; },
      abort: () => { this.i++; return { type: 'tx', tx: 'rollback' }; },
      analyze: () => { this.i++; return { type: 'maint', what: 'ANALYZE', rel: this.cur.k === 'eof' || this.isOp(';') ? null : this.qname() }; },
      vacuum: () => { this.i++; this.eat('full'); const an = this.eat('analyze'); return { type: 'maint', what: an ? 'VACUUM ANALYZE' : 'VACUUM', rel: this.cur.k === 'eof' || this.isOp(';') ? null : this.qname() }; },
      refresh: () => { this.i++; this.need('materialized'); this.need('view'); return { type: 'refresh', rel: this.qname() }; },
    }[w] ?? (() => this.fail()))();
    this.end();
    st.src = this.s;
    return st;
  }

  // ---- SELECT: [WITH …] core [UNION | INTERSECT | EXCEPT [ALL] core]… [ORDER BY] [LIMIT] [OFFSET]
  select() {
    let ctes = null;
    if (this.eat('with')) {
      ctes = [];
      do {
        const name = this.ident(), cols = this.isOp('(') ? this.idents() : null;
        this.need('as'); this.eat('materialized');
        this.needOp('('); if (!this.isSel()) throw nope(`WITH ${name} AS (${this.cur.raw.toUpperCase()} …): only SELECT`, this.cur.p);
        ctes.push({ name, cols, sub: this.select() }); this.needOp(')');
      } while (this.eatOp(','));
      if (!this.is('select')) throw nope(`WITH … ${this.cur.raw.toUpperCase()}: only WITH … SELECT`, this.cur.p);
    }
    const q = this.core();
    q.with = ctes; q.sets = [];
    // ponytail: set operations run left to right; PostgreSQL binds INTERSECT tighter than UNION and EXCEPT.
    while (this.is('union') || this.is('intersect') || this.is('except')) {
      const op = this.t[this.i++].v, all = this.eat('all'); if (!all) this.eat('distinct');
      let r; if (this.eatOp('(')) { r = this.select(); this.needOp(')'); } else r = this.core();
      q.sets.push({ op, all, q: r });
    }
    if (this.eat('order')) {
      this.need('by');
      do {
        const e = this.expr(), desc = this.eat('desc'); if (!desc) this.eat('asc');
        let nulls = null; if (this.eat('nulls')) nulls = this.eat('first') ? 'first' : (this.need('last'), 'last');
        q.order.push({ e, desc, nulls });
      } while (this.eatOp(','));
    }
    for (let k = 0; k < 2; k++) {
      if (this.eat('limit')) q.limit = this.eat('all') ? null : this.num();
      if (this.eat('offset')) { q.offset = this.num(); this.eat('rows') || this.eat('row'); }
    }
    return q;
  }
  core() {
    this.need('select');
    const q = { type: 'select', distinct: false, items: [], from: [], where: null, group: [], having: null, order: [], limit: null, offset: 0 };
    if (this.eat('distinct')) { if (this.is('on')) throw nope('DISTINCT ON', this.cur.p); q.distinct = true; } else this.eat('all');
    if (!this.is('from') && this.cur.k !== 'eof' && !this.isOp(';') && !this.isOp(')')) {
      do {
        const e = this.expr();
        if (e.t === 'star') { q.items.push({ star: true, q: e.q }); continue; }
        let as = null;
        if (this.eat('as')) as = this.cur.k === 'str' ? this.t[this.i++].v : this.ident(); else if (this.free()) as = this.ident();
        q.items.push({ e, as });
      } while (this.eatOp(','));
    }
    if (this.eat('from')) q.from = this.fromList();
    if (this.eat('where')) q.where = this.expr();
    if (this.eat('group')) { this.need('by'); do q.group.push(this.expr()); while (this.eatOp(',')); }
    if (this.eat('having')) q.having = this.expr();
    if (this.is('window')) this.fail();
    return q;
  }
  fromItem() {
    let f;
    if (this.eatOp('(')) { if (!this.isSel()) this.fail(); f = { sub: this.select() }; this.needOp(')'); }
    else f = { name: this.qname() };
    if (this.isOp('(')) throw nope('functions in FROM', this.cur.p);
    if (this.eat('as')) f.alias = this.ident(); else if (this.free()) f.alias = this.ident();
    return f;
  }
  fromList() {
    const out = [this.fromItem()];
    for (;;) {
      let join;
      if (this.eatOp(',')) { out.push({ ...this.fromItem(), join: 'cross' }); continue; }
      if (this.eat('join')) join = 'inner';
      else if (this.is('inner') && this.is('join', 1)) { this.i += 2; join = 'inner'; }
      else if (this.is('left')) { this.i++; this.eat('outer'); this.need('join'); join = 'left'; }
      else if (this.is('cross')) { this.i++; this.need('join'); join = 'cross'; }
      else break;
      const f = { ...this.fromItem(), join };
      if (join !== 'cross') { this.need('on'); f.on = this.expr(); }
      out.push(f);
    }
    return out;
  }

  // ---- Expressions, loosest to tightest.
  expr() { let a = this.and(); while (this.eat('or')) a = { t: 'or', a, b: this.and() }; return a; }
  and() { let a = this.not(); while (this.eat('and')) a = { t: 'and', a, b: this.not() }; return a; }
  not() { return this.eat('not') ? { t: 'not', a: this.not() } : this.cmp(); }
  cmp() {
    const a = this.concat();
    if (this.eat('is')) {
      const not = this.eat('not');
      if (this.eat('null')) return { t: 'isnull', a, not };
      if (this.eat('true') || this.eat('false')) return { t: 'isbool', a, v: this.t[this.i - 1].v === 'true', not };
      if (this.eat('distinct')) { this.need('from'); return { t: 'distinct', a, b: this.concat(), not }; }
      this.fail();
    }
    const not = this.is('not') && (this.is('in', 1) || this.is('like', 1) || this.is('ilike', 1) || this.is('between', 1)) ? !!++this.i : false;
    if (this.eat('in')) {
      this.needOp('(');
      if (this.isSel()) { const sub = this.select(); this.needOp(')'); return { t: 'insub', a, sub, not }; }
      const list = []; do list.push(this.expr()); while (this.eatOp(','));
      this.needOp(')'); return { t: 'in', a, list, not };
    }
    if (this.eat('between')) { const lo = this.concat(); this.need('and'); return { t: 'between', a, lo, hi: this.concat(), not }; }
    if (this.is('like') || this.is('ilike')) { const ci = this.t[this.i++].v === 'ilike'; return { t: 'like', a, b: this.concat(), ci, not }; }
    const t = this.cur;
    if (t.k === 'op' && CMP.has(t.v)) {
      this.i++;
      if (this.is('any') || this.is('all') || this.is('some')) throw nope('ANY / ALL', this.cur.p);
      return { t: 'cmp', op: t.v === '!=' ? '<>' : t.v, a, b: this.concat() };
    }
    return a;
  }
  concat() { let a = this.add(); while (this.eatOp('||')) a = { t: 'cat', a, b: this.add() }; return a; }
  add() { let a = this.mul(); while (this.isOp('+') || this.isOp('-')) { const op = this.t[this.i++].v; a = { t: 'ar', op, a, b: this.mul() }; } return a; }
  mul() { let a = this.unary(); while (this.isOp('*') || this.isOp('/') || this.isOp('%')) { const op = this.t[this.i++].v; a = { t: 'ar', op, a, b: this.unary() }; } return a; }
  unary() { if (this.eatOp('-')) return { t: 'neg', a: this.unary() }; if (this.eatOp('+')) return this.unary(); return this.postfix(); }
  postfix() {
    let a = this.primary();
    for (;;) {
      if (this.eatOp('::')) a = { t: 'cast', a, ty: this.typeName() };
      else if (this.isOp('->') || this.isOp('->>')) { const text = this.t[this.i++].v === '->>'; a = { t: 'json', a, k: this.primary(), text }; }
      else if (this.isOp('[')) throw nope('array subscripts', this.cur.p);
      else return a;
    }
  }
  primary() {
    const t = this.cur, p = t.p;
    if (t.k === 'num') { this.i++; return { t: 'lit', v: t.v, ty: Number.isInteger(t.v) && !t.raw.includes('.') ? 'int4' : 'numeric' }; }
    if (t.k === 'str') { this.i++; return { t: 'lit', v: t.v, ty: 'unknown' }; }
    if (this.eatOp('(')) {
      if (this.isSel()) { const sub = this.select(); this.needOp(')'); return { t: 'sub', sub, p }; }
      const e = this.expr(); this.needOp(')'); return e;
    }
    if (this.eatOp('*')) return { t: 'star', q: null };
    if (t.k === 'id') {
      if (t.v === 'exists' && this.isOp('(', 1)) { this.i += 2; if (!this.isSel()) this.fail(); const sub = this.select(); this.needOp(')'); return { t: 'exists', sub, p }; }
      if (t.v === 'extract' && this.isOp('(', 1)) {
        this.i += 2; const f = this.cur.k === 'str' ? this.t[this.i++].v : this.ident(); this.need('from');
        const a = this.expr(); this.needOp(')'); return { t: 'fn', name: 'extract', args: [{ t: 'lit', v: f, ty: 'unknown' }, a], p };
      }
      if (this.eat('null')) return { t: 'lit', v: null, ty: 'unknown' };
      if (this.eat('true') || this.eat('false')) return { t: 'lit', v: t.v === 'true', ty: 'bool' };
      if (this.eat('case')) return this.caseExpr();
      if (this.eat('cast')) { this.needOp('('); const a = this.expr(); this.need('as'); const ty = this.typeName(); this.needOp(')'); return { t: 'cast', a, ty }; }
      if (['current_date', 'current_timestamp', 'localtimestamp'].includes(t.v) && !this.isOp('(', 1)) { this.i++; return { t: 'fn', name: t.v === 'current_date' ? 'current_date' : 'now', args: [], p }; }
      if (['date', 'timestamp', 'timestamptz', 'interval'].includes(t.v) && this.t[this.i + 1].k === 'str') { this.i++; return { t: 'cast', a: this.primary(), ty: typeOf(t.v) }; }
      if (t.v === 'default') { this.i++; return { t: 'default' }; }
    }
    if (t.k !== 'qid' && !(t.k === 'id' && (!RESERVED.has(t.v) || ['left', 'right'].includes(t.v) && this.isOp('(', 1)))) this.fail();
    const parts = [this.t[this.i++].v];
    while (this.eatOp('.')) { if (this.eatOp('*')) return { t: 'star', q: parts.join('.') }; parts.push(this.ident()); }
    if (this.eatOp('(')) {
      const f = { t: 'fn', name: parts.join('.'), args: [], star: false, distinct: false, p };
      if (this.eatOp('*')) f.star = true;
      else if (!this.isOp(')')) { f.distinct = this.eat('distinct'); do f.args.push(this.expr()); while (this.eatOp(',')); }
      if (this.is('order')) throw nope('ORDER BY inside an aggregate', this.cur.p);
      this.needOp(')');
      if (this.eat('filter')) { this.needOp('('); this.need('where'); f.filter = this.expr(); this.needOp(')'); }
      if (this.eat('over')) {
        if (!this.eatOp('(')) throw nope('named windows', this.cur.p);
        f.over = { part: [], order: [] };
        if (this.eat('partition')) { this.need('by'); do f.over.part.push(this.expr()); while (this.eatOp(',')); }
        if (this.eat('order')) { this.need('by'); do { const e = this.expr(), desc = this.eat('desc'); if (!desc) this.eat('asc'); let nulls = null; if (this.eat('nulls')) nulls = this.eat('first') ? 'first' : (this.need('last'), 'last'); f.over.order.push({ e, desc, nulls }); } while (this.eatOp(',')); }
        if (this.is('rows') || this.is('range') || this.is('groups')) throw nope('window frames (ROWS / RANGE)', this.cur.p);
        this.needOp(')');
      }
      return f;
    }
    return { t: 'col', q: parts.length > 1 ? parts.slice(0, -1).join('.') : null, c: parts.at(-1), p };
  }
  caseExpr() {
    const base = this.is('when') ? null : this.expr(), whens = [];
    while (this.eat('when')) { const c = this.expr(); this.need('then'); whens.push([base ? { t: 'cmp', op: '=', a: base, b: c } : c, this.expr()]); }
    if (!whens.length) this.fail();
    const els = this.eat('else') ? this.expr() : { t: 'lit', v: null, ty: 'unknown' };
    this.need('end'); return { t: 'case', whens, els };
  }
  // A type name as written: words, then (n[,m]), then [].
  typeName() {
    const p = this.cur.p; let w = this.ident();
    if (this.eatOp('.')) w += '.' + this.ident();
    const more = { double: ['precision'], character: ['varying'], timestamp: ['with', 'without'], time: ['with', 'without'] }[w];
    if (more && more.some((x) => this.is(x))) {
      const x = this.t[this.i++].v; w += ' ' + x;
      if (x === 'with' || x === 'without') { this.need('time'); this.need('zone'); w += ' time zone'; }
    }
    if (this.eatOp('(')) { const a = [this.num()]; while (this.eatOp(',')) a.push(this.num()); this.needOp(')'); w += `(${a.join(',')})`; }
    if (this.eatOp('[')) { this.needOp(']'); w += '[]'; }
    return typeOf(w, p);
  }

  // ---- Writes.
  returning() {
    if (!this.eat('returning')) return null;
    const items = [];
    do { const e = this.expr(); if (e.t === 'star') { items.push({ star: true }); continue; } let as = null; if (this.eat('as')) as = this.ident(); else if (this.free()) as = this.ident(); items.push({ e, as }); } while (this.eatOp(','));
    return items;
  }
  insert() {
    this.need('insert'); this.need('into');
    const st = { type: 'insert', rel: this.qname(), cols: null, rows: null, sub: null };
    if (this.eat('as')) this.ident();
    if (this.isOp('(') && !this.is('select', 1)) { this.i++; st.cols = []; do st.cols.push({ n: this.ident(), p: this.t[this.i - 1].p }); while (this.eatOp(',')); this.needOp(')'); }
    if (this.eat('default')) { this.need('values'); st.rows = [[]]; st.defaults = true; }
    else if (this.eat('values')) { st.rows = []; do { this.needOp('('); const r = []; do r.push(this.expr()); while (this.eatOp(',')); this.needOp(')'); st.rows.push(r); } while (this.eatOp(',')); }
    else if (this.isSel()) st.sub = this.select();
    else this.fail();
    if (this.is('on')) throw nope('ON CONFLICT', this.cur.p);
    st.ret = this.returning();
    return st;
  }
  alias() { this.eat('as'); return this.free() && !this.is('set') ? this.ident() : null; }
  update() {
    this.need('update'); this.eat('only');
    const st = { type: 'update', rel: this.qname(), alias: null, sets: [], where: null };
    if (this.eat('as')) st.alias = this.ident(); else if (this.free() && !this.is('set')) st.alias = this.ident();
    this.need('set');
    do {
      if (this.isOp('(')) throw nope('SET (a, b) = (...)', this.cur.p);
      const p = this.cur.p, n = this.ident(); if (this.eatOp('.')) throw nope('qualified column names in SET', p);
      this.needOp('='); st.sets.push({ n, p, e: this.expr() });
    } while (this.eatOp(','));
    if (this.is('from')) throw nope('UPDATE ... FROM', this.cur.p);
    if (this.eat('where')) st.where = this.expr();
    st.ret = this.returning();
    return st;
  }
  delete() {
    this.need('delete'); this.need('from'); this.eat('only');
    const st = { type: 'delete', rel: this.qname(), alias: null, where: null };
    if (this.eat('as')) st.alias = this.ident(); else if (this.free()) st.alias = this.ident();
    if (this.eat('where')) st.where = this.expr();
    st.ret = this.returning();
    return st;
  }
  truncate() {
    this.need('truncate'); this.eat('table'); this.eat('only');
    const st = { type: 'truncate', rels: [], restart: false, cascade: false };
    do st.rels.push(this.qname()); while (this.eatOp(','));
    if (this.eat('restart')) { this.need('identity'); st.restart = true; } else if (this.eat('continue')) this.need('identity');
    st.cascade = this.eat('cascade'); if (!st.cascade) this.eat('restrict');
    return st;
  }
  drop() {
    this.need('drop');
    let kind;
    if (this.eat('table')) kind = 'table'; else if (this.eat('view')) kind = 'view';
    else if (this.eat('materialized')) { this.need('view'); kind = 'matview'; }
    else if (this.eat('index')) kind = 'index';
    else throw nope(`DROP ${this.cur.raw.toUpperCase()}`, this.cur.p);
    const st = { type: 'drop', kind, ifExists: false, rels: [], cascade: false };
    if (this.eat('if')) { this.need('exists'); st.ifExists = true; }
    do st.rels.push(this.qname()); while (this.eatOp(','));
    st.cascade = this.eat('cascade'); if (!st.cascade) this.eat('restrict');
    return st;
  }
  // A column definition: name type [constraints]. The default is kept as its SQL text.
  colDef() {
    const p = this.cur.p, n = this.ident(), ty = this.typeName(), c = { n, t: ty.t, d: ty.d, pk: false, nn: false, auto: !!ty.serial, def: null, cm: '', p };
    for (;;) {
      if (this.eat('primary')) { this.need('key'); c.pk = c.nn = true; }
      else if (this.eat('not')) { this.need('null'); c.nn = true; }
      else if (this.eat('null')) c.nn = false;
      else if (this.eat('default')) { const s = this.cur.p; this.postfix(); c.def = this.s.slice(s, this.cur.p).trim(); }
      else if (this.eat('unique')) c.unique = true;
      else if (this.eat('generated')) { this.eat('by') ? this.need('default') : this.need('always'); this.need('as'); this.need('identity'); c.auto = true; c.nn = true; }
      else if (this.eat('references')) { const ref = this.qname(); let rc = null; if (this.eatOp('(')) { rc = this.ident(); this.needOp(')'); } c.fk = { ref, refcol: rc }; }
      else if (this.is('check') || this.is('constraint') || this.is('collate')) throw nope(`${this.cur.raw.toUpperCase()} in a column definition`, this.cur.p);
      else return c;
    }
  }
  idents() { this.needOp('('); const a = []; do a.push(this.ident()); while (this.eatOp(',')); this.needOp(')'); return a; }
  alter() {
    this.need('alter'); this.need('table');
    const st = { type: 'alter', ifExists: false, rel: null, act: null };
    if (this.eat('if')) { this.need('exists'); st.ifExists = true; }
    this.eat('only'); st.rel = this.qname();
    const a = (x) => (st.act = x, st);
    if (this.eat('add')) {
      if (this.eat('primary')) { this.need('key'); return a({ op: 'addpk', cols: this.idents() }); }
      if (this.is('constraint') || this.is('unique') || this.is('foreign') || this.is('check')) {
        const name = this.eat('constraint') ? this.ident() : null;
        if (this.eat('unique')) return a({ op: 'addunique', name, cols: this.idents() });
        if (!this.eat('foreign')) throw nope('CHECK constraints in ALTER TABLE', this.cur.p);
        this.need('key'); const cols = this.idents(); if (cols.length > 1) throw nope('foreign keys on several columns');
        this.need('references'); const ref = this.qname(), rc = this.isOp('(') ? this.idents() : null;
        if (this.eat('on')) { if (this.eat('delete') || this.eat('update')) { if (!(this.eat('no') && this.eat('action'))) throw nope('ON DELETE / ON UPDATE actions other than NO ACTION', this.cur.p); } else this.fail(); }
        return a({ op: 'addfk', name, col: cols[0], ref, refcol: rc?.[0] ?? null });
      }
      this.eat('column'); let ine = false; if (this.eat('if')) { this.need('not'); this.need('exists'); ine = true; }
      return a({ op: 'addcol', col: this.colDef(), ine });
    }
    if (this.eat('drop')) {
      if (this.eat('constraint')) { let ie = false; if (this.eat('if')) { this.need('exists'); ie = true; } return a({ op: 'dropcon', name: this.ident(), ie, cascade: this.eat('cascade') }); }
      this.eat('column'); let ie = false; if (this.eat('if')) { this.need('exists'); ie = true; }
      const n = this.ident(); const cascade = this.eat('cascade'); if (!cascade) this.eat('restrict');
      return a({ op: 'dropcol', n, ie, cascade });
    }
    if (this.eat('rename')) {
      if (this.eat('to')) return a({ op: 'renametable', to: this.ident() });
      if (this.is('constraint')) throw nope('RENAME CONSTRAINT', this.cur.p);
      this.eat('column'); const from = this.ident(); this.need('to'); return a({ op: 'renamecol', from, to: this.ident() });
    }
    if (this.eat('alter')) {
      this.eat('column'); const n = this.ident();
      if (this.eat('type') || (this.eat('set') && this.eat('data') && (this.need('type'), true))) { const ty = this.typeName(); if (this.is('using')) throw nope('ALTER COLUMN ... USING', this.cur.p); return a({ op: 'type', n, ty }); }
      if (this.eat('set')) {
        if (this.eat('not')) { this.need('null'); return a({ op: 'nn', n, on: true }); }
        if (this.eat('default')) { const s = this.cur.p; this.expr(); return a({ op: 'default', n, def: this.s.slice(s, this.cur.p).trim() }); }
        this.fail();
      }
      if (this.eat('drop')) {
        if (this.eat('not')) { this.need('null'); return a({ op: 'nn', n, on: false }); }
        if (this.eat('default')) return a({ op: 'default', n, def: null });
        if (this.eat('identity')) { if (this.eat('if')) this.need('exists'); return a({ op: 'identity', n, on: false }); }
        this.fail();
      }
      if (this.eat('add')) { this.need('generated'); this.eat('by') ? this.need('default') : this.need('always'); this.need('as'); this.need('identity'); return a({ op: 'identity', n, on: true }); }
      this.fail();
    }
    if (this.is('owner') || this.is('set')) throw nope(`ALTER TABLE ... ${this.cur.raw.toUpperCase()}`, this.cur.p);
    this.fail();
  }
  create() {
    this.need('create');
    const replace = this.eat('or') && (this.need('replace'), true);
    if (this.eat('view')) {
      const rel = this.qname(); if (this.isOp('(')) throw nope('column lists in CREATE VIEW', this.cur.p);
      this.need('as'); const s = this.cur.p; const sub = this.select();
      return { type: 'createview', rel, replace, sub, sql: this.s.slice(s, this.cur.p).trim().replace(/;$/, '') };
    }
    if (replace) this.fail();
    if (this.is('temp') || this.is('temporary') || this.is('unlogged')) throw nope(`${this.cur.raw.toUpperCase()} tables`, this.cur.p);
    const unique = this.eat('unique');
    if (this.eat('index')) {
      const st = { type: 'createindex', unique, ine: false, name: null, rel: null, cols: null };
      if (this.eat('if')) { this.need('not'); this.need('exists'); st.ine = true; }
      if (!this.is('on')) st.name = this.ident();
      this.need('on'); this.eat('only'); st.rel = this.qname();
      if (this.eat('using')) { const m = this.ident(); if (m !== 'btree') throw nope(`${m} indexes`, this.t[this.i - 1].p); }
      st.cols = this.idents();
      return st;
    }
    if (unique || !this.eat('table')) throw nope(`CREATE ${this.cur.raw.toUpperCase()}`, this.cur.p);
    const st = { type: 'create', ine: false, rel: null, cols: [], pk: null, uniq: [], fks: [] };
    if (this.eat('if')) { this.need('not'); this.need('exists'); st.ine = true; }
    st.rel = this.qname();
    if (this.eat('as')) throw nope('CREATE TABLE ... AS', this.cur.p);
    this.needOp('(');
    do {
      if (this.eat('constraint')) this.ident();
      if (this.eat('primary')) { this.need('key'); st.pk = this.idents(); }
      else if (this.eat('unique')) st.uniq.push(this.idents());
      else if (this.eat('foreign')) { this.need('key'); const cols = this.idents(); this.need('references'); const ref = this.qname(); const rc = this.isOp('(') ? this.idents() : null; st.fks.push({ col: cols[0], ref, refcol: rc?.[0] ?? null }); if (cols.length > 1) throw nope('foreign keys on several columns'); }
      else if (this.is('check') || this.is('exclude') || this.is('like')) throw nope(`${this.cur.raw.toUpperCase()} in CREATE TABLE`, this.cur.p);
      else st.cols.push(this.colDef());
    } while (this.eatOp(','));
    this.needOp(')');
    if (this.is('partition') || this.is('inherits') || this.is('with')) throw nope(`${this.cur.raw.toUpperCase()} in CREATE TABLE`, this.cur.p);
    return st;
  }
  comment() {
    this.need('comment'); this.need('on');
    const what = this.eat('table') ? 'table' : this.eat('column') ? 'column' : (() => { throw nope(`COMMENT ON ${this.cur.raw.toUpperCase()}`, this.cur.p); })();
    const parts = [this.ident()]; while (this.eatOp('.')) parts.push(this.ident());
    this.need('is'); const text = this.eat('null') ? '' : this.cur.k === 'str' ? this.t[this.i++].v : this.fail();
    if (what === 'table') return { type: 'comment', rel: parts.length > 1 ? { schema: parts[0], name: parts[1] } : { schema: null, name: parts[0] }, text };
    const n = parts.pop();
    return { type: 'comment', rel: parts.length > 1 ? { schema: parts[0], name: parts[1] } : { schema: null, name: parts[0] }, col: n, text };
  }
  explain() {
    this.need('explain');
    let analyze = false;
    if (this.eatOp('(')) { do { const w = this.ident(); if (w === 'analyze' && !this.is('false') && !this.is('off')) analyze = true; if (this.cur.k === 'id' && !this.isOp(',')) this.i++; } while (this.eatOp(',')); this.needOp(')'); }
    else { analyze = this.eat('analyze'); this.eat('verbose'); }
    if (!this.isSel()) throw nope(analyze ? 'EXPLAIN ANALYZE of a statement that changes data (it would run it)' : 'EXPLAIN of a statement other than SELECT', this.cur.p);
    return { type: 'explain', analyze, q: this.select() };
  }
}

// Declared type text -> { t (short), d (declared) }.
function typeOf(w, p = null) {
  const m = /^([a-z_. ]+?)(\((\d+)(?:,(\d+))?\))?(\[\])?$/.exec(w), base = m?.[1] ?? w, arr = m?.[5] ? '[]' : '', n = m?.[3], s = m?.[4];
  const T = {
    int: ['int4', 'integer'], integer: ['int4', 'integer'], int4: ['int4', 'integer'], bigint: ['int8', 'bigint'], int8: ['int8', 'bigint'], smallint: ['int2', 'smallint'], int2: ['int2', 'smallint'],
    serial: ['int4', 'integer', 1], bigserial: ['int8', 'bigint', 1], real: ['float4', 'real'], float4: ['float4', 'real'], 'double precision': ['float8', 'double precision'], float8: ['float8', 'double precision'],
    text: ['text', 'text'], boolean: ['bool', 'boolean'], bool: ['bool', 'boolean'], date: ['date', 'date'], jsonb: ['jsonb', 'jsonb'], json: ['json', 'json'], uuid: ['uuid', 'uuid'],
    timestamptz: ['timestamptz', 'timestamp with time zone'], 'timestamp with time zone': ['timestamptz', 'timestamp with time zone'],
    timestamp: ['timestamp', 'timestamp without time zone'], 'timestamp without time zone': ['timestamp', 'timestamp without time zone'],
    regclass: ['regclass', 'regclass'], interval: ['interval', 'interval'],
  };
  if (base === 'numeric' || base === 'decimal') return { t: 'numeric' + arr, d: `numeric${n ? `(${n}${s ? `,${s}` : ''})` : ''}${arr}`, scale: s ? +s : null };
  if (['varchar', 'character varying'].includes(base)) return { t: 'varchar' + arr, d: `character varying${n ? `(${n})` : ''}${arr}`, len: n ? +n : null };
  if (['char', 'character', 'bpchar'].includes(base)) return { t: 'bpchar' + arr, d: `character(${n || 1})${arr}`, len: +(n || 1) };
  if (T[base]) return { t: T[base][0] + arr, d: T[base][1] + arr, serial: !!T[base][2] };
  if (/^[a-z_]+(\.[a-z_]+)?$/.test(base)) return { t: base.split('.').pop(), d: base, enumName: base }; // an enum, checked when used
  throw nope(`the type ${w}`, p);
}

export function parse(sql) {
  const meta = /^\s*(\\\S*)/.exec(sql);
  if (meta) throw new SqlErr(`“${meta[1]}” is a psql command, not SQL: psql answers it itself, a server does not. Use the tree, or query information_schema.tables and information_schema.columns.`, null);
  return new Parser(sql).statement();
}

// Statements of a script, split on the semicolons outside strings, quoted names and comments.
export function split(src) {
  const out = []; let start = 0, i = 0;
  const push = (end) => { const raw = src.slice(start, end); if (raw.replace(/--[^\n]*|\/\*[\s\S]*?\*\//g, '').trim()) { const lead = raw.length - raw.trimStart().length; out.push({ sql: raw.trim(), start: start + lead, end }); } };
  while (i < src.length) {
    const c = src[i];
    if (c === "'" || c === '"') { const j = src.indexOf(c, i + 1); i = j < 0 ? src.length : j + 1; continue; }
    if (c === '-' && src[i + 1] === '-') { const j = src.indexOf('\n', i); i = j < 0 ? src.length : j; continue; }
    if (c === '/' && src[i + 1] === '*') { const j = src.indexOf('*/', i + 2); i = j < 0 ? src.length : j + 2; continue; }
    if (c === ';') { push(i); start = i + 1; }
    i++;
  }
  push(src.length);
  return out;
}

// What a statement does, for the confirmations (the app's classes: writes, destructive).
export function classify(st) {
  const kind = st.type, writes = !['select', 'explain', 'show', 'tx'].includes(kind);
  const destructive = kind === 'drop' || kind === 'truncate' || (kind === 'alter' && /^drop/.test(st.act?.op ?? ''))
    || ((kind === 'delete' || kind === 'update') && !st.where);
  return { kind, writes, destructive };
}

// ---------------------------------------------------------------- Execution.
const keyOf = (r) => `${r.schema}.${r.name}`;
function findRel(ctx, q, need = true) {
  const keys = q.schema ? [`${q.schema}.${q.name}`] : ctx.path.map((s) => `${s}.${q.name}`);
  for (const k of keys) if (ctx.db.rels[k]) return [k, ctx.db.rels[k]];
  const cat = catalog(ctx, q.schema ?? 'pg_catalog', q.name); // pg_catalog is always on the search path
  if (cat) return [null, cat];
  const sys = ['information_schema', 'pg_catalog'].includes(q.schema);
  if (need) throw new SqlErr(`relation "${q.schema ? `${q.schema}.` : ''}${q.name}" does not exist`, '42P01', { pos: q.p ?? null, hint: sys ? 'This demo builds information_schema.tables, information_schema.columns and pg_catalog.pg_tables from the sample database, and no other catalog.' : null });
  return [null, null];
}
// The catalog views this demo builds from the live database, as read-only relations.
const DATA_TYPE = (c) => (c.d.endsWith('[]') ? 'ARRAY' : /^[a-z_]+\.[a-z_]+$/.test(c.d) ? 'USER-DEFINED' : c.d.replace(/\(.*\)/, ''));
function catalog(ctx, s, n) {
  const view = (cols, rows) => { ctx.notes?.add(`${s}.${n} lists the sample database's own objects here; on a server it lists the system catalogs too.`); return { kind: 'view', virtual: true, schema: s, name: n, cols: cols.map(([x, t]) => ({ n: x, t, d: t })), rows }; };
  const rels = Object.values(ctx.db.rels).sort((a, b) => (keyOf(a) < keyOf(b) ? -1 : 1)), db = ctx.database ?? 'kerno';
  const colsOf = (r) => r.cols ?? runSelect(new Parser(r.sql).select(), ctx).cols;
  if (s === 'information_schema' && n === 'tables') return view([['table_catalog', 'name'], ['table_schema', 'name'], ['table_name', 'name'], ['table_type', 'text']],
    rels.filter((r) => r.kind !== 'matview').map((r) => [db, r.schema, r.name, r.kind === 'table' ? 'BASE TABLE' : 'VIEW']));
  if (s === 'information_schema' && n === 'columns') return view([['table_catalog', 'name'], ['table_schema', 'name'], ['table_name', 'name'], ['column_name', 'name'], ['ordinal_position', 'int4'], ['column_default', 'text'], ['is_nullable', 'text'], ['data_type', 'text'], ['udt_name', 'name']],
    rels.filter((r) => r.kind !== 'matview').flatMap((r) => colsOf(r).map((c, i) => [db, r.schema, r.name, c.n, i + 1, c.def ?? null, c.nn ? 'NO' : 'YES', c.d ? DATA_TYPE(c) : c.t, c.t.endsWith('[]') ? `_${c.t.slice(0, -2)}` : c.t])));
  if (s === 'pg_catalog' && n === 'pg_tables') return view([['schemaname', 'name'], ['tablename', 'name'], ['tableowner', 'name'], ['tablespace', 'name'], ['hasindexes', 'bool'], ['hasrules', 'bool'], ['hastriggers', 'bool'], ['rowsecurity', 'bool']],
    rels.filter((r) => r.kind === 'table').map((r) => [r.schema, r.name, 'kerno', null, r.cols.some((c) => c.pk) || r.idx.length > 0, false, ctx.db.fks.some((f) => f.table === keyOf(r) || f.ref === keyOf(r)), false]));
  return null;
}
const tableOnly = (ctx, q, verb) => {
  const [k, r] = findRel(ctx, q);
  if (r.kind !== 'table') throw new SqlErr(`cannot ${verb} ${r.kind === 'view' ? 'view' : 'materialized view'} "${r.name}"`, '55000', { pos: q.p, detail: r.kind === 'view' ? 'Views containing GROUP BY are not automatically updatable.' : null });
  return [k, r];
};

// Plain text of an expression, for plan details and default column names.
function show(e) {
  switch (e.t) {
    case 'lit': return e.v === null ? 'NULL' : typeof e.v === 'string' ? `'${e.v.replace(/'/g, "''")}'` : String(e.v);
    case 'col': return e.q ? `${e.q}.${e.c}` : e.c;
    case 'star': return e.q ? `${e.q}.*` : '*';
    case 'fn': return `${e.name}(${e.star ? '*' : (e.distinct ? 'DISTINCT ' : '') + e.args.map(show).join(', ')})`;
    case 'and': case 'or': return `(${show(e.a)} ${e.t.toUpperCase()} ${show(e.b)})`;
    case 'not': return `NOT ${show(e.a)}`;
    case 'neg': return `-${show(e.a)}`;
    case 'cmp': case 'ar': return `${show(e.a)} ${e.op} ${show(e.b)}`;
    case 'cat': return `${show(e.a)} || ${show(e.b)}`;
    case 'isnull': return `${show(e.a)} IS ${e.not ? 'NOT ' : ''}NULL`;
    case 'isbool': return `${show(e.a)} IS ${e.not ? 'NOT ' : ''}${e.v}`.toUpperCase();
    case 'distinct': return `${show(e.a)} IS ${e.not ? 'NOT ' : ''}DISTINCT FROM ${show(e.b)}`;
    case 'in': return `${show(e.a)} ${e.not ? 'NOT ' : ''}IN (${e.list.map(show).join(', ')})`;
    case 'insub': return `${show(e.a)} ${e.not ? 'NOT ' : ''}IN (SELECT …)`;
    case 'between': return `${show(e.a)} ${e.not ? 'NOT ' : ''}BETWEEN ${show(e.lo)} AND ${show(e.hi)}`;
    case 'like': return `${show(e.a)} ${e.not ? 'NOT ' : ''}${e.ci ? 'ILIKE' : 'LIKE'} ${show(e.b)}`;
    case 'cast': return `${show(e.a)}::${e.ty.d}`;
    case 'case': return 'CASE … END';
    case 'sub': return '(SELECT …)';
    case 'exists': return 'EXISTS (SELECT …)';
    case 'json': return `${show(e.a)}${e.text ? '->>' : '->'}${show(e.k)}`;
    default: return '?';
  }
}
const hasAgg = (e) => !!e && typeof e === 'object' && (e.t === 'fn' && AGG.has(e.name) && !e.over || Object.entries(e).some(([k, v]) => k !== 'sub' && (Array.isArray(v) ? v.some((x) => Array.isArray(x) ? x.some(hasAgg) : hasAgg(x)) : v && typeof v === 'object' && v.t && hasAgg(v))));

// Resolves a column reference to [source index, column index] in the scope.
function resolve(sc, e) {
  const match = (s) => !e.q || e.q === s.alias || (s.key && e.q === s.key && s.alias === s.name);
  if (e.q && !sc.some(match)) throw new SqlErr(`missing FROM-clause entry for table "${e.q}"`, '42P01', { pos: e.p });
  const hits = [];
  sc.forEach((s, si) => { if (match(s)) s.cols.forEach((c, ci) => { if (c.n === e.c) hits.push([si, ci]); }); });
  if (!hits.length) throw new SqlErr(`column ${e.q ? `${e.q}.${e.c}` : `"${e.c}"`} does not exist`, '42703', { pos: e.p });
  if (hits.length > 1) throw new SqlErr(`column reference "${e.c}" is ambiguous`, '42702', { pos: e.p });
  return hits[0];
}
const resolveOuter = (sc, e) => { try { resolve(sc, e); return true; } catch { return false; } };
const canon = (e, sc) => { try { return e.t === 'col' ? `#${resolve(sc, e).join('.')}` : JSON.stringify(e, (k, v) => (k === 'p' ? undefined : v && v.t === 'col' ? `#${resolve(sc, v).join('.')}` : v)); } catch { return null; } };
// A subquery runs with its outer scope (o = { sc, env, outer, corr }): a reference to an outer column
// marks every level up to it as correlated, and the subquery then runs again for each outer row.
const outerOf = (C, env) => ({ sc: C.sc, env, outer: C.outer, corr: { hit: false } });
function subquery(e, C) {
  const probe = outerOf(C, null), r0 = runSelect(e.sub, C.ctx, probe);
  return { r0, run: probe.corr.hit ? (r) => runSelect(e.sub, C.ctx, outerOf(C, r)) : () => r0 };
}

// Dates, times and intervals. Timestamps are text in PostgreSQL's output form, read as UTC.
// ponytail: offsets other than +00 are read as UTC; the sample data has none.
const toDate = (v) => { const m = /^(\d{4})-(\d{2})-(\d{2})(?:[ T](\d{2}):(\d{2})(?::(\d{2}))?)?/.exec(String(v)); return m ? new Date(Date.UTC(+m[1], m[2] - 1, +m[3], +(m[4] || 0), +(m[5] || 0), +(m[6] || 0))) : null; };
const ofDate = (d, t) => { const s = d.toISOString(); return t === 'date' ? s.slice(0, 10) : `${s.slice(0, 10)} ${s.slice(11, 19)}${t === 'timestamptz' ? '+00' : ''}`; };
const IVU = { year: [12, 0, 0], mon: [1, 0, 0], month: [1, 0, 0], week: [0, 7, 0], day: [0, 1, 0], hour: [0, 0, 36e5], min: [0, 0, 6e4], minute: [0, 0, 6e4], sec: [0, 0, 1e3], second: [0, 0, 1e3] };
function parseIv(v) {
  const iv = { m: 0, d: 0, ms: 0 }, s = String(v).trim().toLowerCase();
  const rest = s.replace(/(-?\d+(?:\.\d+)?)\s*([a-z]+?)s?\b/g, (x, n, u) => { const k = IVU[u]; if (!k) return x; iv.m += n * k[0]; iv.d += n * k[1]; iv.ms += n * k[2]; return ''; })
    .replace(/(-?)(\d+):(\d{2})(?::(\d{2}(?:\.\d+)?))?/, (x, sg, h, mi, se) => { iv.ms += (sg ? -1 : 1) * (h * 36e5 + mi * 6e4 + (se || 0) * 1e3); return ''; });
  if (rest.replace(/ago/, '').trim() || !s) throw new SqlErr(`invalid input syntax for type interval: "${v}"`, '22007');
  if (/ago/.test(rest)) { iv.m = -iv.m; iv.d = -iv.d; iv.ms = -iv.ms; }
  return iv;
}
function fmtIv({ m, d, ms }) {
  const out = [], y = Math.trunc(m / 12), mo = m % 12, pl = (n, w) => `${n} ${w}${Math.abs(n) === 1 ? '' : 's'}`;
  if (y) out.push(pl(y, 'year')); if (mo) out.push(pl(mo, 'mon')); if (d) out.push(pl(d, 'day'));
  if (ms || !out.length) { const a = Math.abs(ms) / 1e3; out.push(`${ms < 0 ? '-' : ''}${pad2(Math.floor(a / 3600))}:${pad2(Math.floor(a / 60) % 60)}:${pad2(Math.floor(a % 60))}`); }
  return out.join(' ');
}
function addIv(v, iv, sign) {
  const d = toDate(v), day = d.getUTCDate();
  if (iv.m) { d.setUTCDate(1); d.setUTCMonth(d.getUTCMonth() + sign * iv.m); d.setUTCDate(Math.min(day, new Date(Date.UTC(d.getUTCFullYear(), d.getUTCMonth() + 1, 0)).getUTCDate())); }
  return new Date(+d + sign * (iv.d * 864e5 + iv.ms));
}
const TS = new Set(['timestamptz', 'timestamp', 'date']);
function dateAr(e, a, b) {
  const ta = a.lit && a.t === 'text' ? 'interval' : a.t, tb = b.lit && b.t === 'text' ? 'interval' : b.t, op = e.op, f = (fn, t) => ({ t, f: (r, g) => { const x = a.f(r, g), y = b.f(r, g); return x === null || y === null ? null : fn(x, y); } });
  if (TS.has(ta) && tb === 'interval' && (op === '+' || op === '-')) return f((x, y) => ofDate(addIv(x, parseIv(y), op === '+' ? 1 : -1), ta === 'date' ? 'timestamp' : ta), ta === 'date' ? 'timestamp' : ta);
  if (ta === 'interval' && TS.has(tb) && op === '+') return f((x, y) => ofDate(addIv(y, parseIv(x), 1), tb === 'date' ? 'timestamp' : tb), tb === 'date' ? 'timestamp' : tb);
  if (ta === 'date' && INT.has(tb) && (op === '+' || op === '-')) return f((x, y) => ofDate(new Date(+toDate(x) + (op === '+' ? 1 : -1) * y * 864e5), 'date'), 'date');
  if (ta === 'date' && tb === 'date' && op === '-') return f((x, y) => Math.round((toDate(x) - toDate(y)) / 864e5), 'int4');
  if (TS.has(ta) && TS.has(tb) && op === '-') return f((x, y) => { const ms = toDate(x) - toDate(y), d = Math.trunc(ms / 864e5); return fmtIv({ m: 0, d, ms: ms - d * 864e5 }); }, 'interval');
  if (ta === 'interval' && tb === 'interval' && (op === '+' || op === '-')) return f((x, y) => { const p = parseIv(x), q = parseIv(y), s = op === '+' ? 1 : -1; return fmtIv({ m: p.m + s * q.m, d: p.d + s * q.d, ms: p.ms + s * q.ms }); }, 'interval');
  throw new SqlErr(`operator does not exist: ${a.t} ${op} ${b.t}`, '42883', { hint: 'No operator matches the given name and argument types. You might need to add explicit type casts.' });
}
const FIELDS = ['microseconds', 'milliseconds', 'second', 'minute', 'hour', 'day', 'week', 'month', 'quarter', 'year', 'decade', 'century', 'millennium'];
function datePart(field, v) {
  const f = String(field).toLowerCase(), d = toDate(v); if (!d) throw new SqlErr(`invalid input syntax for type timestamp: "${v}"`, '22007');
  const y = d.getUTCFullYear(), doy = Math.floor((d - Date.UTC(y, 0, 1)) / 864e5) + 1, dow = d.getUTCDay();
  const thu = new Date(+d + (3 - ((dow + 6) % 7)) * 864e5), week = Math.floor((thu - Date.UTC(thu.getUTCFullYear(), 0, 1)) / 864e5 / 7) + 1;
  const x = { year: y, month: d.getUTCMonth() + 1, day: d.getUTCDate(), hour: d.getUTCHours(), minute: d.getUTCMinutes(), second: d.getUTCSeconds(), quarter: Math.floor(d.getUTCMonth() / 3) + 1,
    dow, isodow: dow || 7, doy, week, epoch: d / 1e3, decade: Math.floor(y / 10), century: Math.ceil(y / 100) }[f];
  if (x === undefined) throw new SqlErr(`unit "${f}" not recognized for type timestamp with time zone`, '22023');
  return x;
}
function dateTrunc(field, v, t) {
  const f = String(field).toLowerCase(), d = toDate(v), i = FIELDS.indexOf(f); if (!d) throw new SqlErr(`invalid input syntax for type timestamp: "${v}"`, '22007');
  if (i < 0) throw new SqlErr(`unit "${f}" not recognized for type timestamp with time zone`, '22023');
  const y = d.getUTCFullYear(), mo = d.getUTCMonth();
  const out = f === 'week' ? new Date(Date.UTC(y, mo, d.getUTCDate() - ((d.getUTCDay() + 6) % 7))) : f === 'quarter' ? new Date(Date.UTC(y, mo - (mo % 3), 1))
    : new Date(Date.UTC(f === 'decade' ? y - (y % 10) : f === 'century' ? y - ((y - 1) % 100) : f === 'millennium' ? y - ((y - 1) % 1000) : y, i >= 7 ? (i >= 9 ? 0 : mo) : mo, i >= 7 ? 1 : d.getUTCDate(), i >= 5 ? 0 : d.getUTCHours(), i >= 4 ? 0 : d.getUTCMinutes(), i >= 3 ? 0 : d.getUTCSeconds()));
  return ofDate(out, t);
}
// jsonb text as PostgreSQL prints it: ", " between items, ": " after keys.
const jtext = (v) => (Array.isArray(v) ? `[${v.map(jtext).join(', ')}]` : v && typeof v === 'object' ? `{${Object.entries(v).map(([k, x]) => `${JSON.stringify(k)}: ${jtext(x)}`).join(', ')}}` : JSON.stringify(v));

const numType = (a, b) => (a === 'numeric' || b === 'numeric' || a === 'float8' || b === 'float8' || a === 'unknown' || b === 'unknown' ? 'numeric' : a === 'int8' || b === 'int8' ? 'int8' : 'int4');
const toNum = (v, t) => {
  if (typeof v === 'number') return v;
  if (isNumStr(v)) return +v;
  throw new SqlErr(`invalid input syntax for type ${t === 'numeric' ? 'numeric' : 'integer'}: "${v}"`, '22P02');
};
const and3 = (a, b) => (a === false || b === false ? false : a === null || b === null ? null : true);
const or3 = (a, b) => (a === true || b === true ? true : a === null || b === null ? null : false);
const likeRe = (pat, ci) => new RegExp('^' + String(pat).replace(/[.+?^${}()|[\]\\*]/g, '\\$&').replace(/%/g, '.*').replace(/_/g, '.') + '$', ci ? 'is' : 's');

// Scalar functions: [result type (or a function of the argument types), arity, implementation].
const SCALAR = {
  lower: ['text', [1], (s) => s.toLowerCase()], upper: ['text', [1], (s) => s.toUpperCase()], length: ['int4', [1], (s) => [...String(s)].length],
  char_length: ['int4', [1], (s) => [...String(s)].length], trim: ['text', [1], (s) => String(s).trim()], btrim: ['text', [1], (s) => String(s).trim()],
  abs: [(t) => t[0], [1], (x) => Math.abs(toNum(x))], ceil: ['numeric', [1], (x) => Math.ceil(toNum(x))], floor: ['numeric', [1], (x) => Math.floor(toNum(x))],
  round: ['numeric', [1, 2], (x, n = 0) => { const f = 10 ** n, v = toNum(x) * f; return (Math.sign(v) * Math.round(Math.abs(v) + 1e-9)) / f; }],
  substr: ['text', [2, 3], (s, a, n) => [...String(s)].slice(Math.max(0, a - 1), n === undefined ? undefined : Math.max(0, a - 1 + n - Math.max(0, 1 - a))).join('')],
  left: ['text', [2], (s, n) => [...String(s)].slice(0, n < 0 ? n : n).join('')], right: ['text', [2], (s, n) => [...String(s)].slice(-n).join('')],
  replace: ['text', [3], (s, a, b) => String(s).split(String(a)).join(String(b))], strpos: ['int4', [2], (s, a) => String(s).indexOf(String(a)) + 1],
  md5: null, // listed so that the message says "not supported" rather than inventing a hash
};
SCALAR.substring = SCALAR.substr;
const DATEFN = { date_trunc: 1, date_part: 1, extract: 1 };
const LAX = { coalesce: 1, nullif: 1, greatest: 1, least: 1, concat: 1, now: 1, current_date: 1, version: 1, current_database: 1, current_schema: 1, current_user: 1 };

// Compiles an expression to { f(env, grp) -> value, t }. C: { sc, ctx, outer, grouped (Set of canonical
// group keys, or null), aggOk, where }.
function compile(e, C, inAgg = false) {
  if (C.grouped && !inAgg && e.t !== 'lit' && C.grouped.has(canon(e, C.sc) ?? '')) return compile(e, { ...C, grouped: null }, true);
  const sub = (x) => compile(x, C, inAgg);
  switch (e.t) {
    case 'lit': return { f: () => e.v, t: e.ty === 'unknown' ? (e.v === null ? 'unknown' : 'text') : e.ty, lit: true };
    case 'default': throw new SqlErr('DEFAULT is not allowed in this context', '42601');
    case 'star': throw new SqlErr(e.q ? `${e.q}.* is not allowed here` : '* is not allowed here', '42601');
    case 'col': {
      let si, ci;
      try { [si, ci] = resolve(C.sc, e); } catch (err) {
        if (err.code === '42702') throw err;
        for (let o = C.outer, up = []; o; o = o.outer) {
          up.push(o);
          if (!resolveOuter(o.sc, e)) continue;
          const [oi, oc] = resolve(o.sc, e); up.forEach((x) => { x.corr.hit = true; });
          return { f: () => o.env?.[oi]?.[oc] ?? null, t: o.sc[oi].cols[oc].t };
        }
        throw err;
      }
      if (C.grouped && !inAgg) throw new SqlErr(`column "${e.q ? `${e.q}.` : ''}${e.c}" must appear in the GROUP BY clause or be used in an aggregate function`, '42803', { pos: e.p });
      return { f: (env) => env[si]?.[ci] ?? null, t: C.sc[si].cols[ci].t, col: [si, ci] };
    }
    case 'and': case 'or': { const a = sub(e.a), b = sub(e.b), op = e.t === 'and' ? and3 : or3; return { f: (r, g) => op(a.f(r, g), b.f(r, g)), t: 'bool' }; }
    case 'not': { const a = sub(e.a); return { f: (r, g) => { const v = a.f(r, g); return v === null ? null : !v; }, t: 'bool' }; }
    case 'neg': { const a = sub(e.a); return { f: (r, g) => { const v = a.f(r, g); return v === null ? null : -toNum(v, a.t); }, t: a.t === 'unknown' ? 'numeric' : a.t }; }
    case 'cmp': {
      const a = sub(e.a), b = sub(e.b);
      return { f: (r, g) => { const x = a.f(r, g), y = b.f(r, g); if (x === null || y === null) return null; const d = cmp(x, y);
        return { '=': d === 0, '<>': d !== 0, '<': d < 0, '<=': d <= 0, '>': d > 0, '>=': d >= 0 }[e.op]; }, t: 'bool' };
    }
    case 'ar': {
      const a = sub(e.a), b = sub(e.b), t = numType(a.t, b.t), ints = INT.has(a.t) && INT.has(b.t);
      if (TS.has(a.t) || TS.has(b.t) || a.t === 'interval' || b.t === 'interval') return dateAr(e, a, b);
      if (['text', 'bool', 'timestamptz', 'timestamp', 'date'].includes(a.t) && !a.lit || ['text', 'bool', 'timestamptz', 'timestamp', 'date'].includes(b.t) && !b.lit)
        throw new SqlErr(`operator does not exist: ${a.t} ${e.op} ${b.t}`, '42883', { hint: 'No operator matches the given name and argument types. You might need to add explicit type casts.' });
      return { t, f: (r, g) => {
        let x = a.f(r, g), y = b.f(r, g); if (x === null || y === null) return null;
        x = toNum(x, t); y = toNum(y, t);
        if ((e.op === '/' || e.op === '%') && y === 0) throw new SqlErr('division by zero', '22012');
        const v = { '+': x + y, '-': x - y, '*': x * y, '/': ints ? Math.trunc(x / y) : x / y, '%': x % y }[e.op];
        return t === 'numeric' ? Math.round(v * 1e10) / 1e10 : v;
      } };
    }
    case 'cat': { const a = sub(e.a), b = sub(e.b); return { f: (r, g) => { const x = a.f(r, g), y = b.f(r, g); return x === null || y === null ? null : fmt(x, a.t) + fmt(y, b.t); }, t: 'text' }; }
    case 'isnull': { const a = sub(e.a); return { f: (r, g) => (a.f(r, g) === null) !== e.not, t: 'bool' }; }
    case 'isbool': { const a = sub(e.a); return { f: (r, g) => (a.f(r, g) === e.v) !== e.not, t: 'bool' }; }
    case 'distinct': { const a = sub(e.a), b = sub(e.b); return { f: (r, g) => { const x = a.f(r, g), y = b.f(r, g); const same = x === null || y === null ? x === y : cmp(x, y) === 0; return same === e.not; }, t: 'bool' }; }
    case 'in': {
      const a = sub(e.a), list = e.list.map(sub);
      return { f: (r, g) => { const x = a.f(r, g); if (x === null) return null; let nul = false;
        for (const l of list) { const y = l.f(r, g); if (y === null) nul = true; else if (cmp(x, y) === 0) return !e.not; }
        return nul ? null : e.not; }, t: 'bool' };
    }
    case 'insub': {
      const a = sub(e.a), q = subquery(e, C);
      if (q.r0.cols.length !== 1) throw new SqlErr('subquery has too many columns', '42601');
      return { f: (r, g) => { const x = a.f(r, g); if (x === null) return null; let nul = false;
        for (const [y] of q.run(r).rows) { if (y === null) nul = true; else if (cmp(x, y) === 0) return !e.not; }
        return nul ? null : e.not; }, t: 'bool' };
    }
    case 'sub': {
      const q = subquery(e, C);
      if (q.r0.cols.length !== 1) throw new SqlErr('subquery must return only one column', '42601', { pos: e.p });
      return { f: (r) => { const rows = q.run(r).rows; if (rows.length > 1) throw new SqlErr('more than one row returned by a subquery used as an expression', '21000'); return rows[0]?.[0] ?? null; }, t: q.r0.cols[0].t };
    }
    case 'exists': { const q = subquery(e, C); return { f: (r) => q.run(r).rows.length > 0, t: 'bool' }; }
    case 'json': {
      const a = sub(e.a), k = sub(e.k);
      if (!['json', 'jsonb', 'unknown', 'text'].includes(a.t) || a.t === 'text' && !a.lit) throw new SqlErr(`operator does not exist: ${a.t} ${e.text ? '->>' : '->'} ${k.t === 'int4' ? 'integer' : 'unknown'}`, '42883', { hint: 'No operator matches the given name and argument types. You might need to add explicit type casts.' });
      return { t: e.text ? 'text' : 'jsonb', f: (r, g) => {
        const x = a.f(r, g), y = k.f(r, g); if (x === null || y === null) return null;
        let o; try { o = JSON.parse(x); } catch { throw new SqlErr(`invalid input syntax for type json`, '22P02', { detail: `The input "${String(x).slice(0, 40)}" is not JSON.` }); }
        const v = Array.isArray(o) ? o[y < 0 ? o.length + y : y] : o && typeof o === 'object' ? o[String(y)] : undefined;
        return v === undefined || (e.text && v === null) ? null : e.text && typeof v !== 'object' ? String(v) : jtext(v);
      } };
    }
    case 'between': { const a = sub(e.a), lo = sub(e.lo), hi = sub(e.hi); return { f: (r, g) => { const x = a.f(r, g), l = lo.f(r, g), h = hi.f(r, g); if (x === null || l === null || h === null) return null; return (cmp(x, l) >= 0 && cmp(x, h) <= 0) !== e.not; }, t: 'bool' }; }
    case 'like': { const a = sub(e.a), b = sub(e.b); return { f: (r, g) => { const x = a.f(r, g), y = b.f(r, g); if (x === null || y === null) return null; return likeRe(y, e.ci).test(String(x)) !== e.not; }, t: 'bool' }; }
    case 'case': {
      const ws = e.whens.map(([c, v]) => [sub(c), sub(v)]), els = sub(e.els);
      return { f: (r, g) => { for (const [c, v] of ws) if (c.f(r, g) === true) return v.f(r, g); return els.f(r, g); }, t: ws.find(([, v]) => v.t !== 'unknown')?.[1].t ?? els.t };
    }
    case 'cast': { const a = sub(e.a); return { f: (r, g) => castTo(a.f(r, g), e.ty, C.ctx), t: e.ty.t }; }
    case 'fn': return compileFn(e, C, inAgg);
  }
  throw nope('this expression');
}
function castTo(v, ty, ctx) {
  if (v === null) return null;
  const t = ty.t;
  if (INT.has(t)) { const n = typeof v === 'number' ? v : typeof v === 'boolean' ? +v : isNumStr(v) ? +v : NaN; if (Number.isNaN(n) || typeof v === 'string' && /\./.test(v)) throw new SqlErr(`invalid input syntax for type ${ty.d}: "${v}"`, '22P02'); return Math.round(n); }
  if (t === 'numeric' || t === 'float8' || t === 'float4') { const n = typeof v === 'number' ? v : isNumStr(v) ? +v : NaN; if (Number.isNaN(n)) throw new SqlErr(`invalid input syntax for type ${ty.d}: "${v}"`, '22P02'); return ty.scale != null ? +n.toFixed(ty.scale) : n; }
  if (t === 'text' || t === 'varchar' || t === 'bpchar') return fmt(v);
  if (t === 'bool') { const b = typeof v === 'boolean' ? v : toBool(v); if (b === undefined) throw new SqlErr(`invalid input syntax for type boolean: "${v}"`, '22P02'); return b; }
  if (t === 'date') { const m = /^\d{4}-\d{2}-\d{2}/.exec(String(v)); if (!m) throw new SqlErr(`invalid input syntax for type date: "${v}"`, '22007'); return m[0]; }
  if (t === 'timestamptz' || t === 'timestamp') return stampOf(v, t, ty.d);
  if (ty.enumName) { const vals = enumVals(ctx, ty.enumName); if (!vals) throw new SqlErr(`type "${ty.enumName}" does not exist`, '42704'); if (!vals.includes(String(v))) throw new SqlErr(`invalid input value for enum ${ty.enumName}: "${v}"`, '22P02'); return String(v); }
  if (t === 'regclass') return String(v);
  if (t === 'interval') return fmtIv(parseIv(v));
  if (t === 'json' || t === 'jsonb') { try { return jtext(JSON.parse(v)); } catch { throw new SqlErr(`invalid input syntax for type json`, '22P02'); } }
  return fmt(v);
}
const enumVals = (ctx, name) => ctx.db.types[name] ?? ctx.db.types[ctx.path.map((s) => `${s}.${name}`).find((k) => ctx.db.types[k])];
function stampOf(v, t, d) {
  const m = /^(\d{4}-\d{2}-\d{2})(?:[ T](\d{2}:\d{2})(:\d{2})?(?:\.\d+)?)?\s*(Z|[+-]\d{2}(?::?\d{2})?)?$/i.exec(String(v).trim());
  if (!m) throw new SqlErr(`invalid input syntax for type ${d}: "${v}"`, '22007');
  const base = `${m[1]} ${m[2] || '00:00'}${m[3] || ':00'}`;
  return t === 'timestamptz' ? base + (m[4] && m[4].toUpperCase() !== 'Z' ? m[4].slice(0, 3) : '+00') : base;
}
function compileFn(e, C, inAgg) {
  const name = e.name;
  if (e.over) return compileWin(e, C);
  if (e.filter && !AGG.has(name)) throw new SqlErr(`FILTER specified, but ${name} is not an aggregate function`, '42809', { pos: e.p });
  if (AGG.has(name)) {
    if (inAgg) throw new SqlErr('aggregate function calls cannot be nested', '42803', { pos: e.p });
    if (!C.aggOk) throw new SqlErr(`aggregate functions are not allowed in ${C.where || 'this context'}`, '42803', { pos: e.p });
    const a = e.star ? null : e.args.map((x) => compile(x, { ...C, grouped: null }, true));
    if (!e.star && name !== 'string_agg' && a.length !== 1 || name === 'string_agg' && a.length !== 2) throw new SqlErr(`function ${name} takes ${name === 'string_agg' ? 2 : 1} argument here`, '42883');
    const filt = e.filter && compile(e.filter, { ...C, grouped: null, aggOk: false, where: 'FILTER' }, true), only = (g) => (filt ? g.filter((env) => filt.f(env, null) === true) : g);
    const vals = (g) => { let v = only(g).map((env) => a[0].f(env, null)).filter((x) => x !== null); if (e.distinct) { const seen = new Set(); v = v.filter((x) => !seen.has(key(x)) && seen.add(key(x))); } return v; };
    const t0 = a?.[0].t;
    const impl = {
      count: [(g) => (e.star ? only(g).length : vals(g).length), 'int8'],
      sum: [(g) => { const v = vals(g); return v.length ? Math.round(v.reduce((s, x) => s + toNum(x, t0), 0) * 1e10) / 1e10 : null; }, INT.has(t0) ? 'int8' : 'numeric'],
      avg: [(g) => { const v = vals(g); return v.length ? Math.round((v.reduce((s, x) => s + toNum(x, t0), 0) / v.length) * 1e10) / 1e10 : null; }, 'numeric'],
      min: [(g) => vals(g).reduce((m, x) => (m === null || cmp(x, m) < 0 ? x : m), null), t0],
      max: [(g) => vals(g).reduce((m, x) => (m === null || cmp(x, m) > 0 ? x : m), null), t0],
      string_agg: [(g) => { const v = vals(g).map((x) => fmt(x)); return v.length ? v.join(a[1].f(g[0] ?? [], null) ?? '') : null; }, 'text'],
      bool_and: [(g) => { const v = vals(g); return v.length ? v.every((x) => x === true) : null; }, 'bool'],
      bool_or: [(g) => { const v = vals(g); return v.length ? v.some((x) => x === true) : null; }, 'bool'],
    }[name];
    return { f: (env, grp) => impl[0](grp ?? []), t: impl[1], agg: true };
  }
  const args = e.args.map((x) => compile(x, C, inAgg)), A = (r, g) => args.map((x) => x.f(r, g));
  const userFn = C.ctx.db.fns[name] ?? C.ctx.db.fns[C.ctx.path.map((s) => `${s}.${name}`).find((k) => C.ctx.db.fns[k])];
  if (userFn) {
    if (args.length !== userFn.args.length) throw new SqlErr(`function ${name}(${args.map((x) => x.t).join(', ')}) does not exist`, '42883', { pos: e.p, hint: 'No function matches the given name and argument types.' });
    return { t: userFn.t, f: (r, g) => {
      let body = userFn.body; const vs = A(r, g);
      userFn.args.forEach(([p], i) => { body = body.replace(new RegExp(`\\b${p}\\b`, 'g'), lit(vs[i])); });
      return runSelect(new Parser(body).select(), C.ctx).rows[0]?.[0] ?? null;
    } };
  }
  if (DATEFN[name]) {
    if (args.length !== 2) throw new SqlErr(`function ${name} takes 2 arguments here`, '42883', { pos: e.p });
    const t = args[1].t === 'unknown' || args[1].t === 'text' || args[1].t === 'date' ? 'timestamptz' : args[1].t;
    if (name === 'date_trunc') return { t, f: (r, g) => { const [f, v] = A(r, g); return f === null || v === null ? null : dateTrunc(f, v, t); } };
    return { t: 'float8', f: (r, g) => { const [f, v] = A(r, g); return f === null || v === null ? null : datePart(f, v); } };
  }
  if (LAX[name]) {
    const t0 = args.find((x) => x.t !== 'unknown')?.t ?? 'text';
    const fx = {
      coalesce: [(v) => v.find((x) => x !== null) ?? null, t0], nullif: [(v) => (v[0] !== null && v[1] !== null && cmp(v[0], v[1]) === 0 ? null : v[0]), t0],
      greatest: [(v) => v.filter((x) => x !== null).reduce((m, x) => (m === null || cmp(x, m) > 0 ? x : m), null), t0],
      least: [(v) => v.filter((x) => x !== null).reduce((m, x) => (m === null || cmp(x, m) < 0 ? x : m), null), t0],
      concat: [(v) => v.filter((x) => x !== null).map((x, i) => fmt(x, args[i]?.t)).join(''), 'text'],
      now: [() => nowStamp(), 'timestamptz'], current_date: [() => nowStamp().slice(0, 10), 'date'], version: [() => SERVER_VERSION, 'text'],
      current_database: [() => C.ctx.database ?? 'kerno', 'name'], current_schema: [() => C.ctx.path[0], 'name'], current_user: [() => 'kerno', 'name'],
    }[name];
    return { f: (r, g) => fx[0](A(r, g)), t: fx[1] };
  }
  const s = SCALAR[name];
  if (!s) throw nope(`the function ${name}()`, e.p);
  if (!s[1].includes(args.length)) throw new SqlErr(`function ${name}(${args.map((x) => x.t).join(', ')}) does not exist`, '42883', { pos: e.p, hint: 'No function matches the given name and argument types. You might need to add explicit type casts.' });
  return { t: typeof s[0] === 'function' ? s[0](args.map((x) => x.t)) : s[0], f: (r, g) => { const v = A(r, g); return v.some((x) => x === null) ? null : s[2](...v.map((x, i) => (i ? x : typeof x === 'string' || ['lower', 'upper', 'length', 'char_length', 'trim', 'btrim', 'substr', 'left', 'right', 'replace', 'strpos'].includes(name) ? fmt(x, args[0].t) : x))); } };
}

// Window functions: compiled here, filled in by runSelect once the rows are known (C.win).
const WIN = new Set(['row_number', 'rank', 'dense_rank', 'count', 'sum', 'avg', 'min', 'max']);
function compileWin(e, C) {
  if (!WIN.has(e.name)) throw nope(`the window function ${e.name}()`, e.p);
  if (!C.win) throw new SqlErr(`window functions are not allowed in ${C.where || 'this context'}`, '42P20', { pos: e.p });
  const arg = AGG.has(e.name) && !e.star ? compile(e.args[0] ?? (() => { throw new SqlErr(`function ${e.name}() does not exist`, '42883'); })(), C) : null;
  const w = { e, arg, part: e.over.part.map((x) => compile(x, C)), ord: e.over.order.map((o) => ({ c: compile(o.e, C), o })), vals: null };
  C.win.list.push(w);
  const t = { row_number: 'int8', rank: 'int8', dense_rank: 'int8', count: 'int8', sum: INT.has(arg?.t) ? 'int8' : 'numeric', avg: 'numeric', min: arg?.t, max: arg?.t }[e.name];
  return { f: () => w.vals[C.win.i], t };
}
// Orders rows by their keys `k` as ORDER BY does (NULLs last ascending, first descending).
const byKeys = (orders) => (a, b) => {
  for (let i = 0; i < orders.length; i++) {
    const { desc, nulls } = orders[i], x = a.k[i], y = b.k[i];
    if (x === y) continue;
    const nullsFirst = nulls ? nulls === 'first' : desc;
    if (x === null || y === null) return (x === null) === nullsFirst ? -1 : 1;
    const d = cmp(x, y); if (d) return desc ? -d : d;
  }
  return 0;
};
function fillWin(w, sets) {
  const parts = new Map(), at = (c, i) => c.f(sets[i].env, sets[i].grp);
  sets.forEach((s, i) => { const k = w.part.map((p) => key(at(p, i))).join('|'); if (!parts.has(k)) parts.set(k, []); parts.get(k).push(i); });
  w.vals = [];
  const sort = byKeys(w.ord.map((x) => x.o)), name = w.e.name;
  for (const idx of parts.values()) {
    const rows = idx.map((i) => ({ i, k: w.ord.map((x) => at(x.c, i)) })).sort(sort), peers = [];
    rows.forEach((r, n) => { if (n && !sort(rows[n - 1], r)) peers.at(-1).push(r); else peers.push([r]); });
    let seen = w.ord.length ? [] : rows, pos = 0;
    peers.forEach((grp, gi) => {
      if (w.ord.length) seen = seen.concat(grp);
      const v = w.arg ? seen.map((r) => at(w.arg, r.i)).filter((x) => x !== null) : seen, rank = pos + 1;
      const agg = AGG.has(name) && { count: v.length, sum: v.length ? Math.round(v.reduce((s, x) => s + toNum(x), 0) * 1e10) / 1e10 : null, avg: v.length ? Math.round((v.reduce((s, x) => s + toNum(x), 0) / v.length) * 1e10) / 1e10 : null,
        min: v.reduce((m, x) => (m === null || cmp(x, m) < 0 ? x : m), null), max: v.reduce((m, x) => (m === null || cmp(x, m) > 0 ? x : m), null) };
      for (const r of grp) w.vals[r.i] = name === 'row_number' ? ++pos : name === 'rank' ? rank : name === 'dense_rank' ? gi + 1 : agg[name];
      if (name !== 'row_number') pos += grp.length;
    });
  }
}

// A FROM item as { alias, key, name, cols, rows, plan }.
function source(f, ctx, depth) {
  if (f.sub) { const r = runSelect(f.sub, ctx, null, depth + 1); return { alias: f.alias ?? 'subquery', key: null, cols: r.cols, rows: r.rows, plan: { n: 'Subquery Scan', rel: f.alias ?? '', rows: r.rows.length, kids: [r.plan] } }; }
  const cte = !f.name.schema && ctx.ctes?.[f.name.name];
  if (cte) {
    cte.res ??= runSelect(cte.sub, cte.ctx, null, depth + 1);
    if (cte.cols && cte.cols.length > cte.res.cols.length) throw new SqlErr(`WITH query "${f.name.name}" has ${cte.res.cols.length} columns available but ${cte.cols.length} columns specified`, '42P10');
    return { alias: f.alias ?? f.name.name, key: null, name: f.name.name, cols: cte.res.cols.map((c, i) => ({ ...c, n: cte.cols?.[i] ?? c.n, src: null })), rows: cte.res.rows, plan: { n: 'CTE Scan', rel: f.name.name, alias: f.alias, rows: cte.res.rows.length } };
  }
  const [k, rel] = findRel(ctx, f.name), alias = f.alias ?? rel.name;
  if (rel.virtual) return { alias, key: null, name: rel.name, cols: rel.cols, rows: rel.rows, plan: { n: 'Seq Scan', rel: `${rel.schema}.${rel.name}`, alias, rows: rel.rows.length } };
  if (rel.kind === 'table') return { alias, key: k, name: rel.name, cols: rel.cols, rows: rel.rows, plan: { n: 'Seq Scan', rel: k, alias, rows: rel.rows.length } };
  if (depth > 8) throw new SqlErr(`infinite recursion detected in rules for relation "${rel.name}"`, '42P17');
  if (rel.kind === 'matview') { matRows(ctx, rel, depth); return { alias, key: k, name: rel.name, cols: rel.cols, rows: rel.rows, plan: { n: 'Seq Scan', rel: k, alias, rows: rel.rows.length } }; }
  const r = runSelect(new Parser(rel.sql).select(), ctx, null, depth + 1);
  return { alias, key: k, name: rel.name, cols: r.cols, rows: r.rows, plan: { n: 'Subquery Scan', rel: k, alias, rows: r.rows.length, kids: [r.plan] } };
}
function matRows(ctx, rel, depth = 0) { if (!rel.rows) { const r = runSelect(new Parser(rel.sql).select(), ctx, null, depth + 1); rel.rows = r.rows; rel.cols = r.cols; } }

// Runs a SELECT: { cols: [{ n, t }], rows, plan }. `outer` is the enclosing scope (to refuse correlation).
function runSelect(q, ctx, outer = null, depth = 0) {
  if (q.with) { ctx = { ...ctx, ctes: { ...ctx.ctes } }; for (const c of q.with) ctx.ctes[c.name] = { ...c, ctx: { ...ctx, ctes: { ...ctx.ctes } }, res: null }; }
  if (q.sets?.length) return runSets(q, ctx, outer, depth);
  const srcs = q.from.map((f) => ({ ...source(f, ctx, depth), join: f.join, on: f.on }));
  const sc = srcs.map((s) => ({ alias: s.alias, key: s.key, name: s.name, cols: s.cols }));
  const aliases = new Set(); for (const s of sc) { if (aliases.has(s.alias)) throw new SqlErr(`table name "${s.alias}" specified more than once`, '42712'); aliases.add(s.alias); }
  const C = { sc, ctx, outer, grouped: null, aggOk: false };
  // FROM and JOIN: nested loops, as written.
  let envs = [[]], plan = null;
  srcs.forEach((s, j) => {
    if (!j) { envs = s.rows.map((r) => [r]); plan = s.plan; return; }
    const on = s.on && compile(s.on, { ...C, sc: sc.slice(0, j + 1), where: 'JOIN conditions' }), next = [];
    for (const e of envs) {
      let hit = false;
      for (const r of s.rows) { const env = [...e, r]; if (!on || on.f(env) === true) { next.push(env); hit = true; } }
      if (!hit && s.join === 'left') next.push([...e, null]);
    }
    envs = next;
    plan = { n: s.join === 'left' ? 'Nested Loop Left Join' : 'Nested Loop', rows: envs.length, det: s.on ? `Join Filter: ${show(s.on)}` : '', kids: [plan, s.plan] };
  });
  if (q.where) {
    const w = compile(q.where, { ...C, where: 'WHERE' });
    envs = envs.filter((env) => w.f(env) === true);
    plan = { n: 'Filter', rows: envs.length, det: show(q.where), kids: plan ? [plan] : [] };
  }
  // The select list, with * expanded to column references.
  const items = q.items.flatMap((it) => {
    if (!it.star) return [it];
    if (it.q && !sc.some((s) => s.alias === it.q)) throw new SqlErr(`missing FROM-clause entry for table "${it.q}"`, '42P01');
    if (!sc.length) throw new SqlErr('SELECT * with no tables specified is not valid', '42601');
    return sc.flatMap((s) => (!it.q || it.q === s.alias ? s.cols.map((c) => ({ e: { t: 'col', q: s.alias, c: c.n }, as: c.n })) : []));
  });
  const grouping = q.group.length > 0 || !!q.having || items.some((it) => hasAgg(it.e)) || q.order.some((o) => hasAgg(o.e));
  let sets;
  if (grouping) {
    const gexprs = q.group.map((g) => {
      if (g.t === 'lit' && typeof g.v === 'number') { const it = items[g.v - 1]; if (!it) throw new SqlErr(`GROUP BY position ${g.v} is not in select list`, '42P10'); return it.e; }
      if (g.t === 'col' && !g.q && !resolveOuter(sc, g)) { const it = items.find((x) => x.as === g.c); if (it) return it.e; }
      return g;
    });
    const gk = gexprs.map((g) => compile(g, { ...C, where: 'GROUP BY' }));
    const groups = new Map();
    for (const env of envs) { const k = gk.map((g) => key(g.f(env))).join('|'); if (!groups.has(k)) groups.set(k, []); groups.get(k).push(env); }
    sets = [...groups.values()].map((grp) => ({ env: grp[0], grp }));
    if (!q.group.length && !sets.length) sets = [{ env: sc.map(() => null), grp: [] }];
    C.grouped = new Set(gexprs.map((g) => canon(g, sc)));
    C.aggOk = true;
    plan = { n: q.group.length ? 'HashAggregate' : 'Aggregate', rows: sets.length, det: q.group.length ? `Group Key: ${gexprs.map(show).join(', ')}` : '', kids: plan ? [plan] : [] };
    if (q.having) {
      const h = compile(q.having, { ...C, where: 'HAVING' });
      sets = sets.filter((s) => h.f(s.env, s.grp) === true);
      plan = { ...plan, rows: sets.length, det: [plan.det, `Filter: ${show(q.having)}`].filter(Boolean).join(' · ') };
    }
  } else {
    sets = envs.map((env) => ({ env, grp: null }));
    C.aggOk = false; C.where = 'this context';
  }
  C.win = { list: [], i: 0 };
  const comp = items.map((it) => compile(it.e, { ...C, where: C.where }));
  const cols = items.map((it, i) => ({ n: it.as ?? (it.e.t === 'col' ? it.e.c : it.e.t === 'fn' ? it.e.name.split('.').pop() : it.e.t === 'cast' && it.e.a.t === 'col' ? it.e.a.c : it.e.t === 'cast' ? it.e.ty.d.split('(')[0] : '?column?'), t: comp[i].t === 'unknown' ? 'text' : comp[i].t, src: comp[i].col && sc[comp[i].col[0]].key ? { rel: sc[comp[i].col[0]].key, col: sc[comp[i].col[0]].cols[comp[i].col[1]].n } : null }));
  // ORDER BY: an output name, a position, or an expression over the input.
  const okeys = q.order.map((o) => {
    if (o.e.t === 'lit' && typeof o.e.v === 'number') { if (!cols[o.e.v - 1]) throw new SqlErr(`ORDER BY position ${o.e.v} is not in select list`, '42P10'); return { out: o.e.v - 1, o }; }
    if (o.e.t === 'col' && !o.e.q) { const i = cols.findIndex((c) => c.n === o.e.c); if (i >= 0) return { out: i, o }; }
    if (q.distinct) { const i = items.findIndex((it) => JSON.stringify(it.e) === JSON.stringify(o.e)); if (i < 0) throw new SqlErr('for SELECT DISTINCT, ORDER BY expressions must appear in select list', '42P10'); return { out: i, o }; }
    return { c: compile(o.e, { ...C, where: C.where }), o };
  });
  for (const w of C.win.list) fillWin(w, sets);
  if (C.win.list.length) plan = { n: 'WindowAgg', rows: sets.length, kids: plan ? [plan] : [] };
  let rows = sets.map((s, i) => { C.win.i = i; return { out: comp.map((c) => c.f(s.env, s.grp)), s, i }; });
  if (q.distinct) { const seen = new Set(); rows = rows.filter((r) => { const k = r.out.map(key).join('|'); return !seen.has(k) && seen.add(k); }); plan = { n: 'Unique', rows: rows.length, kids: plan ? [plan] : [] }; }
  if (okeys.length) {
    rows.forEach((r) => { C.win.i = r.i; r.k = okeys.map((k) => (k.c ? k.c.f(r.s.env, r.s.grp) : r.out[k.out])); });
    rows.sort(byKeys(okeys.map((k) => k.o)));
    plan = { n: 'Sort', rows: rows.length, det: `Sort Key: ${q.order.map((o) => show(o.e) + (o.desc ? ' DESC' : '')).join(', ')}`, kids: plan ? [plan] : [] };
  }
  if (q.offset || q.limit !== null) {
    rows = rows.slice(q.offset, q.limit === null ? undefined : q.offset + q.limit);
    plan = { n: 'Limit', rows: rows.length, kids: plan ? [plan] : [] };
  }
  if (!plan) plan = { n: 'Result', rows: rows.length };
  return { cols, rows: rows.map((r) => r.out), plan, sources: sc.map((s) => s.key) };
}
// UNION, INTERSECT, EXCEPT [ALL]: the parts' rows, then the statement's ORDER BY and LIMIT on the output.
function runSets(q, ctx, outer, depth) {
  const head = runSelect({ ...q, with: null, sets: null, order: [], limit: null, offset: 0 }, ctx, outer, depth);
  const cols = head.cols.map((c) => ({ ...c, src: null })), k = (row) => row.map(key).join('|');
  const uniq = (rows) => { const seen = new Set(); return rows.filter((r) => !seen.has(k(r)) && seen.add(k(r))); };
  let rows = head.rows, plan = head.plan;
  for (const s of q.sets) {
    const r = runSelect(s.q, ctx, outer, depth), W = s.op.toUpperCase();
    if (r.cols.length !== cols.length) throw new SqlErr(`each ${W} query must have the same number of columns`, '42601');
    const n = new Map(); for (const x of r.rows) n.set(k(x), (n.get(k(x)) ?? 0) + 1);
    if (s.op === 'union') rows = s.all ? rows.concat(r.rows) : uniq(rows.concat(r.rows));
    else rows = (s.all ? rows : uniq(rows)).filter((x) => { const c = n.get(k(x)) ?? 0; if (s.all && c) n.set(k(x), c - 1); return s.op === 'intersect' ? c > 0 : !c; });
    plan = { n: s.op === 'union' ? (s.all ? 'Append' : 'HashAggregate') : `HashSetOp ${W[0]}${W.slice(1).toLowerCase()}`, rows: rows.length, kids: [plan, r.plan] };
  }
  const okeys = q.order.map((o) => {
    const i = o.e.t === 'lit' && typeof o.e.v === 'number' ? o.e.v - 1 : o.e.t === 'col' && !o.e.q ? cols.findIndex((c) => c.n === o.e.c) : -1;
    if (!cols[i]) throw new SqlErr(`invalid UNION/INTERSECT/EXCEPT ORDER BY clause`, '0A000', { detail: 'Only result column names can be used, not expressions or functions.' });
    return { i, o };
  });
  if (okeys.length) { rows = rows.map((r) => ({ r, k: okeys.map((x) => r[x.i]) })).sort(byKeys(okeys.map((x) => x.o))).map((x) => x.r); plan = { n: 'Sort', rows: rows.length, kids: [plan] }; }
  if (q.offset || q.limit !== null) { rows = rows.slice(q.offset, q.limit === null ? undefined : q.offset + q.limit); plan = { n: 'Limit', rows: rows.length, kids: [plan] }; }
  return { cols, rows, plan, sources: [] };
}

// ---------------------------------------------------------------- Writes and their checks.
function coerce(v, c, ctx, rel) {
  if (v === null || v === undefined) return null;
  const bad = (code = '22P02') => new SqlErr(`invalid input syntax for type ${c.d.replace(/\(.*$/, '')}: "${v}"`, code);
  if (INT.has(c.t) || c.t === 'numeric' || c.t === 'float8' || c.t === 'float4') {
    if (typeof v === 'boolean') throw new SqlErr(`column "${c.n}" is of type ${c.d} but expression is of type boolean`, '42804', { hint: 'You will need to rewrite or cast the expression.' });
    const n = typeof v === 'number' ? v : isNumStr(v) && !(INT.has(c.t) && /[.e]/i.test(v)) ? +v : NaN;
    if (Number.isNaN(n)) throw bad();
    if (INT.has(c.t)) return Math.round(n);
    const s = /\(\d+,(\d+)\)/.exec(c.d)?.[1]; return s ? +n.toFixed(+s) : n;
  }
  if (c.t === 'bool') { const b = typeof v === 'boolean' ? v : toBool(v); if (b === undefined) throw bad(); return b; }
  if (c.t === 'date') return castTo(v, { t: 'date', d: 'date' }, ctx);
  if (c.t === 'timestamptz' || c.t === 'timestamp') { if (typeof v !== 'string') throw new SqlErr(`column "${c.n}" is of type ${c.d} but expression is of type ${typeof v === 'number' ? 'integer' : 'boolean'}`, '42804'); return stampOf(v, c.t, c.d); }
  if (c.t === 'jsonb' || c.t === 'json' || c.t === 'interval') return castTo(v, c, ctx);
  const s = fmt(v);
  if (c.t === 'varchar' || c.t === 'bpchar') { const n = /\((\d+)\)/.exec(c.d)?.[1]; if (n && [...s].length > +n) throw new SqlErr(`value too long for type ${c.d}`, '22001'); return s; }
  if (c.t.endsWith('[]') && !/^\{.*\}$/s.test(s)) throw new SqlErr(`malformed array literal: "${s}"`, '22P02', { detail: 'Array value must start with "{" or dimension information.' });
  const vals = ctx.db.types[c.d];
  if (vals && !vals.includes(s)) throw new SqlErr(`invalid input value for enum ${c.d}: "${s}"`, '22P02');
  return s;
}
const fmtRow = (r, cols) => r.map((v, i) => (v === null ? 'null' : fmt(v, cols[i].t))).join(', ');
// Checks the rows a statement would leave in `k`: NOT NULL, keys, checks, foreign keys both ways.
function checkRel(ctx, k, rows) {
  const rel = ctx.db.rels[k], cols = rel.cols, ix = (n) => cols.findIndex((c) => c.n === n);
  for (const r of rows) cols.forEach((c, i) => {
    if (c.nn && r[i] === null) throw new SqlErr(`null value in column "${c.n}" of relation "${rel.name}" violates not-null constraint`, '23502', { detail: `Failing row contains (${fmtRow(r, cols)}).` });
  });
  const pk = cols.filter((c) => c.pk).map((c) => c.n);
  for (const u of [...(pk.length ? [{ name: `${rel.name}_pkey`, cols: pk }] : []), ...rel.uniq, ...rel.idx.filter((x) => x.unique && !rel.uniq.some((y) => y.name === x.name))]) {
    const is = u.cols.map(ix), seen = new Set();
    for (const r of rows) {
      const vals = is.map((i) => r[i]); if (vals.some((v) => v === null)) continue;
      const kk = vals.map(key).join('|');
      if (seen.has(kk)) throw new SqlErr(`duplicate key value violates unique constraint "${u.name}"`, '23505', { detail: `Key (${u.cols.join(', ')})=(${vals.map((v, j) => fmt(v, cols[is[j]].t)).join(', ')}) already exists.` });
      seen.add(kk);
    }
  }
  for (const ch of rel.checks) {
    const i = ix(ch.col);
    for (const r of rows) if (r[i] !== null && !{ '>=': r[i] >= ch.v, '>': r[i] > ch.v }[ch.op]) throw new SqlErr(`new row for relation "${rel.name}" violates check constraint "${ch.name}"`, '23514', { detail: `Failing row contains (${fmtRow(r, cols)}).` });
  }
  for (const fk of ctx.db.fks) {
    if (fk.table === k) {
      const parent = ctx.db.rels[fk.ref], pi = parent.cols.findIndex((c) => c.n === fk.refcol), have = new Set(parent.rows.map((r) => key(r[pi]))), ci = ix(fk.col);
      for (const r of rows) if (r[ci] !== null && !have.has(key(r[ci]))) throw new SqlErr(`insert or update on table "${rel.name}" violates foreign key constraint "${fk.name}"`, '23503', { detail: `Key (${fk.col})=(${fmt(r[ci])}) is not present in table "${parent.name}".` });
    }
    if (fk.ref === k) {
      const child = ctx.db.rels[fk.table], ci = child.cols.findIndex((c) => c.n === fk.col), pi = ix(fk.refcol), have = new Set(rows.map((r) => key(r[pi])));
      for (const r of child.rows) if (r[ci] !== null && !have.has(key(r[ci]))) throw new SqlErr(`update or delete on table "${rel.name}" violates foreign key constraint "${fk.name}" on table "${child.name}"`, '23503', { detail: `Key (${fk.refcol})=(${fmt(r[ci])}) is still referenced from table "${child.name}".` });
    }
  }
}
// The value of a column's DEFAULT (its SQL text), or of its identity sequence.
function defaultOf(c, rel, ctx) {
  if (c.auto) return ++rel.seq;
  if (c.def === null) return null;
  return compile(new Parser(c.def).expr(), { sc: [], ctx, aggOk: false, where: 'DEFAULT expressions' }).f([]);
}
function retRows(st, rel, k, rows, ctx, alias) {
  if (!st.ret) return {};
  const sc = [{ alias: alias ?? rel.name, key: k, name: rel.name, cols: rel.cols }];
  const items = st.ret.flatMap((it) => (it.star ? rel.cols.map((c) => ({ e: { t: 'col', q: null, c: c.n }, as: c.n })) : [it]));
  const comp = items.map((it) => compile(it.e, { sc, ctx, aggOk: false, where: 'RETURNING' }));
  return { cols: items.map((it, i) => ({ n: it.as ?? (it.e.t === 'col' ? it.e.c : it.e.t === 'fn' ? it.e.name : '?column?'), t: comp[i].t })), rows: rows.map((r) => comp.map((c) => c.f([r]))) };
}

// Every index of a schema, with the table it belongs to; `con` when a constraint owns it.
const indexes = (ctx, schema) => Object.values(ctx.db.rels).filter((r) => r.kind === 'table' && r.schema === schema).flatMap((r) => [
  ...(r.cols.some((c) => c.pk) ? [{ name: `${r.name}_pkey`, rel: r, con: true }] : []), ...r.idx.map((x) => ({ name: x.name, rel: r, con: r.uniq.some((u) => u.name === x.name) }))]);
const deps = (db, k) => Object.entries(db.rels).filter(([vk, v]) => v.kind !== 'table' && vk !== k && new RegExp(`\\b${k.replace('.', '\\.')}\\b`).test(v.sql)).map(([vk]) => vk);
function relsFrom(db, k) { return db.fks.filter((f) => f.ref === k && f.table !== k); }

const EXEC = {
  select: (st, ctx) => { const notes = new Set(), r = runSelect(st, { ...ctx, notes }); if (notes.size) r.notices = [...notes]; return r; },
  explain: (st, ctx) => { const r = runSelect(st.q, ctx); return { explain: true, analyze: st.analyze, plan: r.plan, rowsOut: r.rows.length }; },
  show: (st, ctx) => {
    const v = { search_path: ctx.path.join(', '), server_version: '17', server_encoding: 'UTF8', client_encoding: 'UTF8', timezone: 'UTC', transaction_isolation: ctx.isolation ?? 'read committed' }[st.what];
    if (v === undefined) throw nope(`SHOW ${st.what}`);
    return { cols: [{ n: st.what, t: 'text' }], rows: [[v]], plan: { n: 'Result', rows: 1 } };
  },
  tx: (st) => ({ tx: st.tx, tag: st.tx.toUpperCase() }),
  maint: (st, ctx) => { if (st.rel) findRel(ctx, st.rel); return { tag: st.what }; },
  refresh: (st, ctx) => { const [, r] = findRel(ctx, st.rel); if (r.kind !== 'matview') throw new SqlErr(`"${r.name}" is not a materialized view`, '42809'); r.rows = null; matRows(ctx, r); return { tag: 'REFRESH MATERIALIZED VIEW' }; },
  insert: (st, ctx) => {
    const [k, rel] = tableOnly(ctx, st.rel, 'insert into');
    const tcols = st.cols ? st.cols.map((c) => { const i = rel.cols.findIndex((x) => x.n === c.n); if (i < 0) throw new SqlErr(`column "${c.n}" of relation "${rel.name}" does not exist`, '42703', { pos: c.p }); return i; }) : rel.cols.map((_, i) => i);
    let vals;
    if (st.sub) { const r = runSelect(st.sub, ctx); if (r.cols.length > tcols.length) throw new SqlErr('INSERT has more expressions than target columns', '42601'); vals = r.rows.map((row) => row.map((v) => ({ v }))); }
    else vals = st.rows.map((row) => {
      if (!st.defaults && row.length > tcols.length) throw new SqlErr('INSERT has more expressions than target columns', '42601');
      if (!st.defaults && row.length < tcols.length && st.cols) throw new SqlErr('INSERT has more target columns than expressions', '42601');
      return row.map((e) => (e.t === 'default' ? { def: true } : { v: compile(e, { sc: [], ctx, aggOk: false, where: 'VALUES' }).f([]) }));
    });
    const added = vals.map((row) => {
      const given = new Map(tcols.slice(0, row.length).map((ci, j) => [ci, row[j]]));
      return rel.cols.map((c, ci) => { const g = given.get(ci); return g && !g.def ? coerce(g.v, c, ctx, rel) : defaultOf(c, rel, ctx); });
    });
    checkRel(ctx, k, [...rel.rows, ...added]);
    rel.rows = [...rel.rows, ...added];
    return { tag: `INSERT 0 ${added.length}`, affected: added.length, ...retRows(st, rel, k, added, ctx) };
  },
  update: (st, ctx) => {
    const [k, rel] = tableOnly(ctx, st.rel, 'update');
    const sc = [{ alias: st.alias ?? rel.name, key: k, name: rel.name, cols: rel.cols }], C = { sc, ctx, aggOk: false, where: 'UPDATE' };
    const w = st.where && compile(st.where, { ...C, where: 'WHERE' });
    const sets = st.sets.map((s) => { const i = rel.cols.findIndex((c) => c.n === s.n); if (i < 0) throw new SqlErr(`column "${s.n}" of relation "${rel.name}" does not exist`, '42703', { pos: s.p }); return [i, s.e.t === 'default' ? null : compile(s.e, C)]; });
    const changed = [];
    const rows = rel.rows.map((r) => {
      if (w && w.f([r]) !== true) return r;
      const n = [...r]; for (const [i, c] of sets) n[i] = c ? coerce(c.f([r]), rel.cols[i], ctx, rel) : defaultOf(rel.cols[i], rel, ctx);
      changed.push(n); return n;
    });
    checkRel(ctx, k, rows);
    rel.rows = rows;
    return { tag: `UPDATE ${changed.length}`, affected: changed.length, ...retRows(st, rel, k, changed, ctx, st.alias) };
  },
  delete: (st, ctx) => {
    const [k, rel] = tableOnly(ctx, st.rel, 'delete from');
    const w = st.where && compile(st.where, { sc: [{ alias: st.alias ?? rel.name, key: k, name: rel.name, cols: rel.cols }], ctx, aggOk: false, where: 'WHERE' });
    const gone = rel.rows.filter((r) => !w || w.f([r]) === true), rows = rel.rows.filter((r) => !gone.includes(r));
    checkRel(ctx, k, rows);
    rel.rows = rows;
    return { tag: `DELETE ${gone.length}`, affected: gone.length, ...retRows(st, rel, k, gone, ctx, st.alias) };
  },
  truncate: (st, ctx) => {
    const keys = st.rels.map((q) => tableOnly(ctx, q, 'truncate')[0]), notices = [];
    for (let i = 0; i < keys.length; i++) for (const fk of relsFrom(ctx.db, keys[i])) if (!keys.includes(fk.table)) {
      if (!st.cascade) throw new SqlErr('cannot truncate a table referenced in a foreign key constraint', '0A000', { detail: `Table "${ctx.db.rels[fk.table].name}" references "${ctx.db.rels[keys[i]].name}".`, hint: `Truncate table "${ctx.db.rels[fk.table].name}" at the same time, or use TRUNCATE ... CASCADE.` });
      keys.push(fk.table); notices.push(`truncate cascades to table "${ctx.db.rels[fk.table].name}"`);
    }
    for (const k of keys) { ctx.db.rels[k].rows = []; if (st.restart) ctx.db.rels[k].seq = 0; }
    return { tag: 'TRUNCATE TABLE', notices };
  },
  createindex: (st, ctx) => {
    const [k, rel] = tableOnly(ctx, st.rel, 'create an index on');
    for (const c of st.cols) if (!rel.cols.some((x) => x.n === c)) throw new SqlErr(`column "${c}" does not exist`, '42703');
    const name = st.name ?? `${rel.name}_${st.cols.join('_')}_idx`;
    if (indexes(ctx, rel.schema).some((x) => x.name === name)) { if (st.ine) return { tag: 'CREATE INDEX', notices: [`relation "${name}" already exists, skipping`] }; throw new SqlErr(`relation "${name}" already exists`, '42P07'); }
    rel.idx.push({ name, cols: [...st.cols], ...(st.unique && { unique: true }) });
    checkRel(ctx, k, rel.rows);
    return { tag: 'CREATE INDEX' };
  },
  drop: (st, ctx) => {
    if (st.kind === 'index') {
      const notices = [];
      for (const q of st.rels) {
        const hit = (q.schema ? [q.schema] : ctx.path).flatMap((s) => indexes(ctx, s)).find((x) => x.name === q.name);
        if (!hit) { if (st.ifExists) { notices.push(`index "${q.name}" does not exist, skipping`); continue; } throw new SqlErr(`index "${q.name}" does not exist`, '42704', { pos: q.p }); }
        if (hit.con) throw new SqlErr(`cannot drop index ${q.name} because constraint ${q.name} on table ${hit.rel.name} requires it`, '2BP01', { hint: `You can drop constraint ${q.name} on table ${hit.rel.name} instead.` });
        hit.rel.idx = hit.rel.idx.filter((x) => x.name !== q.name);
      }
      return { tag: 'DROP INDEX', notices };
    }
    const notices = [], word = { table: 'table', view: 'view', matview: 'materialized view' }[st.kind];
    for (const q of st.rels) {
      const [k, rel] = findRel(ctx, q, false);
      if (!rel) { if (st.ifExists) { notices.push(`${word} "${q.name}" does not exist, skipping`); continue; } throw new SqlErr(`${word} "${q.name}" does not exist`, '42P01', { pos: q.p }); }
      if (rel.kind !== st.kind) throw new SqlErr(`"${rel.name}" is not a ${word}`, '42809', { hint: `Use DROP ${rel.kind === 'matview' ? 'MATERIALIZED VIEW' : rel.kind.toUpperCase()} to remove a ${rel.kind === 'matview' ? 'materialized view' : rel.kind}.` });
      const dv = deps(ctx.db, k), dfk = relsFrom(ctx.db, k);
      if ((dv.length || dfk.length) && !st.cascade) {
        const what = [...dfk.map((f) => `constraint ${f.name} on table ${f.table} depends on ${word} ${k}`), ...dv.map((v) => `${ctx.db.rels[v].kind === 'matview' ? 'materialized view' : 'view'} ${v} depends on ${word} ${k}`)];
        throw new SqlErr(`cannot drop ${word} ${k} because other objects depend on it`, '2BP01', { detail: what.join('\n'), hint: 'Use DROP ... CASCADE to drop the dependent objects too.' });
      }
      for (const f of dfk) notices.push(`drop cascades to constraint ${f.name} on table ${f.table}`);
      for (const v of dv) { notices.push(`drop cascades to view ${v}`); delete ctx.db.rels[v]; }
      ctx.db.fks = ctx.db.fks.filter((f) => f.table !== k && f.ref !== k);
      delete ctx.db.rels[k];
    }
    return { tag: `DROP ${word.toUpperCase()}`, notices };
  },
  createview: (st, ctx) => {
    const schema = st.rel.schema ?? ctx.path[0], k = `${schema}.${st.rel.name}`, old = ctx.db.rels[k];
    if (!ctx.db.schemas.includes(schema)) throw new SqlErr(`schema "${schema}" does not exist`, '3F000');
    if (old && (!st.replace || old.kind !== 'view')) throw new SqlErr(`relation "${st.rel.name}" already exists`, '42P07');
    runSelect(st.sub, ctx);
    ctx.db.rels[k] = { kind: 'view', schema, name: st.rel.name, sql: st.sql, comment: old?.comment ?? '' };
    return { tag: 'CREATE VIEW' };
  },
  create: (st, ctx) => {
    const schema = st.rel.schema ?? ctx.path[0], k = `${schema}.${st.rel.name}`;
    if (!ctx.db.schemas.includes(schema)) throw new SqlErr(`schema "${schema}" does not exist`, '3F000', { pos: st.rel.p });
    if (ctx.db.rels[k]) { if (st.ine) return { tag: 'CREATE TABLE', notices: [`relation "${st.rel.name}" already exists, skipping`] }; throw new SqlErr(`relation "${st.rel.name}" already exists`, '42P07', { pos: st.rel.p }); }
    const seen = new Set();
    const cols = st.cols.map((c) => { if (seen.has(c.n)) throw new SqlErr(`column "${c.n}" specified more than once`, '42701'); seen.add(c.n); checkType(ctx, c); return { n: c.n, t: c.t, d: c.d, pk: c.pk, nn: c.nn, auto: c.auto, def: c.def, cm: '' }; });
    if (st.pk) { if (cols.some((c) => c.pk)) throw new SqlErr(`multiple primary keys for table "${st.rel.name}" are not allowed`, '42P16'); for (const n of st.pk) { const c = cols.find((x) => x.n === n); if (!c) throw new SqlErr(`column "${n}" named in key does not exist`, '42703'); c.pk = c.nn = true; } }
    if (cols.filter((c) => c.pk).length > 1 && !st.pk) throw new SqlErr(`multiple primary keys for table "${st.rel.name}" are not allowed`, '42P16');
    const fks = [...st.cols.filter((c) => c.fk).map((c) => ({ col: c.n, ...c.fk })), ...st.fks].map((f) => {
      const [rk, r] = findRel(ctx, f.ref); const refcol = f.refcol ?? r.cols.find((c) => c.pk)?.n;
      if (!refcol || !r.cols.some((c) => c.n === refcol)) throw new SqlErr(`there is no unique constraint matching given keys for referenced table "${r.name}"`, '42830');
      if (!cols.some((c) => c.n === f.col)) throw new SqlErr(`column "${f.col}" referenced in foreign key constraint does not exist`, '42703');
      return { name: `${st.rel.name}_${f.col}_fkey`, table: k, col: f.col, ref: rk, refcol };
    });
    const uniq = [...st.cols.filter((c) => c.unique).map((c) => [c.n]), ...st.uniq].map((u) => ({ name: `${st.rel.name}_${u.join('_')}_key`, cols: u }));
    ctx.db.rels[k] = { kind: 'table', schema, name: st.rel.name, size: '8 kB', cols, rows: [], comment: '', uniq, checks: [], idx: uniq.map((u) => ({ ...u, unique: true })), seq: 0 };
    ctx.db.fks.push(...fks);
    return { tag: 'CREATE TABLE' };
  },
  comment: (st, ctx) => {
    const [, rel] = findRel(ctx, st.rel);
    if (st.col) { const c = rel.cols?.find((x) => x.n === st.col); if (!c) throw new SqlErr(`column "${st.col}" of relation "${rel.name}" does not exist`, '42703'); c.cm = st.text; } else rel.comment = st.text;
    return { tag: 'COMMENT' };
  },
  alter: (st, ctx) => {
    const [k, rel] = findRel(ctx, st.rel, !st.ifExists);
    if (!rel) return { tag: 'ALTER TABLE', notices: [`relation "${st.rel.name}" does not exist, skipping`] };
    if (rel.kind !== 'table') throw new SqlErr(`"${rel.name}" is not a table`, '42809');
    const a = st.act, ci = (n, must = true) => { const i = rel.cols.findIndex((c) => c.n === n); if (i < 0 && must) throw new SqlErr(`column "${n}" of relation "${rel.name}" does not exist`, '42703'); return i; };
    const notices = [];
    const viewsOn = (col) => deps(ctx.db, k).filter((v) => new RegExp(`\\b${col}\\b`).test(ctx.db.rels[v].sql));
    switch (a.op) {
      case 'addcol': {
        if (ci(a.col.n, false) >= 0) { if (a.ine) return { tag: 'ALTER TABLE', notices: [`column "${a.col.n}" of relation "${rel.name}" already exists, skipping`] }; throw new SqlErr(`column "${a.col.n}" of relation "${rel.name}" already exists`, '42701'); }
        checkType(ctx, a.col);
        if (a.col.pk && rel.cols.some((c) => c.pk)) throw new SqlErr(`multiple primary keys for table "${rel.name}" are not allowed`, '42P16');
        const c = { n: a.col.n, t: a.col.t, d: a.col.d, pk: a.col.pk, nn: a.col.nn, auto: a.col.auto, def: a.col.def, cm: '' };
        rel.cols.push(c);
        if (c.auto) rel.seq = Math.max(rel.seq, 0);
        rel.rows = rel.rows.map((r) => [...r, coerce(defaultOf(c, rel, ctx), c, ctx, rel)]);
        if (c.nn && rel.rows.some((r) => r.at(-1) === null)) throw new SqlErr(`column "${c.n}" of relation "${rel.name}" contains null values`, '23502');
        if (a.col.fk) { const [rk, r] = findRel(ctx, a.col.fk.ref); ctx.db.fks.push({ name: `${rel.name}_${c.n}_fkey`, table: k, col: c.n, ref: rk, refcol: a.col.fk.refcol ?? r.cols.find((x) => x.pk)?.n }); }
        checkRel(ctx, k, rel.rows);
        break;
      }
      case 'dropcol': {
        const i = ci(a.n, !a.ie); if (i < 0) return { tag: 'ALTER TABLE', notices: [`column "${a.n}" of relation "${rel.name}" does not exist, skipping`] };
        const refd = rel.cols[i].pk ? relsFrom(ctx.db, k) : [], vs = viewsOn(a.n);
        if ((refd.length || vs.length) && !a.cascade) throw new SqlErr(`cannot drop column ${a.n} of table ${k} because other objects depend on it`, '2BP01', { detail: [...refd.map((f) => `constraint ${f.name} on table ${f.table} depends on index ${rel.name}_pkey`), ...vs.map((v) => `view ${v} depends on column ${a.n} of table ${k}`)].join('\n'), hint: 'Use DROP ... CASCADE to drop the dependent objects too.' });
        for (const v of vs) { notices.push(`drop cascades to view ${v}`); delete ctx.db.rels[v]; }
        ctx.db.fks = ctx.db.fks.filter((f) => !(f.table === k && f.col === a.n) && !(refd.includes(f)));
        rel.cols.splice(i, 1); rel.rows = rel.rows.map((r) => r.filter((_, j) => j !== i));
        rel.uniq = rel.uniq.filter((u) => !u.cols.includes(a.n)); rel.checks = rel.checks.filter((c) => c.col !== a.n); rel.idx = rel.idx.filter((x) => !x.cols.includes(a.n));
        break;
      }
      case 'renamecol': {
        const i = ci(a.from); if (ci(a.to, false) >= 0) throw new SqlErr(`column "${a.to}" of relation "${rel.name}" already exists`, '42701');
        rel.cols[i].n = a.to;
        for (const f of ctx.db.fks) { if (f.table === k && f.col === a.from) f.col = a.to; if (f.ref === k && f.refcol === a.from) f.refcol = a.to; }
        for (const u of [...rel.uniq, ...rel.idx]) u.cols = u.cols.map((c) => (c === a.from ? a.to : c));
        for (const c of rel.checks) if (c.col === a.from) c.col = a.to;
        // ponytail: views are kept as text, so the rename is a word replace in the views on this table (PostgreSQL keeps parsed views)
        for (const v of viewsOn(a.from)) ctx.db.rels[v].sql = ctx.db.rels[v].sql.replace(new RegExp(`\\b${a.from}\\b`, 'g'), a.to);
        break;
      }
      case 'renametable': {
        const nk = `${rel.schema}.${a.to}`; if (ctx.db.rels[nk]) throw new SqlErr(`relation "${a.to}" already exists`, '42P07');
        for (const v of deps(ctx.db, k)) ctx.db.rels[v].sql = ctx.db.rels[v].sql.replace(new RegExp(`\\b${k.replace('.', '\\.')}\\b`, 'g'), nk);
        delete ctx.db.rels[k]; rel.name = a.to; ctx.db.rels[nk] = rel;
        for (const f of ctx.db.fks) { if (f.table === k) f.table = nk; if (f.ref === k) f.ref = nk; }
        break;
      }
      case 'type': {
        const i = ci(a.n), c = rel.cols[i], nc = { ...c, t: a.ty.t, d: a.ty.d };
        checkType(ctx, nc);
        rel.rows = rel.rows.map((r) => { const n = [...r]; n[i] = coerce(r[i] === null ? null : typeof r[i] === 'boolean' && !['bool', 'text'].includes(nc.t) ? r[i] : fmt(r[i], c.t), nc, ctx, rel); return n; });
        rel.cols[i] = nc; checkRel(ctx, k, rel.rows);
        break;
      }
      case 'nn': { const i = ci(a.n); if (a.on && rel.rows.some((r) => r[i] === null)) throw new SqlErr(`column "${a.n}" of relation "${rel.name}" contains null values`, '23502'); if (!a.on && rel.cols[i].pk) throw new SqlErr(`column "${a.n}" is in a primary key`, '42P16'); rel.cols[i].nn = a.on; break; }
      case 'default': { const i = ci(a.n); if (a.def) compile(new Parser(a.def).expr(), { sc: [], ctx, aggOk: false, where: 'DEFAULT expressions' }); rel.cols[i].def = a.def; break; }
      case 'identity': { const c = rel.cols[ci(a.n)]; if (a.on && !INT.has(c.t)) throw new SqlErr(`identity column type must be smallint, integer, or bigint`, '22023'); if (a.on && !c.nn) throw new SqlErr(`column "${c.n}" of relation "${rel.name}" must be declared NOT NULL before identity can be added`, '55000'); c.auto = a.on; if (a.on) { const i = ci(a.n); rel.seq = Math.max(0, ...rel.rows.map((r) => r[i] ?? 0)); } break; }
      case 'addpk': {
        if (rel.cols.some((c) => c.pk)) throw new SqlErr(`multiple primary keys for table "${rel.name}" are not allowed`, '42P16');
        for (const n of a.cols) { const c = rel.cols[ci(n)]; c.pk = true; c.nn = true; }
        checkRel(ctx, k, rel.rows);
        break;
      }
      case 'addfk': {
        if (ci(a.col) < 0) break;
        const [rk, r] = findRel(ctx, a.ref);
        if (r.kind !== 'table') throw new SqlErr(`referenced relation "${r.name}" is not a table`, '42809');
        const refcol = a.refcol ?? r.cols.find((c) => c.pk)?.n;
        if (!refcol || !(r.cols.find((c) => c.n === refcol)?.pk && r.cols.filter((c) => c.pk).length === 1 || r.uniq.some((u) => u.cols.length === 1 && u.cols[0] === refcol)))
          throw new SqlErr(`there is no unique constraint matching given keys for referenced table "${r.name}"`, '42830');
        const name = a.name ?? `${rel.name}_${a.col}_fkey`;
        if (ctx.db.fks.some((f) => f.table === k && f.name === name)) throw new SqlErr(`constraint "${name}" for relation "${rel.name}" already exists`, '42710');
        ctx.db.fks.push({ name, table: k, col: a.col, ref: rk, refcol });
        checkRel(ctx, k, rel.rows);
        break;
      }
      case 'addunique': {
        for (const c of a.cols) ci(c);
        const name = a.name ?? `${rel.name}_${a.cols.join('_')}_key`;
        if (indexes(ctx, rel.schema).some((x) => x.name === name)) throw new SqlErr(`relation "${name}" already exists`, '42P07');
        rel.uniq.push({ name, cols: [...a.cols] }); rel.idx.push({ name, cols: [...a.cols], unique: true });
        checkRel(ctx, k, rel.rows);
        break;
      }
      case 'dropcon': {
        if (a.name === `${rel.name}_pkey` && rel.cols.some((c) => c.pk)) {
          const refd = relsFrom(ctx.db, k);
          if (refd.length && !a.cascade) throw new SqlErr(`cannot drop constraint ${a.name} on table ${k} because other objects depend on it`, '2BP01', { detail: refd.map((f) => `constraint ${f.name} on table ${f.table} depends on index ${a.name}`).join('\n'), hint: 'Use DROP ... CASCADE to drop the dependent objects too.' });
          ctx.db.fks = ctx.db.fks.filter((f) => !refd.includes(f)); rel.cols.forEach((c) => { c.pk = false; });
        } else if (ctx.db.fks.some((f) => f.table === k && f.name === a.name)) ctx.db.fks = ctx.db.fks.filter((f) => !(f.table === k && f.name === a.name));
        else if (rel.uniq.some((u) => u.name === a.name)) { rel.uniq = rel.uniq.filter((u) => u.name !== a.name); rel.idx = rel.idx.filter((x) => x.name !== a.name); }
        else if (rel.checks.some((c) => c.name === a.name)) rel.checks = rel.checks.filter((c) => c.name !== a.name);
        else if (a.ie) notices.push(`constraint "${a.name}" of relation "${rel.name}" does not exist, skipping`);
        else throw new SqlErr(`constraint "${a.name}" of relation "${rel.name}" does not exist`, '42704');
        break;
      }
    }
    return { tag: 'ALTER TABLE', notices };
  },
};
function checkType(ctx, c) { if (/^[a-z_]+(\.[a-z_]+)?$/.test(c.d) && !['text', 'boolean', 'date', 'jsonb', 'json', 'uuid', 'integer', 'bigint', 'smallint', 'real', 'regclass'].includes(c.d) && !enumVals(ctx, c.d)) throw new SqlErr(`type "${c.d}" does not exist`, '42704', { pos: c.p ?? null }); if (enumVals(ctx, c.d) && !ctx.db.types[c.d]) c.d = Object.keys(ctx.db.types).find((k) => k.endsWith(`.${c.d}`)); }

// Runs one statement on ctx.db. A statement that fails leaves the database as it was.
export function execute(st, ctx) {
  if (typeof st === 'string') st = parse(st);
  const run = EXEC[st.type];
  if (!classify(st).writes) return run(st, ctx);
  const snap = structuredClone(ctx.db);
  try { return run(st, ctx); } catch (e) { for (const k of Object.keys(ctx.db)) delete ctx.db[k]; Object.assign(ctx.db, snap); throw e; }
}
// A SELECT with an extra condition (the result panel's WHERE box), or without its LIMIT (Count).
export function wrapSelect(st, { where = '', count = false } = {}) {
  const inner = { ...st, ...(count ? { limit: null, offset: 0, order: [] } : {}) };
  const cond = where.trim() ? new Parser(`select * from x where ${where}`).select().where : null;
  return { type: 'select', distinct: false, items: count ? [{ e: { t: 'fn', name: 'count', args: [], star: true } }] : [{ star: true }], from: [{ sub: inner, alias: 'result' }], where: cond, group: [], having: null, order: [], limit: null, offset: 0 };
}

// ---------------------------------------------------------------- Definitions shown in source tabs.
export function ddlOf(db, k) {
  const r = db.rels[k];
  if (r.kind === 'view') return `CREATE OR REPLACE VIEW ${k} AS\n${r.sql};\n` + (r.comment ? `\nCOMMENT ON VIEW ${k} IS '${r.comment.replace(/'/g, "''")}';\n` : '');
  if (r.kind === 'matview') return `CREATE MATERIALIZED VIEW ${k} AS\n${r.sql}\nWITH DATA;\n`;
  const lines = r.cols.map((c) => `    ${c.n} ${c.d}${c.auto ? ' GENERATED BY DEFAULT AS IDENTITY' : ''}${c.def ? ` DEFAULT ${c.def}` : ''}${c.nn ? ' NOT NULL' : ''}`);
  const pk = r.cols.filter((c) => c.pk).map((c) => c.n);
  if (pk.length) lines.push(`    CONSTRAINT ${r.name}_pkey PRIMARY KEY (${pk.join(', ')})`);
  for (const u of r.uniq) lines.push(`    CONSTRAINT ${u.name} UNIQUE (${u.cols.join(', ')})`);
  for (const c of r.checks) lines.push(`    CONSTRAINT ${c.name} CHECK ((${c.col} ${c.op} ${c.v}))`);
  let out = `CREATE TABLE ${k} (\n${lines.join(',\n')}\n);\n`;
  for (const f of db.fks.filter((x) => x.table === k)) out += `\nALTER TABLE ONLY ${k}\n    ADD CONSTRAINT ${f.name} FOREIGN KEY (${f.col}) REFERENCES ${f.ref}(${f.refcol});\n`;
  for (const x of r.idx.filter((i) => !r.uniq.some((u) => u.name === i.name))) out += `\nCREATE ${x.unique ? 'UNIQUE ' : ''}INDEX ${x.name} ON ${k} USING btree (${x.cols.join(', ')});\n`;
  if (r.comment) out += `\nCOMMENT ON TABLE ${k} IS '${r.comment.replace(/'/g, "''")}';\n`;
  for (const c of r.cols.filter((x) => x.cm)) out += `\nCOMMENT ON COLUMN ${k}.${c.n} IS '${c.cm.replace(/'/g, "''")}';\n`;
  return out;
}
export const fnSource = (db, k) => { const f = db.fns[k]; return `CREATE OR REPLACE FUNCTION ${k}(${f.args.map((a) => a.join(' ')).join(', ')})\n RETURNS ${f.returns}\n LANGUAGE sql\n STABLE\nAS $function$\n    ${f.body}\n$function$;\n`; };
export const enumSource = (db, k) => `CREATE TYPE ${k} AS ENUM (\n${db.types[k].map((v) => `    '${v}'`).join(',\n')}\n);\n`;
export const seqSource = (db, k) => {
  const r = db.rels[k], c = r.cols.find((x) => x.auto);
  return `-- The identity sequence of ${k}.${c.n}\nCREATE SEQUENCE ${k}_${c.n}_seq\n    AS ${c.d}\n    START WITH 1\n    INCREMENT BY 1\n    NO MINVALUE\n    NO MAXVALUE\n    CACHE 1;\n\n-- Last value given: ${r.seq || 'none yet'}.\n`;
};

// ---------------------------------------------------------------- Self-check (node or ?kui-check).
export function selfCheck() {
  const fresh = () => ({ db: pristine().kerno, path: ['shop', 'public'] });
  let ctx = fresh();
  const run = (q) => execute(q, ctx), n = (q) => run(q).rows.length, one = (q) => run(q).rows[0][0];
  const eq = (got, want, what) => { if (JSON.stringify(got) !== JSON.stringify(want)) throw new Error(`kui self-check: ${what}: got ${JSON.stringify(got)}, expected ${JSON.stringify(want)}`); };
  const fails = (q, code) => { try { run(q); } catch (e) { if (!(e instanceof SqlErr)) throw e; if (code !== undefined && e.code !== code) throw new Error(`kui self-check: "${q}" failed with ${e.code} (${e.message}), expected ${code}`); return e; } throw new Error(`kui self-check: "${q}" should fail`); };
  const O = ctx.db.rels['shop.orders'].rows;
  eq(n('SELECT * FROM shop.customers'), 20, 'select *');
  eq(n("select id from shop.orders where status = 'shipped'"), O.filter((r) => r[2] === 'shipped').length, 'where =');
  eq(run('SELECT o.id, c.full_name FROM shop.orders o JOIN shop.customers c ON c.id = o.customer_id ORDER BY o.placed_at DESC LIMIT 50').rows[0][1], 'Grace Lovelace', 'join + order desc');
  eq(n('SELECT * FROM shop.products ORDER BY price DESC LIMIT 5 OFFSET 2'), 5, 'limit offset');
  eq(n("select name from shop.products where name ilike '%mug%'"), 1, 'ilike');
  eq(one('select count(*) from shop.orders'), 25, 'count(*)');
  const byStatus = run('select status, count(*) from shop.orders group by status order by 2 desc, 1');
  eq(byStatus.rows.reduce((s, r) => s + r[1], 0), 25, 'group by counts add up');
  eq(byStatus.cols.map((c) => c.n), ['status', 'count'], 'group by column names');
  eq(one('select sum(stock) from shop.products where is_active'), [12, 4, 36, 220, 15, 9, 18, 27, 6, 40, 64, 58, 30, 75].reduce((a, b) => a + b, 0), 'sum + bool where');
  eq(run("select currency, round(avg(total), 2) as avg_total from shop.orders group by currency having count(*) > 3 order by currency").rows.length > 0, true, 'having + round(avg)');
  eq(one('select count(distinct customer_id) from shop.orders'), 20, 'count distinct');
  eq(n('select distinct currency from shop.orders'), 3, 'distinct');
  eq(one("select upper(full_name) || ' <' || lower(email) || '>' from shop.customers where id = 1"), 'GRACE LOVELACE <customer1@example.com>', 'concat + functions');
  eq(n('select * from shop.orders where total between 100 and 300 and (currency = \'EUR\' or currency = \'GBP\') and notes is null'), O.filter((r) => r[5] >= 100 && r[5] <= 300 && (r[6] === 'EUR' || r[6] === 'GBP') && r[7] === null).length, 'between / or / is null');
  eq(n('select * from shop.customers c left join shop.orders o on o.customer_id = c.id and o.status = \'refunded\''), 20 + O.filter((r) => r[2] === 'refunded').length - new Set(O.filter((r) => r[2] === 'refunded').map((r) => r[1])).size, 'left join keeps every customer');
  eq(one('select 1 + 2 * 3'), 7, 'select without from');
  eq(one('select 7 / 2'), 3, 'integer division');
  eq(String(one('select version()')).includes('demo'), true, 'version() says it is the demo');
  eq(n('select * from shop.order_totals'), 25, 'view runs its definition');
  eq(one('select count(*) from shop.orders where customer_id in (select id from shop.customers where is_active)'), O.filter((r) => ctx.db.rels['shop.customers'].rows.find((c) => c[0] === r[1])[4]).length, 'IN subquery');
  fails('select full_name, count(*) from shop.customers', '42803');
  fails('select * from shop.nope', '42P01');
  fails('select nope from shop.orders', '42703');
  fails('select id from shop.orders o join shop.customers c on c.id = o.customer_id', '42702');
  eq(fails('select * from shop.orders natural join shop.customers').message.includes('NATURAL JOIN'), true, 'unsupported syntax is refused plainly');
  // Part B: what a developer types in the first minute.
  eq(n('select id from shop.orders union all select id from shop.orders'), 50, 'UNION ALL');
  eq(run('select status from shop.orders union select status from shop.orders order by 1 desc limit 2').rows, [['shipped'], ['refunded']], 'UNION dedupes, ORDER BY and LIMIT on the output');
  eq(n('select customer_id from shop.orders intersect select id from shop.customers where id < 4'), 3, 'INTERSECT');
  eq(n('select id from shop.customers except select customer_id from shop.orders'), 0, 'EXCEPT');
  fails('select id from shop.orders union select id, status from shop.orders', '42601');
  eq(one('with big as (select * from shop.orders where total > 200), n as (select count(*) as c from big) select c from n'), O.filter((r) => r[5] > 200).length, 'WITH, a CTE reading another');
  fails('with x as (delete from shop.orders) select 1');
  eq(one("select count(*) filter (where status = 'paid') from shop.orders"), O.filter((r) => r[2] === 'paid').length, 'FILTER');
  eq(one("select c.full_name from shop.customers c where exists (select 1 from shop.orders o where o.customer_id = c.id and o.total > 400) order by c.id"), ctx.db.rels['shop.customers'].rows[Math.min(...O.filter((r) => r[5] > 400).map((r) => r[1])) - 1][2], 'correlated EXISTS');
  eq(n('select id from shop.customers c where not exists (select 1 from shop.orders o where o.customer_id = c.id)'), 0, 'NOT EXISTS');
  eq(one('select (select count(*) from shop.orders o where o.customer_id = c.id) from shop.customers c where id = 1'), O.filter((r) => r[1] === 1).length, 'correlated scalar subquery');
  eq(one("select date_trunc('month', timestamptz '2024-07-03 10:40:00+00')"), '2024-07-01 00:00:00+00', 'date_trunc');
  eq(run("select extract(year from date '2024-07-03'), date_part('dow', date '2024-07-03'), extract(epoch from timestamptz '1970-01-02 00:00:00+00')").rows[0], [2024, 3, 86400], 'extract / date_part');
  eq(one("select timestamptz '2024-01-31 08:00:00+00' + interval '1 month'"), '2024-02-29 08:00:00+00', 'interval months clamp to the month end');
  eq(one("select date '2024-07-03' - date '2024-06-30'"), 3, 'date - date');
  eq(one("select timestamp '2024-07-03 12:00:00' - timestamp '2024-07-01 10:30:00'"), '2 days 01:30:00', 'timestamp difference');
  eq(String(one("select now() - interval '2 hours' < now()")), 'true', 'now() - interval');
  eq(run('select id, shipped_at from shop.orders order by shipped_at nulls first, id limit 1').rows[0][1], null, 'NULLS FIRST');
  eq(one("select string_agg(sku, ',') from shop.products where id < 3"), 'KR-1001,KR-1002', 'string_agg');
  const w = run('select id, currency, row_number() over (partition by currency order by total desc) as rn, rank() over (order by currency) as rk, sum(total) over (partition by currency) as s from shop.orders order by currency, rn');
  eq([w.rows[0][2], w.rows[1][2], w.rows[0][3], w.rows.at(-1)[3]], [1, 2, 1, 25 - O.filter((r) => r[6] === 'USD').length + 1], 'row_number / rank');
  eq(w.rows[0][4], Math.round(O.filter((r) => r[6] === w.rows[0][1]).reduce((x, r) => x + r[5], 0) * 100) / 100, 'sum() over (partition by)');
  fails('select id from shop.orders where row_number() over () > 1', '42P20');
  eq(run("select table_name from information_schema.tables where table_schema = 'shop' and table_type = 'VIEW'").rows, [['order_totals']], 'information_schema.tables');
  eq(one("select data_type from information_schema.columns where table_name = 'orders' and column_name = 'status'"), 'USER-DEFINED', 'information_schema.columns');
  eq(n("select * from pg_tables where schemaname = 'shop'"), 4, 'pg_catalog.pg_tables on the search path');
  fails("insert into information_schema.tables values ('x')", '55000');
  fails("update shop.customers set preferences = 'not json' where id = 1", '22P02');
  eq(fails('\\dt').message.includes('psql'), true, 'psql meta-commands answer with a hint');
  eq(one("select '{\"a\": {\"b\": [1, 2]}}'::jsonb -> 'a' ->> 'b'"), '[1, 2]', 'jsonb -> and ->>');
  // Writes.
  eq(run('update shop.products set stock = 0 where id = 3').affected, 1, 'update count');
  eq(one('select stock from shop.products where id = 3'), 0, 'update applied');
  eq(run('update shop.products set price = price * 2 where price < 10 returning id, price').rows.length, 1, 'update returning');
  const ins = run("insert into shop.customers (email, full_name) values ('new@example.com', 'New Person'), ('two@example.com', 'Two') returning id, is_active, tags");
  eq([ins.affected, ins.rows[0]], [2, [21, true, '{}']], 'insert with identity and defaults');
  fails("insert into shop.customers (email) values ('x@example.com')", '23502');
  fails("insert into shop.customers (id, email, full_name) values (1, 'y@example.com', 'Dup')", '23505');
  fails("insert into shop.orders (customer_id, total) values (999, 10)", '23503');
  fails("update shop.orders set status = 'lost' where id = 5000", '22P02');
  fails('delete from shop.customers where id = 1', '23503');
  fails('update shop.products set price = -1 where id = 1', '23514');
  eq(one('select price from shop.products where id = 1'), 64, 'failed update changed nothing');
  eq(run("delete from shop.order_items where order_id = 5000").affected, 2, 'delete count');
  fails('truncate shop.orders', '0A000');
  eq(run('truncate shop.order_items').tag, 'TRUNCATE TABLE', 'truncate');
  fails('drop table shop.customers', '2BP01');
  run('alter table shop.products add column weight_kg numeric(6,2)');
  eq(run('select weight_kg from shop.products limit 1').rows[0], [null], 'add column');
  run('alter table shop.products rename column weight_kg to weight');
  run('alter table shop.products drop column weight');
  run('create table public.notes (id bigint generated by default as identity primary key, body text not null)');
  eq(run("insert into notes (body) values ('hi') returning id").rows[0][0], 1, 'create table + insert');
  run('drop table notes');
  fails('select * from notes', '42P01');
  run('create index products_stock_idx on shop.products (stock)');
  eq(ctx.db.rels['shop.products'].idx.some((x) => x.name === 'products_stock_idx'), true, 'CREATE INDEX');
  fails('create index products_stock_idx on shop.products (price)', '42P07');
  fails('drop index customers_email_key', '2BP01');
  run('drop index shop.products_stock_idx');
  run('create table public.tags (id bigint primary key, product_id bigint)');
  run('alter table public.tags add constraint tags_product_fk foreign key (product_id) references shop.products (id)');
  fails('insert into public.tags values (1, 999)', '23503');
  fails('alter table public.tags add constraint t2 foreign key (product_id) references shop.products (name)', '42830');
  run('drop table public.tags');
  // Splitting and classes.
  eq(split("select ';' as a; -- one; two\nselect 2;\n/* ; */ select 3").map((s) => s.sql.replace(/\s+/g, ' ')), ["select ';' as a", '-- one; two select 2', '/* ; */ select 3'], 'split skips strings and comments');
  const cls = (q) => { const c = classify(parse(q)); return `${+c.writes}${+c.destructive}`; };
  eq([cls("DELETE FROM shop.orders WHERE status = 'cancelled'"), cls('select 1'), cls('delete from shop.orders'), cls('drop table x'), cls('alter table x drop column y')], ['10', '00', '11', '11', '11'], 'statement classes');
  ctx = fresh();
  eq(run('explain select status, count(*) from shop.orders group by status').plan.n, 'HashAggregate', 'explain plan');
  return 'kui sql self-check ok';
}
