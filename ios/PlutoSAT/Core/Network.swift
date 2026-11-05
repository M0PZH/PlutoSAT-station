import Foundation
import Security

struct Credentials {
  static func token(for host: String) -> String? {
    let q: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: "org.plutosat.station", kSecAttrAccount as String: host,
      kSecReturnData as String: true,
    ]
    var result: CFTypeRef?
    guard SecItemCopyMatching(q as CFDictionary, &result) == errSecSuccess,
      let data = result as? Data
    else { return nil }
    return String(data: data, encoding: .utf8)
  }
  static func save(_ token: String?, host: String) {
    let q: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: "org.plutosat.station", kSecAttrAccount as String: host,
    ]
    SecItemDelete(q as CFDictionary)
    if let token {
      var item = q
      item[kSecValueData as String] = Data(token.utf8)
      item[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
      SecItemAdd(item as CFDictionary, nil)
    }
  }
}
@MainActor final class API {
  let base: URL
  var token: String?
  let session: URLSession
  init(address: String) throws {
    guard let u = URL(string: address.trimmingCharacters(in: .whitespacesAndNewlines)),
      ["http", "https"].contains(u.scheme), u.host != nil, u.user == nil, u.password == nil,
      u.query == nil, u.fragment == nil
    else { throw StationError(message: "Enter a station URL, such as http://plutosat.local:8080") }
    base = u
    token = Credentials.token(for: u.absoluteString)
    let config = URLSessionConfiguration.ephemeral
    config.timeoutIntervalForRequest = 12
    config.httpShouldSetCookies = false
    session = URLSession(configuration: config)
  }
  func request(_ path: String, method: String = "GET", body: JSON? = nil) async throws -> JSON {
    let url = URL(string: path, relativeTo: base)!.absoluteURL
    var r = URLRequest(url: url)
    r.httpMethod = method
    if let token { r.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
    if let body {
      r.setValue("application/json", forHTTPHeaderField: "Content-Type")
      r.httpBody = body.data
    }
    let (data, response) = try await session.data(for: r)
    guard let http = response as? HTTPURLResponse else {
      throw StationError(message: "Invalid station response")
    }
    let json = (try? JSON.decode(data)) ?? .null
    guard 200..<300 ~= http.statusCode else {
      throw StationError(
        message: json["error"].string.isEmpty ? "HTTP \(http.statusCode)" : json["error"].string)
    }
    return json
  }
  func socket(_ path: String) -> URLSessionWebSocketTask {
    var c = URLComponents(
      url: URL(string: path, relativeTo: base)!.absoluteURL, resolvingAgainstBaseURL: true)!
    c.scheme = base.scheme == "https" ? "wss" : "ws"
    var r = URLRequest(url: c.url!)
    if let token { r.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization") }
    let task = session.webSocketTask(with: r)
    task.maximumMessageSize = 8 * 1024 * 1024
    return task
  }
}
@MainActor final class Socket {
  private var task: URLSessionWebSocketTask?
  private var receiver: Task<Void, Never>?
  private var nextID = 0
  private var pending: [Int: CheckedContinuation<JSON, Error>] = [:]
  private var timeouts: [Int: Task<Void, Never>] = [:]
  private var sendQueue: [URLSessionWebSocketTask.Message] = []
  private var sending = false
  private(set) var queuedBytes = 0
  var onJSON: ((JSON) -> Void)?
  var onBinary: ((Data) -> Void)?
  var onClose: ((Error) -> Void)?
  var ready = false
  func open(api: API, path: String) {
    close()
    let socket = api.socket(path)
    task = socket
    socket.resume()
    receiver = Task { [weak self] in
      do {
        while !Task.isCancelled {
          let message = try await socket.receive()
          guard let self, self.task === socket else { return }
          switch message {
          case .data(let data): self.onBinary?(data)
          case .string(let text):
            if let j = try? JSON.decode(Data(text.utf8)) {
              if j["type"].string == "hello" || j["type"].string == "tx.hello" { self.ready = true }
              let id = j["request_id"].int != 0 ? j["request_id"].int : j["id"].int
              if let reply = self.pending.removeValue(forKey: id) {
                self.timeouts.removeValue(forKey: id)?.cancel()
                if j["type"].string == "error" {
                  reply.resume(throwing: StationError(message: j["message"].string))
                } else {
                  reply.resume(returning: j)
                }
              }
              self.onJSON?(j)
            }
          @unknown default: break
          }
        }
      } catch {
        guard let self, self.task === socket, !Task.isCancelled else { return }
        self.close()
        self.onClose?(error)
      }
    }
  }
  func close() {
    ready = false
    receiver?.cancel()
    receiver = nil
    task?.cancel(with: .goingAway, reason: nil)
    task = nil
    sendQueue.removeAll()
    queuedBytes = 0
    sending = false
    for t in timeouts.values { t.cancel() }
    timeouts.removeAll()
    let replies = pending
    pending.removeAll()
    for c in replies.values {
      c.resume(throwing: StationError(message: "Station connection closed"))
    }
  }
  func send(_ object: Object) {
    enqueue(.string(String(decoding: JSON.object(object).data, as: UTF8.self)))
  }
  @discardableResult func sendMedia(_ data: Data) -> Bool {
    guard ready else { return false }
    if data.count > 1, data[1] == 17, queuedBytes + data.count >= 512_000 {
      // Preserve sound by evicting queued video before dropping audio.
      var index = sendQueue.count - 1
      while index >= 0 && queuedBytes + data.count >= 512_000 {
        if case .data(let queued) = sendQueue[index], queued.count > 1, queued[1] == 16 {
          queuedBytes -= queued.count
          sendQueue.remove(at: index)
        }
        index -= 1
      }
    }
    guard queuedBytes + data.count < 512_000 else { return false }
    enqueue(.data(data))
    return true
  }
  private func enqueue(_ message: URLSessionWebSocketTask.Message) {
    guard let socket = task else { return }
    sendQueue.append(message)
    if case .data(let d) = message { queuedBytes += d.count }
    guard !sending else { return }
    sending = true
    Task { [weak self] in
      guard let self else { return }
      do {
        while self.task === socket, !self.sendQueue.isEmpty {
          let m = self.sendQueue.removeFirst()
          try await socket.send(m)
          if case .data(let d) = m, self.task === socket { self.queuedBytes -= d.count }
        }
        if self.task === socket { self.sending = false }
      } catch {
        if self.task === socket {
          self.close()
          self.onClose?(error)
        }
      }
    }
  }
  func command(_ type: String, fields: Object = [:]) async throws -> JSON {
    guard ready else { throw StationError(message: "Wait for the station connection") }
    nextID += 1
    let id = nextID
    return try await withCheckedThrowingContinuation { c in
      pending[id] = c
      timeouts[id] = Task { [weak self] in
        try? await Task.sleep(for: .seconds(10))
        guard !Task.isCancelled, let self else { return }
        self.timeouts.removeValue(forKey: id)
        self.pending.removeValue(forKey: id)?.resume(
          throwing: StationError(message: "Station did not reply to \(type)"))
      }
      var o = fields
      o["type"] = .string(type)
      o["id"] = .number(Double(id))
      send(o)
    }
  }
}
