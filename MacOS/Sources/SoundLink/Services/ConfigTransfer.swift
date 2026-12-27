import Foundation

enum ConfigTransferError: LocalizedError {
    case fileNotFound
    case transferFailed(String)
    case tooLarge
    case invalidFormat

    var errorDescription: String? {
        switch self {
        case .fileNotFound: return "Файл конфига не найден"
        case .transferFailed(let message): return "Не удалось загрузить конфиг: \(message)"
        case .tooLarge: return "Файл конфига слишком большой"
        case .invalidFormat: return "Неподдерживаемый формат"
        }
    }
}

enum ConfigKind: String, Sendable {
    case library
    case playlist
    case tracks
}

struct ImportedConfig: Sendable {
    /// `library` / `playlist` are auto-added with their playlists; `nil` / `tracks` is a plain
    /// track list that should go through the playlist picker.
    var kind: ConfigKind?
    var tracks: [Track]
    var playlists: [Playlist]
}

enum ConfigExportRequest: Sendable {
    case library
    case playlists([UUID])
    case tracks([UUID])
}

/// Reads/writes SoundLink JSON configs, both local files and direct HTTP(S) URLs.
/// Exported files use the `.link` extension (plain JSON inside); legacy `.lp` / `.json` configs are
/// still recognized. Local folders can be scanned for configs as a batch.
/// Exported files are regular `Library`-shaped JSON plus `format`/`exportKind`, so a full
/// export doubles as the base library config and still decodes as `Library`.
enum ConfigTransfer {
    static let maxSize = 64 * 1024 * 1024
    /// Native config extension. The content stays JSON, `.json` is accepted on import too.
    static let fileExtension = "link"
    static let supportedExtensions: Set<String> = ["link", "lp", "json"]

    private static let userAgent = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15"
    private static let mediaHosts = [
        "youtube.com", "youtu.be", "soundcloud.com", "bandcamp.com",
        "vk.com", "vk.ru", "vkvideo.ru", "vkontakte.ru"
    ]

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

    // MARK: - Loading from a path / URL

    /// Returns config data when the URL points to a SoundLink JSON config, or `nil` when it is
    /// an ordinary link that should go through the audio/playlist extractor.
    static func loadConfigIfPresent(from url: URL) async throws -> Data? {
        if url.isFileURL {
            let fileURL = url.standardizedFileURL
            guard supportedExtensions.contains(fileURL.pathExtension.lowercased()) else { return nil }
            var isDirectory: ObjCBool = false
            guard FileManager.default.fileExists(atPath: fileURL.path, isDirectory: &isDirectory),
                  !isDirectory.boolValue else {
                throw ConfigTransferError.fileNotFound
            }
            return try readLocalFile(fileURL)
        }

        guard let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https" else {
            return nil
        }
        let ext = url.pathExtension.lowercased()
        if supportedExtensions.contains(ext) {
            return try await fetchRemote(url)
        }
        // Other obvious media links go straight to the normal extractor. For anything else,
        // sniff the response: config links may be extensionless endpoints serving JSON.
        if LinkExtractor.directExtensions.contains(ext) { return nil }
        if let host = url.host?.lowercased(),
           mediaHosts.contains(where: { host == $0 || host.hasSuffix("." + $0) }) {
            return nil
        }
        guard await looksLikeJSON(url) else { return nil }
        return try await fetchRemote(url)
    }

    private static func readLocalFile(_ fileURL: URL) throws -> Data {
        do {
            let values = try fileURL.resourceValues(forKeys: [.fileSizeKey])
            if let size = values.fileSize, size > maxSize { throw ConfigTransferError.tooLarge }
            return try Data(contentsOf: fileURL)
        } catch let error as ConfigTransferError {
            throw error
        } catch {
            throw ConfigTransferError.transferFailed(error.localizedDescription)
        }
    }

    // MARK: - Configs inside a local directory

    /// Every `.link` / legacy `.lp` / `.json` file inside the directory (recursively, hidden files skipped),
    /// sorted by path so multi-config imports are deterministic.
    static func configFileURLs(in directory: URL) -> [URL] {
        let fm = FileManager.default
        guard let enumerator = fm.enumerator(
            at: directory,
            includingPropertiesForKeys: [.isRegularFileKey],
            options: [.skipsHiddenFiles, .skipsPackageDescendants]
        ) else { return [] }
        var files: [URL] = []
        for case let url as URL in enumerator {
            let values = try? url.resourceValues(forKeys: [.isRegularFileKey])
            guard values?.isRegularFile == true else { continue }
            if supportedExtensions.contains(url.pathExtension.lowercased()) {
                files.append(url.standardizedFileURL)
            }
        }
        return files.sorted { $0.path.localizedStandardCompare($1.path) == .orderedAscending }
    }

    /// Decodes all valid SoundLink configs found in the directory. Files that are not valid
    /// configs (random JSON, broken files, oversized files) are ignored so a mixed folder of
    /// audio and other files still imports cleanly.
    static func loadLocalConfigs(in directory: URL) -> [ImportedConfig] {
        var configs: [ImportedConfig] = []
        for url in configFileURLs(in: directory) {
            guard let data = try? readLocalFile(url),
                  let config = try? decode(data) else { continue }
            configs.append(config)
        }
        return configs
    }

    private static func looksLikeJSON(_ url: URL) async -> Bool {
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 8)
        request.setValue("bytes=0-4095", forHTTPHeaderField: "Range")
        request.setValue(userAgent, forHTTPHeaderField: "User-Agent")
        do {
            let (bytes, response) = try await URLSession.shared.bytes(for: request)
            guard let http = response as? HTTPURLResponse,
                  (200..<400).contains(http.statusCode) else { return false }
            if isJSONResponse(http) { return true }

            var prefix = Data()
            for try await byte in bytes {
                prefix.append(byte)
                if prefix.count >= 4096 { break }
            }
            guard let text = String(data: prefix, encoding: .utf8) else { return false }
            let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
            return trimmed.hasPrefix("{") || trimmed.hasPrefix("[")
        } catch {
            return false
        }
    }

    private static func fetchRemote(_ url: URL) async throws -> Data {
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20)
        request.setValue(userAgent, forHTTPHeaderField: "User-Agent")
        do {
            let (data, response) = try await URLSession.shared.data(for: request)
            let status = (response as? HTTPURLResponse)?.statusCode ?? 0
            guard (200..<300).contains(status) else {
                throw ConfigTransferError.transferFailed("HTTP \(status)")
            }
            guard data.count <= maxSize else { throw ConfigTransferError.tooLarge }
            return data
        } catch let error as ConfigTransferError {
            throw error
        } catch {
            throw ConfigTransferError.transferFailed(error.localizedDescription)
        }
    }

    private static func isJSONResponse(_ response: HTTPURLResponse) -> Bool {
        let contentType = (response.value(forHTTPHeaderField: "Content-Type") ?? "").lowercased()
        if contentType.contains("json") { return true }
        let disposition = (response.value(forHTTPHeaderField: "Content-Disposition") ?? "").lowercased()
        return disposition.contains(".json") || disposition.contains(".\(fileExtension)") || disposition.contains(".lp")
    }

    // MARK: - Encoding / decoding

    private struct EncodedEnvelope: Encodable {
        let format = "soundlink"
        let version = 1
        let exportKind: String
        let tracks: [Track]
        let playlists: [Playlist]
    }

    private struct RawEnvelope: Decodable {
        var format: String?
        var version: Int?
        var exportKind: String?
        var tracks: [Track]
        var playlists: [Playlist]?
    }

    static func encode(kind: ConfigKind, tracks: [Track], playlists: [Playlist]) throws -> Data {
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .custom { date, encoder in
            var container = encoder.singleValueContainer()
            try container.encode(isoFractional.string(from: date))
        }
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return try encoder.encode(EncodedEnvelope(exportKind: kind.rawValue, tracks: tracks, playlists: playlists))
    }

    static func decode(_ data: Data) throws -> ImportedConfig {
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .custom { decoder in
            let container = try decoder.singleValueContainer()
            let string = try container.decode(String.self)
            if let date = isoFractional.date(from: string) ?? isoPlain.date(from: string) {
                return date
            }
            throw DecodingError.dataCorruptedError(in: container, debugDescription: "Invalid date: \(string)")
        }

        if let raw = try? decoder.decode(RawEnvelope.self, from: data) {
            let playlists = raw.playlists ?? []
            // An envelope with explicit `exportKind: "tracks"` was a selected-tracks share;
            // any other library-shaped JSON (our own exports or a raw `library.json`) is a
            // full library config and imports without the playlist picker.
            let kind = raw.exportKind.flatMap(ConfigKind.init(rawValue:)) ?? .library
            return ImportedConfig(kind: kind, tracks: raw.tracks, playlists: playlists)
        }
        // Also accept a bare JSON array of track objects as a track list.
        if let tracks = try? decoder.decode([Track].self, from: data) {
            return ImportedConfig(kind: nil, tracks: tracks, playlists: [])
        }
        throw ConfigTransferError.invalidFormat
    }
}
