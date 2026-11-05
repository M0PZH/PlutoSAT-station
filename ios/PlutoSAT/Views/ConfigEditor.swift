import SwiftUI

struct EditorTarget: Identifiable {
  let title: String, path: String, value: JSON
  var keys: [String]? = nil
  var id: String { path }
}
struct InvalidFields: PreferenceKey {
  static let defaultValue: Set<String> = []
  static func reduce(value: inout Set<String>, nextValue: () -> Set<String>) {
    value.formUnion(nextValue())
  }
}
struct ConfigEditor: View {
  @EnvironmentObject var station: Station
  @Environment(\.dismiss) var dismiss
  let target: EditorTarget
  @State private var draft: Object = [:]
  @State private var saving = false
  @State private var failure: String?
  @State private var invalidFields: Set<String> = []
  var body: some View {
    NavigationStack {
      Form {
        Section {
          EditorFields(object: $draft, path: target.path)
        } footer: {
          Text(
            "Frequencies in Hz; rates in samples or bits per second. Changes apply to the station immediately. The station validates every setting."
          )
        }
        if !invalidFields.isEmpty {
          Section {
            Text("Check: \(invalidFields.sorted().joined(separator: ", "))").foregroundStyle(.red)
          }
        }
        if let failure { Section { Text(failure).foregroundStyle(.red) } }
      }
      .onPreferenceChange(InvalidFields.self) { invalidFields = $0 }
      .navigationTitle(target.title).navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .cancellationAction) {
          Button("Cancel") { dismiss() }.disabled(saving)
        }
        ToolbarItem(placement: .confirmationAction) {
          Button {
            save()
          } label: {
            if saving { ProgressView() } else { Text("Apply").bold() }
          }.disabled(saving || !station.connected || !invalidFields.isEmpty)
        }
      }
      .onAppear { draft = target.value.object.filter { target.keys?.contains($0.key) ?? true } }
      .interactiveDismissDisabled(saving)
    }.tint(.stationAccent)
  }
  private func save() {
    saving = true
    Task {
      do {
        var changed = draft.filter { target.value[$0.key] != $0.value }
        if target.path == "/api/tx/0/config", station.txState != "off" { await station.off() }
        if target.path.contains("/rx/"), let rate = changed["sym_rate"]?.double {
          let slot = target.path.contains("/0/") ? 0 : 1
          let other = 1 - slot
          let otherSlot = station.documents["/api/rx/\(other)"] ?? .null
          let otherRate =
            otherSlot["running"].bool
            ? station.statuses[other]?["sym_rate"].double ?? otherSlot["config"]["sym_rate"].double
            : 0
          let exact = 6e6 / (6e6 / rate).rounded()
          if exact + otherRate > max(1, station.info["sym_rate"]["total_max"].double) {
            throw StationError(
              message: "Both receive slots together exceed the station’s symbol-rate limit.")
          }
        }
        if changed.isEmpty {
          dismiss()
          saving = false
          return
        }
        // Nested objects are complete settings objects, as required by the API.
        for (key, value) in draft where value.object.count > 0 && changed[key] != nil {
          changed[key] = value
        }
        try await station.save(target.path, value: .object(changed))
        dismiss()
      } catch { failure = error.localizedDescription }
      saving = false
    }
  }
}
struct EditorFields: View {
  @Binding var object: Object
  var path = ""
  private let choices: [String: [String]] = [
    "modcod": ["auto"] + modcods, "gain_mode": ["manual", "slow_attack", "fast_attack", "hybrid"],
    "mode": ["usb", "lsb", "cw", "FT8", "FT4"], "agc": ["fast", "medium", "slow", "off"],
    "source": ["rx0", "rx1", "channel", "session"], "video_codec": ["h264", "h265"],
    "audio_codec": ["opus", "aac"],
  ]
  var body: some View {
    ForEach(object.keys.sorted(), id: \.self) { key in
      let value = object[key] ?? .null
      let binding = Binding<JSON>(get: { object[key] ?? .null }, set: { object[key] = $0 })
      let label = key.replacingOccurrences(of: "_", with: " ").capitalized
      switch value {
      case .object:
        DisclosureGroup(label) {
          EditorFields(
            object: Binding(
              get: { binding.wrappedValue.object }, set: { binding.wrappedValue = .object($0) }),
            path: path)
        }
      case .bool:
        Toggle(
          label,
          isOn: Binding(
            get: { binding.wrappedValue.bool }, set: { binding.wrappedValue = .bool($0) }))
      case .number:
        if key == "sym_rate" {
          Picker(
            label,
            selection: Binding(
              get: { binding.wrappedValue.int }, set: { binding.wrappedValue = .number(Double($0)) }
            )
          ) {
            ForEach(Array(Set(symbolRates + [value.int])).sorted(), id: \.self) {
              Text("\($0.formatted()) S/s").tag($0)
            }
          }
        } else {
          NumericField(label: label, value: binding)
        }
      case .string:
        if let options = options(for: key) {
          Picker(
            label,
            selection: Binding(
              get: { binding.wrappedValue.string }, set: { binding.wrappedValue = .string($0) })
          ) {
            ForEach(Array(Set(options + [value.string])).sorted(), id: \.self) { Text($0).tag($0) }
          }
        } else {
          TextField(
            label,
            text: Binding(
              get: { binding.wrappedValue.string }, set: { binding.wrappedValue = .string($0) })
          ).textInputAutocapitalization(.never).autocorrectionDisabled()
        }
      case .array, .null: RawJSONField(label: label, value: binding)
      }
    }
  }
}
extension EditorFields {
  fileprivate func options(for key: String) -> [String]? {
    if key == "modcod" { return path.contains("/tx/") ? modcods : ["auto"] + modcods }
    if key == "mode" { return path == "/api/ft8" ? ["FT8", "FT4"] : ["usb", "lsb", "cw"] }
    if key == "source" { return path == "/api/ft8" ? ["channel", "session"] : ["rx0", "rx1"] }
    return choices[key]
  }
}
struct NumericField: View {
  let label: String
  @Binding var value: JSON
  @State private var text = ""
  @State private var invalid = false
  var body: some View {
    LabeledContent(label) {
      TextField(label, text: $text).keyboardType(.numbersAndPunctuation).multilineTextAlignment(
        .trailing
      ).monospacedDigit()
        .onAppear { text = String(value.double) }
        .onChange(of: text) { _, v in
          if let n = Double(v.replacingOccurrences(of: ",", with: ".")), n.isFinite {
            value = .number(n)
            invalid = false
          } else {
            invalid = true
          }
        }
    }.preference(key: InvalidFields.self, value: invalid ? [label] : [])
  }
}
struct RawJSONField: View {
  let label: String
  @Binding var value: JSON
  @State private var text = ""
  @State private var invalid = false
  var body: some View {
    VStack(alignment: .leading) {
      Text(label)
      TextField("JSON value", text: $text, axis: .vertical).font(.caption.monospaced())
        .textInputAutocapitalization(.never).autocorrectionDisabled()
        .onAppear { text = String(decoding: value.data, as: UTF8.self) }
        .onChange(of: text) { _, v in
          if let parsed = try? JSON.decode(Data(v.utf8)) {
            value = parsed
            invalid = false
          } else {
            invalid = true
          }
        }
      if invalid { Text("Enter valid JSON before applying.").font(.caption).foregroundStyle(.red) }
    }.preference(key: InvalidFields.self, value: invalid ? [label] : [])
  }
}
