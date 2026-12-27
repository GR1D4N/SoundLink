import Foundation

struct Track: Codable, Identifiable, Hashable, Sendable {
    var id: UUID
    var title: String
    var artist: String
    var duration: Double?
    var sourceURL: String
    var streamURL: String?
    var thumbnailURL: String?
    var source: String?
    var isDirect: Bool
    var addedAt: Date

    init(
        id: UUID = UUID(),
        title: String,
        artist: String = "",
        duration: Double? = nil,
        sourceURL: String,
        streamURL: String? = nil,
        thumbnailURL: String? = nil,
        source: String? = nil,
        isDirect: Bool = false,
        addedAt: Date = Date()
    ) {
        self.id = id
        self.title = title
        self.artist = artist
        self.duration = duration
        self.sourceURL = sourceURL
        self.streamURL = streamURL
        self.thumbnailURL = thumbnailURL
        self.source = source
        self.isDirect = isDirect
        self.addedAt = addedAt
    }

    private enum CodingKeys: String, CodingKey {
        case id, title, artist, duration, sourceURL, streamURL, thumbnailURL, source, isDirect, addedAt
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = (try? container.decode(UUID.self, forKey: .id)) ?? UUID()
        title = (try? container.decode(String.self, forKey: .title)) ?? ""
        artist = (try? container.decode(String.self, forKey: .artist)) ?? ""
        duration = try? container.decodeIfPresent(Double.self, forKey: .duration)
        // A track without any source can never be played; keep it required so malformed
        // configs are still rejected instead of silently importing empty rows.
        sourceURL = try container.decode(String.self, forKey: .sourceURL)
        streamURL = try? container.decodeIfPresent(String.self, forKey: .streamURL)
        thumbnailURL = try? container.decodeIfPresent(String.self, forKey: .thumbnailURL)
        source = try? container.decodeIfPresent(String.self, forKey: .source)
        isDirect = (try? container.decode(Bool.self, forKey: .isDirect)) ?? false
        addedAt = (try? container.decode(Date.self, forKey: .addedAt)) ?? Date()
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(id, forKey: .id)
        try container.encode(title, forKey: .title)
        try container.encode(artist, forKey: .artist)
        try container.encodeIfPresent(duration, forKey: .duration)
        try container.encode(sourceURL, forKey: .sourceURL)
        try container.encodeIfPresent(streamURL, forKey: .streamURL)
        try container.encodeIfPresent(thumbnailURL, forKey: .thumbnailURL)
        try container.encodeIfPresent(source, forKey: .source)
        try container.encode(isDirect, forKey: .isDirect)
        try container.encode(addedAt, forKey: .addedAt)
    }

    var displayTitle: String {
        let t = title.trimmed
        return t.isEmpty ? "Без названия" : t
    }

    var displayArtist: String {
        let a = artist.trimmed
        return a.isEmpty ? "Неизвестный исполнитель" : a
    }

    var sourceLabel: String? {
        guard let source else { return nil }
        let s = source.lowercased()
        if s.contains("youtube") { return "YouTube" }
        if s.contains("soundcloud") { return "SoundCloud" }
        if s.contains("bandcamp") { return "Bandcamp" }
        if s.contains("vk") || s.contains("vkontakte") { return "VK" }
        if s.contains("local") { return "Local" }
        if s.contains("direct") || s.contains("generic") || s.contains("url") { return "URL" }
        if s.isEmpty { return nil }
        return source
    }
}

struct Playlist: Codable, Identifiable, Hashable, Sendable {
    var id: UUID
    var name: String
    /// Track IDs only — links live once in `Library.tracks`, membership lives here.
    var trackIDs: [UUID]
    var createdAt: Date

    init(id: UUID = UUID(), name: String, trackIDs: [UUID] = [], createdAt: Date = Date()) {
        self.id = id
        self.name = name
        self.trackIDs = trackIDs
        self.createdAt = createdAt
    }

    private enum CodingKeys: String, CodingKey {
        case id, name, trackIDs, createdAt
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = (try? container.decode(UUID.self, forKey: .id)) ?? UUID()
        name = (try? container.decode(String.self, forKey: .name)) ?? ""
        trackIDs = try container.decodeIfPresent([UUID].self, forKey: .trackIDs) ?? []
        createdAt = (try? container.decode(Date.self, forKey: .createdAt)) ?? Date()
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(id, forKey: .id)
        try container.encode(name, forKey: .name)
        try container.encode(trackIDs, forKey: .trackIDs)
        try container.encode(createdAt, forKey: .createdAt)
    }
}

struct Library: Codable, Sendable {
    var version: Int
    var tracks: [Track]
    var playlists: [Playlist]

    init(version: Int = 1, tracks: [Track] = [], playlists: [Playlist] = []) {
        self.version = version
        self.tracks = tracks
        self.playlists = playlists
    }

    private enum CodingKeys: String, CodingKey {
        case version, tracks, playlists
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        version = (try? container.decode(Int.self, forKey: .version)) ?? 1
        tracks = try container.decodeIfPresent([Track].self, forKey: .tracks) ?? []
        playlists = try container.decodeIfPresent([Playlist].self, forKey: .playlists) ?? []
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(version, forKey: .version)
        try container.encode(tracks, forKey: .tracks)
        try container.encode(playlists, forKey: .playlists)
    }
}
