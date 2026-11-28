// The sample database of the demo window: schema shop (and a little of analytics), as plain data.
// No DOM here: sql.js and node can load it. A database is { rels, fks, types, fns, schemas }:
//   rels['shop.orders'] = { kind: 'table' | 'view' | 'matview', schema, name, cols, rows, ... }
// Every connection works on its own structuredClone of `pristine()`.

const pad = (n) => String(n).padStart(2, '0');
// A column: n name, t short type (the grid's), d declared type, pk, nn (NOT NULL), def (SQL text), auto (identity).
const col = (n, t, d, f = '', def = null) => ({ n, t, d, pk: f === 'pk', nn: f !== '', auto: f === 'pk' && /int/.test(t), def, cm: '' });

const NAMES = ['Grace Lovelace', 'Ada Perlman', 'Frances Hamilton', 'Edsger Lovelace', 'Radia Perlman', 'Ken Ritchie', 'Barbara Hopper', 'Dennis Dijkstra', 'Alan Kay', 'Margaret Hamilton', 'Donald Knuth', 'Barbara Liskov', 'Ken Thompson', 'Niklaus Wirth', 'Leslie Lamport', 'Tony Hoare', 'John McCarthy', 'Hedy Lamarr', 'Katherine Johnson', 'Linus Torvalds'];
const PRODUCTS = [['Pour-over kettle', 64, 12], ['Burr grinder', 189, 4], ['Espresso cups, set of 2', 24.9, 36], ['Paper filters, 100', 6.5, 220], ['Glass carafe', 32, 15], ['Coffee scale', 45, 9], ['Cold brew jar', 28, 18], ['Milk jug', 19.5, 27], ['Tamper', 39, 6], ['Knock box', 27, 11], ['Travel mug', 22, 40], ['Ethiopia Guji, 250 g', 14.5, 64], ['Colombia Huila, 250 g', 13, 58], ['Decaf blend, 250 g', 12, 30], ['Cleaning tablets', 11.9, 75]];
export const STATUS = ['pending', 'paid', 'shipped', 'delivered', 'cancelled', 'refunded'];
// The first eight orders are the ones of the reference capture.
const ST0 = ['shipped', 'paid', 'pending', 'refunded', 'cancelled', 'delivered', 'delivered', 'shipped'];
const TOT0 = [19.36, 167.1, 351.55, 254.61, 146.64, 285.5, 501.03, 478.09], CUR0 = ['EUR', 'GBP', 'USD', 'EUR', 'EUR', 'GBP', 'USD', 'EUR'];
const NOTE = 'Leave at the door. If nobody answers, ring the neighbour at number 12: they have agreed to take parcels for us.\nPlease do not leave it in the rain, and call +33 6 12 40 10 71 before 18:00 if the courier needs a code.';
const stamp = (d, tz) => d.toISOString().slice(0, 19).replace('T', ' ') + (tz ? '+00' : '');

const table = (schema, name, size, cols, rows, extra = {}) => ({ kind: 'table', schema, name, size, cols, rows, comment: '', uniq: [], checks: [], idx: [], ...extra,
  seq: Math.max(0, ...rows.map((r) => (typeof r[0] === 'number' ? r[0] : 0))) });

function build() {
  const customers = table('shop', 'customers', '16 kB', [col('id', 'int8', 'bigint', 'pk'), col('email', 'text', 'text', 'nn'), col('full_name', 'text', 'text', 'nn'), col('phone', 'varchar', 'character varying(32)'), col('is_active', 'bool', 'boolean', 'nn', 'true'), col('tags', 'text[]', 'text[]', 'nn', "'{}'::text[]"), col('created_at', 'timestamptz', 'timestamp with time zone', 'nn', 'now()'), col('preferences', 'jsonb', 'jsonb')],
    NAMES.map((name, i) => [i + 1, `customer${i + 1}@example.com`, name, i % 3 === 2 ? null : `+33 6 ${12 + i} ${40 + i} ${10 + 2 * i} ${71 - i}`, i % 7 !== 6, ['{vip}', '{}', '{newsletter}', '{vip,wholesale}', '{wholesale}'][i % 5], `2024-0${1 + (i % 6)}-${pad(3 + i)} 09:${pad((i * 7) % 60)}:00+00`,
      i % 5 === 4 ? null : `{"grind": "${['filter', 'espresso', 'whole'][i % 3]}", "language": "${['fr', 'de', 'es', 'en'][i % 4]}", "marketing": ${i % 2 === 0}}`]),
    { uniq: [{ name: 'customers_email_key', cols: ['email'] }], idx: [{ name: 'customers_email_key', cols: ['email'], unique: true }] });
  const orders = table('shop', 'orders', '24 kB', [col('id', 'int8', 'bigint', 'pk'), col('customer_id', 'int8', 'bigint', 'nn'), col('status', 'order_status', 'shop.order_status', 'nn', "'pending'::shop.order_status"), col('placed_at', 'timestamptz', 'timestamp with time zone', 'nn', 'now()'), col('shipped_at', 'timestamp', 'timestamp without time zone'), col('total', 'numeric', 'numeric(10,2)', 'nn'), col('currency', 'bpchar', 'character(3)', 'nn', "'EUR'::bpchar"), col('notes', 'text', 'text')],
    Array.from({ length: 25 }, (_, k) => {
      const placed = new Date(Date.UTC(2024, 6, 3, 0, 40) - k * 53 * 60000), status = ST0[k] ?? STATUS[(k * 5) % 6];
      return [5000 - k, (k % 20) + 1, status, stamp(placed, true), /shipped|delivered/.test(status) ? stamp(new Date(+placed + 864e5)) : null,
        TOT0[k] ?? Math.round(2000 + ((k * 7919) % 48000)) / 100, CUR0[k] ?? ['EUR', 'EUR', 'USD', 'GBP'][k % 4], k % 6 === 4 ? (k === 4 ? NOTE : 'Leave at the door') : null];
    }),
    { checks: [{ name: 'orders_total_check', col: 'total', op: '>=', v: 0 }], idx: [{ name: 'orders_customer_id_idx', cols: ['customer_id'] }, { name: 'orders_placed_at_idx', cols: ['placed_at'] }] });
  const items = table('shop', 'order_items', '16 kB', [col('id', 'int8', 'bigint', 'pk'), col('order_id', 'int8', 'bigint', 'nn'), col('product_id', 'int8', 'bigint', 'nn'), col('quantity', 'int4', 'integer', 'nn', '1'), col('unit_price', 'numeric', 'numeric(10,2)', 'nn')],
    Array.from({ length: 25 }, (_, i) => [i + 1, 5000 - (i % 15), ((i * 4) % 15) + 1, (i % 3) + 1, PRODUCTS[(i * 4) % 15][1]]),
    { checks: [{ name: 'order_items_quantity_check', col: 'quantity', op: '>', v: 0 }], idx: [{ name: 'order_items_order_id_idx', cols: ['order_id'] }] });
  const products = table('shop', 'products', '16 kB', [col('id', 'int8', 'bigint', 'pk'), col('sku', 'text', 'text', 'nn'), col('name', 'text', 'text', 'nn'), col('price', 'numeric', 'numeric(10,2)', 'nn'), col('stock', 'int4', 'integer', 'nn', '0'), col('is_active', 'bool', 'boolean', 'nn', 'true')],
    PRODUCTS.map(([name, price, stock], i) => [i + 1, `KR-${1001 + i}`, name, price, stock, i !== 9]),
    { uniq: [{ name: 'products_sku_key', cols: ['sku'] }], idx: [{ name: 'products_sku_key', cols: ['sku'], unique: true }],
      checks: [{ name: 'products_price_check', col: 'price', op: '>=', v: 0 }, { name: 'products_stock_check', col: 'stock', op: '>=', v: 0 }] });
  const daily = table('analytics', 'daily_revenue', '8 kB', [col('day', 'date', 'date', 'pk'), col('orders', 'int4', 'integer', 'nn', '0'), col('revenue', 'numeric', 'numeric(12,2)', 'nn', '0')],
    Array.from({ length: 30 }, (_, i) => [new Date(Date.UTC(2024, 5, 4 + i)).toISOString().slice(0, 10), 8 + ((i * 7) % 13), Math.round(90000 + ((i * 7919) % 120000)) / 100]));
  daily.cols[0].auto = false;
  const rels = Object.fromEntries([customers, orders, items, products, daily].map((t) => [`${t.schema}.${t.name}`, t]));
  // Views are SQL that the demo's own engine runs: their data tab and their source tab say the same thing.
  rels['shop.order_totals'] = { kind: 'view', schema: 'shop', name: 'order_totals', comment: '',
    sql: 'SELECT o.id AS order_id, o.customer_id, o.status, count(i.id) AS items,\n       coalesce(sum(i.quantity * i.unit_price), 0) AS items_total, o.total\nFROM shop.orders o\nLEFT JOIN shop.order_items i ON i.order_id = o.id\nGROUP BY o.id, o.customer_id, o.status, o.total' };
  rels['shop.monthly_revenue'] = { kind: 'matview', schema: 'shop', name: 'monthly_revenue', size: '8 kB', comment: '', rows: null, cols: null,
    sql: "SELECT substr(placed_at::text, 1, 7) AS month, count(*) AS orders, sum(total) AS revenue\nFROM shop.orders\nWHERE status NOT IN ('cancelled', 'refunded')\nGROUP BY 1" };
  return {
    schemas: ['analytics', 'public', 'shop'],
    rels,
    fks: [
      { name: 'orders_customer_id_fkey', table: 'shop.orders', col: 'customer_id', ref: 'shop.customers', refcol: 'id' },
      { name: 'order_items_order_id_fkey', table: 'shop.order_items', col: 'order_id', ref: 'shop.orders', refcol: 'id' },
      { name: 'order_items_product_id_fkey', table: 'shop.order_items', col: 'product_id', ref: 'shop.products', refcol: 'id' },
    ],
    types: { 'shop.order_status': [...STATUS] },
    // A function is a SELECT whose parameter the engine replaces by the argument's literal.
    fns: { 'shop.customer_lifetime_value': { args: [['p_customer_id', 'bigint']], returns: 'numeric', t: 'numeric',
      body: "SELECT coalesce(sum(total), 0)\n    FROM shop.orders\n    WHERE customer_id = p_customer_id\n      AND status NOT IN ('cancelled', 'refunded')" } },
  };
}

// The database "postgres" of the same server: an empty public schema.
const emptyDb = () => ({ schemas: ['public'], rels: {}, fks: [], types: {}, fns: {} });

const PRISTINE = { kerno: build(), postgres: emptyDb() };
// A fresh copy of the server's databases, for a connection or for "Reset sample data".
export const pristine = () => structuredClone(PRISTINE);
// The sizes the tree and the dashboard show for the server's databases.
export const DB_SIZES = { kerno: '8.2 MB', postgres: '7.3 MB' };
export const SERVER_VERSION = 'PostgreSQL 17 (sample database of the Kerno demo window, running in your browser: no server)';
