// One popup menu for every menu of the window: context menus, toolbar dropdowns, pickers.
// openMenu(items, at, opts): `at` is an element (the menu opens under it) or [x, y] in window units.
// An item: { label, act(), dis, check (true/false: a checkable item), kbd, sub: [items] } ; 0 is a separator,
// { head: 'Label' } a section label. Arrow keys move, Right/Left open and close a submenu, Escape closes.
import { A, ACT, D } from './core.js';
import { esc, ic } from './ui.js';

const levels = []; let back = null, quietMenu = false;

export function openMenu(items, at, { label = '', quiet = false } = {}) {
  closeMenu(false);
  back = document.activeElement && D.root.contains(document.activeElement) ? document.activeElement : null;
  quietMenu = quiet;
  open(0, items, at, label);
  if (!quiet) focusFirst(0);
}
const isOpen = () => levels.length > 0;
export { isOpen as menuOpen };

function open(lv, items, at, label) {
  levels.splice(lv).forEach((l) => l.el.remove());
  const el = document.createElement('div');
  el.className = 'k-menu'; el.setAttribute('role', 'menu'); if (label) el.setAttribute('aria-label', label);
  el.innerHTML = items.map((it, i) => {
    if (!it) return '<hr>';
    if (it.head) return `<div class="k-mh" role="presentation">${esc(it.head)}</div>`;
    const role = it.check === undefined ? 'menuitem' : it.radio ? 'menuitemradio' : 'menuitemcheckbox';
    return `<button type="button" role="${role}" tabindex="-1" data-a="mi" data-v="${lv}:${i}"${it.dis ? ' aria-disabled="true"' : ''}${it.check !== undefined ? ` aria-checked="${!!it.check}"` : ''}${it.sub ? ' aria-haspopup="menu"' : ''}${it.title ? ` title="${esc(it.title)}"` : ''}>`
      + `<span class="ck">${it.check ? ic('check') : ''}</span><span class="lb">${esc(it.label)}</span>${it.kbd ? `<kbd>${esc(it.kbd)}</kbd>` : ''}${it.sub ? ic('chev', 'sub') : ''}</button>`;
  }).join('');
  D.mlayer.append(el);
  levels.push({ el, items });
  place(el, at);
  A.menu = true;
}
// Keeps the menu inside the window: below or above its anchor, left-aligned or shifted.
function place(el, at) {
  const W = parseFloat(D.root.style.width), H = parseFloat(D.root.style.height);
  let x, y, top = null, left = null;
  const sub = !Array.isArray(at) && !!at.closest('.k-menu');
  if (Array.isArray(at)) [x, y] = at;
  else { const r = at.getBoundingClientRect(), [l, t] = D.local(r.left, r.top), [rr, b] = D.local(r.right, r.bottom); left = l; x = sub ? rr - 2 : l; y = sub ? t - 5 : b + 2; top = sub ? null : t; }
  const w = el.offsetWidth, h = el.offsetHeight;
  if (x + w > W - 6) x = Math.max(6, sub ? left - w + 2 : W - w - 6);
  if (y + h > H - 6) y = top !== null && top - h - 2 > 34 ? top - h - 2 : Math.max(34, H - h - 6);
  el.style.left = `${x}px`; el.style.top = `${y}px`;
}
function focusFirst(lv) { levels[lv]?.el.querySelector('[data-a="mi"]:not([aria-disabled="true"])')?.focus({ preventScroll: true }); }

export function closeMenu(refocus = true) {
  if (!levels.length) return;
  levels.splice(0).forEach((l) => l.el.remove());
  A.menu = null;
  if (refocus && back?.isConnected && !quietMenu) back.focus({ preventScroll: true });
  back = null;
}

function choose(el) {
  const [lv, i] = el.dataset.v.split(':').map(Number), it = levels[lv]?.items[i];
  if (!it || it.dis) return;
  if (it.sub) { open(lv + 1, it.sub, el); focusFirst(lv + 1); return; }
  closeMenu(true);
  it.act?.();
}
ACT.mi = (el) => choose(el);

// Hovering an item with a submenu opens it, as a desktop menu does.
export function menuHover(e) {
  const el = e.target.closest?.('[data-a="mi"]'); if (!el) return;
  const [lv, i] = el.dataset.v.split(':').map(Number), it = levels[lv]?.items[i];
  if (it?.sub && !it.dis) { if (levels[lv + 1]?.items !== it.sub) open(lv + 1, it.sub, el); }
  else if (levels.length > lv + 1) levels.splice(lv + 1).forEach((l) => l.el.remove());
}

export function menuKey(e) {
  const el = e.target, lvEl = el.closest('.k-menu'), lv = levels.findIndex((l) => l.el === lvEl);
  if (lv < 0) return false;
  const items = [...lvEl.querySelectorAll('[data-a="mi"]')], i = items.indexOf(el);
  const mv = (d) => items[(i + d + items.length) % items.length]?.focus();
  const k = e.key;
  if (k === 'ArrowDown') mv(1); else if (k === 'ArrowUp') mv(-1); else if (k === 'Home') items[0]?.focus(); else if (k === 'End') items.at(-1)?.focus();
  else if (k === 'ArrowRight' && el.getAttribute('aria-haspopup')) choose(el);
  else if (k === 'ArrowLeft' && lv > 0) { levels.splice(lv).forEach((l) => l.el.remove()); levels[lv - 1].el.querySelector(`[data-v^="${lv - 1}:"][aria-haspopup]`)?.focus(); }
  else if (k === 'Escape') { if (lv > 0) { levels.splice(lv).forEach((l) => l.el.remove()); levels[lv - 1].el.querySelector('[aria-haspopup]')?.focus(); } else closeMenu(true); }
  else if (k === 'Tab') closeMenu(true);
  else return false;
  e.preventDefault(); e.stopPropagation();
  return true;
}
