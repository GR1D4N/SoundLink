import Foundation
import os

/// Disk-facing half of the local library: reading/repairing `library.json`,
/// canonical link identity and atomic writes.
///
/// Everything here is `nonisolated` and free of main-actor state so the store
/// can run load/save on background queues (`Task.detached`, the save queue)
/// without hopping back to the main actor.
enum LibraryPersistence {
    private static let log = Logger(subsystem: "com.soundlink.app", category: "library")

    /// Result of one `library.json` read: the repaired library plus the facts
    /// the store needs for its toasts and follow-up save.
    struct LoadedLibrary: Sendable {
        let library: Library
        let changed: Bool
        let missingLocal: Int
        let hadNestedPlaylists: Bool
        let didLoad: Bool
        /// When the file existed but could not be decoded, the quarantine
        /// location it was moved to (the save path must not overwrite the only
        /// evidence of what broke).
        let movedCorruptFile: URL?
    }

    struct SanitizedLibrary: Sendable {
        let library: Library
        let changed: Bool
        let missingLocal: Int
    }

    nonisolated(unsafe) private static let isoFractional: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()

    nonisolated(unsafe) private static let isoPlain: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f
    }()

    // MARK: - Load

    /// Reads, decodes and repairs `library.json`.
    static func load(from url: URL) -> LoadedLibrary {
        guard let data = try? Data(contentsOf: url) else {
            return LoadedLibrary(library: Library(), changed: false, missingLocal: 0, hadNestedPlaylists: false, didLoad: false, movedCorruptFile: nil)
        }
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .custom { decoder in
            let container = try decoder.singleValueContainer()
            let string = try container.decode(String.self)
            if let date = isoFractional.date(from: string) ?? isoPlain.date(from: string) {
                return date
            }
            throw DecodingError.dataCorruptedError(in: container, debugDescription: "Invalid date: \(string)")
        }
        do {
            // Old versions stored nested playlists via `parentID`; decoding ignores that key now.
            let hadNestedPlaylists = data.range(of: Data("\"parentID\"".utf8)) != nil
            let decoded = try decoder.decode(Library.self, from: data)
            let result = sanitize(decoded)
            return LoadedLibrary(
                library: result.library,
                changed: result.changed,
                missingLocal: result.missingLocal,
                hadNestedPlaylists: hadNestedPlaylists,
                didLoad: true,
                movedCorruptFile: nil
            )
        } catch {
            log.error("failed to decode library.json: \(error, privacy: .public)")
            // Quarantine the unreadable file before continuing with an empty
            // library: otherwise the first autosave atomically replaces it and
            // the evidence (and any half-recoverable JSON) is gone forever.
            let quarantined = quarantineCorrupt(url)
            return LoadedLibrary(library: Library(), changed: false, missingLocal: 0, hadNestedPlaylists: false, didLoad: false, movedCorruptFile: quarantined)
        }
    }

    /// `library.json` → `library.json.corrupt-<unixts>` via rename. Returns nil
    /// when nothing could be moved (file vanished or the rename failed).
    private static func quarantineCorrupt(_ url: URL, at now: Date = Date()) -> URL? {
        let fm = FileManager.default
        guard fm.fileExists(atPath: url.path) else { return nil }
        let stamp = Int(now.timeIntervalSince1970)
        // Two corrupt loads within the same second would collide on the name;
        // a counter keeps every earlier quarantine intact.
        var target = url.appendingPathExtension("corrupt-\(stamp)")
        var attempt = 1
        while fm.fileExists(atPath: target.path) {
            target = url.appendingPathExtension("corrupt-\(stamp)-\(attempt)")
            attempt += 1
        }
        do {
            try fm.moveItem(at: url, to: target)
            return target
        } catch {
            log.error("could not quarantine corrupt library: \(error, privacy: .public)")
            return nil
        }
    }

    // MARK: - Sanitize

    /// Repairs a loaded library off the main actor: drops local tracks whose files no longer
    /// exist, merges duplicate tracks that point to the same link (remapping playlist
    /// references) and drops dangling or repeated playlist references.
    static func sanitize(_ input: Library) -> SanitizedLibrary {
        var library = input
        var changed = false
        var missingLocal = 0

        // Store every link once. Playlists only reference tracks by ID; duplicates that only
        // differ by URL shape (youtu.be vs youtube.com, trailing slash, tracking params) merge.
        var keyToIndex: [String: Int] = [:]
        var remap: [UUID: UUID] = [:]
        var uniqueTracks: [Track] = []
        uniqueTracks.reserveCapacity(library.tracks.count)
        var validIDs = Set<UUID>()
        validIDs.reserveCapacity(library.tracks.count)

        for var track in library.tracks {
            // A local link whose file was deleted or moved can never play again — prune it.
            if isLocalTrack(track), !localFileExists(track) {
                missingLocal += 1
                changed = true
                continue
            }
            // Direct links don't need a second copy of the same URL in `streamURL`.
            if track.isDirect, track.streamURL != nil {
                track.streamURL = nil
                changed = true
            }
            let key = canonicalLinkKey(track.sourceURL)
            if let index = keyToIndex[key] {
                changed = true
                var kept = uniqueTracks[index]
                if (kept.title.trimmed.isEmpty || kept.title == "Без названия"),
                   !track.title.trimmed.isEmpty, track.title != "Без названия" {
                    kept.title = track.title
                }
                if kept.artist.trimmed.isEmpty { kept.artist = track.artist }
                if kept.duration == nil { kept.duration = track.duration }
                if kept.thumbnailURL == nil { kept.thumbnailURL = track.thumbnailURL }
                if kept.streamURL == nil { kept.streamURL = track.streamURL }
                if kept.source == nil { kept.source = track.source }
                uniqueTracks[index] = kept
                remap[track.id] = kept.id
            } else {
                keyToIndex[key] = uniqueTracks.count
                uniqueTracks.append(track)
                validIDs.insert(track.id)
            }
        }
        library.tracks = uniqueTracks

        for i in library.playlists.indices {
            var seen = Set<UUID>()
            var ids: [UUID] = []
            ids.reserveCapacity(library.playlists[i].trackIDs.count)
            for id in library.playlists[i].trackIDs {
                let mapped = remap[id] ?? id
                if validIDs.contains(mapped), seen.insert(mapped).inserted {
                    ids.append(mapped)
                }
            }
            if ids != library.playlists[i].trackIDs {
                library.playlists[i].trackIDs = ids
                changed = true
            }
        }

        return SanitizedLibrary(library: library, changed: changed, missingLocal: missingLocal)
    }

    // MARK: - Write

    /// Persists `library.json` atomically. Throws so callers can surface the
    /// failure instead of swallowing it — a silently lost library is exactly
    /// what the backup generation exists to soften.
    static func write(_ library: Library, to url: URL) throws {
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .custom { date, encoder in
            var container = encoder.singleValueContainer()
            try container.encode(isoFractional.string(from: date))
        }
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        let data = try encoder.encode(library)
        backUpExistingLibrary(at: url)
        try data.write(to: url, options: .atomic)
    }

    /// Renames the previous `library.json` to `library.json.bak` before it is
    /// overwritten (one generation is enough for a manual recovery). A failed
    /// backup must not block the save itself — `.atomic` still guarantees the
    /// destination is replaced as a unit, only the fallback copy is lost.
    private static func backUpExistingLibrary(at url: URL, fm: FileManager = .default) {
        let backup = url.appendingPathExtension("bak")
        guard fm.fileExists(atPath: url.path) else { return }
        do {
            if fm.fileExists(atPath: backup.path) {
                try fm.removeItem(at: backup)
            }
            try fm.moveItem(at: url, to: backup)
        } catch {
            log.error("library backup rename failed: \(error, privacy: .public)")
        }
    }

    // MARK: - Local files

    /// Returns the local file URL for a track when its link points at the file system.
    static func localFileURL(for track: Track) -> URL? {
        for raw in [track.sourceURL, track.streamURL].compactMap({ $0 }) {
            let text = raw.trimmed
            if let url = URL(string: text), url.isFileURL {
                return url.standardizedFileURL
            }
            if text.hasPrefix("/") || text.hasPrefix("~") {
                let expanded = (text as NSString).expandingTildeInPath
                if expanded.hasPrefix("/") {
                    return URL(fileURLWithPath: expanded).standardizedFileURL
                }
            }
        }
        return nil
    }

    static func isLocalTrack(_ track: Track) -> Bool {
        if localFileURL(for: track) != nil { return true }
        return track.source?.lowercased().contains("local") ?? false
    }

    /// True when the track is local and its file is still present on disk.
    static func localFileExists(_ track: Track) -> Bool {
        guard let url = localFileURL(for: track) else {
            // Tagged Local but the path is unparseable: treat it as broken, not as remote.
            return !(track.source?.lowercased().contains("local") ?? false)
        }
        var isDirectory: ObjCBool = false
        let exists = FileManager.default.fileExists(atPath: url.path, isDirectory: &isDirectory)
        return exists && !isDirectory.boolValue
    }

    // MARK: - Canonical link identity

    /// Normalized identity of a link used to avoid storing the same track twice.
    static func canonicalLinkKey(_ raw: String) -> String {
        let trimmed = raw.trimmed
        if let fileURL = URL(string: trimmed), fileURL.scheme?.lowercased() == "file" {
            return "file:" + fileURL.standardizedFileURL.path
        }
        if trimmed.hasPrefix("/") || trimmed.hasPrefix("~") {
            let expanded = (trimmed as NSString).expandingTildeInPath
            return "file:" + URL(fileURLWithPath: expanded).standardizedFileURL.path
        }
        guard var comps = URLComponents(string: trimmed), let host = comps.host?.lowercased() else {
            return trimmed.lowercased()
        }
        var hostname = host
        if hostname.hasPrefix("www.") { hostname.removeFirst(4) }

        // VK: vk.ru / vk.com / m.vk.* / vkontakte.ru all point at the same audio / playlist.
        if hostname == "vk.ru" || hostname == "m.vk.ru" || hostname == "m.vk.com"
            || hostname == "vkontakte.ru" || hostname == "m.vkontakte.ru" {
            hostname = "vk.com"
        }
        if hostname == "vk.com" {
            if let id = VKMusic.trackPathID(comps.path) {
                return "vk:audio\(id)"
            }
            if let id = VKMusic.playlistIdentity(path: comps.path, queryItems: comps.queryItems) {
                return "vk:playlist\(id)"
            }
        }

        // YouTube: all URL shapes for a video map to the same id.
        let path = comps.path
        if hostname == "youtu.be" {
            let id = path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            if !id.isEmpty { return "youtube:\(id)" }
        }
        if hostname == "youtube.com" || hostname == "m.youtube.com" || hostname == "music.youtube.com" {
            if let v = comps.queryItems?.first(where: { $0.name == "v" })?.value, !v.isEmpty {
                return "youtube:\(v)"
            }
            let parts = path.split(separator: "/").map(String.init)
            if parts.count >= 2, ["shorts", "embed", "live"].contains(parts[0]), !parts[1].isEmpty {
                return "youtube:\(parts[1])"
            }
        }

        // Drop only well-known tracking parameters; other query parameters may be required by CDNs.
        let tracking: Set<String> = ["si", "utm_source", "utm_medium", "utm_campaign", "utm_term", "utm_content", "fbclid", "gclid", "ref"]
        let items = (comps.queryItems ?? []).filter { !tracking.contains($0.name.lowercased()) }
        comps.scheme = comps.scheme?.lowercased()
        comps.host = hostname
        comps.fragment = nil
        comps.queryItems = items.isEmpty ? nil : items
        var normalizedPath = comps.path
        while normalizedPath.count > 1 && normalizedPath.hasSuffix("/") { normalizedPath.removeLast() }
        comps.path = normalizedPath
        return comps.string ?? trimmed.lowercased()
    }
}
