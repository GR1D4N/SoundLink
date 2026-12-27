import Foundation
import SwiftUI
import AppKit
import UniformTypeIdentifiers

enum AppPaths {
    static let supportDirectory: URL = {
        // Test hook: keep smoke tests away from the user's real library.
        let env = ProcessInfo.processInfo.environment
        if let override = (env["SOUNDLINK_SUPPORT_DIR"] ?? env["LINKPLAY_SUPPORT_DIR"])?.trimmed,
           !override.isEmpty {
            return URL(fileURLWithPath: override, isDirectory: true)
        }
        let fm = FileManager.default
        let base = fm.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Library/Application Support")
        let target = base.appendingPathComponent("SoundLink", isDirectory: true)
        let legacy = base.appendingPathComponent("LinkPlay", isDirectory: true)
        let targetLibrary = target.appendingPathComponent("library.json")
        let legacyLibrary = legacy.appendingPathComponent("library.json")
        // Carry an existing LinkPlay library over on the first SoundLink launch without
        // modifying the legacy folder.
        if !fm.fileExists(atPath: targetLibrary.path), fm.fileExists(atPath: legacyLibrary.path) {
            if !fm.fileExists(atPath: target.path) {
                if (try? fm.copyItem(at: legacy, to: target)) != nil {
                    return target
                }
                return legacy
            }
            if (try? fm.copyItem(at: legacyLibrary, to: targetLibrary)) != nil {
                return target
            }
            return legacy
        }
        return target
    }()

    static let libraryURL = supportDirectory.appendingPathComponent("library.json")
    static let artworkDirectory = supportDirectory.appendingPathComponent("Artwork", isDirectory: true)

    static func ensureDirectories() {
        let fm = FileManager.default
        try? fm.createDirectory(at: supportDirectory, withIntermediateDirectories: true)
        try? fm.createDirectory(at: artworkDirectory, withIntermediateDirectories: true)
    }
}

/// Loads Finder file/folder URLs from a SwiftUI drop, preserving the drop order.
///
/// Finder registers a dragged file under its concrete content type (`public.mp3`,
/// `public.plain-text`, `public.folder`, ...) rather than under `public.file-url`, and the
/// item returned by `loadItem` can be an `NSURL`, a string, or URL bytes. Trying the
/// registered types directly and inspecting the returned item handles all of those cases.
enum FileDropLoader {
    static func loadURLs(from providers: [NSItemProvider], completion: @escaping @MainActor ([URL]) -> Void) {
        guard !providers.isEmpty else {
            Task { @MainActor in completion([]) }
            return
        }
        let lock = NSLock()
        var loaded = [[URL]](repeating: [], count: providers.count)
        let group = DispatchGroup()

        for (index, provider) in providers.enumerated() {
            var types: [String] = []
            let fileType = UTType.fileURL.identifier
            if provider.hasItemConformingToTypeIdentifier(fileType) {
                types.append(fileType)
            }
            for type in provider.registeredTypeIdentifiers where !types.contains(type) {
                types.append(type)
            }
            guard !types.isEmpty else { continue }
            group.enter()
            func tryType(_ position: Int) {
                guard position < types.count else {
                    group.leave()
                    return
                }
                provider.loadItem(forTypeIdentifier: types[position], options: nil) { item, _ in
                    let urls = Self.fileURLs(from: item)
                    if !urls.isEmpty {
                        lock.lock()
                        loaded[index] = urls
                        lock.unlock()
                        group.leave()
                    } else {
                        tryType(position + 1)
                    }
                }
            }
            tryType(0)
        }

        group.notify(queue: .main) {
            let urls = loaded.flatMap { $0 }
            Task { @MainActor in completion(urls) }
        }
    }

    private static func fileURLs(from item: Any?) -> [URL] {
        guard let item else { return [] }
        if let url = item as? URL { return normalize([url]) }
        if let url = item as? NSURL { return normalize([url as URL]) }
        if let string = item as? String { return urls(fromText: string) }
        if let data = item as? Data {
            if let string = String(data: data, encoding: .utf8), !string.trimmed.isEmpty {
                let textURLs = urls(fromText: string)
                if !textURLs.isEmpty { return textURLs }
            }
            if let url = URL(dataRepresentation: data, relativeTo: nil) {
                let normalized = normalize([url])
                if !normalized.isEmpty { return normalized }
            }
            return []
        }
        if let array = item as? [Any] {
            return array.flatMap { fileURLs(from: $0) }
        }
        if let array = item as? NSArray {
            return array.compactMap { $0 as Any? }.flatMap { fileURLs(from: $0) }
        }
        return []
    }

    private static func urls(fromText raw: String) -> [URL] {
        let text = raw.trimmed.trimmingCharacters(in: CharacterSet(charactersIn: "\"'\n\r\t"))
        guard !text.isEmpty else { return [] }
        if text.lowercased().hasPrefix("file://") {
            if let url = URL(string: text), url.isFileURL { return normalize([url]) }
            let path = String(text.dropFirst("file://".count))
            if !path.isEmpty {
                return normalize([URL(fileURLWithPath: (path as NSString).expandingTildeInPath)])
            }
            return []
        }
        if text.hasPrefix("/") || text == "~" || text.hasPrefix("~/") {
            let expanded = (text as NSString).expandingTildeInPath
            if expanded.hasPrefix("/") {
                return normalize([URL(fileURLWithPath: expanded)])
            }
        }
        return []
    }

    private static func normalize(_ urls: [URL]) -> [URL] {
        var seen = Set<String>()
        var result: [URL] = []
        for url in urls where url.isFileURL {
            // Finder often hands over a file reference URL (`file:///.file/id=…/`);
            // `filePathURL` resolves it to the real path.
            let pathURL = (url as NSURL).filePathURL ?? url
            let standardized = pathURL.standardizedFileURL
            let path = standardized.path
            guard !path.isEmpty, seen.insert(path).inserted else { continue }
            result.append(standardized)
        }
        return result
    }
}

enum DragPayload {
    static let trackPrefix = "soundlink:track:"
    static let playlistPrefix = "soundlink:playlist:"
    /// App-private pasteboard type for dragged tracks. Keeping internal track drags off
    /// `public.plain-text` lets the window-wide file/folder target handle Finder drops
    /// everywhere without playlist rows or the content list intercepting them.
    /// Declared in Info.plist as an exported UTI; `exportedAs` resolves it in-process even
    /// when running an unbundled test binary. Finder providers never conform to it, so
    /// internal track drags stay distinguishable from dropped files.
    static let trackType = UTType(exportedAs: "com.soundlink.track", conformingTo: .data)
    /// Playlist rows use a separate type so reordering around sidebar rows does not trigger
    /// the window-wide track/file drop target (and vice versa).
    static let playlistType = UTType(exportedAs: "com.soundlink.playlist", conformingTo: .data)

    /// Item provider for one or several dragged tracks.
    static func itemProvider(trackIDs: [UUID]) -> NSItemProvider {
        let payload = trackPayload(trackIDs)
        let provider = NSItemProvider()
        provider.registerDataRepresentation(forTypeIdentifier: trackType.identifier, visibility: .all) { completion in
            completion(payload.data(using: .utf8), nil)
            return nil
        }
        return provider
    }

    /// Item provider for reordering a playlist within the sidebar.
    static func playlistItemProvider(id: UUID) -> NSItemProvider {
        let payload = playlistPrefix + id.uuidString
        let provider = NSItemProvider()
        provider.registerDataRepresentation(forTypeIdentifier: playlistType.identifier, visibility: .all) { completion in
            completion(payload.data(using: .utf8), nil)
            return nil
        }
        return provider
    }

    /// Payload for one or several dragged tracks.
    static func trackPayload(_ ids: [UUID]) -> String {
        trackPrefix + ids.map(\.uuidString).joined(separator: ",")
    }

    static func parseTrackIDs(from payload: String) -> [UUID] {
        let legacyPrefix = "linkplay:track:"
        let prefix: String
        if payload.hasPrefix(trackPrefix) {
            prefix = trackPrefix
        } else if payload.hasPrefix(legacyPrefix) {
            prefix = legacyPrefix
        } else {
            return []
        }
        let list = payload.dropFirst(prefix.count)
        return list.split(separator: ",").compactMap { UUID(uuidString: String($0)) }
    }

    static func parsePlaylistID(from payload: String) -> UUID? {
        guard payload.hasPrefix(playlistPrefix) else { return nil }
        return UUID(uuidString: String(payload.dropFirst(playlistPrefix.count)))
    }
}

extension String {
    var trimmed: String { trimmingCharacters(in: .whitespacesAndNewlines) }
}

/// Rules for server addresses typed by the user. Plain HTTP is only accepted
/// for local endpoints (dev servers); anything reachable over the network must
/// use HTTPS so tokens and audio never travel in clear text.
enum ServerAddress {
    /// True for loopback, `.local` names and private IPv4 ranges.
    static func isLocalHost(_ rawHost: String) -> Bool {
        let host = rawHost.lowercased().trimmingCharacters(in: CharacterSet(charactersIn: "[]"))
        if host.isEmpty { return false }
        if host == "localhost" || host == "::1" { return true }
        if host.hasSuffix(".local") { return true }
        if host.hasPrefix("127.") { return true }
        let parts = host.split(separator: ".").compactMap { Int($0) }
        guard parts.count == 4, parts.allSatisfy({ (0...255).contains($0) }) else { return false }
        switch (parts[0], parts[1]) {
        case (10, _), (192, 168): return true
        case (172, 16...31): return true
        default: return false
        }
    }

    /// Normalizes a typed address into `scheme://host[:port]`. Returns nil when
    /// the input is not a usable server address or when a non-local host asks
    /// for plain `http`.
    static func normalizeServer(_ raw: String) -> String? {
        var text = raw.trimmed
        guard !text.isEmpty else { return nil }
        if !text.contains("://") {
            // Bare host: private/loopback addresses default to http (local dev),
            // everything else must go through https.
            let hostPart = text.split(separator: "/").first.map(String.init) ?? text
            let bareHost = hostPart.split(separator: ":").first.map(String.init) ?? hostPart
            let local = isLocalHost(bareHost) || hostPart.hasPrefix("[::1]")
            text = (local ? "http://" : "https://") + text
        }
        guard var comps = URLComponents(string: text), let host = comps.host, !host.isEmpty else { return nil }
        if comps.scheme?.lowercased() == "ws" { comps.scheme = "http" }
        if comps.scheme?.lowercased() == "wss" { comps.scheme = "https" }
        guard let scheme = comps.scheme?.lowercased(), scheme == "http" || scheme == "https" else { return nil }
        if scheme == "http", !isLocalHost(host) { return nil }
        // URLComponents keeps IPv6 hosts in brackets; rebuild them explicitly.
        let bareHost = host.trimmingCharacters(in: CharacterSet(charactersIn: "[]"))
        let hostPart = bareHost.contains(":") ? "[\(bareHost)]" : bareHost
        return scheme + "://" + hostPart + (comps.port.map { ":\($0)" } ?? "")
    }
}

enum TimeFormat {
    static func clock(_ seconds: Double) -> String {
        guard seconds.isFinite, seconds >= 0 else { return "0:00" }
        let total = Int(seconds.rounded())
        let h = total / 3600
        let m = (total % 3600) / 60
        let s = total % 60
        if h > 0 { return String(format: "%d:%02d:%02d", h, m, s) }
        return String(format: "%d:%02d", m, s)
    }

    static func total(_ seconds: Double) -> String {
        guard seconds.isFinite, seconds > 0 else { return "0 мин" }
        let minutes = Int((seconds / 60).rounded())
        if minutes < 1 { return "меньше минуты" }
        if minutes >= 60 {
            let h = minutes / 60
            let m = minutes % 60
            return m == 0 ? "\(h) ч" : "\(h) ч \(m) мин"
        }
        return "\(minutes) мин"
    }

    static func tracksMeta(count: Int, duration: Double) -> String {
        let n = count
        let mod10 = n % 10
        let mod100 = n % 100
        let word: String
        if mod10 == 1 && mod100 != 11 {
            word = "трек"
        } else if (2...4).contains(mod10) && !(12...14).contains(mod100) {
            word = "трека"
        } else {
            word = "треков"
        }
        return "\(n) \(word) · \(total(duration))"
    }
}

extension Color {
    init(hex: UInt32, opacity: Double = 1) {
        let r = Double((hex >> 16) & 0xFF) / 255
        let g = Double((hex >> 8) & 0xFF) / 255
        let b = Double(hex & 0xFF) / 255
        self.init(.sRGB, red: r, green: g, blue: b, opacity: opacity)
    }
}
