import Foundation
import SwiftUI
import AppKit
import UniformTypeIdentifiers

enum AppPaths {
    static let supportDirectory: URL = {
        // Test hook: keep smoke tests away from the user's real library.
        if let override = ProcessInfo.processInfo.environment["LINKPLAY_SUPPORT_DIR"]?.trimmed, !override.isEmpty {
            return URL(fileURLWithPath: override, isDirectory: true)
        }
        let fm = FileManager.default
        let base = fm.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Library/Application Support")
        return base.appendingPathComponent("LinkPlay", isDirectory: true)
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
enum FileDropLoader {
    static func loadURLs(from providers: [NSItemProvider], completion: @escaping @MainActor ([URL]) -> Void) {
        let lock = NSLock()
        let group = DispatchGroup()
        var loaded = [URL?](repeating: nil, count: providers.count)

        for (index, provider) in providers.enumerated() {
            guard provider.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier) else { continue }
            group.enter()
            provider.loadItem(forTypeIdentifier: UTType.fileURL.identifier, options: nil) { item, _ in
                defer { group.leave() }
                let url: URL?
                if let data = item as? Data {
                    url = URL(dataRepresentation: data, relativeTo: nil)
                } else if let value = item as? URL {
                    url = value
                } else if let value = item as? NSURL {
                    url = value as URL
                } else if let value = item as? String {
                    url = URL(string: value)
                } else {
                    url = nil
                }
                if let url, url.isFileURL {
                    lock.lock()
                    loaded[index] = url
                    lock.unlock()
                }
            }
        }

        group.notify(queue: .main) {
            let urls = loaded.compactMap { $0 }
            Task { @MainActor in completion(urls) }
        }
    }
}

enum DragPayload {
    static let trackPrefix = "linkplay:track:"
    /// App-private pasteboard type for dragged tracks. Keeping internal track drags off
    /// `public.plain-text` lets the window-wide file/folder target handle Finder drops
    /// everywhere without playlist rows or the content list intercepting them.
    static let trackType = UTType("com.linkplay.track") ?? .data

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

    /// Payload for one or several dragged tracks.
    static func trackPayload(_ ids: [UUID]) -> String {
        trackPrefix + ids.map(\.uuidString).joined(separator: ",")
    }

    static func parseTrackIDs(from payload: String) -> [UUID] {
        guard payload.hasPrefix(trackPrefix) else { return [] }
        let list = payload.dropFirst(trackPrefix.count)
        return list.split(separator: ",").compactMap { UUID(uuidString: String($0)) }
    }
}

extension String {
    var trimmed: String { trimmingCharacters(in: .whitespacesAndNewlines) }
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
