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

    private func diskURL(for key: String) -> URL {
        AppPaths.artworkDirectory.appendingPathComponent("\(key).img")
    }

    func memoryImage(for track: Track) -> NSImage? {
        cache.object(forKey: track.id.uuidString as NSString)
    }

    func image(for track: Track) async -> NSImage? {
        let key = track.id.uuidString
        if let cached = cache.object(forKey: key as NSString) { return cached }
        if let task = inFlight[key] { return await task.value }

        let remote = track.thumbnailURL.flatMap { URL(string: $0) }
        let url = diskURL(for: key)
        // Off the main actor: disk reads, image decoding and downloads must not block
        // scrolling of the track list.
        let task = Task.detached(priority: .utility) { () -> NSImage? in
            // 1. Disk cache
            if let data = try? Data(contentsOf: url), let image = NSImage(data: data), image.isValid {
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

    func saveEmbedded(data: Data, for trackID: UUID) {
        let key = trackID.uuidString
        guard let image = NSImage(data: data), image.isValid else { return }
        try? data.write(to: diskURL(for: key), options: .atomic)
        cache.setObject(image, forKey: key as NSString)
    }
}
