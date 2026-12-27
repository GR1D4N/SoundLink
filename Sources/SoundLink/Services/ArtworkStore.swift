import AppKit
import Foundation

@MainActor
final class ArtworkStore {
    static let shared = ArtworkStore()

    private let cache = NSCache<NSString, NSImage>()
    private var inFlight: [String: Task<NSImage?, Never>] = [:]

    private init() {
        AppPaths.ensureDirectories()
        cache.countLimit = 400
        cache.totalCostLimit = 64 * 1024 * 1024
    }

    /// Cache identity includes the thumbnail URL so replacing a track's artwork never
    /// serves a stale memory or disk image. Deterministic across launches (unlike
    /// `Hasher`), because it also names the on-disk cache file.
    nonisolated static func cacheKey(for track: Track) -> String {
        "\(track.id.uuidString)-\(fnv1aHex(track.thumbnailURL ?? ""))"
    }

    nonisolated private static func fnv1aHex(_ string: String) -> String {
        var hash: UInt64 = 0xcbf29ce484222325
        for byte in string.utf8 {
            hash ^= UInt64(byte)
            hash = hash &* 0x100000001b3
        }
        return String(format: "%016llx", hash)
    }

    private func diskURL(for key: String) -> URL {
        AppPaths.artworkDirectory.appendingPathComponent("\(key).img")
    }

    func memoryImage(for track: Track) -> NSImage? {
        cache.object(forKey: Self.cacheKey(for: track) as NSString)
    }

    func image(for track: Track) async -> NSImage? {
        let key = Self.cacheKey(for: track)
        if let cached = cache.object(forKey: key as NSString) { return cached }
        if let task = inFlight[key] { return await task.value }

        let remote = track.thumbnailURL.flatMap { URL(string: $0) }
        let url = diskURL(for: key)
        let legacyURL = Self.diskURLLegacy(for: track.id)
        // Off the main actor: disk reads, image decoding and downloads must not block
        // scrolling of the track list.
        let task = Task.detached(priority: .utility) { () -> NSImage? in
            // 1. Disk cache for the current thumbnail URL.
            if let data = try? Data(contentsOf: url), let image = NSImage(data: data), image.isValid {
                return image
            }
            // 1b. One-time migration from the old id-only cache file names.
            if let data = try? Data(contentsOf: legacyURL), let image = NSImage(data: data), image.isValid {
                try? data.write(to: url, options: .atomic)
                try? FileManager.default.removeItem(at: legacyURL)
                return image
            }
            // 2. Remote download
            guard let remote else { return nil }
            var request = URLRequest(url: remote)
            request.timeoutInterval = 15
            request.setValue("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15", forHTTPHeaderField: "User-Agent")
            guard let (data, response) = try? await URLSession.shared.data(for: request),
                  let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode),
                  let image = NSImage(data: data), image.isValid else {
                return nil
            }
            try? data.write(to: url, options: .atomic)
            return image
        }
        inFlight[key] = task
        let image = await task.value
        inFlight[key] = nil
        if let image { cache.setObject(image, forKey: key as NSString) }
        return image
    }

    /// Legacy cache filename used before artwork keys included the thumbnail URL.
    private nonisolated static func diskURLLegacy(for trackID: UUID) -> URL {
        AppPaths.artworkDirectory.appendingPathComponent("\(trackID.uuidString).img")
    }

    func saveEmbedded(data: Data, for track: Track) {
        let key = Self.cacheKey(for: track)
        guard let image = NSImage(data: data), image.isValid else { return }
        let url = diskURL(for: key)
        Task.detached(priority: .utility) {
            try? data.write(to: url, options: .atomic)
        }
        cache.setObject(image, forKey: key as NSString)
    }

    /// Removes the cached image for a specific track/thumbnail version.
    func removeArtwork(for track: Track) {
        let key = Self.cacheKey(for: track)
        cache.removeObject(forKey: key as NSString)
        let url = diskURL(for: key)
        Task.detached(priority: .utility) {
            try? FileManager.default.removeItem(at: url)
        }
    }

    /// Deletes artwork files that no longer belong to any library track (removed tracks,
    /// superseded thumbnail URLs, legacy id-only files) off the main actor.
    func pruneOrphans(keeping keys: Set<String>) {
        let directory = AppPaths.artworkDirectory
        Task.detached(priority: .utility) {
            guard let files = try? FileManager.default.contentsOfDirectory(
                at: directory,
                includingPropertiesForKeys: [.isRegularFileKey],
                options: [.skipsHiddenFiles]
            ) else { return }
            for file in files {
                let name = file.lastPathComponent
                guard name.hasSuffix(".img") else { continue }
                let stem = String(name.dropLast(4))
                if !keys.contains(stem) {
                    try? FileManager.default.removeItem(at: file)
                }
            }
        }
    }
}
