// Spectrum bins use the daemon's full-scale, bin-centred-tone calibration.
// This is a peak-bin measurement, not integrated channel power: reduced
// spectra are max-pooled, and the FFT window's noise bandwidth is not sent.

/** Selected DATV slot's occupied RF band, in IF Hz (no display-only LNB LO). */
export function selectedChannelBand(state) {
  const slot = state.slot ?? 0, rx = state[`rx${slot}`], c = rx?.config;
  if (rx && !rx.available) return { ok: false, reason: `Receive slot ${slot} unavailable` };
  const lo = state.radio?.rx_lo_hz;
  if (!c || !Number.isFinite(lo) || !Number.isFinite(c.offset_hz)) return { ok: false, reason: 'Waiting for channel settings' };
  const status = state[`status${slot}`];
  const exact = status?.running && Number.isFinite(status.sym_rate)
    && Math.abs((status.sym_rate_config ?? status.sym_rate) - c.sym_rate) <= Math.max(1, c.sym_rate * 0.005);
  const rate = exact ? status.sym_rate : c.sym_rate, rolloff = c.rolloff ?? 0.35;
  if (!(rate > 0) || !Number.isFinite(rate) || !Number.isFinite(rolloff) || rolloff < 0 || rolloff > 1)
    return { ok: false, reason: 'Invalid channel bandwidth' };
  return { ok: true, slot, centreHz: lo + c.offset_hz, bandwidthHz: rate * (1 + rolloff) };
}

/** Peak of bins wholly within the selected channel, rejecting clipped bands. */
export function measureChannelPeak(frame, band) {
  if (!band?.ok) return band ?? { ok: false, reason: 'No channel selected' };
  if (!Number.isFinite(band.centreHz) || !(band.bandwidthHz > 0) || !Number.isFinite(band.bandwidthHz))
    return { ok: false, reason: 'Invalid channel bandwidth' };
  const { db, bins, binHz, centreHz, unit } = frame ?? {};
  if (unit !== 0) return { ok: false, reason: 'Spectrum is not in dBFS' };
  if (!db?.length || db.length !== bins || !(binHz > 0) || !Number.isFinite(binHz) || !Number.isFinite(centreHz))
    return { ok: false, reason: 'Invalid spectrum' };
  // Protocol bin k is centred at centreHz + (k - N/2) * binHz.
  const start = centreHz - (bins / 2 + 0.5) * binHz, end = start + bins * binHz;
  const lo = band.centreHz - band.bandwidthHz / 2, hi = band.centreHz + band.bandwidthHz / 2;
  if (lo < start || hi > end) return { ok: false, reason: hi <= start || lo >= end ? 'Channel outside spectrum' : 'Channel partly outside spectrum' };
  // Exclude boundary bins which can contain a stronger neighbouring channel
  // after max-pooling. A narrow channel may need a higher FFT resolution.
  const first = Math.max(0, Math.ceil((lo - start) / binHz - 1e-9));
  const last = Math.min(bins, Math.floor((hi - start) / binHz + 1e-9));
  if (first >= last) return { ok: false, reason: 'Channel narrower than spectrum resolution' };
  let peakDb = -Infinity;
  for (let i = first; i < last; i++) {
    if (!Number.isFinite(db[i])) return { ok: false, reason: 'Invalid spectrum level' };
    peakDb = Math.max(peakDb, db[i]);
  }
  return { ok: true, peakDb, binsUsed: last - first, binHz };
}

/** Frame-rate-independent smoothing in linear power, with a resettable best. */
export class ChannelPeakTracker {
  constructor({ smoothingMs = 350, staleMs = 2000 } = {}) {
    this.smoothingMs = smoothingMs;
    this.staleMs = staleMs;
    this.reset();
  }
  reset() { this.power = null; this.bestDb = null; this.at = null; this.key = null; }
  push(db, now, key) {
    if (!Number.isFinite(db) || !Number.isFinite(now)) return null;
    const power = 10 ** (db / 10), dt = this.at == null ? Infinity : now - this.at;
    if (this.power == null || key !== this.key || dt < 0 || dt > this.staleMs) this.reset();
    const a = this.power == null || this.smoothingMs <= 0 ? 1 : -Math.expm1(-Math.max(0, dt) / this.smoothingMs);
    this.power = this.power == null ? power : this.power + (power - this.power) * a;
    this.at = now; this.key = key;
    const valueDb = 10 * Math.log10(this.power);
    this.bestDb = this.bestDb == null ? valueDb : Math.max(this.bestDb, valueDb);
    return this.read(now);
  }
  read(now) {
    return this.at == null || now - this.at > this.staleMs ? null : { valueDb: 10 * Math.log10(this.power), bestDb: this.bestDb };
  }
  resetPeak() { this.bestDb = this.power == null ? null : 10 * Math.log10(this.power); }
}
