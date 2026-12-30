import AppKit
import Foundation
import Observation

/// Connection state of the realtime chat channel of the open stream.
enum StreamConnection: String, Equatable, Sendable {
    case offline
    case connecting
    case online
}

/// Errors surfaced to the live-stream UI.
enum StreamError: LocalizedError, Equatable {
    case invalidServer
    case network(String)
    case server(String)
    case notFound
    case forbidden
    case nickTaken
    case loginRequired
    case waitingForLive
    case waitingForAudio
    /// Chat protocol rejection (§2.1): `chat_too_long` / `rate_limited` /
    /// `chat_muted` / `chat_kicked` from the REST fallback, carrying the
    /// server's cooldown hint in milliseconds so the UI can honour it.
    case chatPolicy(code: String, message: String?, retryAfterMs: Double?)

    var errorDescription: String? {
        switch self {
        case .invalidServer:
            return "Сервер должен использовать https://… (http:// разрешён только для локальных адресов). Пример: https://soundlink.example.com"
        case .network(let text): return "Сервер недоступен: \(text)"
        case .server(let text): return text
        case .notFound: return "Трансляция не найдена или уже завершилась"
        case .forbidden: return "Недостаточно прав: трансляцией управляет только её автор"
        case .nickTaken: return "Этот ник уже занят — выберите другой"
        case .loginRequired: return "Сначала войдите в чат"
        case .waitingForLive: return "Эфир ещё не начался"
        case .waitingForAudio: return "Ждём звук от стримера…"
        case .chatPolicy(_, let message, _): return message ?? "Сообщение отклонено сервером"
        }
    }
}

/// Which modal is currently shown for streams.
enum StreamSheet: Identifiable, Equatable {
    case create
    case control(String)

    var id: String {
        switch self {
        case .create: return "stream-create"
        case .control(let id): return "stream-control-\(id)"
        }
    }
}

/// Owns everything about STREAM'S: created/followed live streams, the chat
/// socket, audio capture/upload, the listener projection onto AudioPlayer and
/// ephemeral per-stream login tokens.
@MainActor
@Observable
final class StreamsStore {
    // MARK: Observable state

    private(set) var saved: [SavedStream] = []
    /// Presented modal: creation or the broadcaster's control panel.
    var sheet: StreamSheet?
    /// Stream open in the content view (listener).
    private(set) var activeStreamID: String?
    /// Stream whose audio is currently playing.
    private(set) var listeningStreamID: String?
    /// Stream whose control panel is active (broadcaster).
    private(set) var controlStreamID: String?
    private(set) var info: StreamPublic?
    private(set) var chat: [StreamChatMessage] = []
    private(set) var connection: StreamConnection = .offline
    private(set) var listeners = 0
    private(set) var live = false
    /// Listener nickname claimed on this stream (nil until login).
    private(set) var loginNick: String?
    private(set) var userToken: String?
    var loginError: String?
    private(set) var isLoggingIn = false
    var lastError: String?
    var isBusy = false
    /// Server rejection shown under the chat input: an over-long draft, or the
    /// remaining cooldown after `rate_limited` / `chat_muted` (§2.2).
    private(set) var chatStatus: String?
    /// Non-nil while a `rate_limited` / `chat_muted` cooldown blocks sending.
    /// The send button is disabled until this deadline passes.
    private(set) var chatSendDisabledUntil: Date?
    /// Set on `chat_kicked` or a 1008 close. The chat socket is NOT
    /// auto-reconnected while this holds; only `reconnectChatFromKick()` clears
    /// it. Network drops keep reconnecting per the retry policy regardless.
    private(set) var isChatKicked = false
    /// True once live-audio recovery exhausted its retry budget; the stream
    /// view then offers a manual retry instead of another silent reconnect.
    private(set) var liveRecoveryFailed = false

    // Broadcaster state
    private(set) var isBroadcasting = false
    private(set) var isCapturing = false
    private(set) var isSwitchingSource = false
    private(set) var isMuted = false
    private(set) var isMonitoring = false
    private(set) var level: Double = 0
    private(set) var bitrateKbps = 0
    private(set) var sources: [AudioInputSource] = []
    var selectedSourceID: String?

    // MARK: Private

    @ObservationIgnored private var session: URLSession!
    @ObservationIgnored private var chatSocket: StreamSocket?
    @ObservationIgnored private var ingestSocket: StreamSocket?
    @ObservationIgnored private let capture = AudioCapture()
    @ObservationIgnored private var userTokens: [String: (token: String, nick: String)] = [:]
    @ObservationIgnored private var bytesSent = 0
    @ObservationIgnored private var bitrateTask: Task<Void, Never>?
    @ObservationIgnored private var chatReconnectTask: Task<Void, Never>?
    @ObservationIgnored private var ingestReconnectTask: Task<Void, Never>?
    @ObservationIgnored private var ingestKeepaliveTask: Task<Void, Never>?
    @ObservationIgnored private var recoveryTask: Task<Void, Never>?
    /// Drives the visible per-second countdown while a chat cooldown blocks the
    /// send button; cancelled when the deadline lands or the view detaches.
    @ObservationIgnored private var chatCooldownTask: Task<Void, Never>?
    /// Attempt + window bookkeeping for the bounded live-listener recovery, so
    /// `StreamRetryPolicy` stays a pure type.
    @ObservationIgnored private var liveRecoveryDeadline: Date?
    @ObservationIgnored private var liveRecoveryAttempts = 0
    @ObservationIgnored private var refreshTask: Task<Void, Never>?
    @ObservationIgnored private var subscribeTask: Task<Void, Never>?
    /// Called when the stream open in the content view disappears (ended or
    /// deleted elsewhere) so navigation can return to «Все треки».
    @ObservationIgnored var onActiveStreamClosed: ((String) -> Void)?
    @ObservationIgnored private weak var playerRef: AudioPlayer?

    private let streamsURL: URL
    private let saveQueue = DispatchQueue(label: "soundlink.streams.persist")

    init() {
        streamsURL = AppPaths.supportDirectory.appendingPathComponent("streams.json")
        let cfg = URLSessionConfiguration.default
        cfg.httpAdditionalHeaders = ["User-Agent": "SoundLink/macOS"]
        cfg.timeoutIntervalForRequest = 15
        cfg.timeoutIntervalForResource = 60
        session = URLSession(configuration: cfg)
        loadSaved()
        sources = AudioCapture.availableSources()
        selectedSourceID = sources.first?.id
        startRefreshLoop()
        // Quitting the app is a stream termination too: ask the server to drop
        // the room immediately instead of waiting for the ingest cleanup timer.
        NotificationCenter.default.addObserver(
            forName: NSApplication.willTerminateNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.stopHostBroadcastForTermination()
            }
        }
    }

    // MARK: - Derived state

    var activeStream: SavedStream? {
        guard let id = activeStreamID else { return nil }
        return saved.first { $0.id == id }
    }

    var controlStream: SavedStream? {
        guard let id = controlStreamID else { return nil }
        return saved.first { $0.id == id }
    }

    var currentStream: SavedStream? {
        guard let id = activeStreamID ?? controlStreamID else { return nil }
        return saved.first { $0.id == id }
    }

    var isListening: Bool { listeningStreamID != nil }

    var shareURL: String {
        currentStream?.shareURL ?? ""
    }

    var needsLogin: Bool {
        guard activeStreamID != nil else { return false }
        return userToken == nil
    }

    var canChat: Bool {
        (activeStreamID == nil && controlStreamID != nil) || userToken != nil
    }

    /// True while a server cooldown blocks the send button.
    var isChatCoolingDown: Bool {
        guard let until = chatSendDisabledUntil else { return false }
        return until.timeIntervalSinceNow > 0
    }

    /// Everything the chat input checks before enabling send (§2.2).
    var canSendChat: Bool {
        !isChatKicked && !isChatCoolingDown
    }

    // MARK: - Chat policy (pure, see StreamRetryPolicy tests)

    /// Hard limit from the server contract (`SL_CHAT_MAX_RUNES`).
    nonisolated static let chatMaxChars = 1000
    /// Chat login nickname cap — matches the server's `MaxNickRunes`. Longer
    /// input is clipped while typing so a rejected login is impossible here.
    nonisolated static let nickMaxChars = 15

    nonisolated static func clampedNick(_ text: String) -> String {
        guard text.unicodeScalars.count > nickMaxChars else { return text }
        return String(String.UnicodeScalarView(text.unicodeScalars.prefix(nickMaxChars)))
    }

    /// The client-side cooldown is the server hint + half a second so the send
    /// cannot race the token bucket across clock skew.
    nonisolated static let chatCooldownMargin: TimeInterval = 0.5
    /// Error codes the chat UX handles specially (§2.2), identical for the WS
    /// messages and the REST fallback.
    nonisolated static let chatPolicyCodes: Set<String> = ["chat_too_long", "rate_limited", "chat_muted", "chat_kicked"]

    /// Clips a draft to the server's rune limit (§2.1 rejects longer, silent
    /// truncation is gone). Counts unicode scalars like the server's Go runes.
    nonisolated static func clampedChatDraft(_ text: String) -> String {
        guard text.unicodeScalars.count > chatMaxChars else { return text }
        return String(String.UnicodeScalarView(text.unicodeScalars.prefix(chatMaxChars)))
    }

    /// Cooldown deadline for a server `retryAfter` hint. When the error carries
    /// `serverTime` (unix ms) the deadline derives from the server wall clock so
    /// a skewed local clock cannot shorten it; otherwise local now + wait.
    nonisolated static func chatCooldownDeadline(
        retryAfterMs: Double?,
        serverTimeMs: Double?,
        now: Date = Date(),
        margin: TimeInterval = chatCooldownMargin
    ) -> Date {
        let wait = max(retryAfterMs ?? 0, 0) / 1000 + margin
        if let serverTimeMs { return Date(timeIntervalSince1970: serverTimeMs / 1000 + wait) }
        return now.addingTimeInterval(wait)
    }

    /// True when the listener's own messages were sent under `nick`.
    func isOwn(_ message: StreamChatMessage) -> Bool {
        if message.host { return activeStreamID == nil && controlStreamID != nil }
        return message.nick == loginNick
    }

    // MARK: - Persistence

    private func loadSaved() {
        guard let data = try? Data(contentsOf: streamsURL),
              let list = try? StreamJSON.decoder.decode([SavedStream].self, from: data) else { return }
        saved = list
    }

    private func persist() {
        let list = saved
        let encoder = StreamJSON.encoder
        saveQueue.async { [streamsURL] in
            guard let data = try? encoder.encode(list) else { return }
            try? data.write(to: streamsURL, options: .atomic)
            try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: streamsURL.path)
        }
    }

    private func upsert(_ stream: SavedStream) {
        if let index = saved.firstIndex(where: { $0.id == stream.id }) {
            var merged = stream
            if merged.hostToken == nil { merged.hostToken = saved[index].hostToken }
            saved[index] = merged
        } else {
            saved.append(stream)
        }
        persist()
    }

    private func removeSaved(_ id: String) {
        saved.removeAll { $0.id == id }
        persist()
    }

    // MARK: - AudioPlayer bridge

    /// Attaches the listener playback bridge. Called once at startup.
    func attach(player: AudioPlayer) {
        playerRef = player
        player.liveStreamURLProvider = { [weak self] in
            guard let self else { throw StreamError.notFound }
            return try await self.ticketURL()
        }
        player.liveStreamRecoveryHandler = { [weak self] in
            self?.recoverLiveAudio()
        }
        // Chain with the rooms hook so playing a library track detaches both.
        let previous = player.onLocalUserPlay
        player.onLocalUserPlay = { [weak self] in
            previous?()
            self?.localPlaybackStarted()
        }
    }

    private func ticketURL() async throws -> URL {
        guard let id = listeningStreamID, let savedStream = saved.first(where: { $0.id == id }) else {
            throw StreamError.notFound
        }
        let token = userTokens[id]?.token ?? savedStream.guestToken
        let resp = try await requestJSON(
            "GET",
            path: "/api/v1/streams/\(id)/ticket",
            serverBase: savedStream.base,
            token: token
        )
        if let flag = resp["live"] as? Bool { live = flag }
        guard live else { throw StreamError.waitingForLive }
        if let audio = resp["audio"] as? Bool, !audio {
            throw StreamError.waitingForAudio
        }
        guard let path = resp["url"] as? String, let url = URL(string: savedStream.base + path) else {
            throw StreamError.server("Сервер вернул неожиданный ответ")
        }
        // The server answered with a ticket: the outage is over, so a future
        // hiccup gets the full retry budget again.
        resetLiveRecoveryBudget()
        return url
    }

    /// Restarts live playback after a transient network/AVPlayer failure.
    /// Bounded like the room reconnect policy (6 attempts / 120 s, exponential
    /// 1.5→30 s with jitter) instead of the old flat 1.8 s loop that hammered
    /// an unreachable server for the rest of the session. On exhaustion the
    /// user gets an actionable message plus `retryLiveAudio()`.
    private func recoverLiveAudio() {
        guard listeningStreamID != nil, live, !liveRecoveryFailed else { return }
        recoveryTask?.cancel()
        recoveryTask = nil
        if liveRecoveryDeadline == nil {
            liveRecoveryDeadline = Date().addingTimeInterval(StreamRetryPolicy.window)
        }
        let elapsed = StreamRetryPolicy.window - (liveRecoveryDeadline?.timeIntervalSinceNow ?? 0)
        guard StreamRetryPolicy.allowsNextAttempt(after: liveRecoveryAttempts, elapsed: elapsed) else {
            giveUpLiveRecovery()
            return
        }
        liveRecoveryAttempts += 1
        let delay = StreamRetryPolicy.interval(attempt: liveRecoveryAttempts)
        recoveryTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            guard !Task.isCancelled, let self, let id = self.listeningStreamID else { return }
            guard self.live, self.saved.contains(where: { $0.id == id }) else { return }
            self.startListening(force: true)
        }
    }

    private func giveUpLiveRecovery() {
        recoveryTask?.cancel()
        recoveryTask = nil
        liveRecoveryDeadline = nil
        liveRecoveryFailed = true
        lastError = "Не удалось вернуть звук трансляции (\(StreamRetryPolicy.maxAttempts) попыток за \(Int(StreamRetryPolicy.window)) с). Нажмите «Подновить звук», когда эфир снова будет доступен"
    }

    /// Manual retry from the stream view: resets the recovery budget and rejoins
    /// the live edge immediately (same role as the room's «Переподключиться»).
    func retryLiveAudio() {
        liveRecoveryAttempts = 0
        liveRecoveryDeadline = nil
        liveRecoveryFailed = false
        guard live, listeningStreamID != nil else { return }
        startListening(force: true)
    }

    /// Called when a ticket fetch landed: the server answers again, so the next
    /// hiccup starts from a fresh budget.
    private func resetLiveRecoveryBudget() {
        liveRecoveryAttempts = 0
        liveRecoveryDeadline = nil
        liveRecoveryFailed = false
    }

    private func localPlaybackStarted() {
        // Entering live mode also detaches a room; that is not local playback.
        guard playerRef?.isLiveStream != true else { return }
        guard listeningStreamID != nil || activeStreamID != nil else { return }
        listeningStreamID = nil
        activeStreamID = nil
        closeChat()
    }

    // MARK: - Opening streams

    /// Sidebar click / join result: hosts get the control panel, listeners the
    /// audio + chat view.
    func open(_ savedStream: SavedStream) {
        if savedStream.isHost {
            openControl(savedStream)
        } else {
            Task { [weak self] in
                guard let self else { return }
                do {
                    try await self.activateListener(savedStream)
                } catch {
                    self.lastError = error.localizedDescription
                }
            }
        }
    }

    /// Joins by invite link (`https://host/s/<id>#<token>`).
    func join(link: StreamLink, hostToken: String? = nil) async throws -> SavedStream {
        guard let guest = link.guestToken, !guest.isEmpty else { throw StreamError.notFound }
        isBusy = true
        defer { isBusy = false }
        let resp = try await requestJSON(
            "GET",
            path: "/api/v1/streams/\(link.streamID)",
            serverBase: link.serverURL,
            token: guest,
            timeout: 10
        )
        guard let obj = resp["stream"] as? [String: Any], let stream = StreamJSON.decodeStream(obj) else {
            throw StreamError.server("Неожиданный ответ сервера")
        }
        let role = (resp["role"] as? String) ?? "guest"
        var savedStream = SavedStream(
            id: stream.id,
            name: stream.name,
            serverURL: link.serverURL,
            shareURL: link.shareURL,
            hostToken: role == "host" ? (hostToken ?? guest) : nil,
            addedAt: Date(),
            lastJoinedAt: Date()
        )
        if let existing = saved.first(where: { $0.id == stream.id }) {
            if savedStream.hostToken == nil { savedStream.hostToken = existing.hostToken }
            savedStream.name = existing.hostToken != nil ? existing.name : stream.name
        }
        upsert(savedStream)
        if savedStream.isHost {
            openControl(savedStream)
        } else {
            try await activateListener(savedStream, stream: stream, role: role, nick: resp["nick"] as? String)
        }
        return savedStream
    }

    private func activateListener(
        _ savedStream: SavedStream,
        stream: StreamPublic? = nil,
        role: String = "guest",
        nick: String? = nil
    ) async throws {
        if let stream {
            info = stream
        } else {
            let resp = try await requestJSON(
                "GET",
                path: "/api/v1/streams/\(savedStream.id)",
                serverBase: savedStream.base,
                token: userTokens[savedStream.id]?.token ?? savedStream.guestToken
            )
            guard let obj = resp["stream"] as? [String: Any], let fetched = StreamJSON.decodeStream(obj) else {
                throw StreamError.server("Неожиданный ответ сервера")
            }
            info = fetched
        }
        activeStreamID = savedStream.id
        listeningStreamID = savedStream.id
        live = info?.live ?? false
        listeners = info?.listeners ?? 0
        loginError = nil
        if let cached = userTokens[savedStream.id] {
            userToken = cached.token
            loginNick = cached.nick
        } else {
            userToken = nil
            loginNick = role == "user" ? nick : nil
        }
        chat = []
        resetLiveRecoveryBudget()
        let streamID = savedStream.id
        let token = userToken ?? savedStream.guestToken
        connectChat(streamID: streamID, base: savedStream.base, token: token)
        if live { startListening(force: true) }
    }

    private func startListening(force: Bool = false) {
        guard let id = listeningStreamID, let savedStream = saved.first(where: { $0.id == id }) else { return }
        guard live else { return }
        if !force {
            guard playerRef?.isLiveStream != true || playerRef?.currentTrack == nil else { return }
        }
        playerRef?.playLiveStream(
            title: info?.name ?? savedStream.name,
            artist: "Прямой эфир"
        )
    }

    /// Leaves the listener view: stops audio and the chat channel but keeps the
    /// stream in STREAM'S.
    func leaveActive() {
        guard listeningStreamID != nil || activeStreamID != nil else { return }
        listeningStreamID = nil
        activeStreamID = nil
        recoveryTask?.cancel()
        recoveryTask = nil
        resetLiveRecoveryBudget()
        playerRef?.exitLiveStreamMode()
        closeChat()
    }

    /// Forgets a followed (non-hosted) stream from the sidebar.
    func forget(_ savedStream: SavedStream) async -> String? {
        if savedStream.isHost {
            return await stopBroadcast(id: savedStream.id)
        }
        if activeStreamID == savedStream.id || listeningStreamID == savedStream.id {
            leaveActive()
        }
        removeSaved(savedStream.id)
        return nil
    }

    // MARK: - Broadcast control

    func presentCreate() {
        // A running broadcast owns the capture pipeline; "+" reopens its
        // control panel instead of silently abandoning the server room.
        if let stream = controlStream {
            openControl(stream)
            return
        }
        refreshSources()
        sheet = .create
    }

    /// Re-enumerates audio inputs and keeps the selection valid.
    func refreshSources() {
        sources = AudioCapture.availableSources()
        if selectedSourceID == nil || !sources.contains(where: { $0.id == selectedSourceID }) {
            selectedSourceID = sources.first?.id
        }
    }

    func minimizeControl() {
        sheet = nil
    }

    /// Creates the server-side stream and immediately starts the broadcast.
    func createStream(serverRaw: String, name: String, sourceID: String?) async throws -> SavedStream {
        guard let server = Self.normalizeServer(serverRaw) else { throw StreamError.invalidServer }
        if sources.isEmpty { sources = AudioCapture.availableSources() }
        guard !sources.isEmpty else { throw AudioCapture.CaptureError.noInput }
        // Stop listening to someone else's stream before capturing audio.
        leaveActive()

        isBusy = true
        defer { isBusy = false }
        let resp = try await requestJSON(
            "POST",
            path: "/api/v1/streams",
            serverBase: server,
            token: nil,
            body: ["name": name.trimmed.isEmpty ? "Трансляция" : name.trimmed],
            timeout: 15
        )
        guard
            let obj = resp["stream"] as? [String: Any],
            let stream = StreamJSON.decodeStream(obj),
            let hostToken = resp["hostToken"] as? String,
            let share = resp["shareURL"] as? String
        else {
            throw StreamError.server("Сервер вернул неожиданный ответ")
        }
        let savedStream = SavedStream(
            id: stream.id,
            name: stream.name,
            serverURL: server,
            shareURL: share,
            hostToken: hostToken,
            addedAt: Date(),
            lastJoinedAt: Date()
        )
        upsert(savedStream)
        info = stream

        do {
            try await startBroadcasting(savedStream, sourceID: sourceID ?? selectedSourceID)
        } catch {
            _ = try? await requestJSON(
                "DELETE",
                path: "/api/v1/streams/\(stream.id)",
                serverBase: server,
                token: hostToken,
                timeout: 10
            )
            removeSaved(stream.id)
            throw error
        }

        controlStreamID = stream.id
        activeStreamID = nil
        live = true
        connectChat(streamID: stream.id, base: server, token: hostToken)
        sheet = .control(stream.id)
        return savedStream
    }

    private func openControl(_ savedStream: SavedStream) {
        guard let token = savedStream.hostToken else { return }
        leaveActive()
        Task { [weak self] in
            guard let self else { return }
            do {
                let resp = try await self.requestJSON(
                    "GET",
                    path: "/api/v1/streams/\(savedStream.id)",
                    serverBase: savedStream.base,
                    token: token,
                    timeout: 10
                )
                guard let obj = resp["stream"] as? [String: Any], let stream = StreamJSON.decodeStream(obj) else {
                    throw StreamError.server("Неожиданный ответ сервера")
                }
                self.info = stream
                self.live = stream.live
                self.listeners = stream.listeners
                self.activeStreamID = nil
                self.controlStreamID = savedStream.id
                self.sheet = .control(savedStream.id)
                self.connectChat(streamID: savedStream.id, base: savedStream.base, token: token)
                if !self.isBroadcasting {
                    if self.sources.isEmpty { self.sources = AudioCapture.availableSources() }
                    if self.selectedSourceID == nil || !self.sources.contains(where: { $0.id == self.selectedSourceID }) {
                        self.selectedSourceID = self.sources.first?.id
                    }
                    do {
                        try await self.startBroadcasting(savedStream, sourceID: self.selectedSourceID)
                    } catch {
                        self.lastError = error.localizedDescription
                    }
                }
            } catch StreamError.notFound {
                self.removeSaved(savedStream.id)
                self.lastError = "Трансляция уже завершена"
            } catch {
                self.lastError = error.localizedDescription
            }
        }
    }

    private func startBroadcasting(_ savedStream: SavedStream, sourceID: String?) async throws {
        guard let hostToken = savedStream.hostToken else { throw StreamError.forbidden }
        let source = sourceID ?? selectedSourceID
        if source == nil { selectedSourceID = sources.first?.id }

        capture.onData = { [weak self] data in self?.sendAudio(data) }
        capture.onLevel = { [weak self] value in self?.level = Double(value) }
        capture.onError = { [weak self] text in self?.lastError = text }
        do {
            try await capture.start(sourceID: source ?? selectedSourceID)
            isCapturing = capture.isRunning
            capture.setMonitoring(isMonitoring)
        } catch {
            isCapturing = false
            isSwitchingSource = false
            throw error
        }

        isMuted = false
        bytesSent = 0
        bitrateKbps = 0
        connectIngest(streamID: savedStream.id, base: savedStream.base, token: hostToken)
        startBitrateTimer()
    }

    private func connectIngest(streamID: String, base: String, token: String) {
        ingestSocket?.finish()
        guard let url = Self.wsURL(base: base, path: "/api/v1/streams/\(streamID)/ingest") else {
            lastError = StreamError.invalidServer.errorDescription
            return
        }
        let socket = StreamSocket(url: url, token: token)
        ingestSocket = socket
        socket.onStateChange = { [weak self, weak socket] state in
            guard let self, let socket, self.ingestSocket === socket else { return }
            switch state {
            case .connected:
                self.isBroadcasting = true
                self.live = true
                self.ingestReconnectTask?.cancel()
                self.ingestReconnectTask = nil
                self.startIngestKeepalive(socket: socket)
            case .connecting:
                break
            case .disconnected(let reason):
                self.isBroadcasting = false
                self.ingestKeepaliveTask?.cancel()
                self.ingestKeepaliveTask = nil
                if let reason { self.lastError = reason }
                self.scheduleIngestReconnect(streamID: streamID, base: base, token: token)
            }
        }
        socket.start()
    }

    /// Text keepalives keep the ingest socket alive while the broadcaster is
    /// muted (no audio frames) and reset the server's read deadline.
    private func startIngestKeepalive(socket: StreamSocket) {
        ingestKeepaliveTask?.cancel()
        ingestKeepaliveTask = Task { [weak self, weak socket] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 20_000_000_000)
                guard !Task.isCancelled, let self, let socket, self.ingestSocket === socket else { return }
                socket.send(["type": "keepalive"])
            }
        }
    }

    /// Ingest keeps retrying for as long as the control panel is open (an
    /// ended broadcast cancels the task), but with the shared exponential
    /// growth capped at 30 s instead of the old flat ≤16 s cadence.
    private func scheduleIngestReconnect(streamID: String, base: String, token: String) {
        guard controlStreamID == streamID, ingestReconnectTask == nil else { return }
        ingestReconnectTask = Task { [weak self] in
            var attempt = 0
            while !Task.isCancelled {
                attempt += 1
                let delay = StreamRetryPolicy.interval(attempt: attempt)
                try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
                guard !Task.isCancelled, let self, self.controlStreamID == streamID else { return }
                if self.isBroadcasting { return }
                self.connectIngest(streamID: streamID, base: base, token: token)
                // Give the socket time to finish its handshake before retrying.
                try? await Task.sleep(nanoseconds: 5_000_000_000)
                if self.isBroadcasting { return }
            }
        }
    }

    private func sendAudio(_ data: Data) {
        guard isBroadcasting, !isMuted, ingestSocket != nil else { return }
        if ingestSocket?.send(data: data) == true {
            bytesSent += data.count
        }
    }

    private func startBitrateTimer() {
        bitrateTask?.cancel()
        bitrateTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 1_000_000_000)
                guard let self else { return }
                self.bitrateKbps = Int(Double(self.bytesSent) * 8 / 1000)
                self.bytesSent = 0
            }
        }
    }

    func toggleMute() {
        isMuted.toggle()
    }

    /// Local check: play the captured source through the Mac's output.
    func toggleMonitoring() {
        guard isCapturing else { return }
        isMonitoring.toggle()
        capture.setMonitoring(isMonitoring)
    }

    func changeSource(_ id: String) {
        if id == selectedSourceID, capture.isRunning { return }
        selectedSourceID = id
        guard controlStreamID != nil else { return }
        // Drop the server's buffered tail: a reconnect must not replay audio
        // captured from the previous device.
        ingestSocket?.send(["type": "reset"])
        isCapturing = false
        isSwitchingSource = true
        level = 0
        Task { [weak self] in
            guard let self else { return }
            do {
                try await self.capture.start(sourceID: id)
                self.isCapturing = self.capture.isRunning
                self.capture.setMonitoring(self.isMonitoring)
                self.isSwitchingSource = false
            } catch {
                self.isCapturing = false
                self.isSwitchingSource = false
                self.lastError = error.localizedDescription
            }
        }
    }

    /// Ends the broadcast and deletes the stream room (and all metadata) on the
    /// server.
    func stopBroadcast(id: String? = nil) async -> String? {
        guard let streamID = id ?? controlStreamID,
              let savedStream = saved.first(where: { $0.id == streamID }) else { return nil }
        let ownsBroadcast = controlStreamID == streamID
        if ownsBroadcast {
            capture.stop()
            capture.setMonitoring(false)
            isMonitoring = false
            isCapturing = false
            isSwitchingSource = false
            ingestSocket?.finish()
            ingestSocket = nil
            ingestReconnectTask?.cancel()
            ingestReconnectTask = nil
            ingestKeepaliveTask?.cancel()
            ingestKeepaliveTask = nil
            bitrateTask?.cancel()
            bitrateTask = nil
            isBroadcasting = false
            isMuted = false
            level = 0
            bitrateKbps = 0
            if activeStreamID == nil { closeChat() }
        }
        var failure: String?
        if let token = savedStream.hostToken {
            do {
                _ = try await requestJSON(
                    "DELETE",
                    path: "/api/v1/streams/\(streamID)",
                    serverBase: savedStream.base,
                    token: token,
                    timeout: 10
                )
            } catch StreamError.notFound {
                // Already gone (the server removes abandoned streams by itself).
            } catch {
                failure = error.localizedDescription
            }
        }
        removeSaved(streamID)
        if controlStreamID == streamID {
            controlStreamID = nil
            sheet = nil
        }
        if activeStreamID == streamID {
            activeStreamID = nil
            listeningStreamID = nil
            playerRef?.exitLiveStreamMode()
        }
        if activeStreamID == nil, controlStreamID == nil {
            closeChat()
            info = nil
            chat = []
            live = false
        }
        return failure
    }

    /// Best-effort DELETE on app quit so the room disappears at once. The
    /// request is fired asynchronously: blocking the main thread while the app
    /// is terminating only froze the UI, and the server drops an idle broadcast
    /// by itself ~15 s after the ingest socket goes away.
    private func stopHostBroadcastForTermination() {
        guard let id = controlStreamID,
              let savedStream = saved.first(where: { $0.id == id }),
              let token = savedStream.hostToken,
              let url = URL(string: savedStream.base + "/api/v1/streams/\(id)") else { return }
        capture.stop()
        capture.restoreOriginalInputIfNeeded()
        capture.setMonitoring(false)
        isMonitoring = false
        isCapturing = false
        isSwitchingSource = false
        ingestSocket?.finish()
        ingestSocket = nil
        ingestReconnectTask?.cancel()
        ingestKeepaliveTask?.cancel()
        bitrateTask?.cancel()
        chatSocket?.finish()
        isBroadcasting = false

        var request = URLRequest(url: url)
        request.httpMethod = "DELETE"
        request.timeoutInterval = 2
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        session.dataTask(with: request) { _, _, _ in }.resume()
        removeSaved(id)
    }

    // MARK: - Chat

    private func connectChat(streamID: String, base: String, token: String) {
        chatSocket?.finish()
        guard let url = Self.wsURL(base: base, path: "/api/v1/streams/\(streamID)/ws") else {
            connection = .offline
            return
        }
        let socket = StreamSocket(url: url, token: token)
        chatSocket = socket
        connection = .connecting
        // Re-establishing the channel (reopen, login, manual button) starts a
        // fresh chat session; server-side mutes still reject sends afterwards.
        isChatKicked = false
        socket.onMessage = { [weak self] message in
            Task { @MainActor in self?.handle(message) }
        }
        socket.onCloseCode = { [weak self, weak socket] code, reason in
            guard let self, let socket, self.chatSocket === socket else { return }
            // 1008 (`chat_spam`) is a protocol-level ban, not a network drop:
            // no auto-reconnect — the banner's manual button re-opens the chat.
            if code == .policyViolation {
                // The close reason is a machine code ("chat_spam"); the human
                // text came with the `chat_kicked` error, if that path landed.
                self.markChatKicked(reason: nil)
            }
        }
        socket.onStateChange = { [weak self, weak socket] state in
            guard let self, let socket, self.chatSocket === socket else { return }
            switch state {
            case .connected:
                self.connection = .online
                self.chatReconnectTask?.cancel()
                self.chatReconnectTask = nil
            case .connecting:
                self.connection = .connecting
            case .disconnected(let reason):
                self.connection = .offline
                if let reason, self.lastError == nil { self.lastError = reason }
                self.scheduleChatReconnect()
            }
        }
        socket.start()
    }

    /// Token the chat channel uses for the stream currently open (host context
    /// first, then the listener's user token, then the guest token).
    private func chatToken(for stream: SavedStream) -> String {
        let hostContext = activeStreamID == nil && controlStreamID != nil
        return hostContext
            ? (stream.hostToken ?? "")
            : (userTokens[stream.id]?.token ?? stream.guestToken)
    }

    private func closeChat() {
        chatSocket?.finish()
        chatSocket = nil
        chatReconnectTask?.cancel()
        chatReconnectTask = nil
        chatCooldownTask?.cancel()
        chatCooldownTask = nil
        connection = .offline
        chat = []
        loginError = nil
        isChatKicked = false
        chatStatus = nil
        chatSendDisabledUntil = nil
    }

    /// Schedules a network-drop reconnect. A protocol kick deliberately does
    /// NOT reconnect (§2.2): only the manual button does.
    private func scheduleChatReconnect() {
        guard !isChatKicked else { return }
        guard chatReconnectTask == nil, let stream = currentStream else { return }
        let token = chatToken(for: stream)
        guard !token.isEmpty else { return }
        chatReconnectTask = Task { [weak self] in
            var attempt = 0
            while !Task.isCancelled {
                attempt += 1
                // Bounded retries with exponential backoff capped at 60 s: an
                // unreachable server must not be polled for the whole session.
                guard attempt <= Self.maxChatReconnectAttempts else {
                    guard let self else { return }
                    self.chatReconnectTask = nil
                    if self.currentStream?.id == stream.id, self.connection != .online {
                        self.lastError = "Чат недоступен: сервер не отвечает"
                    }
                    return
                }
                let delay = min(pow(2.0, Double(min(attempt + 1, 6))), 60.0)
                try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
                guard !Task.isCancelled, let self else { return }
                guard self.currentStream?.id == stream.id else {
                    self.chatReconnectTask = nil
                    return
                }
                if self.connection == .online { return }
                self.connectChat(streamID: stream.id, base: stream.base, token: token)
            }
        }
    }

    /// `chat_kicked` / WS close 1008: freeze the chat channel, do not
    /// auto-reconnect (§2.2); audio and listening stay untouched.
    private func markChatKicked(reason: String?) {
        guard !isChatKicked else { return }
        isChatKicked = true
        chatReconnectTask?.cancel()
        chatReconnectTask = nil
        let socket = chatSocket
        chatSocket = nil  // the state callback below must not auto-reconnect
        socket?.finish()
        connection = .offline
        chatStatus = nil
        chatSendDisabledUntil = nil
        chatCooldownTask?.cancel()
        chatCooldownTask = nil
        lastError = reason ?? "Чат временно отключён за спам — нажмите «Переподключить чат», когда бан спадёт"
    }

    /// The banner's manual reconnect button: clears the kick mark and rejoins
    /// the chat immediately.
    func reconnectChatFromKick() {
        guard let stream = currentStream else { return }
        isChatKicked = false
        chatStatus = nil
        chatSendDisabledUntil = nil
        chatCooldownTask?.cancel()
        chatCooldownTask = nil
        let token = chatToken(for: stream)
        guard !token.isEmpty else {
            loginError = StreamError.loginRequired.errorDescription
            return
        }
        connectChat(streamID: stream.id, base: stream.base, token: token)
    }

    /// Handles a chat policy error from either transport (WS message or REST
    /// fallback) so both paths honour the same UX contract (§2.2).
    private func applyChatPolicyError(code: String, text: String?, retryAfterMs: Double?, serverTimeMs: Double?) {
        switch code {
        case "chat_too_long":
            chatStatus = text ?? "Сообщение слишком длинное (максимум \(Self.chatMaxChars) символов)"
        case "rate_limited", "chat_muted":
            chatSendDisabledUntil = Self.chatCooldownDeadline(retryAfterMs: retryAfterMs, serverTimeMs: serverTimeMs)
            chatCooldownKind = code == "rate_limited" ? .rateLimited : .muted
            refreshChatCooldownText()
            startChatCooldownTicker()
        case "chat_kicked":
            markChatKicked(reason: text ?? "Вас временно отключили от чата за спам")
        default:
            if let text, !text.isEmpty { lastError = text }
        }
    }

    @ObservationIgnored private var chatCooldownKind: ChatCooldownKind?
    private enum ChatCooldownKind { case rateLimited, muted }

    /// Recomputes the under-input text from the remaining cooldown (the
    /// countdown banner for `chat_muted`, «попробуйте через N c» for
    /// `rate_limited`).
    private func refreshChatCooldownText() {
        guard let until = chatSendDisabledUntil else { return }
        // Subtract the local margin so the number matches the server hint.
        let seconds = max(Int(ceil(until.timeIntervalSinceNow - Self.chatCooldownMargin)), 0)
        switch chatCooldownKind ?? .rateLimited {
        case .rateLimited:
            chatStatus = "Слишком часто — попробуйте через \(seconds) c"
        case .muted:
            chatStatus = "Вы не можете писать в чат ещё \(seconds) c"
        }
    }

    /// Ticks the countdown once a second and releases the send lock when the
    /// deadline lands, so the UI needs no timers of its own.
    private func startChatCooldownTicker() {
        chatCooldownTask?.cancel()
        chatCooldownTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 1_000_000_000)
                guard !Task.isCancelled, let self else { return }
                guard self.chatSendDisabledUntil != nil else { return }
                if self.chatSendDisabledUntil?.timeIntervalSinceNow ?? 0 <= 0 {
                    self.chatSendDisabledUntil = nil
                    self.chatCooldownKind = nil
                    self.chatStatus = nil
                    return
                }
                self.refreshChatCooldownText()
            }
        }
    }

    /// Input-field clamp used by the chat views on every keystroke: prevents
    /// over-long sends (§2.2 hard limit 1000) and explains the cut under the
    /// field instead of silently dropping characters. The hint is replaced by
    /// the next policy error and cleared on a successful send.
    func clampChatDraft(_ text: String) -> String {
        let clamped = Self.clampedChatDraft(text)
        if clamped != text {
            chatStatus = "Длина сообщения ограничена \(Self.chatMaxChars) символами"
        }
        return clamped
    }

    func login(nick: String) async {
        guard let id = activeStreamID, let savedStream = saved.first(where: { $0.id == id }) else { return }
        let cleaned = Self.clampedNick(nick).trimmed
        guard !cleaned.isEmpty else {
            loginError = "Введите ник"
            return
        }
        isLoggingIn = true
        loginError = nil
        defer { isLoggingIn = false }
        do {
            let resp = try await requestJSON(
                "POST",
                path: "/api/v1/streams/\(id)/login",
                serverBase: savedStream.base,
                token: savedStream.guestToken,
                body: ["nick": cleaned]
            )
            guard let token = resp["token"] as? String, let claimed = resp["nick"] as? String else {
                throw StreamError.server("Неожиданный ответ сервера")
            }
            userTokens[id] = (token, claimed)
            userToken = token
            loginNick = claimed
            connectChat(streamID: id, base: savedStream.base, token: token)
        } catch let error as StreamError {
            if error == .nickTaken {
                loginError = "Этот ник уже занят — выберите другой"
            } else {
                loginError = error.localizedDescription
            }
        } catch {
            loginError = error.localizedDescription
        }
    }

    func sendChat(_ text: String) {
        // Belt and braces: the view clamps the field, the store enforces the
        // 1000-rune limit so an over-long paste can never hit the server (§2.2).
        let value = Self.clampedChatDraft(text.trimmed)
        guard !value.isEmpty, let stream = currentStream else { return }
        if isChatKicked {
            chatStatus = "Чат отключён за спам — используйте «Переподключить чат»"
            return
        }
        if isChatCoolingDown {
            // Keep the countdown where it is; the button is disabled anyway.
            refreshChatCooldownText()
            return
        }
        let token: String?
        if activeStreamID == nil, controlStreamID != nil {
            token = stream.hostToken
        } else {
            token = userToken
        }
        guard let token, !token.isEmpty else {
            loginError = StreamError.loginRequired.errorDescription
            return
        }
        if connection == .online, let chatSocket {
            chatSocket.send(["type": "chat", "text": value])
            return
        }
        Task { [weak self] in
            guard let self else { return }
            do {
                let resp = try await self.requestJSON(
                    "POST",
                    path: "/api/v1/streams/\(stream.id)/chat",
                    serverBase: stream.base,
                    token: token,
                    body: ["text": value]
                )
                if let obj = resp["message"] as? [String: Any],
                   let data = try? JSONSerialization.data(withJSONObject: obj),
                   let message = try? StreamJSON.decoder.decode(StreamChatMessage.self, from: data) {
                    self.appendChat(message)
                }
                self.chatStatus = nil
            } catch StreamError.chatPolicy(let code, let reason, let retryAfterMs) {
                // REST fallback reports the same policy as the socket (§2.1),
                // with `Retry-After` mapped into retryAfterMs by validate().
                self.applyChatPolicyError(code: code, text: reason, retryAfterMs: retryAfterMs, serverTimeMs: nil)
            } catch {
                self.lastError = error.localizedDescription
            }
        }
    }

    private func appendChat(_ message: StreamChatMessage) {
        guard !chat.contains(where: { $0.id == message.id }) else { return }
        // The server echoed our own message: whatever policy error was showing
        // under the input is behind us now.
        if isOwn(message) { chatStatus = nil }
        chat.append(message)
        if chat.count > 400 { chat.removeFirst(chat.count - 400) }
    }

    /// The broadcaster can remove any message from the stream chat.
    func deleteChatMessage(_ id: String) {
        guard let stream = currentStream, let token = stream.hostToken else { return }
        Task { [weak self] in
            guard let self else { return }
            do {
                _ = try await self.requestJSON(
                    "DELETE",
                    path: "/api/v1/streams/\(stream.id)/chat/\(id)",
                    serverBase: stream.base,
                    token: token
                )
                self.chat.removeAll { $0.id == id }
            } catch {
                self.lastError = error.localizedDescription
            }
        }
    }

    // MARK: - Realtime handling

    private func handle(_ message: StreamSocketMessage) {
        switch message.kind {
        case .welcome:
            if let stream = message.stream {
                info = stream
                live = stream.live
                listeners = stream.listeners
            }
            if let history = message.chat { chat = history }
            if let n = message.listeners { listeners = n }
            if let nick = message.nick, !nick.isEmpty, let id = activeStreamID ?? controlStreamID,
               userTokens[id] == nil, activeStreamID != nil, message.role == "user" {
                loginNick = nick
            }
            connection = .online
            if live, listeningStreamID != nil { startListening() }
        case .chat:
            if let chatMessage = message.chatMessage { appendChat(chatMessage) }
        case .chat_deleted:
            if let id = message.deletedID {
                chat.removeAll { $0.id == id }
            }
        case .presence:
            if let n = message.listeners { listeners = n }
        case .status:
            if let flag = message.live {
                live = flag
                if flag, listeningStreamID != nil {
                    // A new live phase starts a fresh recovery budget.
                    resetLiveRecoveryBudget()
                    startListening(force: true)
                }
            }
            if let n = message.listeners { listeners = n }
        case .ended:
            handleEnded(message.message)
        case .error:
            if let code = message.errorCode, Self.chatPolicyCodes.contains(code) {
                applyChatPolicyError(
                    code: code,
                    text: message.message,
                    retryAfterMs: message.retryAfterMs,
                    serverTimeMs: message.serverTimeMs
                )
                return
            }
            if message.errorCode == "login_required" {
                loginError = StreamError.loginRequired.errorDescription
            } else if let text = message.message, !text.isEmpty {
                lastError = text
            }
        case .pong:
            break
        }
    }

    private func handleEnded(_ reason: String?) {
        guard let id = activeStreamID ?? controlStreamID else { return }
        if controlStreamID == id {
            capture.stop()
            capture.setMonitoring(false)
            isMonitoring = false
            isCapturing = false
            isSwitchingSource = false
            ingestSocket?.finish()
            ingestSocket = nil
            ingestReconnectTask?.cancel()
            ingestReconnectTask = nil
            ingestKeepaliveTask?.cancel()
            ingestKeepaliveTask = nil
            bitrateTask?.cancel()
            bitrateTask = nil
            isBroadcasting = false
            controlStreamID = nil
            sheet = nil
        }
        if listeningStreamID == id {
            listeningStreamID = nil
            recoveryTask?.cancel()
            recoveryTask = nil
            resetLiveRecoveryBudget()
            playerRef?.exitLiveStreamMode()
        }
        if activeStreamID == id {
            activeStreamID = nil
            onActiveStreamClosed?(id)
        }
        closeChat()
        info = nil
        live = false
        removeSaved(id)
        lastError = reason ?? "Трансляция завершена"
    }

    // MARK: - Background refresh (remove streams that ended elsewhere)

    /// Consecutive failed refresh cycles before the background poller stops.
    private static let maxRefreshFailures = 6
    /// Chat reconnect attempts before the client gives up until the stream is
    /// reopened.
    private static let maxChatReconnectAttempts = 8

    private func startRefreshLoop() {
        refreshTask?.cancel()
        refreshTask = Task { [weak self] in
            var failures = 0
            while !Task.isCancelled {
                // 30 s idle cadence, backing off to 60 s while the server is
                // unreachable; after enough consecutive failures the loop stops
                // instead of polling an offline server forever.
                let delay = min(30.0 * pow(2.0, Double(failures)), 60.0)
                try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
                guard !Task.isCancelled, let self else { return }
                guard !self.saved.isEmpty else {
                    failures = 0
                    continue
                }
                let ok = await self.refreshSaved()
                if ok {
                    failures = 0
                } else {
                    failures += 1
                    if failures >= Self.maxRefreshFailures { return }
                }
            }
        }
    }

    /// Returns false when every request in the pass failed (the server looks
    /// unreachable), true otherwise.
    private func refreshSaved() async -> Bool {
        var attempted = false
        var reachedServer = false
        for stream in saved where controlStreamID != stream.id {
            let token = stream.hostToken ?? userTokens[stream.id]?.token ?? stream.guestToken
            guard !token.isEmpty else { continue }
            attempted = true
            do {
                let resp = try await requestJSON(
                    "GET",
                    path: "/api/v1/streams/\(stream.id)",
                    serverBase: stream.base,
                    token: token,
                    timeout: 8
                )
                reachedServer = true
                if let obj = resp["stream"] as? [String: Any], let fetched = StreamJSON.decodeStream(obj) {
                    if activeStreamID == stream.id {
                        info = fetched
                        live = fetched.live
                        listeners = fetched.listeners
                        if fetched.live, listeningStreamID != nil { startListening() }
                    }
                }
            } catch StreamError.notFound {
                reachedServer = true
                if listeningStreamID == stream.id {
                    listeningStreamID = nil
                    playerRef?.exitLiveStreamMode()
                }
                if activeStreamID == stream.id {
                    activeStreamID = nil
                    closeChat()
                    lastError = "Трансляция завершена"
                    onActiveStreamClosed?(stream.id)
                }
                removeSaved(stream.id)
            } catch {
                // Network hiccup: keep the stream in the list.
            }
            // Do not burst the server with requests.
            try? await Task.sleep(nanoseconds: 300_000_000)
        }
        return !attempted || reachedServer
    }

    // MARK: - Links / helpers

    func copyInvite() {
        let share = currentStream?.shareURL ?? ""
        guard !share.isEmpty else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(share, forType: .string)
    }

    static func normalizeServer(_ raw: String) -> String? {
        ServerAddress.normalizeServer(raw)
    }

    /// Checks that the typed address is a SoundLink server (same behaviour as
    /// the room creation dialog).
    func probeServer(_ raw: String) async throws -> [String: Any] {
        guard let base = Self.normalizeServer(raw) else { throw StreamError.invalidServer }
        let resp = try await requestJSON("GET", path: "/api/v1/info", serverBase: base, token: nil, timeout: 8)
        guard (resp["product"] as? String) == "soundlink-server" else {
            throw StreamError.server("По этому адресу не сервер SoundLink")
        }
        return resp
    }

    private static func wsURL(base: String, path: String) -> URL? {
        guard var comps = URLComponents(string: base + path) else { return nil }
        if comps.scheme?.lowercased() == "https" { comps.scheme = "wss" }
        if comps.scheme?.lowercased() == "http" { comps.scheme = "ws" }
        comps.queryItems = nil
        return comps.url
    }

    // MARK: - REST plumbing

    @discardableResult
    func requestJSON(
        _ method: String,
        path: String,
        serverBase: String? = nil,
        token: String?,
        body: [String: Any]? = nil,
        timeout: TimeInterval? = nil
    ) async throws -> [String: Any] {
        let base = serverBase ?? currentStream?.base ?? ""
        guard let url = URL(string: base + path) else { throw StreamError.invalidServer }
        var request = URLRequest(url: url)
        request.httpMethod = method
        if let timeout { request.timeoutInterval = timeout }
        if let token, !token.isEmpty {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONSerialization.data(withJSONObject: body)
        }
        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await session.data(for: request)
        } catch let error as URLError where error.code == .timedOut {
            throw StreamError.network("сервер не ответил вовремя")
        } catch is CancellationError {
            throw CancellationError()
        }
        try Self.validate(data, response)
        if data.isEmpty { return [:] }
        return (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
    }

    /// Shared with the tests: REST error mapping for the chat policy (§2.1)
    /// must mirror the WS error messages.
    static func validate(_ data: Data, _ response: URLResponse) throws {
        guard let http = response as? HTTPURLResponse else {
            throw StreamError.network("нет ответа HTTP")
        }
        switch http.statusCode {
        case 200..<300: return
        case 404: throw StreamError.notFound
        default:
            let obj = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? nil
            let code = obj?["error"] as? String
            let message = obj?["message"] as? String
            // Chat policy rejections keep their code + cooldown so the UI can
            // honour §2.2 identically to the WS path; REST reports the wait in
            // the `Retry-After` header (seconds) or a `retryAfter` field (ms).
            if let code, StreamsStore.chatPolicyCodes.contains(code) {
                var retryAfterMs = (obj?["retryAfter"] as? Double) ?? (obj?["retryAfter"] as? Int).map(Double.init)
                if retryAfterMs == nil, let header = http.value(forHTTPHeaderField: "Retry-After"),
                   let seconds = Double(header) {
                    retryAfterMs = seconds * 1000
                }
                throw StreamError.chatPolicy(code: code, message: message, retryAfterMs: retryAfterMs)
            }
            if http.statusCode == 409 || code == "nick_taken" {
                throw StreamError.nickTaken
            }
            if code == "login_required" {
                throw StreamError.loginRequired
            }
            if http.statusCode == 403 {
                throw StreamError.forbidden
            }
            if http.statusCode == 429 {
                throw StreamError.server("Слишком много запросов — попробуйте позже")
            }
            throw StreamError.server(message ?? "Ошибка сервера (HTTP \(http.statusCode))")
        }
    }
}
