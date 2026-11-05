import CoreGraphics
import Foundation

extension Station {
  /// Explicit screenshot mode only. No network connection or transmission is started.
  func loadDemo() {
    func json(_ s: String) -> JSON { (try? JSON.decode(Data(s.utf8))) ?? .null }
    role = "admin"
    connection = "Demo · offline"
    documents["/api/info"] = json(
      """
      {"server":"plutosatd 0.1.0","protocol":1,"hardware":"board","adc_rate_hz":12000000,"rx_core":{"version":"2.0.0"},"sym_rate":{"total_max":2280000}}
      """)
    documents["/api/radio"] = json(
      """
      {"rx_lo_hz":744500000,"lnb_lo_hz":9750000000,"gain_mode":"slow_attack","gain_db":40,"rf_bandwidth_hz":12000000,"loopback":"off"}
      """)
    let config = json(
      """
      {"offset_hz":1250000,"sym_rate":333000,"modcod":"auto","pilots":false,"rolloff":0.35,"gold":0,"iterations":30,"ddc_gain":4,"auto_start":false,"scan":{"dwell_frames":8,"min_dwell_s":0.3,"max_dwell_s":12,"fail_frames":4,"relock_s":5,"order":["qpsk2/3","qpsk3/4"],"pls":true,"pls_count":3},"watchdog":{"enabled":true,"frames":12,"min_s":0.5}}
      """)
    for n in 0..<2 {
      documents["/api/rx/\(n)"] = .object([
        "slot": .number(Double(n)), "available": .bool(true), "running": .bool(n == 0),
        "config": config,
      ])
    }
    statuses[0] = json(
      """
      {"slot":0,"state":"locked","locked":true,"modcod":"qpsk2/3","mer_db":12.8,"esn0_db":13.1,"ts_bitrate":440751,"service":{"name":"QO-100 · Wideband"},"counters":{"frames":12408,"lost":0,"bad":0},"llrq":{"depth":0,"dropped":0,"max_it_lo":38}}
      """)
    documents["/api/tx/0"] = json(
      """
      {"slot":0,"available":true,"state":"off","config":{"freq_hz":2405500000,"offset_hz":1250000,"sym_rate":333000,"modcod":"qpsk2/3","pilots":false,"rolloff":0.35,"gold":0,"atten_db":30,"carrier_only":false,"callsign":"M0ABC","video_codec":"h265","audio_codec":"aac","audio_bps":0,"mux_delay_ms":200,"keyframe_frames":14,"queue_max_ms":800,"inflight_ms":50,"rate_margin":0.05,"timeout_s":900,"heartbeat_s":3},"limits":{"band_min_hz":2401500000,"band_max_hz":2409500000},"plan":{"modcod":"qpsk2/3","video_bps":310000,"audio_bps":24000,"frame_ms":97.5,"recommended":{"width":640,"height":360,"fps":20,"keyint_s":3}}}
      """)
    var snapshot = SpectrumSnapshot()
    snapshot.centre = 744_500_000
    snapshot.binHz = 12_000_000 / 1024
    snapshot.bins = (0..<1024).map { i in
      let x = Double(i)
      let noise = sin(x * 1.71) * 2 + cos(x * 0.31) * 1.5
      let a = 47 * exp(-pow((x - 620) / 20, 8))
      let b = 29 * exp(-pow((x - 290) / 11, 6))
      let c = 36 * exp(-pow((x - 810) / 28, 8))
      return Float(-103 + noise + a + b + c)
    }
    snapshot.rows = (0..<80).map { y in
      stride(from: 0, to: 1024, by: 4).map { x in
        snapshot.bins[x] + Float(sin(Double(x + y * 7)) * 2)
      }
    }
    spectra[0] = snapshot
    constellations[0] = (0..<1024).map { i in
      let side = i % 4
      return CGPoint(
        x: (side % 2 == 0 ? -0.5 : 0.5) + sin(Double(i) * 2.1) * 0.065,
        y: (side < 2 ? -0.5 : 0.5) + cos(Double(i) * 1.7) * 0.065)
    }
    var nb = snapshot
    nb.centre = 739_750_000
    nb.binHz = 600000 / 1024
    spectra[20] = nb
    var zoom = nb
    zoom.centre = 739_701_550
    zoom.binHz = 48000 / 1024
    spectra[16] = zoom
    nbSession = json(
      """
      {"id":1,"channel":0,"freq_hz":739700000,"mode":"usb","filter_hz":2700,"agc":"medium","config":{"cw_pitch_hz":700,"manual_gain_db":50}}
      """)
    nbSessions = [
      .object([
        "id": .number(1), "name": .string("M0ABC"), "freq_hz": .number(739_700_000),
        "mode": .string("usb"),
      ])
    ]
    documents["/api/ft8"] = .object(["state": .string("running"), "mode": .string("FT8")])
    nbLevel = -73

  }
}
