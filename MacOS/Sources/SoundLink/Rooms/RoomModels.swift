import Foundation

// MARK: - Shared schema with Server/ (internal/model/model.go)
//
// Track/Playlist JSON on the server is byte-identical to the local library.
// The types below add only the room-specific wire envelopes.

/// Server transport state of a room. Position is valid at `updatedAtMs`
/// (server wall clock); the live playhead is derived with the clock offset.
struct RoomPlayback: Codable, Equatable, Sendable {
    var trackID: String?
    var status: String          // playing | paused | stopped
    var position: Double
    var updatedAtMs: Int64
    var repeatOne: Bool
    /// Active shuffle permutation (shuffle-and-play). The visible queue keeps
    /// its order; the server walks this sequence for next/prev/auto-advance.
    var shuffleOrder: [String]

    init(
        trackID: String?,
        status: String,
        position: Double,
        updatedAtMs: Int64,
        repeatOne: Bool,
        shuffleOrder: [String] = []
    ) {
        self.trackID = trackID
        self.status = status
        self.position = position
        self.updatedAtMs = updatedAtMs
        self.repeatOne = repeatOne
        self.shuffleOrder = shuffleOrder
    }

    enum CodingKeys: String, CodingKey {
        case trackID, status, position
        case updatedAtMs = "updatedAt"
        case repeatOne = "repeat"
        case shuffleOrder
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        trackID = try c.decodeIfPresent(String.self, forKey: .trackID)
        status = (try? c.decode(String.self, forKey: .status)) ?? "stopped"
        position = (try? c.decode(Double.self, forKey: .position)) ?? 0
        updatedAtMs = (try? c.decode(Int64.self, forKey: .updatedAtMs)) ?? 0
        repeatOne = (try? c.decode(Bool.self, forKey: .repeatOne)) ?? false
        shuffleOrder = (try? c.decodeIfPresent([String].self, forKey: .shuffleOrder)) ?? []
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encodeIfPresent(trackID, forKey: .trackID)
        try c.encode(status, forKey: .status)
        try c.encode(position, forKey: .position)
        try c.encode(updatedAtMs, forKey: .updatedAtMs)
        try c.encode(repeatOne, forKey: .repeatOne)
        if !shuffleOrder.isEmpty {
            try c.encode(shuffleOrder, forKey: .shuffleOrder)
        }
    }

    static let stopped = RoomPlayback(trackID: nil, status: "stopped", position: 0, updatedAtMs: 0, repeatOne: false)
}

/// Public room view returned by the API (`room` objects).
struct RoomPublic: Codable, Sendable {
    var id: String
    var name: String
    var createdAt: Date?
    var collaborative: Bool
    var tracks: [Track]
    var queue: [String]
    var playback: RoomPlayback

    private enum CodingKeys: String, CodingKey {
        case id, name, createdAt, collaborative, tracks, queue, playback
    }

    init(id: String, name: String, createdAt: Date?, collaborative: Bool, tracks: [Track], queue: [String], playback: RoomPlayback) {
        self.id = id
        self.name = name
        self.createdAt = createdAt
        self.collaborative = collaborative
        self.tracks = tracks
        self.queue = queue
        self.playback = playback
    }

    /// Tolerant: a null/absent queue or tracks must not fail the whole room
    /// decode (older servers emit `"queue": null` for an empty room).
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = (try? c.decode(String.self, forKey: .name)) ?? ""
        createdAt = try? c.decodeIfPresent(Date.self, forKey: .createdAt)
        collaborative = (try? c.decode(Bool.self, forKey: .collaborative)) ?? true
        tracks = (try? c.decodeIfPresent([Track].self, forKey: .tracks)) ?? []
        queue = (try? c.decodeIfPresent([String].self, forKey: .queue)) ?? []
        playback = (try? c.decode(RoomPlayback.self, forKey: .playback)) ?? .stopped
    }
}

/// A room the user has created or joined, persisted in rooms.json. The
/// guest token lives in `shareURL`'s fragment; both tokens are stored locally.
struct SavedRoom: Codable, Identifiable, Equatable, Sendable {
    var id: String          // room id on the server
    var name: String
    var serverURL: String   // base URL, e.g. https://soundlink.example.com
    var shareURL: String    // https://host/r/<id>#<guestToken>
    var hostToken: String?  // present only when the local user is the host
    var collaborative: Bool
    var addedAt: Date
    var lastJoinedAt: Date?

    var guestToken: String {
        RoomLink.guestToken(fromShareURL: shareURL) ?? ""
    }

    /// Server base URL without trailing slash.
    var base: String {
        serverURL.hasSuffix("/") ? String(serverURL.dropLast()) : serverURL
    }
}

/// Parsed invite link: `https://host/r/<roomID>#<guestToken>` (also accepts
/// `?token=`, the `/api/v1/rooms/<id>` form and the `soundlink://join` deep link).
struct RoomLink: Equatable, Sendable {
    var serverURL: String
    var roomID: String
    var guestToken: String?

    static func parse(_ raw: String) -> RoomLink? {
        let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }

        if text.hasPrefix("soundlink://") {
            guard let comps = URLComponents(string: text), comps.host == "join" else { return nil }
            let items = comps.queryItems ?? []
            guard let server = items.first(where: { $0.name == "server" })?.value,
                  let path = items.first(where: { $0.name == "path" })?.value else { return nil }
            var base = URL(string: server)
            guard let host = base?.host else { return nil }
            if base?.scheme?.lowercased() == "ws" { base = URL(string: "https://" + (base?.host ?? "") + portSuffix(base)) }
            if base?.scheme?.lowercased() == "wss" { base = URL(string: "https://" + (base?.host ?? "") + portSuffix(base)) }
            let roomID = path.split(separator: "/").last.map(String.init) ?? ""
            guard isRoomID(roomID) else { return nil }
            let token = items.first(where: { $0.name == "token" })?.value
            let scheme = URL(string: server)?.scheme?.lowercased() ?? "https"
            let serverURL = normalizeServer(scheme: scheme, host: host, port: portSuffix(base))
            return RoomLink(serverURL: serverURL, roomID: roomID, guestToken: token?.nonEmpty)
        }

        guard let url = URL(string: text), let scheme = url.scheme?.lowercased(),
              scheme == "http" || scheme == "https", let host = url.host else { return nil }
        let comps = URLComponents(url: url, resolvingAgainstBaseURL: false)

        // Fragment: "#<guestToken>" or legacy "#g=<token>&h=<hostToken>".
        var token: String?
        if let frag = comps?.fragment?.nonEmpty {
            if frag.contains("="), let parsed = URLComponents(string: "http://x/?" + frag) {
                token = parsed.queryItems?.first(where: { $0.name == "g" })?.value ?? parsed.queryItems?.first?.value
            } else {
                token = frag
            }
        }
        if token == nil, let q = comps?.queryItems?.first(where: { $0.name == "token" })?.value {
            token = q
        }

        let segments = (comps?.path ?? "").split(separator: "/").map(String.init)
        let roomID: String
        if let idx = segments.firstIndex(of: "r"), segments.count > idx + 1 {
            roomID = segments[idx + 1]
        } else if let idx = segments.firstIndex(of: "rooms"), segments.count > idx + 1 {
            roomID = segments[idx + 1]
        } else if let last = segments.last, isRoomID(last) {
            roomID = last
        } else {
            return nil
        }
        guard isRoomID(roomID) else { return nil }

        let port = comps?.port.map { ":\($0)" } ?? ""
        return RoomLink(serverURL: normalizeServer(scheme: scheme, host: host, port: port), roomID: roomID, guestToken: token?.nonEmpty)
    }

    /// A share URL for the app to display/copy.
    var shareURL: String {
        guard let token = guestToken?.nonEmpty else { return "\(baseURL)/r/\(roomID)" }
        return "\(baseURL)/r/\(roomID)#\(token)"
    }

    var baseURL: String {
        serverURL.hasSuffix("/") ? String(serverURL.dropLast()) : serverURL
    }

    /// Room links are recognizable by the strict 12-char base62 id after `/r/`.
    static func looksLikeRoomLink(_ raw: String) -> Bool {
        parse(raw) != nil
    }

    static func isRoomID(_ s: Substring) -> Bool { isRoomID(String(s)) }

    static func isRoomID(_ s: String) -> Bool {
        guard s.count == 12 else { return false }
        let allowed = CharacterSet(charactersIn: "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz")
        return s.unicodeScalars.allSatisfy { allowed.contains($0) }
    }

    static func guestToken(fromShareURL share: String) -> String? {
        parse(share)?.guestToken
    }

    private static func normalizeServer(scheme: String, host: String, port: String) -> String {
        "\(scheme)://\(host)\(port)"
    }

    private static func portSuffix(_ url: URL?) -> String {
        guard let p = url?.port else { return "" }
        return ":\(p)"
    }
}

extension String {
    fileprivate var nonEmpty: String? {
        isEmpty ? nil : self
    }
}

extension Track {
    /// Identifier as the server knows it: lowercase UUID string (Swift's
    /// `uuidString` renders uppercase, Go's `uuid` hex is lowercase).
    var serverID: String { id.uuidString.lowercased() }
}

extension ExtractedTrack {
    /// Converts a client-side extraction result into the shared Track schema
    /// so it can be seeded into a room (`/tracks/add`) unchanged.
    func makeTrack() -> Track {
        Track(
            title: title,
            artist: artist,
            duration: duration,
            sourceURL: sourceURL,
            streamURL: streamURL,
            thumbnailURL: thumbnailURL,
            source: source,
            isDirect: isDirect
        )
    }
}

// MARK: - WebSocket message envelopes

/// One decoded realtime message from the server.
/// `@unchecked Sendable`: `raw` carries a freshly-decoded, non-shared JSON tree.
struct RoomSocketMessage: @unchecked Sendable {
    enum Kind: String { case welcome, state, queue, presence, pong, ack, error }

    var kind: Kind
    var raw: [String: Any]
    /// Heavy fields decoded straight from the original message bytes. One
    /// JSONDecoder pass replaces the JSONSerialization → Data → decode
    /// round-trip that every `tracks`/`playback` access used to perform.
    private let payload: Payload?

    private struct Payload: Decodable {
        var playback: RoomPlayback?
        var tracks: [Track]?
        var queue: [String]?
        var room: RoomPublic?
    }

    init?(json: Data) {
        guard let obj = try? JSONSerialization.jsonObject(with: json) as? [String: Any],
              let type = obj["type"] as? String, let kind = Kind(rawValue: type) else { return nil }
        self.kind = kind
        self.raw = obj
        self.payload = try? RoomJSON.decoder.decode(Payload.self, from: json)
    }

    var serverTimeMs: Double? { raw["serverTime"] as? Double }
    var ref: String? { raw["ref"] as? String }
    var listeners: Int? { raw["listeners"] as? Int }
    var role: String? { raw["role"] as? String }

    var playback: RoomPlayback? {
        if let payload { return payload.playback }
        // Fallback for a message that failed the single-pass decode.
        guard let obj = raw["playback"] as? [String: Any] else { return nil }
        return RoomJSON.decodePlayback(obj)
    }

    var queueIDs: [String]? {
        if let payload { return payload.queue }
        return raw["queue"] as? [String]
    }
    var queueRev: Int? { raw["queueRev"] as? Int }

    var tracks: [Track]? {
        if let payload { return payload.tracks }
        guard let arr = raw["tracks"] as? [[String: Any]] else { return nil }
        return RoomJSON.decodeTracks(arr)
    }

    var room: RoomPublic? {
        if let payload { return payload.room }
        guard let obj = raw["room"] as? [String: Any] else { return nil }
        return RoomJSON.decodeRoom(obj)
    }

    var errorMessage: String? { raw["message"] as? String }
}

/// JSON codable helpers shared by all room networking (same date policy as the
/// library: ISO 8601 with optional fractional seconds).
enum RoomJSON {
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

    static let fractional: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()

    static let plain: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f
    }()

    static func decodeRoom(_ obj: [String: Any]) -> RoomPublic? {
        guard let data = try? JSONSerialization.data(withJSONObject: obj) else { return nil }
        return try? decoder.decode(RoomPublic.self, from: data)
    }

    /// Fallback for decoded JSON trees (message payloads that failed the
    /// single-pass decode, REST responses).
    static func decodePlayback(_ obj: [String: Any]) -> RoomPlayback? {
        guard let data = try? JSONSerialization.data(withJSONObject: obj) else { return nil }
        return try? decoder.decode(RoomPlayback.self, from: data)
    }

    static func decodeTracks(_ arr: [[String: Any]]) -> [Track] {
        guard let data = try? JSONSerialization.data(withJSONObject: arr) else { return [] }
        return (try? decoder.decode([Track].self, from: data)) ?? []
    }
}
