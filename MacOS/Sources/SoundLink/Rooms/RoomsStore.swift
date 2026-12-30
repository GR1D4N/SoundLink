import Foundation
import AppKit
import Observation

/// Connection state of the realtime channel to the active room.
enum RoomConnection: String, Equatable, Sendable {
    case offline
    case connecting
    case online
}

/// Errors surfaced to the room UI.
enum RoomError: LocalizedError {
    case invalidServer
    case network(String)
    case server(String)
    case forbidden
    case notFound
    case tooLarge(String)
    case ytDlpMissing

    var errorDescription: String? {
        switch self {
        case .invalidServer:
            return "Сервер должен использовать https://… (http:// разрешён только для локальных адресов). Пример: https://soundlink.example.com"
        case .network(let m): return "Сервер недоступен: \(m)"
        case .server(let m): return m
        case .forbidden: return "Недостаточно прав: комната управляется только хостом"
        case .notFound: return "Комната не найдена или ссылка устарела"
        case .tooLarge(let m): return m
        case .ytDlpMissing: return "Сервер не может распознать эту ссылку"
        }
    }
}

/// Owns everything about ROOM'S: persisted rooms, REST calls to the server,
/// the WebSocket transport, clock sync, and the bridge that drives AudioPlayer
/// from the authoritative server transport.
@MainActor
@Observable
final class RoomsStore {
    // MARK: Observable state

    private(set) var saved: [SavedRoom] = []
    private(set) var activeRoomID: String?
    private(set) var snapshot: RoomPublic?
    private(set) var role = "guest"
    private(set) var connection: RoomConnection = .offline
    private(set) var listeners = 0
    /// Tracks checked via their numbers in the room queue. Selection is local to
    /// this client and never sent to the server.
    private(set) var selectedTrackIDs: Set<UUID> = []
    @ObservationIgnored private var selectionAnchorID: UUID?
    /// True while a create/join/addLink round-trip is running.
    var isBusy = false
    /// Last non-fatal error for banners.
    var lastError: String?

    // MARK: Private

    @ObservationIgnored private var session: URLSession!
    @ObservationIgnored private var socket: RoomSocket?
    @ObservationIgnored private var reconnectTask: Task<Void, Never>?
    @ObservationIgnored private var pingTask: Task<Void, Never>?
    @ObservationIgnored private var reconcileTask: Task<Void, Never>?
    @ObservationIgnored private var tickets: [UUID: (url: URL, expiry: Date)] = [:]
    /// Tracks whose next ticket request must ask the server to discard its
    /// cached CDN resolution (`fresh=1`) — set by the playback-failure retry.
    @ObservationIgnored private var freshTicketRequests: Set<UUID> = []
    /// Server time minus local time (seconds), maintained by ping/pong RTT.
    @ObservationIgnored private(set) var clockOffset = 0.0
    @ObservationIgnored private var pendingPongs: [Int64: Date] = [:]
    @ObservationIgnored private var lastPongAt = Date.distantPast
    @ObservationIgnored private var didNotifyUnavailable = false
    /// Last queue revision applied from the server; older `state`/`queue`
    /// messages are ignored so out-of-order deliveries cannot roll the queue
    /// back.
    @ObservationIgnored private var lastQueueRev: Int?
    /// Derived queue view: `snapshot.tracks` indexed by server id plus the
    /// queue-ordered array. Rebuilt only when the snapshot's tracks/queue
    /// change, not on every access.
    @ObservationIgnored private var queueCacheByID: [String: Track] = [:]
    @ObservationIgnored private var queueCacheOrder: [Track] = []
    @ObservationIgnored private var queueCacheDirty = true
    /// Per-server upload cap reported by `/api/v1/info` (`limits.maxUploadMB`);
    /// servers that do not report it keep the client-side default.
    @ObservationIgnored private var uploadLimitMB: [String: Int64] = [:]
    private static let defaultUploadLimitMB: Int64 = 100
    /// A single WebSocket handshake attempt must finish within this window.
    @ObservationIgnored private static let connectTimeout: TimeInterval = 10
    /// Automatic reconnect attempts after a drop before the client gives up.
    @ObservationIgnored private static let maxReconnectAttempts = 6
    /// Total time budget for automatic reconnects (from the first failure).
    @ObservationIgnored private static let reconnectWindow: TimeInterval = 120
    /// A connected socket that has not answered a ping for this long is dead.
    @ObservationIgnored private static let pingTimeout: TimeInterval = 60
    @ObservationIgnored private var connectWatchdog: Task<Void, Never>?
    @ObservationIgnored private var connectAttempt: UUID?
    @ObservationIgnored private var reconnectAttempts = 0
    @ObservationIgnored private var reconnectDeadline: Date?
    @ObservationIgnored private weak var playerRef: AudioPlayer?
    /// Set while the player's buffer is starved. Corrective seeks during a stall
    /// fight AVPlayer's own recovery, so they are deferred; the next reconcile
    /// tick after the stall clears performs exactly one resync to the live
    /// server position.
    @ObservationIgnored private var resyncAfterStall = false
    /// Measured time from issuing a room load/seek to the first audible frame
    /// (ticket fetch, stream open, priming). Start targets lead the live position
    /// by this much so the first audible sample lands on the shared playhead.
    @ObservationIgnored private var startupEwma: Double = 0
    /// Armed on every room load/resume/seek; the first audible tick folds the
    /// realized startup latency into `startupEwma` so the next event aims
    /// closer. Measurement only — it never fires an extra seek (that re-open
    /// freeze is the stutter). Between events the client plays at 1x, quiet.
    @ObservationIgnored private var pendingSnap = false
    @ObservationIgnored private var loadIssuedAt: Date?
    /// Timestamp of the last gapful corrective seek, for the rescue cooldown.
    @ObservationIgnored private var lastCorrectionSeek: Date?
    /// Sync bands, mirroring the Windows client.
    private static let syncRescueSecs: Double = 5.0
    private static let seekCooldownSecs: TimeInterval = 5

    private let roomsURL: URL
    private let saveQueue = DispatchQueue(label: "soundlink.rooms.persist")

    init() {
        // Server addresses are never remembered between sessions; drop the value
        // that earlier builds kept in UserDefaults.
        UserDefaults.standard.removeObject(forKey: "rooms.lastServerURL")
        // Support-dir override is shared with the library (dev smoke tests).
        roomsURL = AppPaths.supportDirectory.appendingPathComponent("rooms.json")
        let cfg = URLSessionConfiguration.default
        cfg.httpAdditionalHeaders = ["User-Agent": "SoundLink/macOS"]
        cfg.timeoutIntervalForRequest = 20
        cfg.timeoutIntervalForResource = 180
        session = URLSession(configuration: cfg)
        loadSaved()
    }

    // MARK: Derived state

    var activeRoom: SavedRoom? {
        guard let id = activeRoomID else { return nil }
        return saved.first { $0.id == id }
    }

    var isHost: Bool { role == "host" }

    var canControl: Bool {
        guard let snap = snapshot else { return false }
        return isHost || snap.collaborative
    }

    var roomTracks: [Track] { snapshot?.tracks ?? [] }

    /// Queue entries in server order. Duplicate ids in `snapshot.tracks` must
    /// not abort the app; the first entry for an id wins and later copies are
    /// ignored (the server never emits duplicates).
    var queueTracks: [Track] {
        if !queueCacheDirty { return queueCacheOrder }
        queueCacheDirty = false
        guard let snap = snapshot else {
            queueCacheByID.removeAll(keepingCapacity: true)
            queueCacheOrder = []
            return []
        }
        var byID: [String: Track] = [:]
        byID.reserveCapacity(snap.tracks.count)
        for track in snap.tracks where byID[track.serverID] == nil {
            byID[track.serverID] = track
        }
        queueCacheByID = byID
        queueCacheOrder = snap.queue.compactMap { byID[$0] }
        return queueCacheOrder
    }

    /// Drops the derived queue views; every snapshot mutation must call this.
    private func invalidateQueueCache() {
        queueCacheDirty = true
    }

    var currentTrack: Track? {
        guard let snap = snapshot, let id = snap.playback.trackID else { return nil }
        return snap.tracks.first { $0.serverID == id }
    }

    /// Position on the server transport clock, in seconds. Runs off a monotonic
    /// anchor installed with every accepted server snapshot: `position` advanced
    /// to `serverTime` at generation, so the playhead is `position + (serverTime
    /// - updatedAt) + rtt/2 + local elapsed`. No wall clock participates — the
    /// machine-to-server skew is exactly what used to teleport the playhead of a
    /// client rejoining a playing room.
    var livePosition: Double {
        guard let pb = snapshot?.playback else { return 0 }
        guard pb.status == "playing" else { return pb.position }
        if let position = anchorPosition, let at = anchorAt {
            let elapsed = Double(DispatchTime.now().uptimeNanoseconds - at.uptimeNanoseconds) / 1_000_000_000
            return position + elapsed
        }
        // No anchor yet (first message of a session): wall-clock fallback.
        let nowServer = Date().timeIntervalSince1970 * 1000 + clockOffset * 1000
        let drift = max(0, (nowServer - Double(pb.updatedAtMs)) / 1000)
        return pb.position + drift
    }

    /// Monotonic anchor state (`DispatchTime`, immune to wall-clock jumps).
    @ObservationIgnored private var anchorPosition: Double?
    @ObservationIgnored private var anchorAt: DispatchTime?
    /// Smoothed WS round-trip; its half is the one-way transit folded into the
    /// anchor, nothing else.
    @ObservationIgnored private var rttEwma: TimeInterval = 0

    /// Re-bases the monotonic anchor onto a freshly accepted **server** snapshot.
    func notePlaybackAnchor(_ pb: RoomPlayback, serverTimeMs: Double?) {
        guard pb.status == "playing" else {
            anchorPosition = nil
            anchorAt = nil
            return
        }
        let age = serverTimeMs
            .map { min(max(($0 - Double(pb.updatedAtMs)) / 1000, 0), 2) } ?? 0
        let oneWay = min(max(rttEwma / 2, 0), 0.25)
        anchorPosition = pb.position + age + oneWay
        anchorAt = DispatchTime.now()
    }

    /// Re-anchors after local optimistic writes to `snapshot.playback`: the
    /// snapshot was written "now", no transit term participates.
    func noteCurrentPlaybackAnchor() {
        guard let pb = snapshot?.playback else { return }
        guard pb.status == "playing" else {
            anchorPosition = nil
            anchorAt = nil
            return
        }
        anchorPosition = pb.position
        anchorAt = DispatchTime.now()
    }

    // MARK: - Persistence of joined rooms

    private func loadSaved() {
        guard let data = try? Data(contentsOf: roomsURL),
              let list = try? RoomJSON.decoder.decode([SavedRoom].self, from: data) else { return }
        saved = list
    }

    private func persist() {
        let list = saved
        let encoder = RoomJSON.encoder
        saveQueue.async { [roomsURL] in
            guard let data = try? encoder.encode(list) else { return }
            try? data.write(to: roomsURL, options: .atomic)
            // rooms.json carries host tokens: keep it private to the user.
            try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: roomsURL.path)
        }
    }

    // MARK: - Connection lifecycle

    /// Attaches to AudioPlayer. Called once at startup; safe to call again.
    func attach(player: AudioPlayer) {
        playerRef = player
        player.roomStreamResolver = { [weak self] track in
            try await self?.streamURL(for: track)
        }
        player.roomCommandHandler = { [weak self] command in
            self?.handlePlayerCommand(command)
        }
        // An expired ticket or a rejected stream surfaces as HTTP 403/503/502:
        // the player asks for the reload mode implied by that status.
        player.roomStreamRetry = { [weak self] trackID, mode in
            self?.reloadRoomStream(trackID: trackID, mode: mode) ?? false
        }
        // Playing a library track locally detaches the room projection.
        player.onLocalUserPlay = { [weak self] in
            self?.deactivate()
        }
    }

    /// Forgets the cached ticket for a track so the next resolve asks the
    /// server for a fresh one.
    func invalidateTicket(for trackID: UUID) {
        tickets.removeValue(forKey: trackID)
    }

    /// Reloads the current room track at the live position. `sameURL` keeps the
    /// ticket and the server-side CDN URL (the origin just needs a moment),
    /// `newTicket` replaces only the local ticket, and `fresh` asks the server
    /// to discard its cached CDN resolution as well.
    private func reloadRoomStream(trackID: UUID, mode: AudioPlayer.RoomStreamReload) -> Bool {
        guard let player = playerRef, let snap = snapshot,
              let track = snap.tracks.first(where: { $0.id == trackID }) else { return false }
        switch mode {
        case .sameURL:
            break
        case .newTicket:
            invalidateTicket(for: trackID)
        case .fresh:
            invalidateTicket(for: trackID)
            freshTicketRequests.insert(trackID)
        }
        player.playRoomTrack(
            track,
            queue: queueTracks,
            position: livePosition,
            autoPlay: snap.playback.status == "playing",
            keepRetryState: true
        )
        return true
    }

    /// Opens the room and starts realtime sync. `join` flag: room was created
    /// elsewhere and has no host token here.
    func activate(_ room: SavedRoom) {
        // Reconnecting to the same room (the "leave -> rejoin" case) keeps the
        // ticket cache: tickets live ~15 min, so the current track's stream is
        // already resolved and the rejoin skips a full ticket round-trip — the
        // main remaining source of rejoin lag. Only a genuine room switch clears.
        if activeRoomID != room.id {
            tickets.removeAll()
        }
        activeRoomID = room.id
        snapshot = nil
        invalidateQueueCache()
        lastQueueRev = nil
        role = room.hostToken != nil ? "host" : "guest"
        lastError = nil
        didNotifyUnavailable = false
        freshTicketRequests.removeAll()
        clearSelection()
        resetConnectionRetry()
        resyncAfterStall = false
        lastCorrectionSeek = nil
        anchorPosition = nil
        anchorAt = nil
        pendingSnap = false
        loadIssuedAt = nil
        connectSocket()
        startBackgroundTimers()
    }

    /// Manual reconnect (from the sidebar): resets the automatic-retry budget
    /// and tries immediately.
    func reconnect() {
        guard activeRoomID != nil else { return }
        resetConnectionRetry()
        didNotifyUnavailable = false
        connectSocket()
    }

    func deactivate() {
        activeRoomID = nil
        snapshot = nil
        invalidateQueueCache()
        lastQueueRev = nil
        listeners = 0
        connection = .offline
        clearSelection()
        socket?.finish()
        socket = nil
        connectAttempt = nil
        resetConnectionRetry()
        resyncAfterStall = false
        lastCorrectionSeek = nil
        anchorPosition = nil
        anchorAt = nil
        pendingSnap = false
        loadIssuedAt = nil
        pingTask?.cancel()
        reconcileTask?.cancel()
        playerRef?.exitRoomMode()
    }

    func leaveActive() {
        deactivate()
    }

    /// Removes a room from the sidebar. A host also deletes it on the server
    /// (that is the whole point of the action), so the request is sent to the
    /// room's own server with its host token. When that request fails the room
    /// stays in the list — the token is the only way to delete it later — and
    /// the error is returned for the caller to show.
    func forget(_ room: SavedRoom) async -> String? {
        if activeRoomID == room.id { deactivate() }
        if let token = room.hostToken, !token.isEmpty {
            do {
                _ = try await requestJSON(
                    "DELETE",
                    path: "/api/v1/rooms/\(room.id)",
                    serverBase: room.base,
                    token: token,
                    timeout: 15
                )
            } catch RoomError.notFound {
                // Already deleted on the server — nothing left to do there.
            } catch {
                return error.localizedDescription
            }
        }
        saved.removeAll { $0.id == room.id }
        persist()
        return nil
    }

    // MARK: - Create / join

    /// Normalizes whatever the user typed into a server base URL. Plain http is
    /// only accepted for local hosts; remote servers must use https.
    static func normalizeServer(_ raw: String) -> String? {
        ServerAddress.normalizeServer(raw)
    }

    /// Creates a room on `serverRaw`. `sources` are link strings (remote pages,
    /// configs) resolved *by the server*; `localTracks` are client-resolved
    /// tracks whose remote links go through /tracks/add and whose audio files
    /// are uploaded. Playback starts automatically when the room has tracks.
    func createRoom(
        serverRaw: String,
        name: String,
        collaborative: Bool,
        sources: [String],
        localTracks: [Track],
        localFiles: [UUID: URL]
    ) async throws -> SavedRoom {
        guard let server = Self.normalizeServer(serverRaw) else { throw RoomError.invalidServer }
        isBusy = true
        defer { isBusy = false }

        let created: [String: Any] = try await requestJSON("POST", path: "/api/v1/rooms", serverBase: server, token: nil, body: [
            "name": name.trimmed.isEmpty ? "Комната" : name.trimmed,
            "collaborative": collaborative,
        ], timeout: 15)
        applyLimits(created, serverBase: server)
        guard let roomObj = created["room"] as? [String: Any],
              let room = RoomJSON.decodeRoom(roomObj),
              let hostToken = created["hostToken"] as? String,
              let share = created["shareURL"] as? String else {
            throw RoomError.server("Сервер вернул неожиданный ответ")
        }
        var savedRoom = SavedRoom(
            id: room.id, name: room.name, serverURL: server, shareURL: share,
            hostToken: hostToken, collaborative: room.collaborative, addedAt: Date(), lastJoinedAt: Date()
        )

        // Seeding the freshly created room can fail halfway. The host token is
        // the only way to delete the room later, so on any failure the room is
        // removed from the server before the error is rethrown instead of being
        // left orphaned.
        do {
            // Remote links: the server parses them (supports playlists/configs and,
            // when SL_ALLOW_LOCAL_FILES is enabled there, server-local paths).
            for source in sources.map({ $0.trimmed }).filter({ !$0.isEmpty }) {
                do {
                    _ = try await requestJSON("POST", path: "/api/v1/rooms/\(room.id)/tracks/addURL", serverBase: server, token: hostToken, body: ["url": source])
                } catch let error as RoomError {
                    // Keep the room usable; report the first failed source.
                    lastError = "Источник «\(source.prefix(40))…»: \(error.errorDescription ?? "ошибка")"
                }
            }

            // Client-resolved tracks: uploads for local audio, /tracks/add for
            // links. A failed upload must not abort the whole create, but it
            // must not disappear either — seedRoom aggregates the reasons into
            // a warning; a failed batch stays fatal (rollback below).
            if let trackWarning = try await seedRoom(
                server: server,
                roomID: room.id,
                token: hostToken,
                tracks: localTracks,
                localFiles: localFiles
            ) {
                lastError = lastError.map { "\($0)\n\(trackWarning)" } ?? trackWarning
            }

            // Start playing if anything landed in the queue.
            if let state = try? await requestJSON("GET", path: "/api/v1/rooms/\(room.id)", serverBase: server, token: hostToken),
               let roomMap = state["room"] as? [String: Any],
               let queue = roomMap["queue"] as? [String], !queue.isEmpty {
                _ = try? await requestJSON("POST", path: "/api/v1/rooms/\(room.id)/play", serverBase: server, token: hostToken, body: [:])
            }
        } catch {
            _ = try? await requestJSON(
                "DELETE",
                path: "/api/v1/rooms/\(room.id)",
                serverBase: server,
                token: hostToken,
                timeout: 10
            )
            throw error
        }

        savedRoom.lastJoinedAt = Date()
        if let idx = saved.firstIndex(where: { $0.id == room.id }) { saved[idx] = savedRoom } else { saved.append(savedRoom) }
        persist()
        activate(savedRoom)
        return savedRoom
    }

    /// Joins via an invite link (from the modal, top bar, drop or deep link).
    func join(link: RoomLink, hostToken: String? = nil) async throws -> SavedRoom {
        isBusy = true
        defer { isBusy = false }
        let token = link.guestToken ?? ""
        guard !token.isEmpty else { throw RoomError.notFound }
        let resp: [String: Any] = try await requestJSON("GET", path: "/api/v1/rooms/\(link.roomID)", serverBase: link.serverURL, token: token, timeout: 10)
        guard let roomObj = resp["room"] as? [String: Any], let room = RoomJSON.decodeRoom(roomObj) else {
            throw RoomError.server("Неожиданный ответ сервера")
        }
        let role = (resp["role"] as? String) ?? "guest"
        var savedRoom = SavedRoom(
            id: room.id, name: room.name, serverURL: link.serverURL,
            shareURL: link.shareURL,
            hostToken: role == "host" ? (hostToken ?? token) : nil,
            collaborative: room.collaborative, addedAt: Date(), lastJoinedAt: Date()
        )
        if let idx = saved.firstIndex(where: { $0.id == room.id }) {
            // Rejoin refreshes tokens/mode but keeps any host token we already stored.
            if savedRoom.hostToken == nil { savedRoom.hostToken = saved[idx].hostToken }
            savedRoom.name = saved[idx].name
            saved[idx] = savedRoom
        } else {
            saved.append(savedRoom)
        }
        persist()
        activate(savedRoom)
        return savedRoom
    }

    // MARK: - User actions (room UI)

    // MARK: Queue selection

    /// Toggles selection of a queue row by its number. With `extendRange`
    /// (Shift-click) the whole range from the last clicked row is selected.
    func toggleSelection(of trackID: UUID, extendRange: Bool = false) {
        let tracks = queueTracks
        if extendRange, let anchor = selectionAnchorID,
           let from = tracks.firstIndex(where: { $0.id == anchor }),
           let to = tracks.firstIndex(where: { $0.id == trackID }) {
            let range = from <= to ? from...to : to...from
            selectedTrackIDs.formUnion(tracks[range].map(\.id))
            return
        }
        if selectedTrackIDs.contains(trackID) {
            selectedTrackIDs.remove(trackID)
            if selectionAnchorID == trackID { selectionAnchorID = nil }
        } else {
            selectedTrackIDs.insert(trackID)
            selectionAnchorID = trackID
        }
    }

    func clearSelection() {
        if !selectedTrackIDs.isEmpty { selectedTrackIDs.removeAll() }
        selectionAnchorID = nil
    }

    /// Track IDs a row action applies to: the whole selection in queue order
    /// when this row is part of it, otherwise just this row.
    func actionTrackIDs(for trackID: UUID) -> [UUID] {
        guard selectedTrackIDs.contains(trackID), selectedTrackIDs.count > 1 else { return [trackID] }
        let ordered = queueTracks.map(\.id).filter { selectedTrackIDs.contains($0) }
        return ordered.count > 1 ? ordered : [trackID]
    }

    /// Selected queue tracks in queue order.
    func selectedTracksInQueue() -> [Track] {
        queueTracks.filter { selectedTrackIDs.contains($0.id) }
    }

    /// Queue tracks for the given IDs, in queue order.
    func tracks(withIDs ids: [UUID]) -> [Track] {
        let wanted = Set(ids)
        return queueTracks.filter { wanted.contains($0.id) }
    }

    /// Drops selected IDs that are no longer present in the shared queue.
    private func pruneSelection() {
        guard !selectedTrackIDs.isEmpty else { return }
        let visible = Set(queueTracks.map(\.id))
        let pruned = selectedTrackIDs.intersection(visible)
        if pruned != selectedTrackIDs { selectedTrackIDs = pruned }
        if let anchor = selectionAnchorID, !visible.contains(anchor) { selectionAnchorID = nil }
    }

    /// Server wall clock now (`local + offset`), in milliseconds. Optimistic
    /// writes must stamp `updatedAtMs` with it: `livePosition` compares the stamp
    /// against the server clock, so a local stamp would fold the raw machine skew
    /// into the playhead.
    private func serverNowMs() -> Int64 {
        Int64((Date().timeIntervalSince1970 + clockOffset) * 1000)
    }

    func playTrack(_ id: UUID) {
        guard canControl else {
            lastError = RoomError.forbidden.errorDescription
            return
        }
        let sid = id.uuidString.lowercased()
        send("play", args: ["trackID": sid])
        // Optimistic projection: start the local item right away; the server
        // broadcast will converge everyone else (and correct any drift).
        // NOTE: read the snapshot into a local copy before writing — reading
        // and writing the same stored property in one expression trips Swift's
        // exclusivity checking (runtime abort).
        guard var snap = snapshot, let track = snap.tracks.first(where: { $0.id == id }) else { return }
        snap.playback = RoomPlayback(
            trackID: sid, status: "playing", position: 0,
            updatedAtMs: serverNowMs(),
            repeatOne: snap.playback.repeatOne
        )
        snapshot = snap
        invalidateQueueCache()
        noteCurrentPlaybackAnchor()
        playerRef?.enterRoomMode()
        playerRef?.playRoomTrack(track, queue: queueTracks, position: 0, autoPlay: true)
        prewarmNextTicket()
        // A track start is a sync event: sample the realized startup latency.
        loadIssuedAt = Date()
        pendingSnap = true
    }

    func togglePlayPause() {
        guard canControl else {
            lastError = RoomError.forbidden.errorDescription
            return
        }
        let playing = snapshot?.playback.status == "playing"
        send(playing ? "pause" : "resume", args: [:])
        if let player = playerRef, player.currentTrack != nil {
            // Freeze the extrapolated position first (Windows does the same):
            // flipping the status alone would leave `position@updatedAt` from the
            // last real mutation, and the live clock would teleport on resume.
            let frozen = livePosition
            if playing {
                player.pauseFromRoom()
                snapshot?.playback.position = frozen
                snapshot?.playback.status = "paused"
            } else {
                player.resumeFromRoom()
                snapshot?.playback.position = frozen
                snapshot?.playback.updatedAtMs = serverNowMs()
                snapshot?.playback.status = "playing"
            }
            noteCurrentPlaybackAnchor()
        }
    }

    func seek(_ seconds: Double) {
        guard canControl else { return }
        send("seek", args: ["position": seconds])
        snapshot?.playback.position = seconds
        snapshot?.playback.updatedAtMs = serverNowMs()
        noteCurrentPlaybackAnchor()
        playerRef?.syncPosition(seconds)
        loadIssuedAt = Date()
        pendingSnap = true
    }

    func next() { send("next", args: [:]) }
    func previous() { send("prev", args: [:]) }

    /// Starts shuffle-and-play for the whole room: the server builds a random
    /// permutation of the queue and playback walks it, while every listener
    /// keeps seeing the original list (exactly like shuffle in the library).
    /// The pick is applied locally right away (the button always gives
    /// feedback) and confirmed by the server; a failed request restores the
    /// previous transport.
    func shuffle() {
        guard canControl else {
            lastError = RoomError.forbidden.errorDescription
            return
        }
        guard let room = activeRoom,
              var snap = snapshot,
              !snap.queue.isEmpty else { return }
        let order = Self.shuffledOrder(snap.queue, avoiding: snap.playback.trackID)
        guard let pick = order.first else { return }
        let previousPlayback = snap.playback
        let previousLivePosition = livePosition

        snap.playback = RoomPlayback(
            trackID: pick, status: "playing", position: 0,
            updatedAtMs: serverNowMs(),
            repeatOne: snap.playback.repeatOne,
            shuffleOrder: order
        )
        snapshot = snap
        invalidateQueueCache()
        noteCurrentPlaybackAnchor()
        if let track = queueTracks.first(where: { $0.serverID == pick }) {
            playerRef?.enterRoomMode()
            playerRef?.playRoomTrack(track, queue: queueTracks, position: 0, autoPlay: true)
            prewarmNextTicket()
            loadIssuedAt = Date()
            pendingSnap = true
        }

        Task { [weak self] in
            guard let self else { return }
            do {
                let resp: [String: Any] = try await self.requestJSON(
                    "POST",
                    path: "/api/v1/rooms/\(room.id)/shuffle",
                    token: room.tokenForControl,
                    body: ["trackID": pick]
                )
                guard self.activeRoomID == room.id else { return }
                if let queue = resp["queue"] as? [String] {
                    self.snapshot?.queue = queue
                    self.invalidateQueueCache()
                    self.playerRef?.syncRoomQueue(self.queueTracks)
                }
                if let raw = resp["playback"] as? [String: Any],
                   let playback = RoomJSON.decodePlayback(raw) {
                    notePlaybackAnchor(playback, serverTimeMs: resp["serverTime"] as? Double)
                    self.applyPlayback(playback, force: false)
                }
            } catch {
                guard self.activeRoomID == room.id else { return }
                var restored = previousPlayback
                if restored.status == "playing" {
                    restored.position = previousLivePosition
                    restored.updatedAtMs = serverNowMs()
                }
                self.snapshot?.playback = restored
                noteCurrentPlaybackAnchor()
                self.applyPlayback(restored, force: true)
                self.lastError = error.localizedDescription
            }
        }
    }

    /// A random permutation of the queue that does not start on the current
    /// entry when an alternative exists, so the control visibly does something.
    private static func shuffledOrder(_ queue: [String], avoiding current: String?) -> [String] {
        var order = queue.shuffled()
        guard order.count > 1, let current, order[0] == current else { return order }
        order.swapAt(0, Int.random(in: 1..<order.count))
        return order
    }

    /// Count + noun agreement for the create-room upload warning.
    private static func filesWord(_ n: Int) -> String {
        let mod10 = n % 10
        let mod100 = n % 100
        let word: String
        if mod10 == 1 && mod100 != 11 { word = "файл" }
        else if (2...4).contains(mod10) && !(12...14).contains(mod100) { word = "файла" }
        else { word = "файлов" }
        return "\(n) \(word)"
    }

    func toggleRepeat() {
        guard canControl else { return }
        guard let snap = snapshot else { return }
        let enabled = !snap.playback.repeatOne
        send("repeat", args: ["enabled": enabled])
        snapshot?.playback.repeatOne = enabled
        playerRef?.setRepeatSilently(enabled)
    }

    func addLink(_ raw: String) {
        let text = raw.trimmed
        guard !text.isEmpty, canControl, let room = activeRoom else { return }
        isBusy = true
        Task { [weak self] in
            guard let self else { return }
            defer { self.isBusy = false }
            do {
                if RoomLink.looksLikeRoomLink(text) {
                    self.lastError = "Это ссылка на комнату — подключитесь к ней отдельно"
                    return
                }
                _ = try await self.requestJSON("POST", path: "/api/v1/rooms/\(room.id)/tracks/addURL", token: room.tokenForControl, body: ["url": text])
            } catch {
                self.lastError = error.localizedDescription
            }
        }
    }

    func removeTrack(_ id: UUID) {
        guard canControl, let room = activeRoom else { return }
        Task { [weak self] in
            _ = try? await self?.requestJSON("DELETE", path: "/api/v1/rooms/\(room.id)/tracks/\(id.uuidString.lowercased())", token: room.tokenForControl)
        }
    }

    /// Bulk removal of the selected tracks ("Удалить" in the selection bar).
    /// Goes through the socket when online, REST otherwise — the server replies
    /// with an authoritative queue broadcast either way.
    func removeTracks(_ ids: [UUID]) {
        guard canControl, !ids.isEmpty else { return }
        let trackIDs = ids.map { $0.uuidString.lowercased() }
        send("removeTracks", args: ["trackIDs": trackIDs])
    }

    /// Drops every track from the server-side room queue (confirmation handled
    /// by the UI before calling).
    func clearQueue() {
        guard canControl else { return }
        send("clearQueue", args: [:])
    }

    // MARK: - Seeding (playlists → queue)

    /// Pushes client-resolved tracks into a room: local audio uploads one by
    /// one, the rest goes through a batched `/tracks/add`. Returns the
    /// aggregated upload warning; throws only when the batch itself failed.
    func seedRoom(server: String, roomID: String, token: String, tracks: [Track], localFiles: [UUID: URL]) async throws -> String? {
        var remoteSeeds: [Track] = []
        var uploadFailures: [String] = []
        for track in tracks {
            if let file = localFiles[track.id] {
                do {
                    _ = try await upload(file: file, track: track, serverBase: server, roomID: roomID, token: token)
                } catch {
                    uploadFailures.append("«\(track.displayTitle)»: \(error.localizedDescription)")
                }
            } else {
                remoteSeeds.append(track)
            }
        }
        var warning: String?
        if !uploadFailures.isEmpty {
            let shown = uploadFailures.prefix(3).joined(separator: "; ")
            let more = uploadFailures.count > 3 ? " и ещё \(uploadFailures.count - 3)" : ""
            warning = "Не загружено \(Self.filesWord(uploadFailures.count)): \(shown)\(more)"
        }
        if !remoteSeeds.isEmpty {
            let payload = try RoomJSON.encoder.encode(["tracks": remoteSeeds])
            let obj = try JSONSerialization.jsonObject(with: payload) as? [String: Any] ?? [:]
            _ = try await requestJSON("POST", path: "/api/v1/rooms/\(roomID)/tracks/add", serverBase: server, token: token, body: obj)
        }
        return warning
    }

    /// Adds the picked playlists' tracks to the active room queue (the "+" in
    /// the room's link field). Reports server rejections through `lastError`
    /// (RootView turns those into toasts) and returns the queued track count.
    func addTracksToActiveRoom(tracks: [Track], localFiles: [UUID: URL]) async -> Int {
        guard canControl, let room = activeRoom else {
            lastError = RoomError.forbidden.errorDescription
            return 0
        }
        guard !tracks.isEmpty else { return 0 }
        isBusy = true
        defer { isBusy = false }
        do {
            if let warning = try await seedRoom(
                server: room.serverURL,
                roomID: room.id,
                token: room.tokenForControl,
                tracks: tracks,
                localFiles: localFiles
            ) {
                lastError = warning
            }
            return tracks.count
        } catch {
            lastError = error.localizedDescription
            return 0
        }
    }

    func copyInvite() {
        guard let room = activeRoom else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(room.shareURL, forType: .string)
    }

    // MARK: - AudioPlayer command routing

    private func handlePlayerCommand(_ command: AudioPlayer.RoomCommand) {
        guard canControl else {
            if case .seek = command {} else { lastError = RoomError.forbidden.errorDescription }
            return
        }
        switch command {
        case .toggle: togglePlayPause()
        case .pause: send("pause", args: [:])
        case .resume: send("resume", args: [:])
        case .next: next()
        case .previous: previous()
        case .seek(let s): seek(s)
        case .toggleRepeat: toggleRepeat()
        }
    }

    /// Commands also reach the server over the socket when online, else REST.
    /// Every call is a playback mutation, so a listener-only room can never
    /// send one (the server enforces the same rule independently).
    private func send(_ name: String, args: [String: Any]) {
        guard canControl else {
            lastError = RoomError.forbidden.errorDescription
            return
        }
        guard let room = activeRoom else { return }
        if let socket, connection == .online {
            socket.send(["type": "cmd", "ref": UUID().uuidString, "name": name, "args": args])
            return
        }
        Task { [weak self] in
            guard let self else { return }
            let path: String
            switch name {
            case "addTracks": path = "/tracks/add"
            default: path = "/\(name)"
            }
            do {
                _ = try await self.requestJSON("POST", path: "/api/v1/rooms/\(room.id)" + path, token: room.tokenForControl, body: args)
            } catch {
                self.lastError = error.localizedDescription
            }
        }
    }

    // MARK: - Stream resolution (AVPlayer entry point)

    /// Returns the server-proxied ticket URL for a room track, refreshing
    /// short-lived tickets in the background. `nil` for non-room tracks.
    func streamURL(for track: Track) async throws -> URL? {
        guard let room = activeRoom, snapshot?.tracks.contains(where: { $0.id == track.id }) == true else { return nil }
        let now = Date()
        if let cached = tickets[track.id], cached.expiry > now.addingTimeInterval(30) {
            return cached.url
        }
        // A retry after a playback failure must also invalidate the server-side
        // cached CDN URL, not just the local ticket.
        let wantsFresh = freshTicketRequests.remove(track.id) != nil
        let freshQuery = wantsFresh ? "&fresh=1" : ""
        let resp: [String: Any] = try await requestJSON(
            "GET",
            path: "/api/v1/rooms/\(room.id)/ticket?trackID=\(track.serverID)\(freshQuery)",
            token: room.tokenForControl
        )
        guard let path = resp["url"] as? String, let expires = resp["expiresIn"] as? Double,
              let absolute = URL(string: room.base + path) else { return nil }
        tickets[track.id] = (absolute, now.addingTimeInterval(max(60, expires - 60)))
        return absolute
    }

    /// Pre-fetches the ticket of the track that follows the current one in the
    /// effective play order, so a track switch opens the stream right away
    /// instead of first waiting a ticket round-trip — the perceived "hang" on
    /// switching. Fire-and-forget; failures just leave the lazy path.
    private func prewarmNextTicket() {
        guard let snap = snapshot, let current = snap.playback.trackID else { return }
        let order = snap.playback.shuffleOrder.isEmpty ? snap.queue : snap.playback.shuffleOrder
        guard let idx = order.firstIndex(of: current), idx + 1 < order.count else { return }
        guard let next = snap.tracks.first(where: { $0.serverID == order[idx + 1] }) else { return }
        Task { [weak self] in _ = try? await self?.streamURL(for: next) }
    }

    // MARK: - Realtime socket

    private func connectSocket() {
        connectWatchdog?.cancel()
        connectWatchdog = nil
        socket?.finish()
        guard let room = activeRoom else { return }
        connection = .connecting
        let sock = RoomSocket(room: room)
        socket = sock
        let attempt = UUID()
        connectAttempt = attempt
        sock.onMessage = { [weak self] message in
            Task { @MainActor in self?.handle(message) }
        }
        sock.onStateChange = { [weak self, weak sock] state in
            Task { @MainActor in
                // Ignore late callbacks from a socket that was already replaced.
                guard let self, let sock, self.socket === sock else { return }
                self.socketStateChanged(state)
            }
        }
        sock.start()

        // URLSession's handshake timeout is not guaranteed to fire on every
        // failure mode (a server can accept TCP and then stay silent), so the
        // attempt gets its own watchdog.
        connectWatchdog = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(Self.connectTimeout * 1_000_000_000))
            guard !Task.isCancelled, let self,
                  self.connectAttempt == attempt, self.socket === sock,
                  self.connection != .online else { return }
            self.connectWatchdog = nil
            sock.finish()
            self.socketStateChanged(.disconnected(reason: "Сервер комнаты не отвечает"))
        }
    }

    private func socketStateChanged(_ state: RoomSocket.State) {
        switch state {
        case .connected:
            connectWatchdog?.cancel()
            connectWatchdog = nil
            reconnectTask?.cancel()
            reconnectTask = nil
            reconnectAttempts = 0
            reconnectDeadline = nil
            pendingPongs.removeAll()
            lastPongAt = Date()
            connection = .online
            lastError = nil
        case .connecting:
            connection = .connecting
        case .disconnected(let reason):
            connection = .offline
            socket = nil
            connectWatchdog?.cancel()
            connectWatchdog = nil
            if let reason, !didNotifyUnavailable {
                didNotifyUnavailable = true
                lastError = reason
            }
            scheduleReconnect()
        }
    }

    /// Schedules one connection attempt at a time with exponential backoff and
    /// jitter. The budget is bounded by both attempt count and total time, so an
    /// offline or unreachable room cannot keep hammering the server forever in
    /// the background. A manual reconnect resets the budget.
    private func scheduleReconnect() {
        guard activeRoomID != nil, connection != .online, reconnectTask == nil else { return }
        if let deadline = reconnectDeadline {
            guard Date() < deadline else {
                giveUpConnecting()
                return
            }
        } else {
            reconnectDeadline = Date().addingTimeInterval(Self.reconnectWindow)
        }
        guard reconnectAttempts < Self.maxReconnectAttempts else {
            giveUpConnecting()
            return
        }
        reconnectAttempts += 1
        let delay = Self.reconnectDelay(attempt: reconnectAttempts)
        reconnectTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            guard !Task.isCancelled, let self else { return }
            self.reconnectTask = nil
            guard self.activeRoomID != nil, self.connection != .online else { return }
            self.connectSocket()
        }
    }

    private func giveUpConnecting() {
        reconnectTask?.cancel()
        reconnectTask = nil
        reconnectDeadline = nil
        connection = .offline
        lastError = "Комната офлайн: сервер не отвечает. Проверьте соединение и нажмите «Переподключиться»"
    }

    /// 1, 2, 4, 8, 16, 30 s with ±20% jitter: clients that lost the same server
    /// do not reconnect in a synchronised burst.
    private static func reconnectDelay(attempt: Int) -> TimeInterval {
        let base = min(pow(2.0, Double(max(0, attempt - 1))), 30.0)
        return base * Double.random(in: 0.8...1.2)
    }

    /// Cancels pending retries/watchdogs; used by activation, deactivation and
    /// manual reconnect.
    private func resetConnectionRetry() {
        reconnectTask?.cancel()
        reconnectTask = nil
        connectWatchdog?.cancel()
        connectWatchdog = nil
        reconnectAttempts = 0
        reconnectDeadline = nil
    }

    /// Drops a half-open socket (no pong for a while) and lets the normal retry
    /// budget take over.
    private func forceDisconnect(reason: String) {
        connection = .offline
        connectWatchdog?.cancel()
        connectWatchdog = nil
        socket?.finish()
        socket = nil
        // No live server authority anymore: drop the armed sync event.
        pendingSnap = false
        loadIssuedAt = nil
        socketStateChanged(.disconnected(reason: reason))
    }

    private func startBackgroundTimers() {
        pingTask?.cancel()
        reconcileTask?.cancel()
        pingTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 15_000_000_000)
                // `return`, not `continue`: a deinitialised store must end the
                // loop, otherwise the timer wakes forever with nobody to serve.
                guard !Task.isCancelled, let self else { return }
                guard self.connection == .online else {
                    self.pendingPongs.removeAll()
                    continue
                }
                // Half-open socket: the network dropped without a close frame.
                if Date().timeIntervalSince(self.lastPongAt) > Self.pingTimeout {
                    self.pendingPongs.removeAll()
                    self.forceDisconnect(reason: "Соединение с комнатой потеряно")
                    continue
                }
                let t = Int64(Date().timeIntervalSince1970 * 1000)
                self.pendingPongs[t] = Date()
                self.socket?.send(["type": "ping", "clientTime": t])
            }
        }
        // Reconcile the local playhead with the server clock once a second
        // while connected (and while the app is playing a room track).
        reconcileTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 1_000_000_000)
                guard !Task.isCancelled, let self else { return }
                self.reconcile()
            }
        }
    }

    /// The live server position plus the measured startup lead: aiming a load
    /// here makes the first audible frame land *on* the shared playhead, not a
    /// ticket-fetch-and-buffer pipeline behind it.
    var roomStartTarget: Double {
        livePosition + min(max(startupEwma, 0), 3)
    }

    /// Event-driven room sync. Alignment happens at join/reconnect/resume/track
    /// switch (the callers aim the load at `roomStartTarget` once); this
    /// one-per-second tick only measures the realized startup latency on the
    /// first audible tick (refining `startupEwma` so the next join aims closer)
    /// and rescues a true pipeline collapse with a cooled seek. It never issues
    /// a routine snap: a corrective seek re-opens the stream and that freeze is
    /// the stutter users reported. Between events it is silent — a steady client
    /// plays at 1x, aligned with everyone anchored on the same server snapshot.
    /// A small residual offset right after a rejoin is the deliberate trade for
    /// gapless audio; the next track change re-anchors.
    private func reconcile() {
        guard connection == .online, let player = playerRef, player.isRoomMode else { return }
        // While the buffer is starved the server clock still advances, so we
        // must not chase it with seeks; mark the pending resync and wait for
        // the stall to clear.
        if player.isStalling {
            resyncAfterStall = true
            return
        }
        guard snapshot?.playback.status == "playing" else { return }
        // One corrective seek the moment playback recovers from a stall.
        let serverPos = livePosition
        if resyncAfterStall {
            resyncAfterStall = false
            if player.isPlaying { player.syncPosition(serverPos) }
            return
        }
        // Only while audio is actually playing locally: during loading, after a
        // failed load, or while paused, syncing the playhead would run the
        // progress timer forward with no sound behind it.
        guard player.isPlaying, !player.isLoading else { return }
        if pendingSnap {
            // Measurement only: fold the realized startup latency into the
            // estimate for the next event. No corrective seek here — a seek is
            // a re-open, and that freeze is the stutter users hear.
            pendingSnap = false
            if let issued = loadIssuedAt {
                let latency = Date().timeIntervalSince(issued)
                if latency < 15 {
                    startupEwma = startupEwma == 0 ? latency : startupEwma * 0.5 + latency * 0.5
                }
                loadIssuedAt = nil
            }
            return
        }
        let drift = serverPos - player.currentTime
        let cooled = lastCorrectionSeek.map { Date().timeIntervalSince($0) >= Self.seekCooldownSecs } ?? true
        if abs(drift) > Self.syncRescueSecs, cooled {
            // Only a genuine collapse (long stall, machine sleep) earns a seek.
            lastCorrectionSeek = Date()
            loadIssuedAt = Date()
            pendingSnap = true
            player.syncPosition(roomStartTarget)
        }
    }

    private func handle(_ message: RoomSocketMessage) {
        switch message.kind {
        case .welcome:
            role = message.role ?? "guest"
            if let room = message.room {
                snapshot = room
                invalidateQueueCache()
                if let rev = message.queueRev { lastQueueRev = rev }
                // Anchor before the projection: `applyPlayback` reads `livePosition`,
                // which must run off the message, not the machine clock.
                notePlaybackAnchor(room.playback, serverTimeMs: message.serverTimeMs)
                applyPlayback(room.playback, force: true)
                // Kick the ping cycle immediately (instead of waiting for the 15 s
                // loop) so the RTT estimate that feeds the anchor's transit term
                // lands within one round trip of the join.
                if room.playback.status == "playing" {
                    let t = Int64(Date().timeIntervalSince1970 * 1000)
                    pendingPongs[t] = Date()
                    socket?.send(["type": "ping", "clientTime": t])
                }
            }
            if let n = message.listeners { listeners = n }
            pruneSelection()
        case .state:
            // A retransmitted/out-of-order snapshot must not roll the queue back.
            if let rev = message.queueRev, let last = lastQueueRev, rev < last { return }
            if let rev = message.queueRev { lastQueueRev = rev }
            guard var snap = snapshot else { return }
            if let pb = message.playback {
                snap.playback = pb
                if let q = message.queueIDs { snap.queue = q }
                snapshot = snap
                invalidateQueueCache()
                notePlaybackAnchor(pb, serverTimeMs: message.serverTimeMs)
                applyPlayback(pb, force: false)
            }
            if let n = message.listeners { listeners = n }
            pruneSelection()
        case .queue:
            if let rev = message.queueRev, let last = lastQueueRev, rev < last { return }
            if let rev = message.queueRev { lastQueueRev = rev }
            guard var snap = snapshot else { return }
            if let tracks = message.tracks { snap.tracks = tracks }
            if let q = message.queueIDs { snap.queue = q }
            snapshot = snap
            invalidateQueueCache()
            playerRef?.syncRoomQueue(queueTracks)
            pruneSelection()
            if let parsed = message.playback {
                notePlaybackAnchor(parsed, serverTimeMs: message.serverTimeMs)
                applyPlayback(parsed, force: false)
            }
        case .presence:
            listeners = message.listeners ?? listeners
        case .pong:
            lastPongAt = Date()
            if let ct = message.raw["clientTime"] as? Double, let st = message.serverTimeMs,
               let sentAt = pendingPongs.removeValue(forKey: Int64(ct)) {
                let rtt = Date().timeIntervalSince(sentAt)
                let nowLocal = Date().timeIntervalSince1970
                // Offset so that serverTime ≈ nowLocal + offset at the moment the
                // pong landed; midpoint-corrected estimate of the one-way delay.
                let offset = st / 1000 - (nowLocal - rtt / 2)
                // The anchor only needs the RTT (half of it is the one-way transit);
                // `clockOffset` stays for ticket diagnostics and the no-anchor fallback.
                rttEwma = rttEwma == 0 ? rtt : rttEwma * 0.7 + rtt * 0.3
                clockOffset = clockOffset == 0 ? offset : clockOffset * 0.7 + offset * 0.3
            }
        case .ack:
            break
        case .error:
            if let code = message.raw["code"] as? String, code == "room_deleted" {
                lastError = "Комната удалена сервером"
                if let id = activeRoomID {
                    saved.removeAll { $0.id == id }
                    persist()
                }
                deactivate()
                return
            }
            if let text = message.errorMessage, !text.isEmpty {
                // extract_failed / forbidden / rate_limited и пр.
                lastError = text
            }
        }
    }

    // MARK: - Player projection

    /// Projects the authoritative server transport onto the local player.
    private func applyPlayback(_ pb: RoomPlayback, force: Bool) {
        guard let player = playerRef else { return }
        // The room owns transport controls even when its queue is empty: without
        // this, a repeat click in an empty room would only flip the local flag
        // and never reach the server (or other participants).
        player.enterRoomMode()
        // Repeat is a room-wide flag independent of the current item, so it is
        // applied first: the early exits below (empty room, track change) must
        // not leave everyone else's indicator stale.
        if pb.repeatOne != player.isRepeatEnabled {
            player.setRepeatSilently(pb.repeatOne)
        }
        let targetID = pb.trackID.flatMap { UUID(uuidString: $0) }
        let target = targetID.flatMap { id in snapshot?.tracks.first { $0.id == id } }

        // Track change: reload the item at the synced position.
        if let target, player.currentTrack?.id != target.id {
            // The new item starts from a clean buffering slate.
            resyncAfterStall = false
            player.enterRoomMode()
            // Aim at the live position plus the measured startup lead so the
            // first audible frame lands on the shared playhead. No corrective
            // seek follows: any small residual is traded for gapless audio and
            // re-anchors on the next track change.
            let start = pb.status == "playing" ? roomStartTarget : pb.position
            player.playRoomTrack(target, queue: queueTracks, position: start, autoPlay: pb.status == "playing")
            prewarmNextTicket()
            if pb.status == "playing" {
                loadIssuedAt = Date()
                pendingSnap = true
            }
            return
        }
        if target == nil {
            if player.currentTrack != nil { player.stop() }
            return
        }
        player.enterRoomMode()
        player.syncRoomQueue(queueTracks)
        let serverPos = pb.status == "playing" ? livePosition : pb.position
        // A starved buffer must not receive corrective seeks; mark the single
        // resync for when the stall clears, but still apply transport state
        // changes (pause/stop) right away — those are the server's commands,
        // not drift corrections. (The track-change reload above is allowed for
        // the same reason: it rebuilds the item.)
        let deferSeeks = player.isStalling
        if deferSeeks { resyncAfterStall = true }
        switch pb.status {
        case "playing":
            // A load/retry is already in flight: do not restart it from zero.
            if player.isLoading { return }
            if !player.isPlaying {
                // Resume is a sync event: aim, arm, play.
                if !deferSeeks {
                    loadIssuedAt = Date()
                    pendingSnap = true
                    player.syncPosition(roomStartTarget)
                }
                player.resumeFromRoom()
            } else if abs(player.currentTime - serverPos) > Self.syncRescueSecs,
                      lastCorrectionSeek.map({ Date().timeIntervalSince($0) >= Self.seekCooldownSecs }) ?? true {
                // Same-track echo while playing: only a gross mismatch earns a seek.
                if !deferSeeks {
                    lastCorrectionSeek = Date()
                    loadIssuedAt = Date()
                    pendingSnap = true
                    player.syncPosition(roomStartTarget)
                }
            }
        case "stopped":
            if player.isPlaying { player.pauseFromRoom() }
            if !deferSeeks { player.syncPosition(0) }
        default: // paused
            if player.isPlaying { player.pauseFromRoom() }
            if !deferSeeks, abs(player.currentTime - pb.position) > 2.5 { player.syncPosition(pb.position) }
        }
        _ = force
    }

    // MARK: - REST plumbing

    /// Uploads a local audio file; the server stores it and appends a track.
    func upload(file: URL, track: Track, serverBase: String, roomID: String, token: String) async throws -> [String: Any] {
        let attrs = try? FileManager.default.attributesOfItem(atPath: file.path)
        let size = (attrs?[.size] as? Int64) ?? 0
        // The server advertises its cap in /api/v1/info; fall back to the
        // historical 100 MB when the field is missing.
        let limitMB = await resolveUploadLimit(serverBase: serverBase)
        let limitBytes = limitMB * 1024 * 1024
        guard size < limitBytes else {
            throw RoomError.tooLarge("Файл «\(track.displayTitle)» больше \(limitMB) МБ — на сервер не загружен")
        }
        guard let url = Self.uploadURL(base: serverBase, roomID: roomID, track: track) else { throw RoomError.invalidServer }
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        request.setValue(Self.mimeFor(file), forHTTPHeaderField: "Content-Type")
        let (data, response) = try await session.upload(for: request, fromFile: file)
        try Self.validate(data, response)
        return (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
    }

    private static func uploadURL(base: String, roomID: String, track: Track) -> URL? {
        var comps = URLComponents(string: base + "/api/v1/rooms/\(roomID)/upload")
        let seconds = track.duration.map { String(Int($0.rounded())) } ?? "0"
        comps?.queryItems = [
            URLQueryItem(name: "title", value: track.displayTitle),
            URLQueryItem(name: "artist", value: track.artist),
            URLQueryItem(name: "duration", value: seconds),
        ]
        return comps?.url
    }

    private static func mimeFor(_ url: URL) -> String {
        switch url.pathExtension.lowercased() {
        case "mp3": return "audio/mpeg"
        case "m4a", "m4b", "mp4": return "audio/mp4"
        case "flac": return "audio/flac"
        case "wav": return "audio/wav"
        case "ogg", "oga": return "audio/ogg"
        case "opus": return "audio/opus"
        case "aiff", "aif", "aifc": return "audio/aiff"
        default: return "application/octet-stream"
        }
    }

    /// Issues a JSON request. When `serverBase` is nil the active room's
    /// server is used.
    @discardableResult
    func requestJSON(
        _ method: String,
        path: String,
        serverBase: String? = nil,
        token: String?,
        body: [String: Any]? = nil,
        timeout: TimeInterval? = nil
    ) async throws -> [String: Any] {
        let base = serverBase ?? activeRoom?.base ?? ""
        guard let url = URL(string: base + path) else { throw RoomError.invalidServer }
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
            throw RoomError.network("сервер не ответил вовремя")
        } catch is CancellationError {
            throw CancellationError()
        }
        try Self.validate(data, response)
        if data.isEmpty { return [:] }
        return (try? JSONSerialization.jsonObject(with: data) as? [String: Any]) ?? [:]
    }

    /// Shared with the create flow (which needs an explicit base).
    func probeServer(_ raw: String) async throws -> [String: Any] {
        guard let base = Self.normalizeServer(raw) else { throw RoomError.invalidServer }
        let resp: [String: Any] = try await requestJSON("GET", path: "/api/v1/info", serverBase: base, token: nil, body: nil, timeout: 8)
        guard (resp["product"] as? String) == "soundlink-server" else {
            throw RoomError.server("По этому адресу не сервер SoundLink")
        }
        applyLimits(resp, serverBase: base)
        if uploadLimitMB[base] == nil {
            uploadLimitMB[base] = Self.defaultUploadLimitMB
        }
        return resp
    }

    // MARK: - Server limits

    /// Stores the upload cap advertised by `/api/v1/info` for one server.
    private func applyLimits(_ resp: [String: Any], serverBase: String) {
        guard let limits = resp["limits"] as? [String: Any] else { return }
        if let mb = limits["maxUploadMB"] as? Int, mb > 0 {
            uploadLimitMB[serverBase] = Int64(mb)
        } else if let mb = limits["maxUploadMB"] as? Double, mb > 0 {
            uploadLimitMB[serverBase] = Int64(mb)
        }
    }

    /// Upload cap for a server, fetched lazily from `/api/v1/info` when the
    /// address was not probed yet. A server that does not advertise a cap gets
    /// the default cached as well, so later uploads cost no extra request.
    private func resolveUploadLimit(serverBase: String) async -> Int64 {
        if let known = uploadLimitMB[serverBase] { return known }
        guard let resp = try? await requestJSON("GET", path: "/api/v1/info", serverBase: serverBase, token: nil, timeout: 8) else {
            // Network failure: do not cache, retry with the next upload.
            return Self.defaultUploadLimitMB
        }
        applyLimits(resp, serverBase: serverBase)
        let value = uploadLimitMB[serverBase] ?? Self.defaultUploadLimitMB
        uploadLimitMB[serverBase] = value
        return value
    }

    private static func validate(_ data: Data, _ response: URLResponse) throws {
        guard let http = response as? HTTPURLResponse else {
            throw RoomError.network("нет ответа HTTP")
        }
        switch http.statusCode {
        case 200..<300: return
        case 404: throw RoomError.notFound
        case 403:
            // Preserve the server's explanation (e.g. local files disabled)
            // instead of a generic "forbidden".
            let message = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]).flatMap { $0?["message"] as? String }
            throw RoomError.server(message ?? "Недостаточно прав: комната управляется только хостом")
        case 429: throw RoomError.server("Слишком много запросов — попробуйте позже")
        default:
            let message = (try? JSONSerialization.jsonObject(with: data) as? [String: Any]).flatMap { $0?["message"] as? String }
            throw RoomError.server(message ?? "Ошибка сервера (HTTP \(http.statusCode))")
        }
    }
}

extension SavedRoom {
    /// Host token when we have it, else the guest token the room was joined with.
    var tokenForControl: String { hostToken ?? guestToken }
}
