import Foundation

struct Track: Codable, Identifiable, Hashable, Sendable {
    var id: UUID = UUID()
    var title: String
    var artist: String = ""
    var duration: Double?
    var sourceURL: String
    var streamURL: String?
    var thumbnailURL: String?
    var source: String?
    var isDirect: Bool = false
    var addedAt: Date = Date()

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
    var id: UUID = UUID()
    var name: String
    /// Track IDs only — links live once in `Library.tracks`, membership lives here.
    var trackIDs: [UUID] = []
    var createdAt: Date = Date()
}

struct Library: Codable, Sendable {
    var version: Int = 1
    var tracks: [Track] = []
    var playlists: [Playlist] = []
}
