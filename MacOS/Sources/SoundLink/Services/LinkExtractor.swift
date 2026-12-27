import Foundation
import AVFoundation

enum ExtractError: LocalizedError {
    case invalidURL
    case missingTool(String)
    case toolFailed(String)
    case noStream
    case timeout
    case empty
    case localNotFound
    case localUnsupported
    case localNoAudio

    var errorDescription: String? {
        switch self {
        case .invalidURL: return "Не удалось распознать ссылку"
        case .missingTool(let name): return "Не найден \(name). Установите: brew install \(name)"
        case .toolFailed(let message): return message
        case .noStream: return "Не удалось получить аудиопоток"
        case .timeout: return "Превышено время ожидания"
        case .empty: return "В ссылке нет треков"
        case .localNotFound: return "Файл или папка не найдены"
        case .localUnsupported: return "Поддерживаются только аудиофайлы"
        case .localNoAudio: return "В папке нет аудиофайлов"
        }
    }
}

struct ExtractedTrack: Sendable {
    var title: String
    var artist: String = ""
    var duration: Double?
    var sourceURL: String
    var streamURL: String?
    var thumbnailURL: String?
    var source: String?
    var isDirect: Bool = false
    var artworkData: Data?
}

enum ExtractResult: Sendable {
    case track(ExtractedTrack)
    case playlist(name: String, tracks: [ExtractedTrack], source: String?)
}

enum LinkExtractor {
    /// Extensions AVFoundation opens natively by file URL (verified on macOS 26).
    /// ALAC is supported inside `.m4a`/`.mp4`/`.caf`; bare `.alac` and `.wave` are not.
    static let directExtensions: Set<String> = [
        "mp3", "m4a", "m4b", "aac", "flac", "wav", "aiff", "aif", "aifc",
        "mp4", "caf", "opus", "ogg", "oga"
    ]

    // MARK: URL parsing

    static func extractURL(from input: String) -> URL? {
        let text = input.trimmed
        guard !text.isEmpty else { return nil }
        if let local = localFileURL(from: text) { return local }
        if let url = detectURL(in: text) { return url }
        if !text.contains(" "), text.contains(".") {
            return URL(string: "https://" + text)
        }
        return nil
    }

    /// Recognizes absolute paths (`/...`), home-relative paths (`~/...`), `./`, `../`
    /// and `file://` URLs. Returns a file URL for existing or not-yet-checked paths.
    private static func localFileURL(from raw: String) -> URL? {
        let text = raw.trimmed.trimmingCharacters(in: CharacterSet(charactersIn: "\"'"))
        guard !text.isEmpty else { return nil }
        let lower = text.lowercased()
        if lower.hasPrefix("file://") {
            if let url = URL(string: text), url.isFileURL { return url }
            // Tolerate a pasted file URL with unescaped spaces.
            let path = String(text.dropFirst("file://".count))
            if !path.isEmpty { return URL(fileURLWithPath: path) }
            return nil
        }
        if text.hasPrefix("/") || text == "~" || text.hasPrefix("~/") || text.hasPrefix("./") || text.hasPrefix("../") {
            let expanded = (text as NSString).expandingTildeInPath
            if expanded.hasPrefix("/") {
                return URL(fileURLWithPath: expanded)
            }
            let base = URL(fileURLWithPath: FileManager.default.currentDirectoryPath, isDirectory: true)
            return base.appendingPathComponent(expanded)
        }
        return nil
    }

    private static func detectURL(in text: String) -> URL? {
        if let url = URL(string: text),
           let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https",
           url.host != nil {
            return url
        }
        let pattern = #"https?://[^\s<>"'«»]+"#
        guard let regex = try? NSRegularExpression(pattern: pattern, options: [.caseInsensitive]) else { return nil }
        let ns = text as NSString
        guard let match = regex.firstMatch(in: text, range: NSRange(location: 0, length: ns.length)) else { return nil }
        var candidate = ns.substring(with: match.range)
        candidate = candidate.trimmingCharacters(in: CharacterSet(charactersIn: ").,;:!?»\""))
        return URL(string: candidate)
    }

    static func isDirectAudioURL(_ url: URL) -> Bool {
        directExtensions.contains(url.pathExtension.lowercased())
    }

    // MARK: Fetch

    static func fetch(url: URL) async throws -> ExtractResult {
        if url.isFileURL {
            return try await fetchLocal(url: url)
        }
        if VKMusic.isVKMusicLink(url) {
            return try await VKMusic.shared.fetch(url: url)
        }
        if isDirectAudioURL(url) {
            let probed = await probeDirect(url: url)
            return .track(makeDirectTrack(url: url, probed: probed, source: "Direct"))
        }
        do {
            let result = try await fetchWithYtDlp(url: url)
            if case .track(let extracted) = result, !extracted.isDirect,
               let source = extracted.source?.lowercased(), source.contains("generic") {
                // yt-dlp's generic extractor accepts extensionless/tokenized direct audio
                // links but gives no duration and only a URL-derived title. Probe the link
                // natively to read audio tags, artwork and duration, and mark it direct.
                let probed = await probeDirect(url: url)
                if probed.duration != nil || probed.isPlayable || !(probed.title?.trimmed ?? "").isEmpty {
                    var direct = makeDirectTrack(url: url, probed: probed, source: "Direct")
                    if (probed.title?.trimmed ?? "").isEmpty, extracted.title != "Без названия" {
                        direct.title = extracted.title
                    }
                    if direct.artist.trimmed.isEmpty { direct.artist = extracted.artist }
                    if direct.duration == nil { direct.duration = extracted.duration }
                    if direct.thumbnailURL == nil { direct.thumbnailURL = extracted.thumbnailURL }
                    return .track(direct)
                }
            }
            return result
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            // Any HTTP(S) link yt-dlp did not recognize may still be a direct audio file
            // (extensionless CDN links, tokenized URLs, etc.). Probe it natively.
            let scheme = url.scheme?.lowercased() ?? ""
            guard scheme == "http" || scheme == "https" else { throw error }
            let probed = await probeDirect(url: url)
            guard probed.duration != nil || probed.isPlayable else { throw error }
            return .track(makeDirectTrack(url: url, probed: probed, source: "Direct"))
        }
    }

    private static func makeDirectTrack(url: URL, probed: DirectProbe, source: String) -> ExtractedTrack {
        let probedTitle = probed.title?.trimmed ?? ""
        let title = probedTitle.isEmpty ? titleFromURL(url) : probedTitle
        return ExtractedTrack(
            title: title,
            artist: probed.artist?.trimmed ?? "",
            duration: probed.duration,
            sourceURL: url.absoluteString,
            streamURL: nil,
            thumbnailURL: nil,
            source: source,
            isDirect: true,
            artworkData: probed.artwork
        )
    }

    // MARK: Local files & directories

    private static func fetchLocal(url: URL) async throws -> ExtractResult {
        let fm = FileManager.default
        let fileURL = url.standardizedFileURL
        var isDirectory: ObjCBool = false
        guard fm.fileExists(atPath: fileURL.path, isDirectory: &isDirectory) else {
            throw ExtractError.localNotFound
        }

        if isDirectory.boolValue {
            let files = audioFiles(in: fileURL)
            guard !files.isEmpty else { throw ExtractError.localNoAudio }
            let tracks = await probeFiles(files, source: "Local")
            let rawName = fileURL.lastPathComponent.trimmed
            let name = rawName.isEmpty || rawName == "/" ? "Локальная папка" : rawName
            return .playlist(name: name, tracks: tracks, source: "Local")
        }

        guard directExtensions.contains(fileURL.pathExtension.lowercased()) else {
            throw ExtractError.localUnsupported
        }
        let probed = await probeDirect(url: fileURL)
        return .track(makeDirectTrack(url: fileURL, probed: probed, source: "Local"))
    }

    /// Probes files with a bounded number of concurrent AVFoundation tag reads while
    /// preserving the sorted input order. Probing big folders sequentially is noticeably slower
    /// than the disk scan itself.
    private static func probeFiles(_ files: [URL], source: String) async -> [ExtractedTrack] {
        guard !files.isEmpty else { return [] }
        let maxConcurrent = min(4, files.count)
        var results = [ExtractedTrack?](repeating: nil, count: files.count)
        await withTaskGroup(of: (Int, ExtractedTrack).self) { group in
            var nextIndex = 0
            func enqueue(_ index: Int) {
                let file = files[index]
                group.addTask {
                    let probed = await probeDirect(url: file)
                    return (index, makeDirectTrack(url: file, probed: probed, source: source))
                }
            }
            for _ in 0..<maxConcurrent {
                enqueue(nextIndex)
                nextIndex += 1
            }
            while let (index, track) = await group.next() {
                results[index] = track
                if nextIndex < files.count {
                    enqueue(nextIndex)
                    nextIndex += 1
                }
            }
        }
        return results.compactMap { $0 }
    }

    /// All supported audio files inside a directory (recursively, sorted by path).
    /// Non-audio files and hidden files are ignored.
    static func audioFiles(in directory: URL) -> [URL] {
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
            if directExtensions.contains(url.pathExtension.lowercased()) {
                files.append(url.standardizedFileURL)
            }
        }
        return files.sorted { $0.path.localizedStandardCompare($1.path) == .orderedAscending }
    }

    static func titleFromURL(_ url: URL) -> String {
        let name = url.deletingPathExtension().lastPathComponent
        let decoded = name.removingPercentEncoding ?? name
        let cleaned = decoded.replacingOccurrences(of: "_", with: " ").trimmed
        return cleaned.isEmpty ? "Аудио" : cleaned
    }

    // MARK: Direct audio probing (ID3 / MP4 tags via AVFoundation)

    private struct DirectProbe {
        var title: String?
        var artist: String?
        var duration: Double?
        var artwork: Data?
        var isPlayable: Bool = false
    }

    private static func probeDirect(url: URL) async -> DirectProbe {
        var probe = DirectProbe()
        let asset = AVURLAsset(url: url)
        if let d = try? await asset.load(.duration) {
            let s = d.seconds
            if s.isFinite, s > 0 { probe.duration = s }
        }
        if let playable = try? await asset.load(.isPlayable) {
            probe.isPlayable = playable
        }
        let metadata = (try? await asset.load(.commonMetadata)) ?? []
        let titles = AVMetadataItem.metadataItems(from: metadata, filteredByIdentifier: .commonIdentifierTitle)
        if let item = titles.first,
           let t = ((try? await item.load(.stringValue)) ?? nil)?.trimmed, !t.isEmpty {
            probe.title = t
        }
        let artists = AVMetadataItem.metadataItems(from: metadata, filteredByIdentifier: .commonIdentifierArtist)
        if let item = artists.first,
           let a = ((try? await item.load(.stringValue)) ?? nil)?.trimmed, !a.isEmpty {
            probe.artist = a
        }
        let artworks = AVMetadataItem.metadataItems(from: metadata, filteredByIdentifier: .commonIdentifierArtwork)
        if let item = artworks.first,
           let data = (try? await item.load(.dataValue)) ?? nil, !data.isEmpty {
            probe.artwork = data
        }
        return probe
    }

    // MARK: yt-dlp metadata

    private static func fetchWithYtDlp(url: URL) async throws -> ExtractResult {
        let ytdlp = try BinaryLocator.ytDlp()
        let args = ["-J", "--flat-playlist", "--no-playlist", "--no-warnings", "--no-progress", url.absoluteString]
        let result = try await ProcessRunner.run(executable: ytdlp, arguments: args, timeout: 120)
        guard result.exitCode == 0 else { throw ExtractError.toolFailed(errorMessage(from: result)) }
        guard let json = try? JSONSerialization.jsonObject(with: result.stdout) as? [String: Any] else {
            throw ExtractError.toolFailed("Некорректный ответ yt-dlp")
        }
        let type = (json["_type"] as? String) ?? "video"
        if type == "playlist" || type == "multi_video" {
            let entries = (json["entries"] as? [Any]) ?? []
            var tracks: [ExtractedTrack] = []
            var incomplete: [Int] = []
            for case let entry as [String: Any] in entries {
                guard let t = parseEntry(entry) else { continue }
                if t.title == "Без названия" || t.duration == nil {
                    incomplete.append(tracks.count)
                }
                tracks.append(t)
            }
            guard !tracks.isEmpty else { throw ExtractError.empty }
            if !incomplete.isEmpty {
                tracks = await enrichIncompleteTracks(tracks, at: incomplete, ytdlp: ytdlp)
            }
            let rawName = ((json["title"] as? String) ?? "Плейлист").trimmed
            let source = (json["extractor_key"] as? String) ?? (json["extractor"] as? String)
            return .playlist(name: rawName.isEmpty ? "Плейлист" : rawName, tracks: tracks, source: source)
        }
        guard let track = parseEntry(json) else {
            throw ExtractError.toolFailed("Не удалось получить метаданные трека")
        }
        return .track(track)
    }

    /// Some extractors (e.g. SoundCloud sets) return flat entries with only a URL and no
    /// title/artist/duration. Resolve those entries one by one in parallel (bounded) and merge
    /// the metadata back; entries that still fail get a readable title from their URL.
    private static func enrichIncompleteTracks(_ tracks: [ExtractedTrack], at indices: [Int], ytdlp: URL) async -> [ExtractedTrack] {
        var result = tracks
        let maxConcurrent = 6
        // Do not let a huge playlist stall the import forever; unresolved entries fall back
        // to a title derived from the link and can still be played later.
        let deadline = Date().addingTimeInterval(75)
        var resolved: [Int: ExtractedTrack] = [:]

        await withTaskGroup(of: (Int, ExtractedTrack?).self) { group in
            var next = 0

            func enqueue(_ position: Int) {
                let idx = indices[position]
                let sourceURL = tracks[idx].sourceURL
                group.addTask {
                    let meta = await enrichTrack(sourceURL: sourceURL, ytdlp: ytdlp)
                    return (idx, meta)
                }
            }

            for _ in 0..<min(maxConcurrent, indices.count) {
                enqueue(next)
                next += 1
            }

            for await (idx, meta) in group {
                if let meta { resolved[idx] = meta }
                if next < indices.count, Date() < deadline {
                    enqueue(next)
                    next += 1
                }
            }
        }

        for (idx, meta) in resolved {
            var merged = meta
            if merged.title == "Без названия" { merged.title = tracks[idx].title }
            if merged.artist.trimmed.isEmpty { merged.artist = tracks[idx].artist }
            if merged.duration == nil { merged.duration = tracks[idx].duration }
            if merged.thumbnailURL == nil { merged.thumbnailURL = tracks[idx].thumbnailURL }
            result[idx] = merged
        }

        for idx in indices where result[idx].title == "Без названия" {
            if let url = URL(string: result[idx].sourceURL) {
                result[idx].title = titleFromURL(url)
            }
        }
        return result
    }

    private static func enrichTrack(sourceURL: String, ytdlp: URL) async -> ExtractedTrack? {
        let args = ["-J", "--no-playlist", "--no-warnings", "--no-progress", sourceURL]
        guard let result = try? await ProcessRunner.run(executable: ytdlp, arguments: args, timeout: 20),
              result.exitCode == 0,
              let json = try? JSONSerialization.jsonObject(with: result.stdout) as? [String: Any],
              let track = parseEntry(json) else { return nil }
        return track
    }

    private static func parseEntry(_ e: [String: Any]) -> ExtractedTrack? {
        var page = (e["webpage_url"] as? String)?.trimmed
        if page == nil, let u = (e["url"] as? String)?.trimmed, u.lowercased().hasPrefix("http") {
            page = u
        }
        if page == nil {
            let key = (e["ie_key"] as? String) ?? (e["extractor_key"] as? String) ?? ""
            if key == "Youtube", let id = e["id"] as? String {
                page = "https://www.youtube.com/watch?v=\(id)"
            }
        }
        guard var sourceURL = page, sourceURL.lowercased().hasPrefix("http") else { return nil }

        if let u = URL(string: sourceURL), let host = u.host?.lowercased(), host.contains("youtube.com"),
           u.path == "/watch",
           let v = URLComponents(url: u, resolvingAgainstBaseURL: false)?.queryItems?.first(where: { $0.name == "v" })?.value {
            sourceURL = "https://www.youtube.com/watch?v=\(v)"
        }

        var title = ((e["title"] as? String) ?? "").trimmed
        if title.isEmpty { title = "Без названия" }

        var artist = artistString(e)
        if artist.isEmpty, let uploader = (e["uploader"] as? String)?.trimmed { artist = uploader }
        if artist.hasSuffix(" - Topic") { artist = String(artist.dropLast(8)).trimmed }

        let duration = number(e["duration"]).flatMap { $0 > 0 ? $0 : nil }
        let thumbnail = thumbnailURL(from: e)
        let source = (e["extractor_key"] as? String) ?? (e["ie_key"] as? String) ?? host(from: sourceURL)

        return ExtractedTrack(
            title: title,
            artist: artist,
            duration: duration,
            sourceURL: sourceURL,
            streamURL: nil,
            thumbnailURL: thumbnail,
            source: source,
            isDirect: false
        )
    }

    private static func artistString(_ e: [String: Any]) -> String {
        if let a = (e["artist"] as? String)?.trimmed, !a.isEmpty { return a }
        if let arr = e["artists"] as? [String] {
            let joined = arr.map { $0.trimmed }.filter { !$0.isEmpty }.joined(separator: ", ")
            if !joined.isEmpty { return joined }
        }
        if let c = (e["creator"] as? String)?.trimmed, !c.isEmpty { return c }
        if let c = (e["creator"] as? [String]) {
            let joined = c.map { $0.trimmed }.filter { !$0.isEmpty }.joined(separator: ", ")
            if !joined.isEmpty { return joined }
        }
        if let u = (e["uploader"] as? String)?.trimmed, !u.isEmpty { return u }
        if let c = (e["channel"] as? String)?.trimmed, !c.isEmpty { return c }
        return ""
    }

    private static func thumbnailURL(from e: [String: Any]) -> String? {
        if let list = e["thumbnails"] as? [[String: Any]] {
            for item in list.reversed() {
                if let s = item["url"] as? String, !s.isEmpty { return s }
            }
        }
        if let s = e["thumbnail"] as? String, !s.isEmpty { return s }
        return nil
    }

    private static func number(_ value: Any?) -> Double? {
        if let n = value as? NSNumber { return n.doubleValue }
        if let s = value as? String { return Double(s) }
        return nil
    }

    private static func host(from string: String) -> String? {
        URL(string: string)?.host
    }

    // MARK: Stream resolution

    static func resolveStreamURL(for track: Track) async throws -> URL {
        if let page = URL(string: track.sourceURL), VKMusic.isVKTrackLink(page) {
            return try await VKMusic.shared.resolveStreamURL(for: track)
        }
        if track.isDirect {
            let raw: String = track.streamURL ?? track.sourceURL
            if let url = URL(string: raw) { return url }
        }
        guard let page = URL(string: track.sourceURL),
              let scheme = page.scheme?.lowercased(), scheme == "http" || scheme == "https" else {
            throw ExtractError.invalidURL
        }
        let ytdlp = try BinaryLocator.ytDlp()
        let format = "bestaudio[ext=m4a]/bestaudio[ext=mp3]/bestaudio[protocol^=http]/bestaudio/best"
        var args = ["-f", format, "-g", "--no-warnings", "--no-playlist", "--no-progress"]
        let host = page.host?.lowercased() ?? ""
        if host.contains("youtube.com") || host.contains("youtu.be") {
            // AVPlayer rejects URLs issued for the default TV client; the visionOS client
            // returns regular m4a URLs that AVFoundation can stream natively.
            args += ["--extractor-args", "youtube:player_client=visionos"]
        }
        args.append(page.absoluteString)
        let result = try await ProcessRunner.run(executable: ytdlp, arguments: args, timeout: 45)
        guard result.exitCode == 0 else { throw ExtractError.toolFailed(errorMessage(from: result)) }
        let text = String(data: result.stdout, encoding: .utf8) ?? ""
        for line in text.split(whereSeparator: \.isNewline) {
            let s = String(line).trimmed
            if s.lowercased().hasPrefix("http"), let url = URL(string: s) { return url }
        }
        throw ExtractError.noStream
    }

    static func errorMessage(from result: ProcessResult) -> String {
        let text = String(data: result.stderr, encoding: .utf8) ?? ""
        let lines = text.split(whereSeparator: \.isNewline).map { String($0).trimmed }.filter { !$0.isEmpty }
        let raw: String
        if let errLine = lines.last(where: { $0.uppercased().hasPrefix("ERROR:") }) {
            raw = String(errLine.dropFirst("ERROR:".count)).trimmed
        } else if let last = lines.last {
            raw = last
        } else {
            return "yt-dlp завершился с кодом \(result.exitCode)"
        }
        return friendlyToolError(raw)
    }

    /// Translates the most common yt-dlp / YouTube failures into short Russian explanations,
    /// keeping the original text as a fallback for unfamiliar errors.
    static func friendlyToolError(_ raw: String) -> String {
        let lower = raw.lowercased()
        if lower.contains("requested format is not available") || lower.contains("no video formats found") {
            return "Источник не отдал аудиопоток в поддерживаемом формате. Обновите yt-dlp: brew upgrade yt-dlp"
        }
        if lower.contains("confirm you") && lower.contains("not a bot") || lower.contains("not a bot") {
            return "YouTube требует подтвердить, что запрос сделан не ботом. Обновите yt-dlp (brew upgrade yt-dlp) или попробуйте позже"
        }
        if lower.contains("private video") || lower.contains("this video is private") {
            return "Видео недоступно: это приватный ролик"
        }
        if lower.contains("age") && (lower.contains("restrict") || lower.contains("confirm your age") || lower.contains("inappropriate")) {
            return "Видео имеет возрастное ограничение и недоступно без входа в аккаунт"
        }
        if lower.contains("not available in your country") || lower.contains("geo restrict") || lower.contains("blocked it in your country") {
            return "Видео недоступно в вашем регионе"
        }
        if lower.contains("members-only") || lower.contains("join this channel") {
            return "Видео доступно только участникам канала"
        }
        if lower.contains("video unavailable") || lower.contains("video is not available")
            || lower.contains("has been removed") || lower.contains("account associated with this video has been terminated")
            || lower.contains("this video has been removed") {
            return "Видео недоступно: удалено, скрыто или ограничено на источнике"
        }
        if lower.contains("http error 403") || lower.contains("403: forbidden") {
            return "Источник отклонил доступ (HTTP 403). Обновите yt-dlp: brew upgrade yt-dlp"
        }
        if lower.contains("http error 429") || lower.contains("too many requests") {
            return "Источник временно ограничил запросы (HTTP 429). Попробуйте позже"
        }
        if lower.contains("unsupported url") {
            return "Ссылка не поддерживается загрузчиком потоков"
        }
        return String(raw.prefix(280))
    }
}
