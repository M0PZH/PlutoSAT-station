// QO-100 narrowband transponder band plan for HamUI's channel strip
// (Spectrum `channels`, the plan format of hamui/src/js/ham/channels.js).
//
// HamUI (cfe9232) only ships the wideband plan (`bandplans.qo100Wideband`);
// this is a local plan in the same format until HamUI has one (requested
// upstream as `bandplans.qo100Narrowband`).
//
// Source: AMSAT-DL, "QO-100 NB Transponder Bandplan and Operating
// Guidelines", https://amsat-dl.org/en/p4-a-nb-transponder-bandplan-and-operating-guidelines
// (the plan as extended on 2020-02-14; downlink frequencies, MHz):
//   10489.500-.505  lower beacon (CW, 400 Hz shift) + guard
//   10489.505-.540  CW only
//   10489.540-.580  digimodes, max. 500 Hz bandwidth
//   10489.580-.650  digimodes, max. 2.7 kHz
//   10489.650-.745  SSB only, max. 2.7 kHz
//   10489.745-.755  middle beacon 10489.750 (400 bit/s BPSK) + guards
//   10489.755-.850  SSB only, max. 2.7 kHz
//   10489.850-.8575 broadcast 10489.855 + guards
//   10489.8575-.865 emergency 10489.860 + guards
//   10489.865-.990  mixed modes (max. 2.7 kHz), special purpose, contests
//   10489.990-.997  multimedia beacon 10489.9935 (8APSK 7200 bit/s) + guards
//   10489.997-10490.000 upper beacon 10490.000 (CW, 400 Hz shift) + guard
// The strip is an operating aid; check the published plan before transmitting.

const MHz = 1e6;

const deepFreeze = (o) => { Object.values(o).forEach((v) => v && typeof v === 'object' && deepFreeze(v)); return Object.freeze(o); };

/** Segments of the plan (downlink Hz), with the mode a click in them suggests. */
export const NB_SEGMENTS = deepFreeze([
  { from: 10489.500 * MHz, to: 10489.505 * MHz, label: 'Beacon', mode: 'cw' },
  { from: 10489.505 * MHz, to: 10489.540 * MHz, label: 'CW', mode: 'cw' },
  { from: 10489.540 * MHz, to: 10489.580 * MHz, label: 'Digi 500 Hz', mode: 'usb' },
  { from: 10489.580 * MHz, to: 10489.650 * MHz, label: 'Digi 2.7 kHz', mode: 'usb' },
  { from: 10489.650 * MHz, to: 10489.745 * MHz, label: 'SSB', mode: 'usb' },
  { from: 10489.745 * MHz, to: 10489.755 * MHz, label: 'Beacon', mode: 'usb' },
  { from: 10489.755 * MHz, to: 10489.850 * MHz, label: 'SSB', mode: 'usb' },
  { from: 10489.850 * MHz, to: 10489.8575 * MHz, label: 'Bcst', mode: 'usb' },
  { from: 10489.8575 * MHz, to: 10489.865 * MHz, label: 'Emerg', mode: 'usb' },
  { from: 10489.865 * MHz, to: 10489.990 * MHz, label: 'Mixed · contest', mode: 'usb' },
  { from: 10489.990 * MHz, to: 10489.997 * MHz, label: 'MM beacon', mode: 'usb' },
  { from: 10489.997 * MHz, to: 10490.000 * MHz, label: 'Beacon', mode: 'cw' },
]);

/** The plan for HamUI's Spectrum `channels` option (receive only). */
export const qo100Narrowband2020 = deepFreeze({
  meta: {
    name: 'QO-100 narrowband transponder',
    date: '2020-02-14',
    source: 'AMSAT-DL NB transponder bandplan (https://amsat-dl.org/en/p4-a-nb-transponder-bandplan-and-operating-guidelines)',
  },
  offsetHz: -8089.5 * MHz,       // uplink = downlink - 8089.5 MHz (2400.0 .. 2400.5 MHz)
  select: 'rx',
  occupancy: false,
  // fixed frequencies: the beacons and the reserved channels, across the strip
  fixed: [
    { hz: 10489.5025 * MHz, width: 5e3, label: 'CW beacon', rxOnly: true, data: { mode: 'cw' } },
    { hz: 10489.750 * MHz, width: 5e3, label: 'PSK beacon', rxOnly: true, data: { mode: 'usb' } },
    { hz: 10489.855 * MHz, width: 4e3, label: 'Bcst', data: { mode: 'usb' } },
    { hz: 10489.860 * MHz, width: 4e3, label: 'Emergency', data: { mode: 'usb' } },
    { hz: 10489.9935 * MHz, width: 6e3, label: 'MM beacon', rxOnly: true, data: { mode: 'usb' } },
    { hz: 10489.9985 * MHz, width: 3e3, label: 'CW beacon', rxOnly: true, data: { mode: 'cw' } },
  ],
  lanes: [],
  regions: NB_SEGMENTS.map(({ from, to, label }) => ({ from, to, label })),
});

export const qo100Narrowband = qo100Narrowband2020;

/** The segment containing a downlink frequency, or null. */
export function segmentAt(downlinkHz) {
  return NB_SEGMENTS.find((s) => downlinkHz >= s.from && downlinkHz < s.to) ?? null;
}
