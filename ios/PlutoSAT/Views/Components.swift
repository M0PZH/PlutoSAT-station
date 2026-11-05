import SwiftUI

extension Color {
  static let stationAccent = Color(
    uiColor: UIColor {
      $0.userInterfaceStyle == .dark
        ? UIColor(red: 0.30, green: 0.89, blue: 0.77, alpha: 1)
        : UIColor(red: 0.02, green: 0.43, blue: 0.37, alpha: 1)
    })
  static let stationBackground = Color(
    uiColor: UIColor {
      $0.userInterfaceStyle == .dark
        ? UIColor(red: 0.035, green: 0.055, blue: 0.09, alpha: 1)
        : UIColor(red: 0.94, green: 0.96, blue: 0.97, alpha: 1)
    })
  static let stationSurface = Color(
    uiColor: UIColor {
      $0.userInterfaceStyle == .dark
        ? UIColor(red: 0.075, green: 0.10, blue: 0.15, alpha: 1) : .white
    })
}
struct Panel<Content: View>: View {
  var title: String, symbol: String, detail: String = ""
  @ViewBuilder var content: Content
  var body: some View {
    VStack(alignment: .leading, spacing: 16) {
      HStack(spacing: 8) {
        Image(systemName: symbol).foregroundStyle(Color.stationAccent)
        Text(title).font(.subheadline.weight(.semibold))
        Spacer(minLength: 4)
        if !detail.isEmpty { Text(detail).font(.caption.monospaced()).foregroundStyle(.secondary) }
      }
      content
    }
    .padding(18).frame(maxWidth: .infinity, alignment: .leading)
    .background(Color.stationSurface, in: RoundedRectangle(cornerRadius: 22))
    .overlay { RoundedRectangle(cornerRadius: 22).stroke(.white.opacity(0.065), lineWidth: 1) }
  }
}
struct Metric: View {
  let title: String, value: String
  var unit = "", color = Color.primary
  var body: some View {
    VStack(alignment: .leading, spacing: 5) {
      Text(title.uppercased()).font(.system(size: 10, weight: .semibold, design: .rounded))
        .tracking(1.2).foregroundStyle(.secondary)
      (Text(value).font(.system(.title2, design: .rounded, weight: .medium)).foregroundStyle(color)
        + Text(unit.isEmpty ? "" : " \(unit)").font(.caption).foregroundStyle(.secondary))
        .monospacedDigit().lineLimit(1).minimumScaleFactor(0.6)
    }.frame(maxWidth: .infinity, alignment: .leading)
  }
}
struct StatusPill: View {
  let text: String
  var color = Color.stationAccent
  var body: some View {
    Label {
      Text(text).font(.caption.weight(.semibold))
    } icon: {
      Circle().fill(color).frame(width: 5, height: 5)
    }
    .foregroundStyle(color).padding(.horizontal, 10).padding(.vertical, 6).background(
      color.opacity(0.12), in: Capsule())
  }
}
struct StationHeader: View {
  @EnvironmentObject var station: Station
  let eyebrow: String, title: String
  var body: some View {
    VStack(alignment: .leading, spacing: 8) {
      HStack {
        Text(eyebrow.uppercased()).font(.system(size: 10, weight: .bold)).tracking(2.5)
          .foregroundStyle(Color.stationAccent)
        Spacer()
        StatusPill(text: station.connection, color: station.connected ? .stationAccent : .secondary)
      }
      Text(title).font(.system(.largeTitle, design: .rounded, weight: .bold))
    }.padding(.top, 8).padding(.bottom, 4)
  }
}
struct StationScroll<Content: View>: View {
  @ViewBuilder var content: Content
  var body: some View {
    ScrollView {
      VStack(alignment: .leading, spacing: 18) { content }.padding(.horizontal, 20).padding(
        .bottom, 30
      ).frame(maxWidth: 1100).frame(maxWidth: .infinity)
    }.background(Color.stationBackground).toolbar(.hidden, for: .navigationBar)
  }
}
struct EmptyStream: View {
  var title = "Ready when you are", subtitle = "Connect to your station to start receiving."
  var symbol = "antenna.radiowaves.left.and.right"
  var body: some View {
    VStack(spacing: 12) {
      ZStack {
        Circle().stroke(Color.stationAccent.opacity(0.08), lineWidth: 1).frame(
          width: 108, height: 108)
        Circle().stroke(Color.stationAccent.opacity(0.14), lineWidth: 1).frame(
          width: 76, height: 76)
        Image(systemName: symbol).font(.system(size: 30, weight: .light)).foregroundStyle(
          Color.stationAccent)
      }
      Text(title).font(.headline)
      Text(subtitle).font(.caption).foregroundStyle(.secondary).multilineTextAlignment(.center)
    }.padding(20).frame(maxWidth: .infinity)
  }
}
struct PlayerPanel: View {
  @ObservedObject var player: ReceiverPlayer
  let label: String
  var body: some View {
    VStack(spacing: 0) {
      ZStack {
        VideoSurface(player: player)
        if !player.hasVideo {
          EmptyStream(title: "Listening for video", subtitle: player.note, symbol: "play.rectangle")
        }
        VStack {
          HStack {
            Text(label).font(.caption2.bold().monospaced()).padding(7).background(
              .black.opacity(0.5), in: Capsule())
            Spacer()
          }
          Spacer()
        }.padding(12)
      }.aspectRatio(16 / 9, contentMode: .fit).background(.black)
      HStack(spacing: 12) {
        Image(systemName: "waveform").foregroundStyle(Color.stationAccent)
        Text(player.hasVideo ? "Live picture" : "Awaiting signal").font(.caption).foregroundStyle(
          .secondary)
        Spacer()
        Button {
          player.muted.toggle()
          try? AudioSession.activate()
        } label: {
          Image(systemName: player.muted ? "speaker.slash.fill" : "speaker.wave.2.fill").frame(
            width: 32, height: 32)
        }.accessibilityLabel(player.muted ? "Unmute receive audio" : "Mute receive audio")
        Slider(value: $player.volume, in: 0...1).frame(maxWidth: 90).accessibilityLabel(
          "Receive volume")
      }.padding(.horizontal, 14).padding(.vertical, 7).background(Color.stationSurface)
    }.clipShape(RoundedRectangle(cornerRadius: 22)).environment(\.colorScheme, .dark)
  }
}
struct SpectrumView: View {
  let snapshot: SpectrumSnapshot
  var lnb = 9750e6
  var marker: Double?
  var onTune: ((Double) -> Void)?
  @State private var floor = -115.0
  @State private var ceiling = -25.0
  @State private var zoom = 1.0
  @State private var previousZoom = 1.0
  @State private var controls = false
  var body: some View {
    VStack(spacing: 8) {
      if snapshot.bins.isEmpty {
        EmptyStream(
          title: "Spectrum is quiet", subtitle: "Live FFT data appears here when connected.",
          symbol: "waveform.path")
      } else {
        GeometryReader { geometry in
          Canvas { context, size in
            let bins = visibleBins
            let traceHeight = size.height * 0.50
            for i in 0...3 {
              let y = Double(i) * traceHeight / 3
              var p = Path()
              p.move(to: CGPoint(x: 0, y: y))
              p.addLine(to: CGPoint(x: size.width, y: y))
              context.stroke(p, with: .color(.white.opacity(0.07)), lineWidth: 0.5)
              context.draw(
                Text("\(Int(ceiling - Double(i)*(ceiling-floor)/3))").font(
                  .system(size: 9, design: .monospaced)
                ).foregroundStyle(.secondary), at: CGPoint(x: 14, y: y + 8))
            }
            var line = Path()
            for (i, db) in bins.enumerated() {
              let point = CGPoint(
                x: Double(i) / Double(max(1, bins.count - 1)) * size.width,
                y: min(
                  traceHeight, max(0, (ceiling - Double(db)) / (ceiling - floor) * traceHeight)))
              if i == 0 { line.move(to: point) } else { line.addLine(to: point) }
            }
            var area = line
            area.addLine(to: CGPoint(x: size.width, y: traceHeight))
            area.addLine(to: CGPoint(x: 0, y: traceHeight))
            area.closeSubpath()
            context.fill(
              area,
              with: .linearGradient(
                Gradient(colors: [.stationAccent.opacity(0.25), .stationAccent.opacity(0.01)]),
                startPoint: .zero, endPoint: CGPoint(x: 0, y: traceHeight)))
            context.stroke(line, with: .color(.stationAccent), lineWidth: 1)
            if let image = waterfall() {
              context.draw(
                Image(decorative: image, scale: 1),
                in: CGRect(
                  x: 0, y: traceHeight + 8, width: size.width, height: size.height - traceHeight - 8
                ))
            }
            if let marker {
              let fraction =
                (marker - snapshot.centre) / (snapshot.binHz * Double(snapshot.bins.count) / zoom)
                + 0.5
              if 0...1 ~= fraction {
                var p = Path()
                p.move(to: CGPoint(x: fraction * size.width, y: 0))
                p.addLine(to: CGPoint(x: fraction * size.width, y: size.height))
                context.stroke(
                  p, with: .color(.orange), style: StrokeStyle(lineWidth: 1, dash: [4, 3]))
              }
            }
          }
          .contentShape(Rectangle())
          .gesture(
            DragGesture(minimumDistance: 0).onEnded { value in
              let fraction = min(1, max(0, value.location.x / geometry.size.width))
              onTune?(
                snapshot.centre + (fraction - 0.5) * snapshot.binHz * Double(snapshot.bins.count)
                  / zoom)
            }
          )
          .simultaneousGesture(
            MagnificationGesture().onChanged { zoom = min(8, max(1, previousZoom * $0)) }.onEnded {
              _ in previousZoom = zoom
            })
        }.frame(height: 210).clipped().accessibilityLabel(
          "Live spectrum and waterfall. Pinch to zoom; tap to tune.")
        HStack {
          ForEach(0..<3) { i in
            Text(
              mhz(
                snapshot.centre + lnb + Double(i - 1) * snapshot.binHz * Double(snapshot.bins.count)
                  / zoom / 2, digits: 3)
            ).frame(
              maxWidth: .infinity, alignment: i == 0 ? .leading : i == 1 ? .center : .trailing)
          }
        }.font(.system(size: 9, design: .monospaced)).foregroundStyle(.secondary)
        HStack {
          Text("MHz · tap to tune")
          Spacer()
          Button(controls ? "Done" : "Levels") { controls.toggle() }
          if zoom > 1 {
            Button("\(Int(zoom))×") {
              zoom = 1
              previousZoom = 1
            }
          }
        }.font(.caption2).foregroundStyle(.secondary)
        if controls {
          VStack {
            HStack {
              Text("Floor \(Int(floor)) dB")
              Slider(value: $floor, in: -140 ... -60)
            }
            HStack {
              Text("Ceiling \(Int(ceiling)) dB")
              Slider(value: $ceiling, in: -55 ... -5)
            }
          }.font(.caption)
        }
      }
    }
  }
  private var visibleBins: ArraySlice<Float> {
    let n = max(1, Int(Double(snapshot.bins.count) / zoom))
    let start = (snapshot.bins.count - n) / 2
    return snapshot.bins[start..<start + n]
  }
  private func waterfall() -> CGImage? {
    guard let width = snapshot.rows.first?.count, width > 0, !snapshot.rows.isEmpty else {
      return nil
    }
    let height = snapshot.rows.count
    var pixels = [UInt8](repeating: 255, count: width * height * 4)
    for (y, row) in snapshot.rows.enumerated() {
      for (x, db) in row.prefix(width).enumerated() {
        let t = min(1.0, max(0, (Double(db) - floor) / (ceiling - floor)))
        let p = (y * width + x) * 4
        pixels[p] = UInt8(min(255, max(0, (t - 0.55) * 560)))
        pixels[p + 1] = UInt8(min(255, t * t * 370))
        pixels[p + 2] = UInt8(min(255, 24 + t * 190))
        pixels[p + 3] = 255
      }
    }
    guard let provider = CGDataProvider(data: Data(pixels) as CFData),
      let image = CGImage(
        width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: width * 4,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.last.rawValue), provider: provider,
        decode: nil, shouldInterpolate: false, intent: .defaultIntent)
    else { return nil }
    let w = max(1, Int(Double(width) / zoom))
    return image.cropping(to: CGRect(x: (width - w) / 2, y: 0, width: w, height: height))
  }
}
struct JSONDetails: View {
  let value: JSON
  var body: some View {
    ForEach(value.object.keys.sorted(), id: \.self) { key in
      let v = value[key]
      if case .object = v {
        DisclosureGroup(key.replacingOccurrences(of: "_", with: " ").capitalized) {
          JSONDetails(value: v)
        }
      } else if case .array = v {
        DisclosureGroup(key.replacingOccurrences(of: "_", with: " ").capitalized) {
          ForEach(Array(v.array.enumerated()), id: \.offset) { i, child in
            if case .object = child {
              DisclosureGroup("Item \(i+1)") { JSONDetails(value: child) }
            } else {
              Text(child.display).font(.caption.monospaced()).textSelection(.enabled)
            }
          }
        }
      } else {
        LabeledContent(key.replacingOccurrences(of: "_", with: " ").capitalized) {
          Text(v.display).monospacedDigit().textSelection(.enabled).multilineTextAlignment(
            .trailing)
        }
      }
    }
  }
}
