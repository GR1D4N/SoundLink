import Foundation

// MARK: - Wire model (Server/internal/stream)

/// Public live-stream view returned by the API.
struct StreamPublic: Codable, Sendable, Equatable {
    var id: String
    var name: String
    var createdAt: Date?
    var live: Bool
    var listeners: Int

    private enum CodingKeys: String, CodingKey {
        case id, name, createdAt, live, listeners
    }

    init(id: String, name: String, createdAt: Date?, live: Bool, listeners: Int) {
        self.id = id
        self.name = name
        self.createdAt = createdAt
        self.live = live
        self.listeners = listeners
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = (try? c.decode(String.self, forKey: .name)) ?? ""
        createdAt = try? c.decodeIfPresent(Date.self, forKey: .createdAt)
        live = (try? c.decode(Bool.self, forKey: .live)) ?? false
        listeners = (try? c.decode(Int.self, forKey: .listeners)) ?? 0
    }
}

/// One chat line. `at` is the server wall clock in unix milliseconds.
struct StreamChatMessage: Codable, Identifiable, Equatable, Sendable {
    var id: String
    var nick: String
    var text: String
    var at: Int64
    var host: Bool

    private enum CodingKeys: String, CodingKey {
        case id, nick, text, at, host
    }

    init(id: String, nick: String, text: String, at: Int64, host: Bool) {
        self.id = id
        self.nick = nick
        self.text = text
        self.at = at
        self.host = host
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = (try? c.decode(String.self, forKey: .id)) ?? UUID().uuidString
        nick = (try? c.decode(String.self, forKey: .nick)) ?? ""
        text = (try? c.decode(String.self, forKey: .text)) ?? ""
        at = (try? c.decode(Int64.self, forKey: .at)) ?? 0
        host = (try? c.decode(Bool.self, forKey: .host)) ?? false
    }

    var date: Date { Date(timeIntervalSince1970: Double(at) / 1000) }
}

/// A live stream the user hosts or follows, persisted in streams.json.
struct SavedStream: Codable, Identifiable, Equatable, Sendable {
    var id: String
    var name: String
    var serverURL: String
    var shareURL: String
    var hostToken: String?
    var addedAt: Date
    var lastJoinedAt: Date?

    var isHost: Bool { hostToken?.isEmpty == false }

    var guestToken: String {
        StreamLink.guestToken(fromShareURL: shareURL) ?? ""
    }

    var base: String {
        serverURL.hasSuffix("/") ? String(serverURL.dropLast()) : serverURL
    }
}

/// Parsed live-stream invite: `https://host/s/<id>#<guestToken>` (also accepts
/// `/j/<id>`, `/api/v1/streams/<id>` and the `soundlink://join` deep link).
struct StreamLink: Equatable, Sendable {
    var serverURL: String
    var streamID: String
    var guestToken: String?
    /// True for the universal `/j/<id>` form, which the server may resolve to
    /// either a live stream or a room.
    var universal: Bool = false

    static func parse(_ raw: String) -> StreamLink? {
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }

        if text.hasPrefix("soundlink://") {
            guard let comps = URLComponents(string: text), comps.host == "join" else { return nil }
            let items = comps.queryItems ?? []
            guard let server = items.first(where: { $0.name == "server" })?.value,
                  let path = items.first(where: { $0.name == "path" })?.value else { return nil }
            let segments = path.split(separator: "/").map(String.init)
            let universal = segments.contains("j")
            guard universal || segments.contains("s") else { return nil }
            guard let raw = URL(string: server), let host = raw.host else { return nil }
            let scheme = raw.scheme?.lowercased() == "ws" ? "http" : (raw.scheme?.lowercased() == "wss" ? "https" : (raw.scheme?.lowercased() ?? "https"))
            let streamID = segments.last ?? ""
            guard isStreamID(streamID) else { return nil }
            let token = items.first(where: { $0.name == "token" })?.value
            let port = raw.port.map { ":\($0)" } ?? ""
            return StreamLink(serverURL: "\(scheme)://\(host)\(port)", streamID: streamID, guestToken: token?.streamNonEmpty, universal: universal)
        }

        guard let url = URL(string: text), let scheme = url.scheme?.lowercased(),
              scheme == "http" || scheme == "https", let host = url.host else { return nil }
        let comps = URLComponents(url: url, resolvingAgainstBaseURL: false)

        var token = comps?.fragment?.streamNonEmpty
        if token == nil {
            token = comps?.queryItems?.first(where: { $0.name == "token" })?.value?.streamNonEmpty
        }

        let segments = (comps?.path ?? "").split(separator: "/").map(String.init)
        let universal = segments.contains("j")
        let streamID: String
        if let idx = segments.firstIndex(where: { $0 == "s" || $0 == "j" }), segments.count > idx + 1 {
            streamID = segments[idx + 1]
        } else if let idx = segments.firstIndex(of: "streams"), segments.count > idx + 1 {
            streamID = segments[idx + 1]
        } else {
            return nil
        }
        guard isStreamID(streamID) else { return nil }
        let port = comps?.port.map { ":\($0)" } ?? ""
        return StreamLink(serverURL: "\(scheme)://\(host)\(port)", streamID: streamID, guestToken: token, universal: universal)
    }

    var baseURL: String {
        serverURL.hasSuffix("/") ? String(serverURL.dropLast()) : serverURL
    }

    var shareURL: String {
        guard let token = guestToken?.streamNonEmpty else { return "\(baseURL)/s/\(streamID)" }
        return "\(baseURL)/s/\(streamID)#\(token)"
    }

    static func looksLikeStreamLink(_ raw: String) -> Bool { parse(raw) != nil }

    static func isStreamID(_ s: String) -> Bool {
        guard s.count == 12 else { return false }
        let allowed = CharacterSet(charactersIn: "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz")
        return s.unicodeScalars.allSatisfy { allowed.contains($0) }
    }

    static func guestToken(fromShareURL share: String) -> String? {
        parse(share)?.guestToken
    }
}

extension String {
    fileprivate var streamNonEmpty: String? { isEmpty ? nil : self }
}

// MARK: - WebSocket envelopes

/// One decoded realtime message from a live-stream chat socket.
/// `@unchecked Sendable`: `raw` carries a freshly-decoded, non-shared JSON tree.
struct StreamSocketMessage: @unchecked Sendable {
    enum Kind: String { case welcome, chat, chat_deleted, presence, status, pong, ended, error }

    var kind: Kind
    var raw: [String: Any]

    init?(json: Data) {
        guard let obj = try? JSONSerialization.jsonObject(with: json) as? [String: Any],
              let type = obj["type"] as? String, let kind = Kind(rawValue: type) else { return nil }
        self.kind = kind
        self.raw = obj
    }

    var role: String? { raw["role"] as? String }
    var nick: String? { raw["nick"] as? String }
    var listeners: Int? { raw["listeners"] as? Int }
    var live: Bool? { raw["live"] as? Bool }
    var message: String? { raw["message"] as? String }
    var errorCode: String? { raw["code"] as? String }
    var deletedID: String? { raw["id"] as? String }
    /// `retryAfter` for chat policy errors (§2.2), in milliseconds. JSON numbers
    /// bridge through NSNumber, so both scalar shapes are accepted.
    var retryAfterMs: Double? {
        if let d = raw["retryAfter"] as? Double { return d }
        return (raw["retryAfter"] as? Int).map(Double.init)
    }
    /// Server wall clock in unix ms, when the message carries one. Cooldowns
    /// derived from it survive a skewed local clock.
    var serverTimeMs: Double? {
        if let d = raw["serverTime"] as? Double { return d }
        return (raw["serverTime"] as? Int).map(Double.init)
    }

    var stream: StreamPublic? {
        guard let obj = raw["stream"] as? [String: Any],
              let data = try? JSONSerialization.data(withJSONObject: obj) else { return nil }
        return try? StreamJSON.decoder.decode(StreamPublic.self, from: data)
    }

    var chat: [StreamChatMessage]? {
        guard let arr = raw["chat"] as? [[String: Any]],
              let data = try? JSONSerialization.data(withJSONObject: arr) else { return nil }
        return try? StreamJSON.decoder.decode([StreamChatMessage].self, from: data)
    }

    var chatMessage: StreamChatMessage? {
        guard let obj = raw["message"] as? [String: Any],
              let data = try? JSONSerialization.data(withJSONObject: obj) else { return nil }
        return try? StreamJSON.decoder.decode(StreamChatMessage.self, from: data)
    }
}

enum StreamJSON {
    static let decoder: JSONDecoder = {
        let d = JSONDecoder()
        d.dateDecodingStrategy = .custom { decoder in
            let c = try decoder.singleValueContainer()
            let s = try c.decode(String.self)
            if let date = RoomJSON.fractional.date(from: s) ?? RoomJSON.plain.date(from: s) {
                return date
            }
            throw DecodingError.dataCorruptedError(in: c, debugDescription: "bad date \(s)")
        }
        return d
    }()

    static let encoder: JSONEncoder = {
        let e = JSONEncoder()
        e.dateEncodingStrategy = .custom { date, encoder in
            var c = encoder.singleValueContainer()
            try c.encode(RoomJSON.fractional.string(from: date))
        }
        return e
    }()

    static func decodeStream(_ obj: [String: Any]) -> StreamPublic? {
        guard let data = try? JSONSerialization.data(withJSONObject: obj) else { return nil }
        return try? decoder.decode(StreamPublic.self, from: data)
    }
}
