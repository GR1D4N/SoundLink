import Foundation

enum VKError: LocalizedError, Sendable {
    case anonymousUnavailable(String)
    case network(String)
    case api(Int, String)
    case emptyPlaylist
    case emptyTrack
    case noStream

    var errorDescription: String? {
        switch self {
        case .anonymousUnavailable(let info):
            let text = info.trimmed.isEmpty ? "VK не выдал анонимный токен" : info
            return "VK: не удалось открыть анонимный доступ (\(text))"
        case .network(let message):
            return "VK: сеть недоступна (\(message))"
        case .api(let code, let message):
            let text = message.trimmed.isEmpty ? "неизвестная ошибка" : message
            switch code {
            case 5: return "VK: анонимная сессия не принята — повторите позже"
            case 6, 9, 29: return "VK: слишком много запросов — повторите позже"
            case 15, 18, 30: return "VK: нет публичного доступа к треку или плейлисту (\(text))"
            case 100, 201: return "VK: трек или плейлист не найден (\(text))"
            default: return "VK: \(text) (код \(code))"
            }
        case .emptyPlaylist:
            return "В плейлисте VK нет доступных треков"
        case .emptyTrack:
            return "VK не вернул трек: он удалён, скрыт или доступен только после входа в VK"
        case .noStream:
            return "VK не вернул ссылку на аудио: трек недоступен, удалён или закрыт для публичного доступа"
        }
    }
}

struct VKTrackID: Equatable, Sendable {
    let ownerID: Int64
    let audioID: Int64
    var accessKey: String?

    /// Format expected by `audio.getById` in the `audios` parameter.
    var apiParam: String {
        var value = "\(ownerID)_\(audioID)"
        if let key = accessKey, !key.isEmpty { value += "_\(key)" }
        return value
    }
}

enum VKLink: Equatable, Sendable {
    case track(VKTrackID)
    case playlist(ownerID: Int64, playlistID: Int64, accessKey: String?)
}

/// Native VK Music (vk.ru / vk.com) client.
///
/// Public VK tracks and playlists are played without any user account: the app obtains an
/// anonymous VK web-client token (`login.vk.ru/?act=get_anonym_token`, scope
/// `audio_anonymous`) and uses it for `audio.getById` / `audio.getPlaylistById`. The token is
/// kept in memory only (it lives for a day and is renewed automatically), is never written to
/// disk, and no browser cookies or user credentials are needed. Stream URLs returned by the
/// API are signed, IP-bound and expire, so only the canonical track link
/// (`https://vk.com/audio{owner}_{id}`) is stored in the library; the stream URL is resolved
/// right before playback.
@MainActor
final class VKMusic {
    static let shared = VKMusic()

    static let webClientID = "6287487"
    static let apiVersion = "5.282"
    static let webUserAgent = "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:153.0) Gecko/20100101 Firefox/153.0"

    /// Public client secrets of VK's web client, used only to request an anonymous visitor
    /// token. Both are tried so a VK-side rotation of one does not immediately break playback.
    private static let anonymSecrets = ["QbYic1K3lEV5kTGiqlq2", "o557NLIkAErNhakXrQ7A"]

    private static let loginSeeds: [(base: String, origin: String)] = [
        ("https://login.vk.ru", "https://vk.ru"),
        ("https://login.vk.com", "https://vk.com")
    ]
    private static let apiSeeds = [
        "https://web.api.vk.ru/method",
        "https://web.api.vk.com/method",
        "https://api.vk.ru/method",
        "https://api.vk.com/method"
    ]

    private var anonymousToken: String?
    private var anonymousExpiry: Date?
    private var tokenTask: Task<(token: String, expires: Date?), Error>?

    /// Ephemeral session with no cookie jar and no response cache: the anonymous token and
    /// any cookies VK may try to set stay in memory and are never written to disk.
    private let session: URLSession

    private enum APIFailure: Error {
        case transport(String)
        case api(code: Int, message: String)
    }

    private init() {
        let config = URLSessionConfiguration.ephemeral
        config.httpCookieStorage = nil
        config.httpCookieAcceptPolicy = .never
        config.httpShouldSetCookies = false
        config.urlCache = nil
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.timeoutIntervalForRequest = 20
        config.timeoutIntervalForResource = 45
        session = URLSession(configuration: config)

        // Old versions could have saved VK browser cookies to vk_auth.json. Playback no longer
        // uses account credentials, so remove any leftover secret file on launch.
        let legacy = AppPaths.supportDirectory.appendingPathComponent("vk_auth.json")
        try? FileManager.default.removeItem(at: legacy)
    }

    // MARK: - Link parsing (nonisolated: used from LinkExtractor / LibraryStore)

    nonisolated static func isVKHost(_ host: String) -> Bool {
        let h = host.lowercased()
        return ["vk.com", "vk.ru", "vkontakte.ru"].contains { h == $0 || h.hasSuffix("." + $0) }
    }

    nonisolated static func parse(_ url: URL) -> VKLink? {
        guard let host = url.host, isVKHost(host) else { return nil }
        let comps = URLComponents(url: url, resolvingAgainstBaseURL: false)
        let path = comps?.path ?? url.path
        let queryItems = comps?.queryItems ?? []
        if let id = parseTrack(path: path, queryItems: queryItems) {
            return .track(id)
        }
        if let playlist = parsePlaylist(path: path, queryItems: queryItems) {
            return .playlist(ownerID: playlist.ownerID, playlistID: playlist.playlistID, accessKey: playlist.accessKey)
        }
        return nil
    }

    nonisolated static func isVKMusicLink(_ url: URL) -> Bool {
        parse(url) != nil
    }

    nonisolated static func isVKTrackLink(_ url: URL) -> Bool {
        if case .track = parse(url) { return true }
        return false
    }

    /// `owner_audio` for a classic `vk.com/audio{owner}_{audio}` path.
    nonisolated static func trackPathID(_ path: String) -> String? {
        guard let g = regexGroups("^/audio(-?\\d+)_(\\d+)(?:_[A-Za-z0-9]+)?/?$", in: path) else { return nil }
        return "\(g[0])_\(g[1])"
    }

    /// `owner_playlist` for `/music/playlist/...`, `/music/album/...` or `?z=audio_playlist...`.
    nonisolated static func playlistIdentity(path: String, queryItems: [URLQueryItem]?) -> String? {
        if let g = regexGroups("^/(?:music/)?(?:playlist|album)/(-?\\d+)_(\\d+)(?:_[A-Za-z0-9]+)?/?$", in: path) {
            return "\(g[0])_\(g[1])"
        }
        if let z = queryItems?.first(where: { $0.name.lowercased() == "z" })?.value,
           let g = regexGroups("audio_playlist(-?\\d+)_(\\d+)", in: z) {
            return "\(g[0])_\(g[1])"
        }
        return nil
    }

    nonisolated private static func parseTrack(path: String, queryItems: [URLQueryItem]) -> VKTrackID? {
        if let g = regexGroups("^/audio(-?\\d+)_(\\d+)(?:_([A-Za-z0-9]+))?/?$", in: path),
           let owner = Int64(g[0]), let audio = Int64(g[1]) {
            let key = g.count > 2 && !g[2].isEmpty ? g[2] : nil
            return VKTrackID(ownerID: owner, audioID: audio, accessKey: key)
        }
        // Legacy `vk.com/audio?z=audio-123_456` / `z=audio_123_456` share links.
        if let z = queryItems.first(where: { $0.name.lowercased() == "z" })?.value,
           let g = regexGroups("^audio_?(-?\\d+)_(\\d+)(?:_([A-Za-z0-9]+))?$", in: z),
           let owner = Int64(g[0]), let audio = Int64(g[1]) {
            let key = g.count > 2 && !g[2].isEmpty ? g[2] : nil
            return VKTrackID(ownerID: owner, audioID: audio, accessKey: key)
        }
        return nil
    }

    nonisolated private static func parsePlaylist(path: String, queryItems: [URLQueryItem]) -> (ownerID: Int64, playlistID: Int64, accessKey: String?)? {
        let queryKey = queryItems.first(where: { ["access_key", "access_hash"].contains($0.name.lowercased()) })?.value
        var groups: [String]?
        if let g = regexGroups("^/(?:music/)?(?:playlist|album)/(-?\\d+)_(\\d+)(?:_([A-Za-z0-9]+))?/?$", in: path) {
            groups = g
        } else if let z = queryItems.first(where: { $0.name.lowercased() == "z" })?.value,
                  let g = regexGroups("audio_playlist(-?\\d+)_(\\d+)(?:(?:_|/)([A-Za-z0-9]+))?", in: z) {
            groups = g
        }
        guard let g = groups, let owner = Int64(g[0]), let playlist = Int64(g[1]) else { return nil }
        let pathKey = g.count > 2 && !g[2].isEmpty ? g[2] : nil
        let key = (queryKey?.isEmpty == false ? queryKey : nil) ?? pathKey
        return (owner, playlist, key)
    }

    nonisolated private static func regexGroups(_ pattern: String, in text: String) -> [String]? {
        guard let regex = try? NSRegularExpression(pattern: pattern, options: [.caseInsensitive]) else { return nil }
        let ns = text as NSString
        guard let match = regex.firstMatch(in: text, options: [], range: NSRange(location: 0, length: ns.length)) else { return nil }
        var groups: [String] = []
        for i in 1..<match.numberOfRanges {
            let range = match.range(at: i)
            groups.append(range.location == NSNotFound ? "" : ns.substring(with: range))
        }
        return groups
    }

    private func loginHosts() -> [(base: String, origin: String)] {
        if let override = ProcessInfo.processInfo.environment["LINKPLAY_VK_LOGIN_BASE"]?.trimmed, !override.isEmpty {
            let trimmed = override.hasSuffix("/") ? String(override.dropLast()) : override
            if let comps = URLComponents(string: trimmed), let scheme = comps.scheme, let host = comps.host {
                let port = comps.port.map { ":\($0)" } ?? ""
                return [(trimmed, "\(scheme)://\(host)\(port)")]
            }
            return [(trimmed, "https://vk.ru")]
        }
        return Self.loginSeeds
    }

    private func apiBases() -> [String] {
        if let override = ProcessInfo.processInfo.environment["LINKPLAY_VK_API_BASE"]?.trimmed, !override.isEmpty {
            return [override]
        }
        return Self.apiSeeds
    }

    // MARK: - Anonymous session (in-memory only)

    /// Obtains a fresh anonymous visitor token from VK's web client. No cookies, login or
    /// personal data are involved; the token lives for ~24 hours and stays in memory.
    private func fetchAnonymousToken() async throws -> (token: String, expires: Date?) {
        var lastInfo = "не удалось связаться с VK"
        let form = "client_id=\(Self.webClientID)&scopes=audio_anonymous%2Cvideo_anonymous%2Cphotos_anonymous%2Cprofile_anonymous&isApiOauthAnonymEnabled=false&version=1&app_id=\(Self.webClientID)"

        for host in loginHosts() {
            for secret in Self.anonymSecrets {
                guard let url = URL(string: host.base + "/?act=get_anonym_token") else { continue }
                var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 15)
                request.httpMethod = "POST"
                request.setValue(Self.webUserAgent, forHTTPHeaderField: "User-Agent")
                request.setValue("*/*", forHTTPHeaderField: "Accept")
                request.setValue("XMLHttpRequest", forHTTPHeaderField: "X-Requested-With")
                request.setValue(host.origin, forHTTPHeaderField: "Origin")
                request.setValue(host.origin + "/", forHTTPHeaderField: "Referer")
                request.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
                request.httpBody = Data("client_secret=\(secret)&\(form)".utf8)
                do {
                    let (data, response) = try await session.data(for: request)
                    let status = (response as? HTTPURLResponse)?.statusCode ?? 0
                    guard (200..<300).contains(status) else {
                        lastInfo = "HTTP \(status)"
                        continue
                    }
                    guard let object = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
                        lastInfo = "некорректный ответ"
                        continue
                    }
                    let type = (object["type"] as? String)?.lowercased() ?? ""
                    if type == "okay" || type == "ok" {
                        guard let payload = object["data"] as? [String: Any],
                              let token = (payload["access_token"] as? String)?.trimmed,
                              !token.isEmpty else {
                            lastInfo = "пустой токен"
                            continue
                        }
                        let rawExpiry = (payload["expires"] as? NSNumber) ?? (payload["expired_at"] as? NSNumber)
                        let expires = rawExpiry.map { Date(timeIntervalSince1970: $0.doubleValue) }
                        return (token, expires)
                    }
                    if let info = object["error_info"] as? String, !info.isEmpty {
                        lastInfo = info
                    } else if let error = object["error"] as? String, !error.isEmpty {
                        lastInfo = error
                    } else {
                        lastInfo = "неизвестная ошибка"
                    }
                } catch is CancellationError {
                    throw CancellationError()
                } catch {
                    lastInfo = error.localizedDescription
                }
            }
        }
        throw VKError.anonymousUnavailable(lastInfo)
    }

    // MARK: - Token management

    private func ensureToken() async throws -> String {
        if let token = anonymousToken, let expiry = anonymousExpiry, expiry.timeIntervalSinceNow > 120 {
            return token
        }
        if let running = tokenTask {
            return try await running.value.token
        }
        let task = Task { try await self.fetchAnonymousToken() }
        tokenTask = task
        defer { tokenTask = nil }
        let minted = try await task.value
        anonymousToken = minted.token
        anonymousExpiry = minted.expires ?? Date().addingTimeInterval(6 * 3600)
        return minted.token
    }

    private func requestAPI(method: String, params: [String: String], token: String) async -> Result<Any, APIFailure> {
        var lastFailure: APIFailure = .transport("VK API недоступен")
        for base in apiBases() {
            let trimmed = base.hasSuffix("/") ? String(base.dropLast()) : base
            guard var comps = URLComponents(string: trimmed + "/" + method) else { continue }
            var items = [
                URLQueryItem(name: "access_token", value: token),
                URLQueryItem(name: "client_id", value: Self.webClientID),
                URLQueryItem(name: "v", value: Self.apiVersion)
            ]
            for key in params.keys.sorted() {
                items.append(URLQueryItem(name: key, value: params[key] ?? ""))
            }
            comps.queryItems = items
            guard let url = comps.url else { continue }
            var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20)
            request.httpMethod = "GET"
            request.setValue(Self.webUserAgent, forHTTPHeaderField: "User-Agent")
            request.setValue("*/*", forHTTPHeaderField: "Accept")
            do {
                let (data, response) = try await session.data(for: request)
                let status = (response as? HTTPURLResponse)?.statusCode ?? 0
                guard (200..<300).contains(status) else {
                    lastFailure = .transport("HTTP \(status)")
                    continue
                }
                guard let object = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
                    lastFailure = .transport("некорректный ответ VK API")
                    continue
                }
                if let error = object["error"] as? [String: Any] {
                    let code = (error["error_code"] as? NSNumber)?.intValue
                        ?? Int((error["error_code"] as? String) ?? "")
                        ?? 0
                    let message = (error["error_msg"] as? String) ?? "неизвестная ошибка"
                    lastFailure = .api(code: code, message: message)
                    if code == 5 { continue }
                    return .failure(lastFailure)
                }
                return .success(object["response"] ?? NSNull())
            } catch is CancellationError {
                return .failure(.transport("отменено"))
            } catch {
                lastFailure = .transport(error.localizedDescription)
            }
        }
        return .failure(lastFailure)
    }

    /// Calls a VK API method. The anonymous token is renewed once on auth errors (code 5).
    private func callAPI(method: String, params: [String: String]) async throws -> Any {
        var token = try await ensureToken()
        var refreshed = false
        while true {
            let result = await requestAPI(method: method, params: params, token: token)
            switch result {
            case .success(let value):
                return value
            case .failure(.transport(let message)):
                if Task.isCancelled { throw CancellationError() }
                throw VKError.network(message)
            case .failure(.api(let code, let message)):
                if code == 5, !refreshed {
                    refreshed = true
                    anonymousToken = nil
                    anonymousExpiry = nil
                    token = try await ensureToken()
                    continue
                }
                throw VKError.api(code, message)
            }
        }
    }

    // MARK: - Extract track / playlist

    func fetch(url: URL) async throws -> ExtractResult {
        guard let link = Self.parse(url) else { throw ExtractError.invalidURL }
        switch link {
        case .track(let id):
            let track = try await fetchTrack(id: id)
            return .track(track)
        case .playlist(let ownerID, let playlistID, let accessKey):
            var params = [
                "owner_id": String(ownerID),
                "playlist_id": String(playlistID),
                "extra_fields": "audio_ids"
            ]
            if let key = accessKey, !key.isEmpty { params["access_key"] = key }
            let response = try await callAPI(method: "audio.getPlaylistById", params: params)
            let root: [String: Any]
            if let dict = response as? [String: Any] {
                root = dict
            } else if let list = response as? [[String: Any]], let first = list.first {
                root = first
            } else {
                throw VKError.emptyPlaylist
            }
            let playlist = root["playlist"] as? [String: Any] ?? root
            let title = ((playlist["title"] as? String) ?? "").trimmed

            var tracks: [ExtractedTrack] = []
            if let list = (playlist["list"] as? [[String: Any]]) ?? (root["audios"] as? [[String: Any]]), !list.isEmpty {
                tracks = list.compactMap { Self.extractedTrack(from: $0) }
            } else {
                // VK returns `audio_ids` as objects (`{"audio_id":"owner_audio_key", ...}`);
                // mocks/tools sometimes use a plain array of those strings. Support both.
                let ids = Self.audioIDs(from: root["audio_ids"] ?? playlist["audio_ids"])
                if !ids.isEmpty {
                    tracks = try await fetchTracks(ids: ids)
                }
            }
            guard !tracks.isEmpty else { throw VKError.emptyPlaylist }
            return .playlist(name: title.isEmpty ? "Плейлист VK" : title, tracks: tracks, source: "VK")
        }
    }

    private func fetchTrack(id: VKTrackID) async throws -> ExtractedTrack {
        let response = try await callAPI(method: "audio.getById", params: ["audios": id.apiParam])
        guard let item = Self.firstAudioObject(in: response),
              let track = Self.extractedTrack(from: item, fallbackAccessKey: id.accessKey) else {
            throw VKError.emptyTrack
        }
        return track
    }

    /// Normalizes `audio_ids` from `audio.getPlaylistById` into `owner_audio_key` strings.
    private static func audioIDs(from value: Any?) -> [String] {
        if let list = value as? [String] {
            return list.map { $0.trimmed }.filter { !$0.isEmpty }
        }
        if let list = value as? [[String: Any]] {
            return list.compactMap { item in
                if let s = (item["audio_id"] as? String)?.trimmed, !s.isEmpty { return s }
                if let owner = int64(item["owner_id"]), let id = int64(item["id"]) {
                    var value = "\(owner)_\(id)"
                    if let key = ((item["access_key"] as? String) ?? (item["access_hash"] as? String))?.trimmed, !key.isEmpty {
                        value += "_\(key)"
                    }
                    return value
                }
                return nil
            }
        }
        return []
    }

    /// Maps `owner_audio` to the access key carried in playlist `audio_ids` entries
    /// (`owner_audio_key`), because VK may omit `access_key` from the audio object.
    private static func accessKeysByBase(_ ids: [String]) -> [String: String] {
        var map: [String: String] = [:]
        for raw in ids {
            let parts = raw.split(separator: "_", maxSplits: 2).map(String.init)
            guard parts.count == 3, !parts[2].isEmpty else { continue }
            map["\(parts[0])_\(parts[1])"] = parts[2]
        }
        return map
    }

    private func fetchTracks(ids: [String]) async throws -> [ExtractedTrack] {
        var tracks: [ExtractedTrack] = []
        var seen = Set<String>()
        var chunk: [String] = []
        let keysByBase = Self.accessKeysByBase(ids)
        func flush() async throws {
            guard !chunk.isEmpty else { return }
            let response = try await callAPI(method: "audio.getById", params: ["audios": chunk.joined(separator: ",")])
            if let list = response as? [[String: Any]] {
                for item in list {
                    let ownerID = Self.int64(item["owner_id"]) ?? 0
                    let audioID = Self.int64(item["id"]) ?? 0
                    let fallbackKey = keysByBase["\(ownerID)_\(audioID)"]
                    guard let track = Self.extractedTrack(from: item, fallbackAccessKey: fallbackKey) else { continue }
                    let key = LibraryStore.canonicalLinkKey(track.sourceURL)
                    if seen.insert(key).inserted { tracks.append(track) }
                }
            }
            chunk.removeAll(keepingCapacity: true)
        }
        for id in ids {
            chunk.append(id)
            if chunk.count >= 100 { try await flush() }
        }
        try await flush()
        return tracks
    }

    private static func firstAudioObject(in response: Any) -> [String: Any]? {
        if let list = response as? [[String: Any]] { return list.first }
        if let dict = response as? [String: Any] { return dict }
        return nil
    }

    private static func int64(_ value: Any?) -> Int64? {
        if let n = value as? NSNumber { return n.int64Value }
        if let s = value as? String { return Int64(s.trimmed) }
        return nil
    }

    private static func double(_ value: Any?) -> Double? {
        if let n = value as? NSNumber { return n.doubleValue }
        if let s = value as? String { return Double(s.trimmed) }
        return nil
    }

    private static func extractedTrack(from object: [String: Any], fallbackAccessKey: String? = nil) -> ExtractedTrack? {
        guard let audioID = int64(object["id"]) else { return nil }
        let ownerID = int64(object["owner_id"]) ?? 0
        let artist = ((object["artist"] as? String) ?? "").trimmed
        var title = ((object["title"] as? String) ?? "").trimmed
        if title.isEmpty { title = "Без названия" }
        let duration = double(object["duration"])
        // Keep the access key for restricted/private tracks: `audio.getById` needs it
        // again when resolving the signed stream URL before playback.
        let rawKey = ((object["access_key"] as? String) ?? (object["access_hash"] as? String))?.trimmed
        let accessKey = (rawKey?.isEmpty == false ? rawKey : nil) ?? fallbackAccessKey
        var sourceURL = "https://vk.com/audio\(ownerID)_\(audioID)"
        if let key = accessKey, !key.isEmpty { sourceURL += "_\(key)" }
        return ExtractedTrack(
            title: title,
            artist: artist,
            duration: duration,
            sourceURL: sourceURL,
            streamURL: nil,
            thumbnailURL: thumbnailURL(from: object),
            source: "VK",
            isDirect: false,
            artworkData: nil
        )
    }

    private static func thumbnailURL(from object: [String: Any]) -> String? {
        guard let album = object["album"] as? [String: Any] else { return nil }
        if let thumb = album["thumb"] as? [String: Any] {
            let ordered = ["photo_1200", "photo_600", "photo_300", "photo_270", "photo_130", "photo_75"]
            for key in ordered {
                if let value = (thumb[key] as? String)?.trimmed, !value.isEmpty { return value }
            }
            for key in thumb.keys.sorted() {
                if let value = (thumb[key] as? String)?.trimmed, value.hasPrefix("http") { return value }
            }
        }
        for key in ["thumb_url", "photo_600", "photo_300", "cover_url"] {
            if let value = (album[key] as? String)?.trimmed, value.hasPrefix("http") { return value }
        }
        return nil
    }

    // MARK: - Stream resolution (called right before playback; URLs expire)

    /// Resolves a fresh signed audio URL for a stored VK track. Prefers the plain mp3
    /// counterpart of VK's HLS link (`…/index.m3u8?extra=…` → `….mp3?extra=…`), otherwise
    /// returns the URL as is (AVPlayer can also play VK's HLS directly).
    func resolveStreamURL(for track: Track) async throws -> URL {
        guard let page = URL(string: track.sourceURL), case .track(let id) = Self.parse(page) else {
            throw ExtractError.invalidURL
        }
        let response = try await callAPI(method: "audio.getById", params: ["audios": id.apiParam])
        guard let item = Self.firstAudioObject(in: response) else { throw VKError.emptyTrack }
        let raw = ((item["url"] as? String) ?? "").trimmed
        guard !raw.isEmpty, let url = URL(string: Self.mp3URL(from: raw)),
              let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https" else {
            throw VKError.noStream
        }
        return url
    }

    /// VK serves `…/<hash>/audios/<hash>/index.m3u8?extra=…`; the same audio is available as
    /// `…/audios/<hash>.mp3?extra=…`, which AVPlayer streams and seeks as a single file.
    nonisolated static func mp3URL(from raw: String) -> String {
        guard let qIndex = raw.firstIndex(of: "?") else { return mp3URLFromPath(raw) }
        let path = String(raw[..<qIndex])
        let query = String(raw[qIndex...])
        let converted = mp3URLFromPath(path)
        return converted == path ? raw : converted + query
    }

    nonisolated private static func mp3URLFromPath(_ path: String) -> String {
        guard path.contains(".m3u8"),
              let regex = try? NSRegularExpression(pattern: "/[0-9a-f]+(/audios)?/([0-9a-f]+)/index\\.m3u8", options: [.caseInsensitive]) else {
            return path
        }
        let ns = path as NSString
        let range = NSRange(location: 0, length: ns.length)
        guard regex.firstMatch(in: path, options: [], range: range) != nil else { return path }
        return regex.stringByReplacingMatches(in: path, options: [], range: range, withTemplate: "$1/$2.mp3")
    }
}
