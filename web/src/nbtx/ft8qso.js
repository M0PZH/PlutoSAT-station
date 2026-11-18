// A WSJT-X-like FT8 / FT4 QSO helper (pure; node tests): the six standard
// messages for a contact, what to send next when a decode addressed to me
// arrives (auto-sequencing), and which slot parity to transmit in.
//
//   Tx1  DX MY GRID      answer a CQ
//   Tx2  DX MY -12       report (answer a call)
//   Tx3  DX MY R-12      roger + report
//   Tx4  DX MY RR73      roger, 73
//   Tx5  DX MY 73        73
//   Tx6  CQ MY GRID      call CQ

/** The report as FT8 sends it: -24 .. +30 dB (WSJT-X clamps), two digits with a sign. */
export function formatReport(snr) {
  const v = Math.max(-30, Math.min(30, Math.round(Number(snr) || 0)));
  return `${v < 0 ? '-' : '+'}${String(Math.abs(v)).padStart(2, '0')}`;
}

const CALL_RE = /^[A-Z0-9/]{3,11}$/;
const GRID_RE = /^[A-R]{2}[0-9]{2}$/;
const REPORT_RE = /^(R)?([+-]\d{2})$/;

export const isCall = (c) => CALL_RE.test(String(c || '').toUpperCase()) && /\d/.test(c);
export const isGrid = (g) => GRID_RE.test(String(g || '').toUpperCase()) && g.toUpperCase() !== 'RR73';

/** The six messages (null where a field is missing). */
export function messages({ myCall, myGrid, dxCall, report }) {
  const me = (myCall || '').toUpperCase(), dx = (dxCall || '').toUpperCase();
  const grid = (myGrid || '').toUpperCase().slice(0, 4);
  const r = formatReport(report ?? -10);
  const pre = me && dx ? `${dx} ${me}` : null;
  return {
    1: pre ? `${pre}${isGrid(grid) ? ` ${grid}` : ''}` : null,
    2: pre ? `${pre} ${r}` : null,
    3: pre ? `${pre} R${r}` : null,
    4: pre ? `${pre} RR73` : null,
    5: pre ? `${pre} 73` : null,
    6: me ? `CQ ${me}${isGrid(grid) ? ` ${grid}` : ''}` : null,
  };
}

/**
 * What a message says: {to, de, kind: 'cq' | 'grid' | 'report' | 'rreport'
 * | 'rr73' | 'rrr' | '73' | 'other', grid, report}.
 */
export function parse(text) {
  const w = String(text || '').trim().toUpperCase().split(/\s+/);
  if (w[0] === 'CQ') {
    // CQ [DX|NA|...] CALL [GRID]
    const rest = w.slice(1);
    const i = rest.length >= 2 && !isCall(rest[0]) ? 1 : 0;
    return { to: 'CQ', de: rest[i] ?? null, kind: 'cq', grid: isGrid(rest[i + 1]) ? rest[i + 1] : null, report: null };
  }
  const [to, de, x] = w;
  const o = { to: to ?? null, de: de ?? null, kind: 'other', grid: null, report: null };
  if (x == null) return o;
  if (x === 'RR73') o.kind = 'rr73';
  else if (x === 'RRR') o.kind = 'rrr';
  else if (x === '73') o.kind = '73';
  else if (isGrid(x)) { o.kind = 'grid'; o.grid = x; }
  else {
    const m = REPORT_RE.exec(x);
    if (m) { o.kind = m[1] ? 'rreport' : 'report'; o.report = parseInt(m[2], 10); }
  }
  return o;
}

/** The slot parity of a slot start (UTC s): 'even' | 'odd' (FT8 15 s, FT4 7.5 s). */
export function slotParity(slot, period = 15) {
  return Math.round(slot / period) % 2 === 0 ? 'even' : 'odd';
}
export const otherParity = (p) => (p === 'even' ? 'odd' : 'even');

/**
 * The contact in progress. `pick(row)`: a decode was double-clicked;
 * `onDecode(row)`: a decode arrived (auto-sequence); `sent(n)`: message n
 * was transmitted. Both return {tx: n, parity} to switch to, or null.
 */
export class Qso {
  constructor({ myCall = '', myGrid = '', period = 15 } = {}) {
    Object.assign(this, { myCall: myCall.toUpperCase(), myGrid: myGrid.toUpperCase(), period });
    this.dxCall = '';
    this.dxGrid = '';
    this.report = -10;       // what I send (their SNR at my receiver)
    this.rcvd = null;        // what they sent me
    this.tx = 6;             // the message selected
    this.parity = 'even';
    this.done = false;
  }

  messages() { return messages({ myCall: this.myCall, myGrid: this.myGrid, dxCall: this.dxCall, report: this.report }); }
  text(n = this.tx) { return this.messages()[n]; }

  /** Start over (CQ). */
  reset() { this.dxCall = ''; this.dxGrid = ''; this.rcvd = null; this.tx = 6; this.done = false; }

  _set(tx, row) {
    this.tx = tx;
    if (row?.slot != null) this.parity = otherParity(slotParity(row.slot, this.period));
    return { tx, parity: this.parity };
  }

  /** A decode chosen by the operator: answer it. */
  pick(row) {
    const m = parse(row.message);
    if (!m.de || m.de === this.myCall) return null;
    this.dxCall = m.de;
    this.dxGrid = m.grid ?? '';
    if (row.snr != null) this.report = row.snr;
    this.done = false;
    if (m.to === this.myCall) return this.onDecode(row, { force: true });
    return this._set(1, row);
  }

  /** A new decode: the next message when it is the DX answering me. */
  onDecode(row, { force = false } = {}) {
    const m = parse(row.message);
    if (!this.myCall || m.to !== this.myCall) return null;
    if (this.dxCall && m.de !== this.dxCall && !force) return null;
    if (!this.dxCall) this.dxCall = m.de;
    if (row.snr != null && (m.kind === 'grid' || !this.rcvd)) this.report = row.snr;
    switch (m.kind) {
      case 'grid': this.dxGrid = m.grid; return this._set(2, row);
      case 'report': this.rcvd = m.report; return this._set(3, row);
      case 'rreport': this.rcvd = m.report; return this._set(4, row);
      case 'rr73': case 'rrr': return this._set(5, row);
      case '73': this.done = true; return this.tx === 4 ? { tx: 0, parity: this.parity } : this._set(5, row);
      default: return null;
    }
  }

  /** After sending message n: the contact is over after 73 (stop transmitting). */
  sent(n) {
    if (n === 5) { this.done = true; return { tx: 0, parity: this.parity }; }
    return null;
  }
}
