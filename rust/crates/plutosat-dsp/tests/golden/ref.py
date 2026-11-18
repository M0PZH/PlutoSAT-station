"""Reference values from the Python models of the main repository, for
tests/golden.rs. Usage: python ref.py <FW_ROOT> <command> [args]; prints
one line of space-separated values per item (or writes files).

  nbiq '<json list of [fs, rate, gain, npairs, atten, budget]>' '<json list of [foff, fs]>'
       '<json list of [fouts, npairs]>' ['<json list of fouts>']
      nbiq.design() for each entry, finc_for() for each offset, the LUT,
      fir_check() for each channel set, allocate() for each rate set (P,
      or "error"), the model's limits
  rxfixed '<json list of rolloffs>' '<json list of decimations>' ['<json list of total decimations>']
      rxfixed.timing_coefs, ddc_coefs, ddc_config (R D cic_shift shift coefs, or none),
      timing_gains, pll_gains, fs_threshold
  txmodel '<json list of [sps, rolloff]>' '<json list of gold codes>'
      txmodel.tx_config(sps, rolloff): P R cic_shift coefs, gold_init
  grframes RATE_IDX ROLLOFF NPKT SEED TS_OUT FRAMES_OUT
      the TS of test_bbframe/test_bbdeframe (np.random.default_rng(SEED))
      and gr-dtv's dvb_bbheader_bb BBFRAMEs for it (packed bytes)
"""
import json
import os
import sys

import numpy as np

root, cmd, args = sys.argv[1], sys.argv[2], sys.argv[3:]
sys.path.insert(0, os.path.join(root, "nbiq", "model"))
sys.path.insert(0, os.path.join(root, "dvbs2", "model"))

def line(*v):
    print(" ".join(str(x) for x in v))


if cmd == "nbiq":
    import nbiq
    import inspect
    has_budget = "budget" in inspect.signature(nbiq.design).parameters
    for fs, rate, gain, npairs, atten, budget in json.loads(args[0]):
        try:
            kw = {"budget": budget} if has_budget and budget is not None else {}
            d = nbiq.design(fs, rate, gain=gain, npairs=npairs, atten=atten, **kw)
            line("design", d["R"], d["cshift"], d["oshift"], d["npairs"], repr(float(d["fout"])), *d["h"])
        except ValueError:
            line("error")
    for f, fs in json.loads(args[1]):
        line("finc", nbiq.finc_for(f, fs))
    line("lut", *nbiq.lut())
    for fouts, npairs in json.loads(args[2]) if len(args) > 2 else []:
        if hasattr(nbiq, "fir_check"):
            load, jq, ok = nbiq.fir_check(fouts, npairs)
            line("fir_check", repr(float(load)), jq, int(ok))
        else:
            line("fir_check", "None")
    for fouts in json.loads(args[3]) if len(args) > 3 else []:
        if not hasattr(nbiq, "allocate"):
            line("allocate", "None")
            continue
        try:
            line("allocate", nbiq.allocate(fouts)[0])
        except ValueError:
            line("allocate", "error")
    line("limits", *[getattr(nbiq, k, None) for k in
                     ("NCH", "R_MIN", "R_MAX", "NPAIRS_MAX", "CIC_N", "CLK_HZ", "FIR_BUDGET",
                      "FIR_LOAD", "FIR_PAIRS", "FIR_JQ")])
elif cmd == "rxfixed":
    import rxfixed as fx
    for ro in json.loads(args[0]):
        line("timing", *fx.timing_coefs(ro).ravel().tolist())
    for d in json.loads(args[1]):
        line("ddc", *fx.ddc_coefs(d).tolist())
    for d in json.loads(args[2]) if len(args) > 2 else []:
        try:
            c = fx.ddc_config(d)
            line("cfg", c["R"], c["D"], c["cic_shift"], c["shift"], *c["coefs"].tolist())
        except ValueError:
            line("cfg", "none")
    line("gains", *fx.timing_gains(), *fx.pll_gains(), fx.fs_threshold())
elif cmd == "txmodel":
    import txmodel as m
    for sps, ro in json.loads(args[0]):
        if hasattr(m, "tx_config"):
            c = m.tx_config(sps, ro)
            line("cfg", c["P"], c["R"], c["cic_shift"], *c["coefs"].tolist())
        else:
            line("cfg", sps, 1, 0, *m.rrc_coefs(sps, ro, 16).tolist())
    for g in json.loads(args[1]):
        line("gold", *m.gold_init(g))
    for r in m.RATES:
        e = m.LDPC[r]
        line("ldpc", r, e["kbch"], e["kldpc"], e["t"], e["q"])
elif cmd == "grframes":
    import grref
    import txmodel as m
    rate_idx, rolloff, npkt, seed = int(args[0]), float(args[1]), int(args[2]), int(args[3])
    rng = np.random.default_rng(seed)
    ts = rng.integers(0, 256, (npkt, 188), dtype=np.uint8)
    ts[:, 0] = 0x47
    bits = grref.bbheader(ts.ravel(), m.RATES[rate_idx], rolloff)
    kb = m.LDPC[m.RATES[rate_idx]]["kbch"]
    nf = len(bits) // kb
    with open(args[4], "wb") as f:
        f.write(ts.tobytes())
    with open(args[5], "wb") as f:
        f.write(np.packbits(bits[:nf * kb]).tobytes())
else:
    sys.exit("unknown command " + cmd)
