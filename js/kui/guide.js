// "What can I do here?": the demo's own guide (not part of Kerno), a short list of things to try,
// each one a link that does it in the window.
import { A, ACT, R, D, conn, note, cur } from './core.js';
import { esc, ic, btn } from './ui.js';
import { DIALOGS, renderLayer } from './dialogs.js';
import { openData, openQuery, runTab, SAVED0, QDEL } from './views.js';
import { openDesign } from './design.js';
import { openFiltered } from './grid.js';
import { revealRel } from './tree.js';
import { openPal } from './palette.js';

const demo = () => conn('demo');
const table = (k) => { revealRel('demo', 'kerno', k); return openData(demo(), 'kerno', k); };
const STEPS = [
  ['Open a table', 'customers, as a double-click in the tree does', () => table('shop.customers')],
  ['Edit a cell, then review the SQL', 'products: a new stock, then the UPDATE Kerno would run', () => {
    const t = table('shop.products'); t.pend['3|stock'] = 24; R.all(); ACT.review(); note('A pending change on products: Review SQL shows the statement, Apply runs it.');
  }],
  ['Run an aggregate', 'orders by status, with count and sum', () => { const t = openQuery(demo(), SAVED0[1].sql); runTab(t, 'all', false); }],
  ['Explain it', 'the steps the engine took for that query', () => { const t = cur()?.kind === 'query' ? cur() : openQuery(demo(), SAVED0[1].sql); runTab(t, 'explain', false); }],
  ['Jump along a foreign key', 'from an order to its customer', () => {
    table('shop.orders'); const o = demo().dbs.kerno.rels['shop.orders'].rows[0];
    openFiltered(demo(), 'kerno', 'shop.customers', `id = ${o[1]}`, `Order ${o[0]} points to customer ${o[1]}: the arrow in a customer_id cell, or right-click › Go to customers, opens it.`);
  }],
  ['Add a column in the designer', 'products, with the DDL preview', () => openDesign(demo(), 'kerno', 'shop.products', true)],
  ['Export a result', 'CSV, JSON, Markdown or INSERT, with a preview', () => { table('shop.orders'); ACT.dexport(); }],
  ['Open the dashboard', 'sessions, locks, roles, sizes, settings', () => ACT.dashboard()],
  ['Try a DELETE on production', 'it asks twice, and changes nothing', () => {
    const c = conn('prod'); c.connected = true; A.treeDirty = true; const t = openQuery(c, QDEL); runTab(t, 'stmt', false);
  }],
  ['Press ⌘K (Ctrl+K)', 'the command palette', () => openPal()],
];
DIALOGS.guide = () => `<div class="k-dim" data-a="close"></div><div class="k-dlg k-guide" role="dialog" aria-modal="true" aria-labelledby="kui-gd" style="width:520px"><button type="button" class="k-close" data-a="close" aria-label="Close">${ic('x')}</button>`
  + '<h3 id="kui-gd">What can I do here?</h3><p class="k-mut">A guide to this demo window: it is not part of Kerno. Each line does it for you; everything else in the window works too, on sample data in your browser.</p>'
  + `<ol class="k-gl">${STEPS.map(([l, d], i) => `<li><button type="button" data-a="guidego" data-v="${i}"${i ? '' : ' data-first'}><b>${esc(l)}</b><span>${esc(d)}</span>${ic('chev')}</button></li>`).join('')}</ol>`
  + `<div class="k-dfoot"><span class="k-note2">Right-click anything: tree, tabs, cells, headers, the editor.</span>${btn('k-btn', 'Close', 'close')}</div></div>`;
Object.assign(ACT, {
  guide: () => { A.dlg = { kind: 'guide' }; renderLayer(); R.focusDlg(); },
  guidego: (el) => {
    A.dlg = null; renderLayer(); STEPS[+el.dataset.v][2](); R.all();
    if (A.dlg) R.focusDlg(); else if (!A.pal) D.view.querySelector('.k-ta, [data-cell][tabindex="0"], [role="tab"][aria-selected="true"]')?.focus({ preventScroll: true });
  },
});
