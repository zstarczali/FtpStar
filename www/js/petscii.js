// FileStar – PETSCII directory editor for Commodore disk images (D64 / D71 / D81).
//
// The directory is shown the way LOAD"$",8 + LIST shows it on a C64, and the
// file names (and the disk name / ID) can be drawn on it with PETSCII graphic
// characters: "directory art". Lines without data (DEL, 0 blocks) can be
// added, moved and deleted; real files can be renamed, re-typed, moved,
// locked or scratched.
//
// Characters: the 8×8 PETSCII set of the BESCII font (c64font.js), drawn
// pixel by pixel and scaled up by a whole number, so every C64 pixel is a
// sharp square.

import { t } from './i18n.js';
import { invoke, h, icon, toast, modal, confirmDlg } from './util.js';
import { FONT } from './c64font.js';

export const PAD = 0xa0;
const COLS = 40;

const C64_BG = '#352879';
const C64_FG = '#6c5eb5';

// ── PETSCII ⇄ screen codes (upper case / graphics set) ──

/** Screen code of a PETSCII byte, or -1 for a control code. */
export function screenCode(b) {
  if (b >= 0x20 && b <= 0x3f) return b;
  if (b >= 0x40 && b <= 0x5f) return b - 0x40;
  if (b >= 0x60 && b <= 0x7f) return b - 0x20;
  if (b >= 0xa0 && b <= 0xbf) return b - 0x40;
  if (b >= 0xc0 && b <= 0xdf) return b - 0x80;
  if (b >= 0xe0 && b <= 0xfe) return b - 0x80;
  if (b === 0xff) return 0x5e;
  return -1;
}

/** PETSCII byte for a screen code (the one the keyboard gives; never the $A0 padding). */
export function petscii(sc) {
  if (sc < 0x20) return sc + 0x40;
  if (sc < 0x40) return sc;
  if (sc < 0x60) return sc + 0x80;
  if (sc < 0x7f) return sc + 0x80;
  return 0xbf;
}

/** A key typed on the host keyboard → PETSCII, or null. */
function keyByte(k) {
  if (k.length !== 1) return null;
  const c = k.charCodeAt(0);
  if (c >= 0x61 && c <= 0x7a) return c - 0x20;
  if (c >= 0x20 && c <= 0x5d && c !== 0x5c) return c;
  if (k === '£') return 0x5c;
  if (k === 'π') return 0xff;
  return null;
}

/** Text → PETSCII bytes (for the disk name of a new image). */
export function toPetscii(s, max = 16) {
  const out = [];
  for (const ch of s) { const b = keyByte(ch); out.push(b == null ? 0x2d : b); if (out.length >= max) break; }
  return out;
}

// ── drawing characters ──

const rgb = (hex) => [parseInt(hex.slice(1, 3), 16), parseInt(hex.slice(3, 5), 16), parseInt(hex.slice(5, 7), 16)];

/** Puts screen code `sc` (bit 7: reversed) into ImageData `img` at character cell cx, cy. */
function blit(img, sc, cx, cy, fg, bg) {
  const rev = sc & 0x80;
  const o = (sc & 0x7f) * 8;
  const W = img.width;
  for (let y = 0; y < 8; y++) {
    const bits = FONT[o + y];
    for (let x = 0; x < 8; x++) {
      const on = !!(bits & (0x80 >> x)) !== !!rev;
      const c = on ? fg : bg;
      const i = ((cy * 8 + y) * W + cx * 8 + x) * 4;
      if (!c) { img.data[i + 3] = 0; continue; } // no background colour: transparent
      img.data[i] = c[0]; img.data[i + 1] = c[1]; img.data[i + 2] = c[2]; img.data[i + 3] = 255;
    }
  }
}

/** A canvas showing one character at 8×8 (scaled up with CSS, pixelated). */
export function glyphCanvas(sc, fg = C64_FG, bg = C64_BG) {
  const c = document.createElement('canvas');
  c.width = 8; c.height = 8;
  const x = c.getContext('2d');
  const img = x.createImageData(8, 8);
  blit(img, sc, 0, 0, rgb(fg), rgb(bg));
  x.putImageData(img, 0, 0);
  return c;
}

/**
 * The PETSCII bytes of a file name as the file list shows it ("{a0}x--.del",
 * "game~2.prg"): the reverse of the backend's host names. Letters become
 * PETSCII letters, {xx} the byte xx; the type extension and the "~2" of
 * duplicate names are dropped, the $A0 padding is not included.
 */
export function hostNameBytes(name) {
  let s = name.replace(/\.(del|seq|prg|usr|rel|cbm)$/i, '').replace(/~\d+$/, '');
  const out = [];
  for (let i = 0; i < s.length; i++) {
    const m = /^\{([0-9a-f]{2})\}/i.exec(s.slice(i));
    if (m) { out.push(parseInt(m[1], 16)); i += 3; continue; }
    const c = s.charCodeAt(i);
    out.push(c >= 0x61 && c <= 0x7a ? c - 0x20 : c < 0x80 ? c : 0x2d);
  }
  while (out.length && out[out.length - 1] === PAD) out.pop();
  return out.slice(0, 16);
}

/** A file name drawn with the C64 characters (8×8 pixels each, scaled up with CSS). */
export function nameCanvas(bytes) {
  const n = Math.max(1, bytes.length);
  const c = document.createElement('canvas');
  c.width = n * 8; c.height = 8;
  c.className = 'petscii-name';
  c.style.width = n * 16 + 'px';
  c.style.height = '16px';
  const x = c.getContext('2d');
  const img = x.createImageData(n * 8, 8);
  const fg = rgb(C64_FG), bg = rgb(C64_BG);
  for (let i = 0; i < n; i++) {
    const b = bytes[i] ?? 0x20;
    let sc = screenCode(b);
    if (sc < 0) sc = 0x3f | 0x80; // a control code: a reversed "?"
    blit(img, sc, i, 0, fg, bg);
  }
  x.putImageData(img, 0, 0);
  return c;
}

/** Any CSS colour → [r, g, b]. */
export function cssRgb(color) {
  const x = document.createElement('canvas').getContext('2d');
  x.fillStyle = '#000';
  x.fillStyle = color;
  const v = x.fillStyle; // "#rrggbb" or "rgba(r, g, b, a)"
  if (v.startsWith('#')) return rgb(v);
  return (v.match(/\d+/g) || [0, 0, 0]).slice(0, 3).map(Number);
}

/**
 * One line of cells ({b, rev}) drawn with the C64 characters. `colors`: {fg, bg}
 * as [r, g, b]; bg null = transparent (the file list uses the theme's text colour).
 */
export function lineCanvas(cells, width = cells.length, colors = null) {
  const n = Math.max(1, width);
  const c = document.createElement('canvas');
  c.width = n * 8; c.height = 8;
  c.className = 'petscii-line';
  c.style.width = n * 16 + 'px';
  c.style.height = '16px';
  const x = c.getContext('2d');
  const img = x.createImageData(n * 8, 8);
  const fg = colors ? colors.fg : rgb(C64_FG);
  const bg = colors ? colors.bg : rgb(C64_BG);
  for (let i = 0; i < n; i++) {
    const cell = cells[i] || { b: 0x20 };
    let sc = screenCode(cell.b);
    if (sc < 0) sc = 0x3f | 0x80;
    if (cell.rev) sc ^= 0x80;
    blit(img, sc, i, 0, fg, bg);
  }
  x.putImageData(img, 0, 0);
  return c;
}

/** Text as cells (the "BLOCKS FREE." line). */
export const textCells = (s) => [...s].map((ch) => ({ b: ch.charCodeAt(0) }));

/** The 16 name bytes ($A0 padded) of a file name of the list (see hostNameBytes). */
export function paddedName(bytes) {
  const n = bytes.slice(0, 16);
  while (n.length < 16) n.push(PAD);
  return n;
}

// ── directory layout (as LIST prints it) ──

const TYPE_NAMES = ['DEL', 'SEQ', 'PRG', 'USR', 'REL', 'CBM'];
const NAME_COL = 6; // first name byte of a file line
const HEAD_NAME_COL = 3; // of the header line
const HEAD_ID_COL = 21;

const ascii = (s) => [...s].map((c) => c.charCodeAt(0));

/** Screen codes of one line: [{sc, rev, kind, i}] — kind: name | id | null. */
export function headerCells(d) {
  const cells = [];
  const put = (b, rev, kind = null, i = 0) => cells.push({ b, rev, kind, i });
  put(0x30, false); put(0x20, false);
  put(0x22, true);
  d.name.forEach((b, i) => put(b, true, 'name', i));
  put(0x22, true); put(0x20, true);
  d.id.forEach((b, i) => put(b, true, 'id', i));
  return cells;
}

export function entryCells(e) {
  const cells = [];
  const put = (b, kind = null, i = 0) => cells.push({ b, rev: false, kind, i });
  const num = String(e.blocks);
  for (const b of ascii(num)) put(b);
  while (cells.length < 5) put(0x20);
  put(0x22);
  const firstPad = e.name.indexOf(PAD);
  e.name.forEach((b, i) => put(i === firstPad ? 0x22 : b, 'name', i));
  put(firstPad < 0 ? 0x22 : 0x20);
  put(e.ftype & 0x80 ? 0x20 : 0x2a);
  for (const b of ascii(TYPE_NAMES[e.ftype & 7] || '???')) put(b);
  put(e.ftype & 0x40 ? 0x3c : 0x20);
  return cells;
}

// ── the editor ──

/** Reads / writes the directory of a disk image open in a tab (its connection) or in the local pane (its path). */
export const dirIo = {
  session: (session) => ({ read: () => invoke('cbm_dir_read', { session }), write: (dir) => invoke('cbm_dir_write', { session, dir }) }),
  path: (path) => ({ read: () => invoke('cbm_dir_read_path', { path }), write: (dir) => invoke('cbm_dir_write_path', { path, dir }) }),
};

export async function dirEditor(io, title, onSaved) {
  let d;
  try { d = await io.read(); } catch (e) { toast(String(e), 'err'); return; }
  const orig = new Map(d.entries.map((e) => [e.slot, e]));
  const st = {
    name: [...d.name], id: [...d.id],
    entries: d.entries.map((e) => ({ ...e, name: [...e.name] })),
  };
  let cur = { row: st.entries.length ? 1 : 0, col: NAME_COL }; // row 0 = header
  let pen = 0x40; // screen code
  let mode = 'draw'; // draw | line | rect | round | box | fill | type
  let boxChars = true; // lines and frames with the PETSCII line graphics (else with the selected character)
  const undo = [];
  const redo = [];
  const snap = () => JSON.stringify(st);
  const push = () => { undo.push(snap()); if (undo.length > 200) undo.shift(); redo.length = 0; };
  // new objects: the line tools at the bottom are rebuilt, so they edit these and not the old ones
  const restore = (s) => { const o = JSON.parse(s); st.name = o.name; st.id = o.id; st.entries = o.entries; toolsKey = ''; };
  /** Undo (back = true) or redo one step. */
  function history(back) {
    const from = back ? undo : redo;
    const to = back ? redo : undo;
    if (!from.length) return;
    to.push(snap());
    restore(from.pop());
    cur.row = Math.min(cur.row, st.entries.length);
    draw();
  }

  let scale = 2;
  try { scale = Math.max(2, Math.min(4, +localStorage.getItem('ftpstar.c64scale') || 2)); } catch {}
  let PX = 8 * scale; // one character cell on screen, in CSS pixels
  const cv = h('canvas.c64-screen', { tabindex: '0' });
  const ctx = cv.getContext('2d');
  // the directory fills the inside of the C64 border; scroll bars appear there
  // when the (zoomed) screen does not fit
  const view = h('div.c64-view', cv);
  const where = h('span.c64-where');
  const showWhere = () => {
    const n = rows();
    const top = Math.round(view.scrollTop / PX);
    const vr = Math.floor(view.clientHeight / PX);
    where.textContent = n > vr ? t('Látható sorok: {0}–{1} / {2}', top + 1, Math.min(n, top + vr), n) : '';
  };
  view.addEventListener('scroll', showWhere);
  const buf = document.createElement('canvas'); // the C64 screen at 1×: 8×8 pixels per character
  const bctx = buf.getContext('2d');
  const FG = rgb(C64_FG), BG = rgb(C64_BG);
  const info = h('div.c64-info');
  const rowTools = h('div.c64-rowtools');
  const palette = h('div.c64-palette');
  const penView = h('canvas.c64-pen', { width: 32, height: 32 });

  const rows = () => st.entries.length + 3; // header, entries, BLOCKS FREE, READY.
  const entryAt = (row) => (row >= 1 && row <= st.entries.length ? st.entries[row - 1] : null);
  /** The byte under a cell: {arr, i} of the name / id it belongs to. */
  function target(row, col) {
    if (row === 0) {
      if (col >= HEAD_NAME_COL && col < HEAD_NAME_COL + 16) return { arr: st.name, i: col - HEAD_NAME_COL };
      if (col >= HEAD_ID_COL && col < HEAD_ID_COL + 5) return { arr: st.id, i: col - HEAD_ID_COL };
      return null;
    }
    const e = entryAt(row);
    if (e && col >= NAME_COL && col < NAME_COL + 16) return { arr: e.name, i: col - NAME_COL };
    return null;
  }
  const editable = (row, col) => !!target(row, col);

  function draw() {
    const n = rows();
    const dpr = window.devicePixelRatio || 1;
    // 1×: every character pixel by pixel
    buf.width = COLS * 8; buf.height = n * 8;
    const img = bctx.createImageData(buf.width, buf.height);
    for (let i = 0; i < img.data.length; i += 4) { img.data[i] = BG[0]; img.data[i + 1] = BG[1]; img.data[i + 2] = BG[2]; img.data[i + 3] = 255; }
    const pads = [];
    const line = (row, cells) => cells.forEach((c, col) => {
      if (col >= COLS) return;
      let sc = screenCode(c.b);
      if (sc < 0) sc = 0x3f | 0x80; // a control code: a reversed "?"
      blit(img, sc | (c.rev ? 0x80 : 0), col, row, FG, BG);
      if (c.kind && c.b === PAD && !(row > 0 && c.kind === 'name' && c.i === st.entries[row - 1].name.indexOf(PAD))) pads.push([row, col]);
    });
    line(0, headerCells(st));
    st.entries.forEach((e, i) => line(i + 1, entryCells(e)));
    const used = st.entries.filter((e) => e.slot != null && !e.art).reduce((a, e) => a + (orig.get(e.slot)?.blocks || 0), 0);
    const origUsed = d.entries.filter((e) => !e.art).reduce((a, e) => a + e.blocks, 0);
    const free = d.free + origUsed - used;
    line(st.entries.length + 1, ascii(`${free} BLOCKS FREE.`).map((b) => ({ b })));
    line(st.entries.length + 2, ascii('READY.').map((b) => ({ b })));
    bctx.putImageData(img, 0, 0);
    // scaled by a whole number, without smoothing (in device pixels, so HiDPI stays sharp too)
    const k = Math.max(1, Math.round(scale * dpr));
    cv.width = COLS * 8 * k; cv.height = n * 8 * k;
    PX = (8 * k) / dpr;
    cv.style.width = COLS * PX + 'px'; cv.style.height = n * PX + 'px';
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.imageSmoothingEnabled = false;
    ctx.drawImage(buf, 0, 0, cv.width, cv.height);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    // the $A0 padding shows as a space: a faint dot tells it from a real space
    ctx.fillStyle = 'rgba(255,255,255,.22)';
    for (const [row, col] of pads) ctx.fillRect(col * PX + PX / 2 - 1, row * PX + PX / 2 - 1, 2, 2);
    // the selected line and the cursor
    if (cur.row >= 1 && cur.row <= st.entries.length) {
      ctx.strokeStyle = 'rgba(255,255,255,.35)'; ctx.lineWidth = 1;
      ctx.strokeRect(0.5, cur.row * PX + 0.5, COLS * PX - 1, PX - 1);
    }
    if (editable(cur.row, cur.col)) {
      ctx.strokeStyle = '#ffd84a'; ctx.lineWidth = 2;
      ctx.strokeRect(cur.col * PX + 1, cur.row * PX + 1, PX - 2, PX - 2);
    }
    // keep the cursor in the window
    const vr = Math.max(1, Math.floor(view.clientHeight / PX)), vc = Math.max(1, Math.floor(view.clientWidth / PX));
    const top = Math.round(view.scrollTop / PX), left = Math.round(view.scrollLeft / PX);
    if (cur.row < top) view.scrollTop = cur.row * PX;
    else if (cur.row >= top + vr) view.scrollTop = (cur.row - vr + 1) * PX;
    if (cur.col < left) view.scrollLeft = cur.col * PX;
    else if (cur.col >= left + vc) view.scrollLeft = (cur.col - vc + 1) * PX;
    drawInfo();
  }

  function drawInfo() {
    const e = entryAt(cur.row);
    const real = st.entries.filter((x) => !x.art).length;
    showWhere();
    undoBtn.disabled = !undo.length;
    redoBtn.disabled = !redo.length;
    info.replaceChildren(
      where,
      h('span', t('{0} / {1} bejegyzés', st.entries.length, d.max)),
      h('span', t('{0} valódi fájl', real)),
      h('span', d.kind.toUpperCase()),
      e ? h('span', t('Sor: {0}', cur.row)) : cur.row === 0 ? h('span', t('Lemez neve és azonosító')) : null);
    // rebuilt only when something it shows changes (not on every painted cell)
    const key = JSON.stringify([cur.row, !!target(cur.row, cur.col), st.entries.length, e?.ftype, e?.blocks, e?.slot]);
    if (key !== toolsKey) { toolsKey = key; drawRowTools(); }
  }
  let toolsKey = '';

  function drawRowTools() {
    const e = entryAt(cur.row);
    const i = cur.row - 1;
    const btn = (ic, label, fn, dis = false) => h('button.btn.sm', { type: 'button', title: label, disabled: dis || null, on: { click: () => { fn(); cv.focus(); } } }, icon(ic), h('span', label));
    const full = st.entries.length >= d.max;
    const kids = [
      btn('plus', t('Új sor'), () => { push(); const ne = { slot: null, ftype: 0x80, name: new Array(16).fill(PAD), blocks: 0, art: true }; st.entries.splice(e ? i + 1 : st.entries.length, 0, ne); cur = { row: (e ? i + 1 : st.entries.length - 1) + 1, col: NAME_COL }; draw(); }, full),
      btn('copy', t('Sor másolása'), () => { push(); st.entries.splice(i + 1, 0, { slot: null, ftype: 0x80, name: [...e.name], blocks: e.art ? e.blocks : 0, art: true }); cur.row++; draw(); }, !e || full),
      btn('up', t('Fel'), () => { push(); [st.entries[i - 1], st.entries[i]] = [st.entries[i], st.entries[i - 1]]; cur.row--; draw(); }, !e || i === 0),
      btn('down', t('Le'), () => { push(); [st.entries[i + 1], st.entries[i]] = [st.entries[i], st.entries[i + 1]]; cur.row++; draw(); }, !e || i >= st.entries.length - 1),
      btn('trash', t('Sor törlése'), async () => {
        if (!e.art && !(await confirmDlg(t('Fájl törlése'), t('Ez a sor egy valódi fájl ({0} blokk). Mentéskor a fájl törlődik a lemezről.', e.blocks), t('Törlés'), true))) return;
        push(); st.entries.splice(i, 1); cur.row = Math.min(cur.row, st.entries.length); draw();
      }, !e),
      btn('fill', t('Sor kitöltése'), () => { const tg = target(cur.row, cur.col); if (!tg) return; push(); tg.arr.fill(petscii(pen)); draw(); }, !target(cur.row, cur.col)),
      btn('eraser', t('Sor ürítése'), () => { const tg = target(cur.row, cur.col); if (!tg) return; push(); tg.arr.fill(PAD); draw(); }, !target(cur.row, cur.col)),
    ];
    if (e) {
      const origType = orig.get(e.slot)?.ftype ?? 0x80;
      const fixed = (origType & 7) === 4 || (origType & 7) === 5;
      const type = h('select.inp.sm', { disabled: fixed || null, on: { change: (ev) => { push(); e.ftype = (e.ftype & 0xf8) | +ev.target.value; draw(); cv.focus(); } } },
        ...TYPE_NAMES.map((n, k) => h('option', { value: k, disabled: k >= 4 && k !== (origType & 7) ? true : null }, n)));
      type.value = e.ftype & 7;
      const flag = (bit, label, inv = false) => h('label.chk', h('input', { type: 'checkbox', checked: inv ? !(e.ftype & bit) : !!(e.ftype & bit), on: { change: () => { push(); e.ftype ^= bit; draw(); cv.focus(); } } }), label);
      const blocks = h('input.inp.sm.c64-blocks', { type: 'number', min: 0, max: 65535, value: e.blocks, disabled: !e.art || null, title: e.art ? t('Adat nélküli sor: a blokkszám szabadon megadható') : t('Valódi fájl: a blokkszám a fájl mérete'),
        on: { change: (ev) => { push(); e.blocks = Math.max(0, Math.min(65535, +ev.target.value || 0)); draw(); } } });
      kids.push(h('span.c64-sep'), h('span.c64-lbl', t('Típus')), type, flag(0x40, t('Zárolt (<)')), flag(0x80, t('Lezáratlan (*)'), true), h('span.c64-lbl', t('Blokk')), blocks);
    }
    rowTools.replaceChildren(...kids);
  }

  function drawPalette() {
    const cells = [];
    for (let sc = 0; sc < 0x80; sc++) {
      const c = glyphCanvas(sc);
      c.className = 'c64-pal' + (sc === pen ? ' on' : '');
      c.title = `$${petscii(sc).toString(16).toUpperCase().padStart(2, '0')}`;
      c.addEventListener('mousedown', (ev) => { ev.preventDefault(); pen = sc; drawPalette(); cv.focus(); });
      cells.push(c);
    }
    palette.replaceChildren(...cells);
    const pc = penView.getContext('2d');
    pc.imageSmoothingEnabled = false;
    pc.clearRect(0, 0, 32, 32);
    pc.drawImage(glyphCanvas(pen), 0, 0, 32, 32);
    penCode.textContent = `$${petscii(pen).toString(16).toUpperCase().padStart(2, '0')}`;
  }

  // ── mouse & keyboard ──
  const cellAt = (ev) => { const r = cv.getBoundingClientRect(); return { col: Math.floor((ev.clientX - r.left) / PX), row: Math.floor((ev.clientY - r.top) / PX) }; };
  let painting = null;
  function paintAt(row, col, b) {
    const tg = target(row, col);
    if (!tg || tg.arr[tg.i] === b) return;
    tg.arr[tg.i] = b;
  }
  cv.addEventListener('contextmenu', (ev) => ev.preventDefault());
  // ── drawing tools ──
  // screen codes of the PETSCII line graphics used by the line and frame tools
  const G = { h: 0x40, v: 0x5d, tl: 0x70, tr: 0x6e, bl: 0x6d, br: 0x7d, rtl: 0x55, rtr: 0x49, rbl: 0x4a, rbr: 0x4b, d1: 0x4d, d2: 0x4e };
  /** Draws `tool` from cell a to cell b; cells outside the names / header are skipped. */
  function shape(tool, a, b, byte) {
    const erase = byte === PAD;
    const put = (r, c, sc) => paintAt(r, c, erase ? PAD : boxChars && sc != null ? petscii(sc) : byte);
    const r0 = Math.min(a.row, b.row), r1 = Math.max(a.row, b.row);
    const c0 = Math.min(a.col, b.col), c1 = Math.max(a.col, b.col);
    if (tool === 'box') { for (let r = r0; r <= r1; r++) for (let c = c0; c <= c1; c++) put(r, c, null); return; }
    if (tool === 'line') {
      const dr = b.row - a.row, dc = b.col - a.col;
      const n = Math.max(Math.abs(dr), Math.abs(dc));
      const sc = !dr ? G.h : !dc ? G.v : Math.abs(dr) === Math.abs(dc) ? (dr * dc > 0 ? G.d1 : G.d2) : null;
      for (let i = 0; i <= n; i++) put(a.row + Math.round((dr * i) / (n || 1)), a.col + Math.round((dc * i) / (n || 1)), sc);
      return;
    }
    // frames: one line or column is just a line
    if (r0 === r1) { for (let c = c0; c <= c1; c++) put(r0, c, G.h); return; }
    if (c0 === c1) { for (let r = r0; r <= r1; r++) put(r, c0, G.v); return; }
    const rd = tool === 'round';
    for (let c = c0 + 1; c < c1; c++) { put(r0, c, G.h); put(r1, c, G.h); }
    for (let r = r0 + 1; r < r1; r++) { put(r, c0, G.v); put(r, c1, G.v); }
    put(r0, c0, rd ? G.rtl : G.tl); put(r0, c1, rd ? G.rtr : G.tr);
    put(r1, c0, rd ? G.rbl : G.bl); put(r1, c1, rd ? G.rbr : G.br);
  }
  /** Fills the area of equal characters around a cell (4 directions, editable cells only). */
  function floodFill(row, col, byte) {
    const tg = target(row, col);
    if (!tg) return;
    const from = tg.arr[tg.i];
    if (from === byte) return;
    const seen = new Set();
    const stack = [[row, col]];
    while (stack.length) {
      const [r, c] = stack.pop();
      const k = r * COLS + c;
      if (seen.has(k)) continue;
      seen.add(k);
      const x = target(r, c);
      if (!x || x.arr[x.i] !== from) continue;
      x.arr[x.i] = byte;
      stack.push([r + 1, c], [r - 1, c], [r, c + 1], [r, c - 1]);
    }
  }

  let drag = null; // a shape being drawn: {tool, start, base, byte}
  cv.addEventListener('mousedown', (ev) => {
    ev.preventDefault();
    cv.focus();
    const { row, col } = cellAt(ev);
    if (row > st.entries.length) return;
    cur = { row, col };
    const byte = ev.button === 2 ? PAD : petscii(pen);
    if (mode === 'draw' && editable(row, col)) {
      push();
      painting = byte;
      paintAt(row, col, painting);
    } else if (mode === 'fill' && editable(row, col)) {
      push();
      floodFill(row, col, byte);
    } else if (['line', 'rect', 'round', 'box'].includes(mode)) {
      push();
      drag = { tool: mode, start: { row, col }, base: snap(), byte };
      shape(mode, drag.start, cur, byte);
    }
    draw();
  });
  cv.addEventListener('mousemove', (ev) => {
    const { row, col } = cellAt(ev);
    if (drag) {
      const end = { row: Math.max(0, Math.min(st.entries.length, row)), col: Math.max(0, Math.min(COLS - 1, col)) };
      if (end.row === cur.row && end.col === cur.col) return;
      cur = end;
      restore(drag.base);
      shape(drag.tool, drag.start, cur, drag.byte);
      draw();
      return;
    }
    if (painting == null) return;
    if (!editable(row, col)) return;
    cur = { row, col };
    paintAt(row, col, painting);
    draw();
  });
  const stopPaint = () => {
    painting = null;
    // a shape that changed nothing leaves no undo step
    if (drag && snap() === drag.base) undo.pop();
    if (drag) { drag = null; draw(); }
  };
  window.addEventListener('mouseup', stopPaint);

  function step(dc) {
    // move along the editable cells of the line, wrapping to the next / previous line
    let { row, col } = cur;
    for (let k = 0; k < 200; k++) {
      col += dc;
      if (col >= COLS) { row++; col = 0; }
      if (col < 0) { row--; col = COLS - 1; }
      if (row < 0 || row > st.entries.length) return;
      if (editable(row, col)) { cur = { row, col }; return; }
    }
  }
  cv.addEventListener('keydown', (ev) => {
    const mod = ev.ctrlKey || ev.metaKey;
    if (mod && ev.key.toLowerCase() === 'z') { ev.preventDefault(); history(!ev.shiftKey); return; }
    if (mod && ev.key.toLowerCase() === 'y') { ev.preventDefault(); history(false); return; }
    if (mod) return;
    const k = ev.key;
    if (k === 'ArrowLeft') { ev.preventDefault(); step(-1); draw(); return; }
    if (k === 'ArrowRight') { ev.preventDefault(); step(1); draw(); return; }
    if (k === 'ArrowUp' || k === 'ArrowDown') {
      ev.preventDefault();
      const row = Math.max(0, Math.min(st.entries.length, cur.row + (k === 'ArrowUp' ? -1 : 1)));
      cur = { row, col: editable(row, cur.col) ? cur.col : row === 0 ? HEAD_NAME_COL : NAME_COL };
      draw(); return;
    }
    if (k === 'Home') { ev.preventDefault(); cur.col = cur.row === 0 ? HEAD_NAME_COL : NAME_COL; draw(); return; }
    if (k === 'End') { ev.preventDefault(); cur.col = cur.row === 0 ? HEAD_ID_COL + 4 : NAME_COL + 15; draw(); return; }
    if (k === 'Backspace') { ev.preventDefault(); step(-1); push(); paintAt(cur.row, cur.col, PAD); draw(); return; }
    if (k === 'Delete') { ev.preventDefault(); push(); paintAt(cur.row, cur.col, PAD); draw(); return; }
    if (k === 'Insert' || (k === ' ' && ev.shiftKey)) { ev.preventDefault(); push(); paintAt(cur.row, cur.col, petscii(pen)); step(1); draw(); return; }
    if (k === 'Enter') { ev.preventDefault(); const row = Math.min(st.entries.length, cur.row + 1); cur = { row, col: row === 0 ? HEAD_NAME_COL : NAME_COL }; draw(); return; }
    const b = keyByte(k);
    if (b != null && editable(cur.row, cur.col)) { ev.preventDefault(); push(); paintAt(cur.row, cur.col, b); step(1); draw(); }
  });

  const modeBtn = (m, ic, label, tip) => h('button.btn.sm' + (mode === m ? '.on' : ''), { type: 'button', title: tip, on: { click: () => { mode = m; modes.replaceChildren(...modeBtns()); cv.focus(); } } }, icon(ic), label);
  const toolBtn = (m, ic, tip) => h('button.btn.sm.c64-tool' + (mode === m ? '.on' : ''), { type: 'button', title: tip, on: { click: () => { mode = m; modes.replaceChildren(...modeBtns()); cv.focus(); } } }, icon(ic));
  const modeBtns = () => [
    modeBtn('draw', 'edit', t('Rajzolás'), t('Bal gomb: a kiválasztott karakter rajzolása, jobb gomb: törlés. A billentyűzettel közben is lehet írni.')),
    toolBtn('line', 'line', t('Vonal: húzással. Vízszintes ─, függőleges │, átlós ╲ ╱; jobb gomb: törlés')),
    toolBtn('rect', 'rect', t('Téglalap: húzással (┌─┐); jobb gomb: törlés')),
    toolBtn('round', 'rectRound', t('Lekerekített téglalap: húzással (╭─╮); jobb gomb: törlés')),
    toolBtn('box', 'rectFill', t('Kitöltött téglalap a kiválasztott karakterrel: húzással; jobb gomb: törlés')),
    toolBtn('fill', 'bucket', t('Kitöltés: az azonos karakterekből álló terület kitöltése a kiválasztott karakterrel; jobb gomb: törlés')),
    modeBtn('type', 'rename', t('Gépelés'), t('Kattintás: a kurzor áthelyezése, utána a billentyűzettel lehet írni.')),
    h('label.chk.c64-boxchars', { title: t('Be: a vonal és a keretek PETSCII vonalgrafikával (─ │ ┌ ╭ …). Ki: a kiválasztott karakterrel.') },
      h('input', { type: 'checkbox', checked: boxChars, on: { change: (ev) => { boxChars = ev.target.checked; cv.focus(); } } }), t('Keretkarakterek')),
  ];
  const modes = h('div.c64-modes', ...modeBtns());
  const zoomBtns = () => [2, 3, 4].map((z) => h('button.btn.sm' + (z === scale ? '.on' : ''), { type: 'button', title: t('Nagyítás: {0}×', z),
    on: { click: () => { const top = Math.round(view.scrollTop / PX), left = Math.round(view.scrollLeft / PX); scale = z; try { localStorage.setItem('ftpstar.c64scale', String(z)); } catch {} zoom.replaceChildren(...zoomBtns()); draw(); view.scrollTop = top * PX; view.scrollLeft = left * PX; showWhere(); cv.focus(); } } }, z + '×'));
  const zoom = h('div.c64-modes', ...zoomBtns());
  const undoBtn = h('button.btn.sm', { type: 'button', title: t('Visszavonás (Ctrl+Z)'), on: { click: () => { history(true); cv.focus(); } } }, icon('undo'), t('Visszavonás'));
  const redoBtn = h('button.btn.sm', { type: 'button', title: t('Újra (Ctrl+Y)'), on: { click: () => { history(false); cv.focus(); } } }, icon('redo'), t('Újra'));
  const historyBtns = h('div.c64-modes', undoBtn, redoBtn);
  const penCode = h('span.c64-pencode');

  drawPalette();
  draw();

  const body = h('div.c64-wrap', h('div.c64-editor',
    h('div.c64-left',
      h('div.c64-top', modes, historyBtns, zoom, h('div.c64-help', t('Nyilak: mozgás · Backspace/Del: törlés · Insert: a kiválasztott karakter · Ctrl+Z / Ctrl+Y: visszavonás / újra'))),
      h('div.c64-border', view)),
    h('div.c64-right',
      h('div.c64-penrow', penView, h('div', h('div', t('Kiválasztott karakter')), penCode)),
      palette,
      h('div.note', icon('info'), t('Karakterkészlet: BESCII (Damian Vila, CC0).')),
      h('div.note', icon('info'), t('Az adat nélküli sorok (DEL, 0 blokk) csak a könyvtárban léteznek: ezekből rajzolható a „direktori art”. A valódi fájlok neve, típusa és sorrendje is módosítható. Mentés előtt zárd be az emulátorban a lemezt.')))),
    h('div.c64-bottom', rowTools, info));

  const res = await modal({
    title: t('Könyvtár szerkesztése – {0}', title), body, wide: true,
    onOpen: (m) => { m.classList.add('c64-modal'); cv.focus(); requestAnimationFrame(() => { draw(); showWhere(); }); },
    buttons: [{ label: t('Mégse'), value: null }, { label: t('Mentés a lemezre'), value: 'save' }],
  });
  window.removeEventListener('mouseup', stopPaint);
  if (res !== 'save') return;
  const out = { ...d, name: st.name, id: st.id, entries: st.entries.map((e) => ({ slot: e.slot, ftype: e.ftype, name: e.name, blocks: e.blocks, art: !!e.art })) };
  try {
    await io.write(out);
    toast(t('A könyvtár elmentve.'), 'ok');
    onSaved?.();
  } catch (e) {
    toast(String(e), 'err');
  }
}

// ── a new, empty disk image ──

/** Asks for the type, name and ID, then saves a formatted image in `dir`. Returns its path or null. */
export async function newImageDlg(dir, join) {
  const kind = h('select.inp', h('option', { value: 'd64' }, t('D64 – 1541 (170 KB, 664 blokk)')), h('option', { value: 'd71' }, t('D71 – 1571 (340 KB, 1328 blokk)')), h('option', { value: 'd81' }, t('D81 – 1581 (800 KB, 3160 blokk)')));
  const file = h('input.inp', { value: 'disk.d64', spellcheck: 'false' });
  const name = h('input.inp', { value: 'NEW DISK', maxlength: 16, spellcheck: 'false' });
  const id = h('input.inp', { value: '01', maxlength: 2, spellcheck: 'false' });
  kind.addEventListener('change', () => { file.value = file.value.replace(/\.d(64|71|81)$/i, '') + '.' + kind.value; });
  const res = await modal({
    title: t('Új Commodore lemezkép'),
    body: h('div',
      h('label.field', h('span', t('Típus')), kind),
      h('label.field', h('span', t('Fájlnév')), file),
      h('div.sm-grid', h('label.field', h('span', t('Lemez neve (max. 16)')), name), h('label.field', h('span', t('Azonosító (ID)')), id))),
    buttons: [{ label: t('Mégse'), value: null }, { label: t('Létrehozás'), value: () => ({ kind: kind.value, file: file.value.trim(), name: name.value, id: id.value }), primary: true }],
  });
  if (!res || !res.file) return null;
  let f = res.file;
  if (!/\.d(64|71|81)$/i.test(f)) f += '.' + res.kind;
  const path = join(dir, f);
  try {
    await invoke('cbm_create', { path, kind: res.kind, name: toPetscii(res.name), id: toPetscii(res.id.padEnd(2, '0'), 2) });
    toast(t('Létrehozva: {0}', f), 'ok');
    return path;
  } catch (e) {
    toast(String(e), 'err');
    return null;
  }
}

/** The same for an Amiga disk image: size, file system and name. */
export async function newAdfDlg(dir, join) {
  const size = h('select.inp', h('option', { value: 'dd' }, t('DD – 880 KB')), h('option', { value: 'hd' }, t('HD – 1,76 MB (csak HD-meghajtóhoz)')));
  const fs = h('select.inp', h('option', { value: 'ofs' }, t('OFS (minden Amiga olvassa)')), h('option', { value: 'ffs' }, t('FFS (több hely, Kickstart 2.0-tól)')));
  const file = h('input.inp', { value: 'disk.adf', spellcheck: 'false' });
  const name = h('input.inp', { value: 'Empty', maxlength: 30, spellcheck: 'false' });
  const res = await modal({
    title: t('Új Amiga lemezkép'),
    body: h('div',
      h('div.sm-grid', h('label.field', h('span', t('Típus')), size), h('label.field', h('span', t('Fájlrendszer')), fs)),
      h('label.field', h('span', t('Fájlnév')), file),
      h('label.field', h('span', t('Lemez neve (max. 30)')), name)),
    buttons: [{ label: t('Mégse'), value: null }, { label: t('Létrehozás'), value: () => ({ hd: size.value === 'hd', ffs: fs.value === 'ffs', file: file.value.trim(), name: name.value }), primary: true }],
  });
  if (!res || !res.file) return null;
  const f = /\.adf$/i.test(res.file) ? res.file : res.file + '.adf';
  const path = join(dir, f);
  try {
    await invoke('adf_create', { path, name: res.name, ffs: res.ffs, hd: res.hd });
    toast(t('Létrehozva: {0}', f), 'ok');
    return path;
  } catch (e) {
    toast(String(e), 'err');
    return null;
  }
}

/** New Amiga hard disk image: a partition table with one FFS partition (DH0). → its path, or null */
export async function newHdfDlg(dir, join) {
  const size = h('input.inp', { type: 'number', min: 4, max: 2000, value: 100 });
  const file = h('input.inp', { value: 'disk.hdf', spellcheck: 'false' });
  const name = h('input.inp', { value: 'System', maxlength: 30, spellcheck: 'false' });
  const res = await modal({
    title: t('Új Amiga merevlemez-kép'),
    body: h('div',
      h('label.field', h('span', t('Méret (MB, 4–2000)')), size),
      h('label.field', h('span', t('Fájlnév')), file),
      h('label.field', h('span', t('Lemez neve (max. 30)')), name),
      h('div.note', t('Egy FFS partíció készül rajta (DH0), Kickstart 2.0-tól. Rendszer nincs rajta: a Workbench-et telepíteni kell.'))),
    buttons: [{ label: t('Mégse'), value: null }, { label: t('Létrehozás'), value: () => ({ mb: Math.round(+size.value) || 0, file: file.value.trim(), name: name.value }), primary: true }],
  });
  if (!res || !res.file) return null;
  const f = /\.hdf$/i.test(res.file) ? res.file : res.file + '.hdf';
  const path = join(dir, f);
  try {
    await invoke('hdf_create', { path, name: res.name, mb: Math.max(0, res.mb) });
    toast(t('Létrehozva: {0}', f), 'ok');
    return path;
  } catch (e) {
    toast(String(e), 'err');
    return null;
  }
}
