// Small shared helpers of the demo window: escaping, icons, logos.
export const esc = (s) => String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
export const pad = (n) => String(n).padStart(2, '0');
export const still = matchMedia('(prefers-reduced-motion: reduce)').matches;
export const LOGO = new URL('../../img/engines/postgresql.svg', import.meta.url).href;
// The mark of the empty state: lime on the dark theme, olive on the light one (assets/brand/BRAND.md).
export const MARK = { dark: new URL('../../img/brand/kerno-symbol-mono-c8f03c.svg', import.meta.url).href, light: new URL('../../img/brand/kerno-symbol-mono-4d6b00.svg', import.meta.url).href };
export const ENGINE_LOGO = Object.fromEntries(['mysql', 'mariadb', 'sqlite'].map((e) => [e, new URL(`../../img/engines/${e}.svg`, import.meta.url).href]));

// Icons: 16-unit stroke glyphs drawn for this page.
const cube = (x, y) => `M${x} ${y}l2.6 1.4v2.9L${x} ${y + 5.7}l-2.6-1.4v-2.9zM${x - 2.6} ${y + 1.4}l2.6 1.4 2.6-1.4M${x} ${y + 2.8}v2.9`;
const P = {
  chev: 'M6 3.5l4.5 4.5L6 12.5', down: 'M3.5 6l4.5 4.5L12.5 6', x: 'M4 4l8 8M12 4l-8 8', plus: 'M8 3v10M3 8h10',
  folder: 'M2 4.5a1 1 0 0 1 1-1h3l1.5 1.5H13a1 1 0 0 1 1 1V12a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1z',
  db: 'M3 4c0-1.1 2.2-2 5-2s5 .9 5 2v8c0 1.1-2.2 2-5 2s-5-.9-5-2zM3 4c0 1.1 2.2 2 5 2s5-.9 5-2M3 8c0 1.1 2.2 2 5 2s5-.9 5-2',
  schema: cube(8, 1.5) + cube(4.6, 7.6) + cube(11.4, 7.6),
  table: 'M2.5 2.5h11v11h-11zM2.5 6h11M2.5 9.75h11M6.5 6v7.5',
  column: 'M2.5 2.5h11v11h-11zM6.2 2.5v11M9.8 2.5v11',
  list: 'M3 4.5h.5M3 8h.5M3 11.5h.5M6 4.5h7M6 8h7M6 11.5h7',
  view: 'M1.5 8S4 3.5 8 3.5 14.5 8 14.5 8 12 12.5 8 12.5 1.5 8 1.5 8zM8 6a2 2 0 1 1 0 4 2 2 0 0 1 0-4z',
  fn: 'M11 2.5c-1.8 0-2.6.8-3 2.8l-1.6 7c-.4 1.6-1 2.2-2.4 2.2M5 7h5.5',
  ext: 'M6 2.5h4v3a1.5 1.5 0 1 0 0 3v3H6.5a1.5 1.5 0 1 1-3 0H2.5V8.5a1.5 1.5 0 1 0 0-3V2.5z',
  key: 'M5.5 7a3 3 0 1 1 2.6 3L6.5 11.5H5v1.5H3.5V11.5L6 9A3 3 0 0 1 5.5 7zM10 6h.01',
  search: 'M7 2.5a4.5 4.5 0 1 1 0 9 4.5 4.5 0 0 1 0-9zM10.3 10.3L13.5 13.5',
  clock: 'M8 2a6 6 0 1 1 0 12A6 6 0 0 1 8 2zM8 5v3.2l2 1.3', mark: 'M4.5 2.5h7v11L8 11l-3.5 2.5z',
  dbadd: 'M3 4c0-1.1 2-2 4.5-2S12 2.9 12 4v3M3 4v7.5c0 1.1 2 2 4.5 2M3 4c0 1.1 2 2 4.5 2S12 5.1 12 4M3 7.75c0 1.1 2 2 4.5 2M12.5 10v4M10.5 12h4',
  plug: 'M6 2v3M10 2v3M4.5 5h7v2.5a3.5 3.5 0 0 1-7 0zM8 11v3',
  unplug: 'M6 2v3M10 2v3M4.5 5h7v2.5a3.5 3.5 0 0 1-7 0zM8 11v3M2.5 13.5l11-11',
  refresh: 'M13 3v2.8h-2.8M13 5.8A5.5 5.5 0 1 0 13.5 9',
  file: 'M4 1.5h5.5l3 3v10H4zM9.5 1.5v3h3M7.2 8L5.8 9.5 7.2 11M9 8l1.4 1.5L9 11',
  check: 'M3.5 8.5l3 3 6-7', undo: 'M5 4.5L2.5 7 5 9.5M2.5 7H10a3.2 3.2 0 0 1 0 6.5H7',
  log: 'M4 2.5h8v11H4zM6 5.5h4M6 8h4M6 10.5h2.5', lock: 'M4 7.5h8v6H4zM5.5 7.5V5a2.5 2.5 0 0 1 4.9-.7', locked: 'M4 7.5h8v6H4zM5.5 7.5V5a2.5 2.5 0 0 1 5 0v2.5',
  dash: 'M2.5 2.5h4.5v4.5h-4.5zM9 2.5h4.5v4.5H9zM2.5 9h4.5v4.5h-4.5zM9 9h4.5v4.5H9z',
  wrench: 'M10.5 2a3.2 3.2 0 0 0-3 4.3l-5 5a1.3 1.3 0 0 0 1.9 1.9l5-5A3.2 3.2 0 0 0 13.8 5.4l-1.9 1.8-2-.3-.3-2L11.4 3a3 3 0 0 0-.9-1z',
  sort: 'M5.5 6.2L8 3.7l2.5 2.5M5.5 9.8L8 12.3l2.5-2.5', eye: 'M1.5 8S4 3.5 8 3.5 14.5 8 14.5 8 12 12.5 8 12.5 1.5 8 1.5 8zM8 6.2a1.8 1.8 0 1 1 0 3.6 1.8 1.8 0 0 1 0-3.6z',
  seq: 'M3 4.5h2v7H3M7 4.5h2v7H7M11 4.5h2v7h-2', jump: 'M6.5 4h5.5v5.5M12 4l-7.5 7.5',
  help: 'M8 1.8a6.2 6.2 0 1 1 0 12.4A6.2 6.2 0 0 1 8 1.8zM6.2 6.3a1.9 1.9 0 1 1 2.6 1.8c-.5.2-.8.6-.8 1.1v.5M8 11.6h.01', type: 'M3 3.5h10M8 3.5v9', link: 'M6.5 9.5l3-3M5 8l-1.5 1.5a2.1 2.1 0 0 0 3 3L8 11M11 8l1.5-1.5a2.1 2.1 0 0 0-3-3L8 5',
};
export const ic = (n, c = '') => `<svg class="ki ${c}" viewBox="0 0 16 16" aria-hidden="true"><path d="${P[n]}"/></svg>`;
export const logo = (c = 'k-logo') => `<img class="${c}" src="${LOGO}" alt="" aria-hidden="true">`;
// A small button with an icon or a label; `a` is its action, `v` its value.
export const btn = (cls, inner, a, { v, title, label, dis, pressed, extra = '' } = {}) => `<button type="button" class="${cls}"${a ? ` data-a="${a}"` : ''}${v !== undefined ? ` data-v="${esc(v)}"` : ''}${title ? ` title="${esc(title)}"` : ''}${label ? ` aria-label="${esc(label)}"` : ''}${dis ? ' disabled' : ''}${pressed !== undefined ? ` aria-pressed="${pressed}"` : ''}${extra}>${inner}</button>`;
