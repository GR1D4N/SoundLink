import AVFoundation
import AppKit
import Foundation
import MediaPlayer
import Observation

@MainActor
@Observable
final class AudioPlayer {
    // MARK: Observable state

    private(set) var currentTrack: Track?
    private(set) var isPlaying: Bool = false
    private(set) var isLoading: Bool = false
    /// True while the current item is starved (`playbackStalled` /
    /// `isPlaybackBufferEmpty`). Room sync must not fire corrective seeks
    /// during a stall — they race the player's own recovery — and the load
    /// spinner is held for the duration as the buffering hint.
    private(set) var isStalling: Bool = false
    var currentTime: Double = 0
    private(set) var duration: Double = 0
    /// Single repeat mode: loop the current track.
    var isRepeatEnabled: Bool = false
    var errorMessage: String?

    var volume: Double {
        didSet {
            let v = Float(volume)
            if player.volume != v { player.volume = v }
            if oldValue != volume {
                UserDefaults.standard.set(volume, forKey: "volume")
                if volume > 0.001 { lastNonZeroVolume = volume }
            }
        }
    }

    private(set) var queue: [Track] = []
    private(set) var queueIndex: Int = 0

    // MARK: Private

    @ObservationIgnored private let player = AVPlayer()
    @ObservationIgnored private var timeObserver: Any?
    @ObservationIgnored private var observers: [Any] = []
    @ObservationIgnored private var statusObservation: NSKeyValueObservation?
    @ObservationIgnored private var loadTask: Task<Void, Never>?
    @ObservationIgnored private var artworkTask: Task<Void, Never>?
    @ObservationIgnored private var urlCache: [UUID: (url: URL, expiry: Date)] = [:]
    @ObservationIgnored private var lastURLCacheSweep = Date.distantPast
    @ObservationIgnored private var remoteTokens: [Any] = []
    @ObservationIgnored private var currentArtwork: NSImage?
    @ObservationIgnored private var didSetupRemote = false
    @ObservationIgnored private var lastNonZeroVolume: Double = 0.8
    /// Set once the current item has finished so end-of-stream ticks/notifications are handled once.
    @ObservationIgnored private var didFinishCurrent = false
    /// Called when the user starts playback from the *local library* while a
    /// room owns the player, so the room layer can detach itself.
    @ObservationIgnored var onLocalUserPlay: (() -> Void)?
    /// Called when a local track cannot be found on disk so the library can drop the broken link.
    @ObservationIgnored var onBrokenLocalTrack: ((Track) -> Void)?
    /// Track whose stream URL is being refreshed by re-resolving it (YouTube/VK expired URLs).
    @ObservationIgnored private var streamRetryTrackID: UUID?
    @ObservationIgnored private var streamRetryAttempts: Int = 0
    /// Room-stream retries: each wait gives the server time to discard the
    /// cached CDN URL and run a fresh extraction before the item reloads.
    @ObservationIgnored private var roomRetryTask: Task<Void, Never>?
    @ObservationIgnored private static let roomRetryDelays: [Double] = [0.5, 1.0, 2.0, 3.0]
    /// A fresh (re-extracted) resolution is attempted at most once per track.
    @ObservationIgnored private var roomFreshAttempted = false
    /// Playback position to restore once a freshly resolved stream becomes ready.
    @ObservationIgnored private var resumeAfterReload: Double?
    /// Item-scoped stall notification token; replaced on every `observeItem`.
    @ObservationIgnored private var stallTokens: [Any] = []
    /// KVO on the two buffer flags (`PlaybackStalled` has no Swift property,
    /// hence the notification above alongside these observations).
    @ObservationIgnored private var bufferEmptyObservation: NSKeyValueObservation?
    @ObservationIgnored private var likelyKeepUpObservation: NSKeyValueObservation?
    /// True while `isLoading` is being held up purely by a stall, so the flag
    /// release does not clobber a load that is genuinely in flight.
    @ObservationIgnored private var stallHoldsLoadingFlag = false

    // MARK: Playback mode
    //
    // Exactly one mode is active at a time. Room and live modes own transport
    // controls; the library mode is the plain local player.

    enum PlaybackMode: Equatable {
        case library
        case room
        case live
    }

    private(set) var mode: PlaybackMode = .library
    var isRoomMode: Bool { mode == .room }
    var isLiveStream: Bool { mode == .live }

    // MARK: Room mode
    //
    // While attached to a SoundLink server room, the *server* transport is the
    // authority: user controls are forwarded as room commands instead of
    // mutating local playback, and the internal `*FromRoom`/sync methods apply
    // server state without re-entering the command path.

    enum RoomCommand {
        case toggle, pause, resume, next, previous, seek(Double), toggleRepeat
    }

    /// Set while a room is active: user-initiated controls route here.
    @ObservationIgnored var roomCommandHandler: ((RoomCommand) -> Void)?
    /// Resolves the server-proxied (ticketed) URL for room tracks; returns nil
    /// for tracks the room layer does not own.
    @ObservationIgnored var roomStreamResolver: ((Track) async throws -> URL?)?
    /// How the room layer should reload a failed item. The server returns
    /// classified statuses: 403 = ticket, 503 = upstream not ready, 502 =
    /// source needs a fresh resolution.
    enum RoomStreamReload: Equatable {
        case sameURL
        case newTicket
        case fresh
    }
    @ObservationIgnored var roomStreamRetry: ((UUID, RoomStreamReload) -> Bool)?

    /// Status → reload strategy mapping shared with the tests. The server
    /// contract is defined in internal/server/stream.go: 403 is reserved for
    /// the ticket, 503 means upstream_not_ready, 502 means source_unavailable.
    static func roomReloadAction(forHTTPStatus status: Int?) -> RoomStreamReload? {
        guard let status else { return nil }
        switch status {
        case 403: return .newTicket
        case 503: return .sameURL
        case 502: return .fresh
        case 408, 429: return .sameURL
        case 500...599: return .sameURL
        default: return nil
        }
    }

    // MARK: Live stream mode
    //
    // While listening to a live stream the local AVPlayer consumes the server's
    // relayed ADTS stream. Only pause/resume and the local volume stay active;
    // pause stops consuming the network stream, resume rejoins the live edge.

    /// Resolves a fresh ticketed URL for the live stream (tickets expire).
    @ObservationIgnored var liveStreamURLProvider: (() async throws -> URL)?
    /// Called when the live item fails or ends so the store can rejoin.
    @ObservationIgnored var liveStreamRecoveryHandler: (() -> Void)?
    @ObservationIgnored private var didReportLiveError = false

    init() {
        let saved = UserDefaults.standard.object(forKey: "volume") as? Double ?? 0.8
        self.volume = min(max(saved, 0), 1)
        self.lastNonZeroVolume = self.volume > 0.001 ? self.volume : 0.8
        player.volume = Float(self.volume)
        player.automaticallyWaitsToMinimizeStalling = true

        setupTimeObserver()
        setupItemNotifications()
        setupRemoteCommands()
        setupKeyMonitor()
    }

    // MARK: - Public controls

    func play(track: Track, queue: [Track]) {
        // Starting a library track detaches the room projection and leaves the
        // room entirely: the socket closes, the server drops this listener and
        // the room sleeps once it is empty. Live listening stops the same way.
        switch mode {
        case .room:
            exitRoomMode()
            onLocalUserPlay?()
        case .live:
            exitLiveStreamMode()
            onLocalUserPlay?()
        case .library:
            break
        }
        streamRetryTrackID = nil
        streamRetryAttempts = 0
        resumeAfterReload = nil
        self.queue = queue.isEmpty ? [track] : queue
        if let idx = self.queue.firstIndex(where: { $0.id == track.id }) {
            queueIndex = idx
        } else {
            self.queue = [track]
            queueIndex = 0
        }
        loadCurrent(autoPlay: true)
    }

    /// Plays the given list in its current order.
    func playAll(_ tracks: [Track]) {
        guard let first = tracks.first else { return }
        play(track: first, queue: tracks)
    }

    /// Shuffles the given list (e.g. the selected playlist) and starts playback.
    func shuffleAndPlay(_ tracks: [Track]) {
        guard !tracks.isEmpty else { return }
        var mixed = tracks.shuffled()
        // Avoid the shuffle looking like a no-op when the list has several tracks.
        if mixed.count > 1, mixed.first?.id == tracks.first?.id {
            mixed.swapAt(0, Int.random(in: 1..<mixed.count))
        }
        play(track: mixed[0], queue: mixed)
    }

    func togglePlayPause() {
        if isLiveStream {
            if isLoading { return }
            if isPlaying { pauseLocal() } else { loadCurrent(autoPlay: true) }
            return
        }
        if isRoomMode, let roomCommandHandler {
            roomCommandHandler(.toggle)
            return
        }
        guard currentTrack != nil || !queue.isEmpty else { return }
        if isLoading { return }
        if isPlaying { pause() } else { resume() }
    }

    func pause() {
        if isLiveStream {
            pauseLocal()
            return
        }
        if isRoomMode, let roomCommandHandler {
            roomCommandHandler(.pause)
            return
        }
        pauseLocal()
    }

    func resume() {
        if isLiveStream {
            // Rejoin the live edge with a fresh ticket instead of resuming a
            // stale buffered position.
            loadCurrent(autoPlay: true)
            return
        }
        if isRoomMode, let roomCommandHandler {
            roomCommandHandler(.resume)
            return
        }
        resumeLocal(restartIfNeeded: true)
    }

    func stop() {
        loadTask?.cancel()
        artworkTask?.cancel()
        roomRetryTask?.cancel()
        roomRetryTask = nil
        statusObservation?.invalidate()
        statusObservation = nil
        stallTokens.forEach { NotificationCenter.default.removeObserver($0) }
        stallTokens.removeAll()
        bufferEmptyObservation?.invalidate()
        bufferEmptyObservation = nil
        likelyKeepUpObservation?.invalidate()
        likelyKeepUpObservation = nil
        clearStallState()
        player.pause()
        player.replaceCurrentItem(with: nil)
        currentTrack = nil
        isPlaying = false
        isLoading = false
        currentTime = 0
        duration = 0
        currentArtwork = nil
        didFinishCurrent = false
        streamRetryTrackID = nil
        streamRetryAttempts = 0
        roomFreshAttempted = false
        resumeAfterReload = nil
        MPNowPlayingInfoCenter.default().nowPlayingInfo = nil
        MPNowPlayingInfoCenter.default().playbackState = .stopped
    }

    func next() {
        if isLiveStream { return }
        if isRoomMode, let roomCommandHandler {
            roomCommandHandler(.next)
            return
        }
        guard !queue.isEmpty else { return }
        if queueIndex + 1 < queue.count {
            queueIndex += 1
            loadCurrent(autoPlay: true)
        } else {
            endOfQueue()
        }
    }

    func previous() {
        if isLiveStream { return }
        if isRoomMode, let roomCommandHandler {
            roomCommandHandler(.previous)
            return
        }
        guard !queue.isEmpty else { return }
        if currentTime > 3.0 {
            seek(to: 0)
            return
        }
        if queueIndex > 0 {
            queueIndex -= 1
            loadCurrent(autoPlay: true)
        } else {
            seek(to: 0)
        }
    }

    func seek(to seconds: Double) {
        if isLiveStream { return }
        if isRoomMode, let roomCommandHandler {
            roomCommandHandler(.seek(seconds))
            return
        }
        seekLocal(to: seconds)
    }

    /// Keeps the active queue/current item in sync when title or artist is edited in the library.
    func applyMetadataUpdate(_ track: Track) {
        for i in queue.indices where queue[i].id == track.id {
            queue[i] = track
        }
        guard currentTrack?.id == track.id else { return }
        currentTrack = track
        updateNowPlaying()
    }

    func toggleRepeat() {
        if isLiveStream { return }
        if isRoomMode, let roomCommandHandler {
            roomCommandHandler(.toggleRepeat)
            return
        }
        isRepeatEnabled.toggle()
    }

    /// Mute / unmute by tapping the speaker icon next to the volume slider.
    func toggleMute() {
        if volume > 0.001 {
            lastNonZeroVolume = volume
            volume = 0
        } else {
            volume = min(max(lastNonZeroVolume, 0.05), 1)
        }
    }

    // MARK: - Room synchronization (server-authoritative projection)

    /// Enables room mode; controls route through `roomCommandHandler`.
    func enterRoomMode() {
        mode = .room
    }

    /// Leaves room mode and clears playback (the room's audio must stop with it).
    /// No-op when a room is not the active mode.
    func exitRoomMode() {
        guard mode == .room else { return }
        mode = .library
        streamRetryTrackID = nil
        streamRetryAttempts = 0
        stop()
        queue = []
        queueIndex = 0
    }

    /// Loads a room track at the server transport position without sending a
    /// command back to the server. `keepRetryState` is used by the ticket
    /// refresh path, which must not reset the one-attempt-per-track budget.
    func playRoomTrack(_ track: Track, queue: [Track], position: Double, autoPlay: Bool, keepRetryState: Bool = false) {
        if !keepRetryState {
            streamRetryTrackID = nil
            streamRetryAttempts = 0
            roomFreshAttempted = false
            resumeAfterReload = nil
        }
        self.queue = queue.isEmpty ? [track] : queue
        if let idx = self.queue.firstIndex(where: { $0.id == track.id }) {
            queueIndex = idx
        } else {
            self.queue = [track]
            queueIndex = 0
        }
        let target = position.isFinite && position >= 0 ? position : 0
        loadCurrent(autoPlay: autoPlay, resumeAt: target > 0 ? target : nil)
    }

    /// Mirrors the server queue into the local queue (order + membership)
    /// without touching playback.
    func syncRoomQueue(_ tracks: [Track]) {
        let currentID = currentTrack?.id
        queue = tracks
        if let currentID, let idx = tracks.firstIndex(where: { $0.id == currentID }) {
            queueIndex = idx
        } else if !tracks.indices.contains(queueIndex) {
            queueIndex = min(queueIndex, max(tracks.count - 1, 0))
        }
    }

    /// Sets the repeat flag from server state (no command round-trip).
    func setRepeatSilently(_ enabled: Bool) {
        isRepeatEnabled = enabled
    }

    func resumeFromRoom() {
        resumeLocal(restartIfNeeded: true)
    }

    func pauseFromRoom() {
        pauseLocal()
    }

    /// Steers the room playhead onto the server transport by nudging the AVPlayer
    /// rate a few percent instead of issuing corrective seeks: every seek on a
    /// proxied HTTP stream re-opens and re-buffers, reintroducing roughly the
    /// delay it tried to remove, so seek-based correction of sub-second drift
    /// only jittered the track and never converged. Positive `fraction` speeds up
    /// (local lags the server), negative slows down, `0` restores 1.0.
    func applyRoomSyncTrim(_ fraction: Double) {
        guard mode == .room else { return }
        // Outside audible room playback the rate is owned by play/pause itself.
        if !isPlaying { return }
        let target = 1.0 + fraction
        let clamped: Double
        if target < 1.0, player.currentItem?.canPlaySlowForward != true {
            // Slow-forward unsupported: a leading local playhead is caught by the
            // next reload or the hard-seek band, not by stalling the audio.
            clamped = min(max(target, 1.0), 1.25)
        } else {
            clamped = min(max(target, 0.8), 1.25)
        }
        if abs(Double(player.rate) - clamped) > 0.004 {
            player.rate = Float(clamped)
        }
    }

    /// Applies a server position without echoing a command back.
    func syncPosition(_ seconds: Double) {
        seekLocal(to: seconds)
    }

    // MARK: - Live stream playback (listener side)

    /// Loads the server's live relay as the current item. The synthetic track
    /// carries only the display title; the real URL is resolved on every load
    /// through `liveStreamURLProvider` (tickets are short-lived).
    func playLiveStream(title: String, artist: String) {
        let wasLive = mode == .live
        if mode == .room {
            // Room → live: stop the room item first, then switch the mode and
            // let the room detach. Live mode is already set when the hook runs,
            // so the stream layer does not mistake this for local playback.
            exitRoomMode()
            mode = .live
            onLocalUserPlay?()
        } else {
            mode = .live
        }
        if !wasLive { didReportLiveError = false }
        streamRetryTrackID = nil
        streamRetryAttempts = 0
        resumeAfterReload = nil
        let placeholder = Track(
            title: title,
            artist: artist,
            sourceURL: "stream://live/\(UUID().uuidString)",
            source: "Stream",
            isDirect: true
        )
        currentTrack = placeholder
        queue = [placeholder]
        queueIndex = 0
        loadCurrent(autoPlay: true)
    }

    /// Leaves live-stream mode and clears the item. No-op when live playback is
    /// not the active mode.
    func exitLiveStreamMode() {
        guard mode == .live else { return }
        mode = .library
        stop()
        queue = []
        queueIndex = 0
    }

    private func pauseLocal() {
        player.pause()
        isPlaying = false
        updateNowPlaying()
    }

    private func resumeLocal(restartIfNeeded: Bool) {
        if currentTrack == nil, !queue.isEmpty {
            loadCurrent(autoPlay: true)
            return
        }
        guard currentTrack != nil else { return }
        if restartIfNeeded, player.currentItem == nil || player.currentItem?.status == .failed {
            streamRetryTrackID = nil
            streamRetryAttempts = 0
            loadCurrent(autoPlay: true)
            return
        }
        // Restart if the track has ended.
        if duration > 0, currentTime >= duration - 0.5 {
            seekLocal(to: 0)
        }
        player.play()
        isPlaying = true
        updateNowPlaying()
    }

    private func seekLocal(to seconds: Double) {
        guard currentTrack != nil, seconds.isFinite else { return }
        let upper = duration > 0 ? duration : max(seconds, 0)
        let clamped = min(max(seconds, 0), upper)
        currentTime = clamped
        let time = CMTime(seconds: clamped, preferredTimescale: 600)
        player.seek(to: time, toleranceBefore: .zero, toleranceAfter: .zero)
        updateNowPlaying()
    }

    // MARK: - Loading

    private func loadCurrent(autoPlay: Bool, resumeAt: Double? = nil, preservePresentation: Bool = false) {
        // Skip broken local links (file deleted or moved), drop them from the library and
        // continue with the next playable queue item.
        while queue.indices.contains(queueIndex) {
            let candidate = queue[queueIndex]
            if LibraryStore.isLocalTrack(candidate), !LibraryStore.localFileExists(candidate) {
                discardMissingLocalTrack(candidate)
                continue
            }
            break
        }
        guard queue.indices.contains(queueIndex) else {
            queue.removeAll()
            queueIndex = 0
            stop()
            return
        }
        let track = queue[queueIndex]
        let isSameTrack = currentTrack?.id == track.id
        let keepPresentation = preservePresentation && isSameTrack
        if !isSameTrack {
            streamRetryTrackID = nil
            streamRetryAttempts = 0
            roomFreshAttempted = false
        }
        // A new item owns `isLoading` from here on; drop any stall hold the
        // previous item set on it.
        clearStallState()

        loadTask?.cancel()
        roomRetryTask?.cancel()
        roomRetryTask = nil
        let shouldLoadArtwork = !keepPresentation || currentArtwork == nil
        if shouldLoadArtwork {
            artworkTask?.cancel()
        }
        let trackID = track.id

        currentTrack = track
        isLoading = true
        isPlaying = false
        if keepPresentation {
            // Stream retries keep the current time/artwork on screen instead of flashing
            // back to 0 / placeholder while the fresh URL resolves.
            if let resumeAt { currentTime = resumeAt }
        } else {
            currentTime = 0
            duration = track.duration ?? 0
            currentArtwork = nil
        }
        errorMessage = nil
        resumeAfterReload = resumeAt
        updateNowPlaying()

        loadTask = Task { [weak self] in
            guard let self else { return }
            do {
                let url = try await self.resolveURL(for: track)
                try Task.checkCancellation()
                guard self.currentTrack?.id == trackID else { return }
                self.startPlayback(url: url, track: track, autoPlay: autoPlay, reloadArtwork: shouldLoadArtwork)
                // Watchdog: if the item never becomes ready, surface an error.
                // Room loads include a server-side yt-dlp run + readiness probe,
                // so they get a longer budget.
                let watchdog: UInt64 = self.isRoomMode ? 35 : 20
                try? await Task.sleep(nanoseconds: watchdog * 1_000_000_000)
                guard !Task.isCancelled else { return }
                // A stall also raises `isLoading`; do not treat a playing
                // (but starved) item as a hung load.
                if self.currentTrack?.id == trackID, self.isLoading, !self.isStalling {
                    if self.isRoomMode, self.scheduleRoomRetry(trackID: trackID, action: .sameURL) { return }
                    self.fail(message: "Поток не отвечает уже \(watchdog) секунд. Проверьте подключение к интернету и попробуйте снова.")
                }
            } catch is CancellationError {
                // Superseded by another load.
            } catch {
                guard !Task.isCancelled, self.currentTrack?.id == trackID else { return }
                let message: String
                if let streamError = error as? StreamError {
                    message = streamError.errorDescription ?? "Ошибка трансляции"
                } else {
                    message = PlaybackErrorDescriber.describe(error: error, track: track).message
                }
                // A room track is retried with the same ticket/URL before the
                // failure reaches the UI.
                if self.isRoomMode, self.scheduleRoomRetry(trackID: trackID, action: .sameURL) { return }
                self.fail(message: message, error: error)
            }
        }
    }

    private func discardMissingLocalTrack(_ track: Track) {
        let removedBefore = queue.prefix(queueIndex).filter { $0.id == track.id }.count
        queue.removeAll { $0.id == track.id }
        queueIndex = max(0, queueIndex - removedBefore)
        onBrokenLocalTrack?(track)
    }

    private func resolveURL(for track: Track) async throws -> URL {
        // Live streams always resolve a fresh ticketed relay URL.
        if isLiveStream, let provider = liveStreamURLProvider {
            return try await provider()
        }
        // Room tracks always stream through the server's ticketed proxy; the
        // resolver returns nil for library tracks.
        if let roomStreamResolver, let roomURL = try await roomStreamResolver(track) {
            return roomURL
        }
        if track.isDirect {
            let raw: String = track.streamURL ?? track.sourceURL
            if let url = URL(string: raw) { return url }
        }
        let now = Date()
        pruneExpiredURLCache(now: now)
        if let cached = urlCache[track.id] {
            if cached.expiry > now { return cached.url }
            urlCache.removeValue(forKey: track.id)
        }
        let url = try await LinkExtractor.resolveStreamURL(for: track)
        urlCache[track.id] = (url, now.addingTimeInterval(25 * 60))
        return url
    }

    /// Drops expired entries periodically and bounds the cache for long sessions.
    private func pruneExpiredURLCache(now: Date) {
        if now.timeIntervalSince(lastURLCacheSweep) >= 30 {
            lastURLCacheSweep = now
            urlCache = urlCache.filter { $0.value.expiry > now }
        }
        if urlCache.count > 256 {
            let overflow = urlCache.sorted { $0.value.expiry < $1.value.expiry }.prefix(urlCache.count - 256)
            for entry in overflow {
                urlCache.removeValue(forKey: entry.key)
            }
        }
    }

    /// Evicts cached signed stream URLs for tracks removed from the library.
    func forgetCachedStreamURLs(for trackIDs: Set<UUID>) {
        guard !trackIDs.isEmpty else { return }
        for id in trackIDs {
            urlCache.removeValue(forKey: id)
        }
    }

    private func startPlayback(url: URL, track: Track, autoPlay: Bool, reloadArtwork: Bool) {
        let item = makePlayerItem(for: url)
        observeItem(item, trackID: track.id)
        didFinishCurrent = false
        player.replaceCurrentItem(with: item)
        if autoPlay {
            player.play()
            isPlaying = true
        }
        updateNowPlaying()
        if reloadArtwork {
            loadArtwork(for: track)
        }
    }

    /// Builds an AVPlayerItem. Some CDNs (Google Video) require an Origin header; AVPlayer's own
    /// headers are rejected with 403, so we pass browser-like headers through AVURLAsset.
    /// VK audio CDNs are likewise requested with the VK web-client browser headers.
    private func makePlayerItem(for url: URL) -> AVPlayerItem {
        let host = url.host?.lowercased() ?? ""
        if host.contains("googlevideo.com") || host.contains("youtube.com") || host.contains("ytimg.com") {
            let headers: [String: String] = [
                "Origin": "https://www.youtube.com",
                "Referer": "https://www.youtube.com/",
                "User-Agent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
            ]
            let asset = AVURLAsset(url: url, options: ["AVURLAssetHTTPHeaderFieldsKey": headers])
            return AVPlayerItem(asset: asset)
        }
        if host.contains("vkuseraudio") || host.contains("vk-cdn") || host.contains("vkuser")
            || host.contains("userapi") || host.contains("vk.ru") || host.contains("vk.com") || host.contains("vk.me") {
            let headers: [String: String] = [
                "Origin": "https://vk.ru",
                "Referer": "https://vk.ru/",
                "User-Agent": VKMusic.webUserAgent
            ]
            let asset = AVURLAsset(url: url, options: ["AVURLAssetHTTPHeaderFieldsKey": headers])
            return AVPlayerItem(asset: asset)
        }
        return AVPlayerItem(url: url)
    }

    private func observeItem(_ item: AVPlayerItem, trackID: UUID) {
        observeStallFlags(for: item, trackID: trackID)
        statusObservation?.invalidate()
        statusObservation = item.observe(\.status, options: [.new]) { [weak self] item, _ in
            let status = item.status
            let error = item.error
            Task { @MainActor [weak self] in
                guard let self, self.currentTrack?.id == trackID, self.player.currentItem === item else { return }
                switch status {
                case .readyToPlay:
                    self.isLoading = false
                    if self.isLiveStream { self.didReportLiveError = false }
                    self.adoptItemDurationIfNeeded(item)
                    if let target = self.resumeAfterReload {
                        self.resumeAfterReload = nil
                        let upper = self.duration > 0 ? max(self.duration - 0.5, 0) : target
                        let clamped = min(max(target, 0), upper)
                        self.currentTime = clamped
                        self.player.seek(
                            to: CMTime(seconds: clamped, preferredTimescale: 600),
                            toleranceBefore: .zero,
                            toleranceAfter: .zero
                        )
                    }
                    self.updateNowPlaying()
                case .failed:
                    self.handleItemFailure(trackID: trackID, error: error, item: item)
                default:
                    break
                }
            }
        }
    }

    /// Stall/buffer observations for one item, following the file's existing
    /// style: `AVPlayerItemPlaybackStalled` via NotificationCenter (like
    /// `setupItemNotifications`) and the two KVO-compliant buffer flags via
    /// `NSKeyValueObservation` (like `status`). Every callback pins the item
    /// identity so a late event from a replaced item cannot touch the new one.
    private func observeStallFlags(for item: AVPlayerItem, trackID: UUID) {
        stallTokens.forEach { NotificationCenter.default.removeObserver($0) }
        stallTokens.removeAll()
        bufferEmptyObservation?.invalidate()
        likelyKeepUpObservation?.invalidate()

        NotificationCenter.default
            .addObserver(forName: .AVPlayerItemPlaybackStalled, object: item, queue: .main) { [weak self] _ in
                Task { @MainActor [weak self] in
                    guard let self, self.currentTrack?.id == trackID,
                          self.player.currentItem === item else { return }
                    self.beginStall(why: "stalled")
                }
            }
            .store(in: &stallTokens)

        bufferEmptyObservation = item.observe(\.isPlaybackBufferEmpty, options: [.new]) { [weak self] observed, change in
            let empty = change.newValue ?? observed.isPlaybackBufferEmpty
            Task { @MainActor [weak self] in
                guard let self, self.currentTrack?.id == trackID,
                      self.player.currentItem === observed else { return }
                if empty {
                    self.beginStall(why: "buffer empty")
                } else {
                    self.endStallIfRecovered(observed)
                }
            }
        }
        likelyKeepUpObservation = item.observe(\.isPlaybackLikelyToKeepUp, options: [.new]) { [weak self] observed, change in
            let keepUp = change.newValue ?? observed.isPlaybackLikelyToKeepUp
            Task { @MainActor [weak self] in
                guard let self, self.currentTrack?.id == trackID,
                      self.player.currentItem === observed else { return }
                guard keepUp else { return }
                self.endStallIfRecovered(observed)
            }
        }
    }

    /// Buffer starvation bookkeeping. While an item is stalling we hold the
    /// loading flag so the player bar shows its buffering spinner and the room
    /// projection defers every corrective seek until playback resumes; one
    /// resync to the live server position follows as soon as it clears.
    private func beginStall(why: String) {
        guard currentTrack != nil, !isStalling else { return }
        isStalling = true
        NSLog("SoundLink: playback stalling (%@)", why)
        if !isLoading {
            isLoading = true
            stallHoldsLoadingFlag = true
        }
    }

    private func endStallIfRecovered(_ item: AVPlayerItem) {
        guard isStalling, item.status == .readyToPlay else { return }
        guard !item.isPlaybackBufferEmpty, item.isPlaybackLikelyToKeepUp else { return }
        endStall()
    }

    private func endStall() {
        isStalling = false
        if stallHoldsLoadingFlag { isLoading = false }
        stallHoldsLoadingFlag = false
    }

    /// Drops the stall flags when the item changes; `isLoading` afterwards is
    /// owned by whatever load is in flight.
    private func clearStallState() {
        if isStalling { isStalling = false }
        stallHoldsLoadingFlag = false
    }

    private func handleItemFailure(trackID: UUID, error: Error?, item: AVPlayerItem?) {
        guard currentTrack?.id == trackID else { return }
        let failedTrack = queue.first(where: { $0.id == trackID }) ?? currentTrack
        if let failedTrack, LibraryStore.isLocalTrack(failedTrack), !LibraryStore.localFileExists(failedTrack) {
            // The file vanished between lookup and AVPlayer start: let loadCurrent prune it
            // and move on to the next queue item.
            loadCurrent(autoPlay: true)
            return
        }

        let underlying = error ?? item?.error
        let info = PlaybackErrorDescriber.describe(error: underlying, item: item, track: failedTrack)
        NSLog(
            "SoundLink: playback error: %@ | status=%ld | underlying=%@",
            info.message,
            item?.status.rawValue ?? -1,
            String(describing: underlying)
        )

        // A room stream goes through the server's ticket proxy. The server now
        // classifies failures: 403 = ticket, 503 = upstream not ready (retry
        // the same URL), 502 = source needs a fresh resolution.
        if isRoomMode {
            if let action = roomRetryAction(info: info, error: underlying),
               scheduleRoomRetry(trackID: trackID, action: action) {
                return
            }
            fail(message: info.message, error: underlying)
            return
        }

        // YouTube/VK stream URLs expire or occasionally resolve to a 403 URL: re-resolve a
        // fresh stream URL a limited number of times before failing and auto-skipping.
        if let failedTrack, info.isRetryable {
            let maxAttempts = PlaybackErrorDescriber.isYouTubeTrack(failedTrack)
                ? 2
                : (PlaybackErrorDescriber.isVKTrack(failedTrack) ? 1 : 0)
            if maxAttempts > 0 {
                if streamRetryTrackID != trackID {
                    streamRetryTrackID = trackID
                    streamRetryAttempts = 0
                }
                if streamRetryAttempts < maxAttempts {
                    streamRetryAttempts += 1
                    urlCache.removeValue(forKey: trackID)
                    let resume = currentTime > 1.5 ? currentTime : nil
                    NSLog(
                        "SoundLink: refreshing stream URL for «%@» (attempt %d/%d)",
                        failedTrack.displayTitle,
                        streamRetryAttempts,
                        maxAttempts
                    )
                    loadCurrent(autoPlay: true, resumeAt: resume, preservePresentation: true)
                    return
                }
            }
        }
        fail(message: info.message, error: underlying)
    }

    /// Maps a room playback failure to the reload strategy implied by the
    /// server contract (see internal/server/stream.go):
    /// 403 = ticket → new ticket; 503 = upstream_not_ready → same URL;
    /// 502 = source_unavailable → fresh resolution.
    private func roomRetryAction(info: PlaybackErrorDescriber.Info, error: Error?) -> RoomStreamReload? {
        if let status = info.httpStatus {
            return Self.roomReloadAction(forHTTPStatus: status)
        }
        if looksLikeResourceUnavailable(error: error) { return .sameURL }
        if info.isRetryable { return .sameURL }
        return nil
    }

    /// Schedules the next room-stream reload with backoff. Returns false when
    /// the attempt budget is exhausted (the caller then surfaces the error).
    private func scheduleRoomRetry(trackID: UUID, action: RoomStreamReload) -> Bool {
        guard let retry = roomStreamRetry else { return false }
        if streamRetryTrackID != trackID {
            streamRetryTrackID = trackID
            streamRetryAttempts = 0
            roomFreshAttempted = false
        }
        guard streamRetryAttempts < Self.roomRetryDelays.count else { return false }
        var effective = action
        switch action {
        case .fresh:
            // One re-extraction per track; repeating it only creates young,
            // non-playable YouTube URLs and a yt-dlp storm.
            guard !roomFreshAttempted else { return false }
            roomFreshAttempted = true
        case .sameURL, .newTicket:
            // The last attempt is reserved for a fresh resolution when the
            // same URL has not started working.
            if streamRetryAttempts == Self.roomRetryDelays.count - 1, !roomFreshAttempted {
                roomFreshAttempted = true
                effective = .fresh
            }
        }
        let delay = Self.roomRetryDelays[streamRetryAttempts]
        streamRetryAttempts += 1
        NSLog(
            "SoundLink: room stream retry %d/%d (%@) for %@ in %.1fs",
            streamRetryAttempts,
            Self.roomRetryDelays.count,
            String(describing: effective),
            trackID.uuidString,
            delay
        )
        // The UI stays in "loading" while the retry is pending; the timer does
        // not advance because nothing is playing.
        isLoading = true
        isPlaying = false
        roomRetryTask?.cancel()
        roomRetryTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            guard !Task.isCancelled, let self, self.currentTrack?.id == trackID else { return }
            if self.isRoomMode, retry(trackID, effective) { return }
            self.fail(message: "Не удалось запустить поток трека. Попробуйте воспроизвести его ещё раз.")
        }
        return true
    }

    /// True when AVFoundation reports the resource as temporarily gone without
    /// an HTTP status. Unlike an HTTP 403 this is not a ticket problem.
    private func looksLikeResourceUnavailable(error: Error?) -> Bool {
        guard let error else { return false }
        var queue: [NSError] = [error as NSError]
        var seen = Set<ObjectIdentifier>()
        var texts: [String] = []
        while let next = queue.popLast() {
            guard seen.insert(ObjectIdentifier(next)).inserted else { continue }
            texts.append(next.localizedDescription)
            if let d = next.userInfo["NSDescription"] as? String { texts.append(d) }
            if let d = next.userInfo[NSLocalizedDescriptionKey] as? String { texts.append(d) }
            if let u = next.userInfo[NSUnderlyingErrorKey] as? NSError { queue.append(u) }
        }
        let text = texts.joined(separator: " ").lowercased()
        return text.contains("resource unavailable") || text.contains("resource is not available")
    }

    private func fail(message: String, error: Error? = nil) {
        isLoading = false
        isPlaying = false
        player.pause()
        roomRetryTask?.cancel()
        roomRetryTask = nil
        let failedTrack = currentTrack
        let underlying = error ?? player.currentItem?.error
        if let underlying {
            NSLog("SoundLink: playback failed: %@ | underlying: %@", message, String(describing: underlying))
        } else {
            NSLog("SoundLink: playback failed: %@", message)
        }
        // Drop the failed item so its late notifications/ticks cannot leak into the next load.
        player.replaceCurrentItem(with: nil)
        resumeAfterReload = nil
        clearStallState()

        // Auto-skip: a playback error moves on to the next queue item instead of stopping.
        // In a room the server transport keeps its own clock; a client-local load
        // error must not skip the track for everyone. The item stays marked as
        // failed so the projection neither resumes it nor advances the timer.
        if isRoomMode {
            errorMessage = message
            updateNowPlaying()
            return
        }
        if isLiveStream {
            if let streamError = error as? StreamError {
                switch streamError {
                case .waitingForLive, .waitingForAudio:
                    // Silence while the streamer has no audio; retry later
                    // without a scary playback error.
                    liveStreamRecoveryHandler?()
                    return
                case .notFound:
                    errorMessage = "Трансляция завершена"
                    updateNowPlaying()
                    return
                default:
                    break
                }
            }
            if !didReportLiveError {
                didReportLiveError = true
                errorMessage = message
                updateNowPlaying()
            }
            liveStreamRecoveryHandler?()
            return
        }
        if queueIndex + 1 < queue.count {
            let skippedTitle = failedTrack?.displayTitle ?? "трек"
            queueIndex += 1
            streamRetryTrackID = nil
            streamRetryAttempts = 0
            loadCurrent(autoPlay: true)
            // RootView surfaces errorMessage as a toast; the next track is already loading.
            errorMessage = "Пропущен трек «\(skippedTitle)»: \(message)"
            return
        }

        errorMessage = message
        updateNowPlaying()
    }

    private func endOfQueue() {
        isPlaying = false
        player.pause()
        if duration > 0 { currentTime = duration }
        updateNowPlaying()
    }

    // MARK: - Time & notifications

    private func setupTimeObserver() {
        let interval = CMTime(seconds: 0.25, preferredTimescale: 600)
        timeObserver = player.addPeriodicTimeObserver(forInterval: interval, queue: .main) { [weak self] time in
            let seconds = time.seconds
            Task { @MainActor [weak self] in
                self?.handleTick(seconds)
            }
        }
    }

    /// Uses the duration from the player item only when metadata did not provide one.
    /// (Some CDN streams report a doubled duration in their container.)
    private func adoptItemDurationIfNeeded(_ item: AVPlayerItem) {
        let known = currentTrack?.duration ?? 0
        guard known <= 0 else { return }
        let seconds = item.duration.seconds
        if seconds.isFinite, seconds > 0 {
            duration = seconds
        }
    }

    /// Called when the current track has finished (either by our own duration check or by
    /// AVPlayer's end notification). Handles repeat-one or advances to the next queue item.
    private func finishCurrentTrack() {
        guard !didFinishCurrent else { return }
        didFinishCurrent = true

        // In a room the server transport owns track advancement: the room's
        // tick moves everyone on; locally we just hold until the state arrives.
        if isRoomMode { return }
        // A live stream has no "end": the relay closed, so rejoin.
        if isLiveStream {
            liveStreamRecoveryHandler?()
            return
        }

        if isRepeatEnabled {
            currentTime = 0
            player.seek(to: .zero, toleranceBefore: .zero, toleranceAfter: .zero)
            player.play()
            isPlaying = true
            updateNowPlaying()
            return
        }

        if queueIndex + 1 < queue.count {
            queueIndex += 1
            loadCurrent(autoPlay: true)
        } else {
            endOfQueue()
        }
    }

    private func handleTick(_ seconds: Double) {
        guard isPlaying, seconds.isFinite, seconds >= 0 else { return }

        // Safety net: a missed LikelyToKeepUp callback must not leave the stall
        // flag (and the loading spinner) stuck once time advances again.
        if isStalling, let item = player.currentItem {
            endStallIfRecovered(item)
        }

        // Some CDN streams (YouTube via yt-dlp) report a container timeline far longer than the
        // real track (e.g. 2× the metadata duration), so AVPlayer never reaches its own end at
        // the real track length. Only in that case finish by the metadata duration; otherwise
        // the item's real end / end notification is used so slightly rounded metadata cannot
        // clip the tail of a track.
        if duration > 0, seconds >= duration - 0.1, itemTimelineIsLonger {
            currentTime = duration
            finishCurrentTrack()
            return
        }

        if didFinishCurrent {
            // A repeat restart (seek to zero) is in flight; ignore stale end-time ticks
            // until the playhead actually reports a position near the start again.
            let threshold = duration > 0 ? max(duration - 0.5, 0.5) : 1.0
            guard seconds < threshold else { return }
            didFinishCurrent = false
        }

        currentTime = seconds

        if let item = player.currentItem, (currentTrack?.duration ?? 0) <= 0 {
            let itemDuration = item.duration.seconds
            if itemDuration.isFinite, itemDuration > 0, abs(duration - itemDuration) > 0.5 {
                duration = itemDuration
                updateNowPlaying()
            }
        }
    }

    /// True when AVPlayer's item reports a duration clearly longer than the real metadata
    /// duration (the doubled-timeline CDN case). Small differences from rounded metadata are ignored.
    private var itemTimelineIsLonger: Bool {
        guard let item = player.currentItem else { return false }
        let itemDuration = item.duration.seconds
        guard itemDuration.isFinite, itemDuration > 0 else { return false }
        return itemDuration > duration * 1.25 + 1.0
    }

    private func setupItemNotifications() {
        let center = NotificationCenter.default
        center.addObserver(forName: .AVPlayerItemDidPlayToEndTime, object: nil, queue: .main) { [weak self] note in
            let item = note.object as? AVPlayerItem
            Task { @MainActor [weak self] in
                guard let self, let item, item === self.player.currentItem,
                      self.isPlaying, !self.isLoading else { return }
                self.finishCurrentTrack()
            }
        }.store(in: &observers)

        center.addObserver(forName: .AVPlayerItemFailedToPlayToEndTime, object: nil, queue: .main) { [weak self] note in
            let item = note.object as? AVPlayerItem
            let error = note.userInfo?[AVPlayerItemFailedToPlayToEndTimeErrorKey] as? Error
            Task { @MainActor [weak self] in
                guard let self, let item, item === self.player.currentItem,
                      let trackID = self.currentTrack?.id else { return }
                self.handleItemFailure(trackID: trackID, error: error, item: item)
            }
        }.store(in: &observers)
    }

    @ObservationIgnored private var keyMonitor: Any?

    /// Plain Space toggles playback unless the user is typing in a text field.
    private func setupKeyMonitor() {
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard event.keyCode == 49,
                  event.modifierFlags.intersection([.command, .option, .control, .shift]).isEmpty else {
                return event
            }
            if NSApp.keyWindow?.firstResponder is NSTextView { return event }
            Task { @MainActor [weak self] in self?.togglePlayPause() }
            return nil
        }
    }

    // MARK: - Artwork

    private func loadArtwork(for track: Track) {
        artworkTask?.cancel()
        let trackID = track.id
        artworkTask = Task { [weak self] in
            let image = await ArtworkStore.shared.image(for: track)
            guard !Task.isCancelled, let self, self.currentTrack?.id == trackID else { return }
            self.currentArtwork = image
            self.updateNowPlaying()
        }
    }

    // MARK: - Now Playing & media keys

    private func updateNowPlaying() {
        let center = MPNowPlayingInfoCenter.default()
        guard let track = currentTrack else {
            center.nowPlayingInfo = nil
            center.playbackState = .stopped
            return
        }
        var info: [String: Any] = [
            MPMediaItemPropertyTitle: track.displayTitle,
            MPMediaItemPropertyArtist: track.displayArtist,
            MPMediaItemPropertyPlaybackDuration: duration,
            MPNowPlayingInfoPropertyElapsedPlaybackTime: currentTime,
            MPNowPlayingInfoPropertyPlaybackRate: isPlaying ? 1.0 : 0.0,
            MPNowPlayingInfoPropertyDefaultPlaybackRate: 1.0
        ]
        if let image = currentArtwork {
            info[MPMediaItemPropertyArtwork] = MPMediaItemArtwork(boundsSize: image.size) { _ in image }
        }
        center.nowPlayingInfo = info
        center.playbackState = isPlaying ? .playing : .paused
    }

    private func setupRemoteCommands() {
        guard !didSetupRemote else { return }
        didSetupRemote = true
        let center = MPRemoteCommandCenter.shared()

        center.playCommand.isEnabled = true
        _ = center.playCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.resume() }
            return .success
        }

        center.pauseCommand.isEnabled = true
        _ = center.pauseCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.pause() }
            return .success
        }

        center.togglePlayPauseCommand.isEnabled = true
        _ = center.togglePlayPauseCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.togglePlayPause() }
            return .success
        }

        center.nextTrackCommand.isEnabled = true
        _ = center.nextTrackCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.next() }
            return .success
        }

        center.previousTrackCommand.isEnabled = true
        _ = center.previousTrackCommand.addTarget { [weak self] _ in
            Task { @MainActor in self?.previous() }
            return .success
        }

        center.changePlaybackPositionCommand.isEnabled = true
        _ = center.changePlaybackPositionCommand.addTarget { [weak self] event in
            let position = (event as? MPChangePlaybackPositionCommandEvent)?.positionTime
            Task { @MainActor in
                if let position { self?.seek(to: position) }
            }
            return .success
        }
    }
}

private extension NSObjectProtocol {
    func store(in array: inout [Any]) {
        array.append(self)
    }
}
