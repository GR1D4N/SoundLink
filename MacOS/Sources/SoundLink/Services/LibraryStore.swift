import AppKit
import Foundation
import Observation
import UniformTypeIdentifiers

@MainActor
@Observable
final class LibraryStore {
    struct Toast: Identifiable, Equatable {
        let id = UUID()
        let text: String
        let isError: Bool
    }

    /// Request to show the "add to playlist" picker for the given tracks.
    struct PlaylistPrompt: Identifiable, Equatable {
        let id = UUID()
        let trackIDs: [UUID]
        /// Pre-filled name for the "new playlist" field (e.g. the title of an imported playlist).
        var suggestedNewName: String = ""
    }

    /// Request to show the title/artist editor for a single track.
    struct TrackEditPrompt: Identifiable, Equatable {
        let id = UUID()
        let trackID: UUID
    }

    private(set) var library: Library {
        didSet { invalidateViewCache() }
    }
    /// Bumped whenever the list visible in the content view may have changed: any library
    /// mutation, playlist switch or the applied (debounced) search query.
    private(set) var viewRevision: Int = 0
    /// Trimmed search query actually applied to the visible list (updated after debounce).
    private(set) var appliedSearchQuery: String = ""
    var selectedPlaylistID: UUID? {
        didSet {
            if oldValue != selectedPlaylistID {
                selectedRoomID = nil
                selectedStreamID = nil
                clearSelection()
                clearPlaylistSelection()
                invalidateViewCache()
            }
        }
    }
    /// The room currently open in the content area. Mutually exclusive with the
    /// playlist selection (`selectedPlaylistID`); nil shows the library.
    var selectedRoomID: String?
    /// The live stream currently open in the content area (listener view).
    var selectedStreamID: String?
    var searchText: String = "" {
        didSet {
            guard oldValue != searchText else { return }
            clearSelection()
            if searchText.trimmed.isEmpty {
                // Clearing the field shows the full list immediately.
                applySearchNow()
            } else {
                scheduleSearchDebounce()
            }
        }
    }
    private(set) var isAdding: Bool = false
    private(set) var toast: Toast?
    /// Last `library.json` save failure. Persistence errors are surfaced as a
    /// toast plus this state flag instead of dying on a crash dialog or being
    /// silently dropped.
    private(set) var lastSaveError: String?
    /// False until the background initial `library.json` load has been applied.
    private(set) var isLibraryLoaded: Bool = false
    /// Tracks currently checked via their numbers in the content list.
    var selectedTrackIDs: Set<UUID> = [] {
        didSet { selectionRevision &+= 1 }
    }
    private(set) var selectionAnchorID: UUID?
    /// Playlists checked with Shift-click in the sidebar for one batch export. Independent
    /// of `selectedPlaylistID` (the playlist currently open in the content view).
    var selectedPlaylistIDs: Set<UUID> = []
    /// Draft of the sticky top-bar link field; shared so a file/folder drop anywhere in the
    /// window can fill it in.
    var linkInput: String = ""
    /// Bumped after a drop so the top bar moves keyboard focus into the link field.
    var linkFocusRequest: UUID = UUID()
    var pendingPlaylistPrompt: PlaylistPrompt?
    var pendingTrackEdit: TrackEditPrompt?
    /// Used by headless dev hooks so importing links does not block on the picker sheet.
    var suppressPlaylistPrompt = false

    @ObservationIgnored private var toastTask: Task<Void, Never>?
    @ObservationIgnored private var searchDebounceTask: Task<Void, Never>?
    @ObservationIgnored private var saveDebounceTask: Task<Void, Never>?
    @ObservationIgnored private var needsSave = false
    @ObservationIgnored private let saveQueue = DispatchQueue(label: "com.soundlink.library-save", qos: .utility)
    @ObservationIgnored private var terminationObserver: NSObjectProtocol?
    @ObservationIgnored private var loadTask: Task<Void, Never>?
    @ObservationIgnored private var selectionRevision: Int = 0
    @ObservationIgnored private var cachedSelectedOrder: (viewRevision: Int, selectionRevision: Int, ids: [UUID])?
    /// Called with track IDs removed from the library so caches (e.g. the player's resolved
    /// stream URL cache) can evict them immediately.
    @ObservationIgnored var onTracksRemoved: ((Set<UUID>) -> Void)?

    // O(1) indices into `library.tracks`, kept in sync on every mutation.
    @ObservationIgnored private var trackIndexByID: [UUID: Int] = [:]
    @ObservationIgnored private var trackIndexByLink: [String: Int] = [:]
    @ObservationIgnored private var searchKeysByID: [UUID: String] = [:]
    @ObservationIgnored private var indicesValid = false

    // Cached list for the content view, rebuilt only when `viewRevision` changes.
    @ObservationIgnored private var cachedView: TrackListView?

    /// Lightweight row reference for `ForEach` (no per-render `Array(enumerated())` copy).
    struct TrackListRow: Identifiable {
        let id: UUID
        let index: Int
    }

    /// Everything the content view derives from the library and selection/search inputs.
    struct TrackListView {
        let tracks: [Track]
        let rows: [TrackListRow]
        let totalDuration: Double
        let idSet: Set<UUID>
        let revision: Int
    }

    init() {
        AppPaths.ensureDirectories()
        // Touch the VK client early so legacy `vk_auth.json` credentials are wiped on launch,
        // even before the first VK link is added.
        _ = VKMusic.shared
        self.library = Library()
        startLoadingLibrary()
        terminationObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.willTerminateNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.flushPendingSaveAndWait()
            }
        }
    }

    // MARK: - View cache / indices / search debounce

    private func invalidateViewCache() {
        cachedView = nil
        viewRevision &+= 1
    }

    private func scheduleSearchDebounce() {
        searchDebounceTask?.cancel()
        searchDebounceTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 180_000_000)
            guard !Task.isCancelled else { return }
            self?.applySearchNow()
        }
    }

    private func applySearchNow() {
        searchDebounceTask?.cancel()
        searchDebounceTask = nil
        let query = searchText.trimmed
        guard appliedSearchQuery != query else { return }
        appliedSearchQuery = query
        invalidateViewCache()
    }

    /// Applies a search query immediately (headless dev hooks cannot wait for the debounce).
    func setSearchImmediately(_ text: String) {
        if searchText != text { searchText = text }
        applySearchNow()
    }

    private func rebuildTrackIndices() {
        let count = library.tracks.count
        trackIndexByID.removeAll(keepingCapacity: true)
        trackIndexByLink.removeAll(keepingCapacity: true)
        searchKeysByID.removeAll(keepingCapacity: true)
        trackIndexByID.reserveCapacity(count)
        trackIndexByLink.reserveCapacity(count)
        searchKeysByID.reserveCapacity(count)
        for (index, track) in library.tracks.enumerated() {
            trackIndexByID[track.id] = index
            let key = LibraryStore.canonicalLinkKey(track.sourceURL)
            if trackIndexByLink[key] == nil { trackIndexByLink[key] = index }
            searchKeysByID[track.id] = LibraryStore.searchKey(for: track)
        }
        indicesValid = true
    }

    private func ensureTrackIndices() {
        if !indicesValid { rebuildTrackIndices() }
    }

    private func trackIndex(for id: UUID) -> Int? {
        ensureTrackIndices()
        guard let index = trackIndexByID[id] else { return nil }
        if library.tracks.indices.contains(index), library.tracks[index].id == id {
            return index
        }
        rebuildTrackIndices()
        guard let rebuilt = trackIndexByID[id],
              library.tracks.indices.contains(rebuilt),
              library.tracks[rebuilt].id == id else { return nil }
        return rebuilt
    }

    nonisolated private static func searchKey(for track: Track) -> String {
        (track.displayTitle + "\n" + track.artist).lowercased()
    }

    /// Cached tracks/rows/total duration for the content view. The getter reads the
    /// observable `viewRevision`, so SwiftUI re-evaluates only when the list actually changes.
    var trackListView: TrackListView {
        let revision = viewRevision
        if let cached = cachedView, cached.revision == revision {
            return cached
        }
        let built = buildTrackListView(revision: revision)
        cachedView = built
        return built
    }

    private func buildTrackListView(revision: Int) -> TrackListView {
        ensureTrackIndices()
        let base: [Track]
        if let playlist = selectedPlaylist {
            base = playlist.trackIDs.compactMap { id in
                guard let index = trackIndexByID[id],
                      library.tracks.indices.contains(index),
                      library.tracks[index].id == id else { return nil }
                return library.tracks[index]
            }
        } else {
            base = library.tracks.sorted { $0.addedAt > $1.addedAt }
        }

        let query = appliedSearchQuery
        let tracks: [Track]
        let totalDuration: Double
        if query.isEmpty {
            tracks = base
            totalDuration = base.reduce(0.0) { $0 + ($1.duration ?? 0) }
        } else {
            let needle = query.lowercased()
            var filtered: [Track] = []
            var duration = 0.0
            for track in base {
                let key = searchKeysByID[track.id] ?? LibraryStore.searchKey(for: track)
                if key.contains(needle) {
                    filtered.append(track)
                    duration += track.duration ?? 0
                }
            }
            tracks = filtered
            totalDuration = duration
        }

        let rows = tracks.enumerated().map { TrackListRow(id: $0.element.id, index: $0.offset) }
        var idSet = Set<UUID>()
        idSet.reserveCapacity(tracks.count)
        for track in tracks { idSet.insert(track.id) }
        return TrackListView(
            tracks: tracks,
            rows: rows,
            totalDuration: totalDuration,
            idSet: idSet,
            revision: revision
        )
    }

    // MARK: - Persistence

    private func startLoadingLibrary() {
        let url = AppPaths.libraryURL
        loadTask = Task { @MainActor [weak self] in
            let loaded = await Task.detached(priority: .userInitiated) {
                LibraryPersistence.load(from: url)
            }.value
            guard let self else { return }
            self.finishLoadingLibrary(loaded)
        }
    }

    /// Waits until the background initial load has been applied to the main actor state.
    func waitUntilLoaded() async {
        while !isLibraryLoaded {
            guard let task = loadTask else { break }
            await task.value
        }
    }

    private func finishLoadingLibrary(_ loaded: LibraryPersistence.LoadedLibrary) {
        loadTask = nil
        if let quarantined = loaded.movedCorruptFile {
            // The user must learn why the library looks empty: the unreadable
            // file was preserved on disk instead of being overwritten.
            showToast("Файл библиотеки повреждён — копия сохранена: \(quarantined.lastPathComponent). Библиотека начата пустой", error: true)
            isLibraryLoaded = true
            return
        }
        guard loaded.didLoad else {
            isLibraryLoaded = true
            return
        }
        library = loaded.library
        rebuildTrackIndices()
        isLibraryLoaded = true
        pruneArtworkCache()
        if loaded.changed || loaded.hadNestedPlaylists { save() }
        if loaded.missingLocal > 0 {
            if loaded.missingLocal == 1 {
                showToast("Файл не найден — трек удалён из библиотеки", error: true)
            } else {
                showToast("Файлы не найдены — удалено треков: \(loaded.missingLocal)", error: true)
            }
        }
    }

    /// Moved to `LibraryPersistence`; kept here so call sites (views and the player) keep working.
    nonisolated static func localFileURL(for track: Track) -> URL? {
        LibraryPersistence.localFileURL(for: track)
    }

    nonisolated static func isLocalTrack(_ track: Track) -> Bool {
        LibraryPersistence.isLocalTrack(track)
    }

    /// True when the track is local and its file is still present on disk.
    nonisolated static func localFileExists(_ track: Track) -> Bool {
        LibraryPersistence.localFileExists(track)
    }

    /// Normalized identity of a link used to avoid storing the same track twice.
    nonisolated static func canonicalLinkKey(_ raw: String) -> String {
        LibraryPersistence.canonicalLinkKey(raw)
    }

    /// Coalesces rapid mutations and writes `library.json` off the main thread after a short
    /// debounce. Call `flushPendingSaveAndWait()` on termination / before a headless exit.
    private func save() {
        needsSave = true
        saveDebounceTask?.cancel()
        saveDebounceTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 350_000_000)
            guard !Task.isCancelled else { return }
            self?.flushPendingSave()
        }
    }

    /// Starts writing the latest library snapshot on the serial background queue.
    func flushPendingSave() {
        saveDebounceTask?.cancel()
        saveDebounceTask = nil
        guard needsSave else { return }
        needsSave = false
        let snapshot = library
        let url = AppPaths.libraryURL
        saveQueue.async { [weak self] in
            do {
                try LibraryPersistence.write(snapshot, to: url)
            } catch {
                // No silent try?: record and toast the failure (the .bak keeps
                // the previous library recoverable).
                NSLog("SoundLink: failed to save library.json: \(error)")
                Task { @MainActor [weak self] in
                    self?.noteSaveError(error)
                }
            }
        }
    }

    /// Synchronous flush used on app termination and by headless tests that call `exit(0)`.
    /// Always drains queued background writes so a just-started async save cannot be lost.
    func flushPendingSaveAndWait() {
        saveDebounceTask?.cancel()
        saveDebounceTask = nil
        let snapshot = needsSave ? library : nil
        needsSave = false
        let url = AppPaths.libraryURL
        // Barrier-async + timed semaphore instead of `sync`: waiting on an
        // unbounded disk write during termination could hang the app forever
        // (and `sync` from the main actor is exactly how such deadlocks grow).
        // Two seconds covers a healthy write; beyond that we log and let the OS
        // reap the process — the previous file plus `.bak` remain intact.
        let done = DispatchSemaphore(value: 0)
        saveQueue.async(flags: .barrier) {
            defer { done.signal() }
            guard let snapshot else { return }
            do {
                try LibraryPersistence.write(snapshot, to: url)
            } catch {
                NSLog("SoundLink: library flush at termination failed: \(error)")
            }
        }
        if done.wait(timeout: .now() + 2) == .timedOut {
            NSLog("SoundLink: library save still running 2s after termination; continuing")
        }
    }

    private func noteSaveError(_ error: Error) {
        let message = "Не удалось сохранить библиотеку: \(error.localizedDescription)"
        lastSaveError = message
        showToast(message, error: true)
    }

    // MARK: - View data

    var selectedPlaylist: Playlist? {
        guard let id = selectedPlaylistID else { return nil }
        return library.playlists.first { $0.id == id }
    }

    var currentTitle: String {
        selectedPlaylist?.name ?? "ALL TRACK’S"
    }

    func track(with id: UUID) -> Track? {
        guard let index = trackIndex(for: id) else { return nil }
        return library.tracks[index]
    }

    /// Tracks in the current view, built once per library/playlist/search change.
    var tracksInCurrentView: [Track] {
        trackListView.tracks
    }

    /// Drops selected IDs that are no longer visible in the current view.
    func pruneSelectionToVisible() {
        guard !selectedTrackIDs.isEmpty || selectionAnchorID != nil else { return }
        pruneSelection(keeping: trackListView.idSet)
    }

    /// Playlists in library order.
    func orderedPlaylists() -> [Playlist] {
        library.playlists
    }

    // MARK: - Top-bar input / window file drops

    /// Fills the top link field with dropped file/folder paths and focuses it. Several dropped
    /// items are kept one per line; the top bar submits each line in order.
    @discardableResult
    func acceptDroppedFileURLs(_ urls: [URL]) -> Bool {
        var seen = Set<String>()
        let paths = urls.filter(\.isFileURL).map(\.path).filter { !$0.isEmpty && seen.insert($0).inserted }
        guard !paths.isEmpty else { return false }
        linkInput = paths.joined(separator: "\n")
        linkFocusRequest = UUID()
        if paths.count > 1 {
            showToast("В поле ссылки добавлено путей: \(paths.count). Нажмите + или Enter")
        }
        return true
    }

    /// Link-field contents split into individual inputs (a drop can fill several lines).
    static func linkInputItems(from raw: String) -> [String] {
        raw.split(whereSeparator: \.isNewline).map { String($0).trimmed }.filter { !$0.isEmpty }
    }

    // MARK: - Import

    func importLink(_ raw: String) async {
        let input = raw.trimmed
        guard !input.isEmpty else { return }
        await waitUntilLoaded()
        guard !isAdding else { return }
        isAdding = true
        defer { isAdding = false }

        guard let url = LinkExtractor.extractURL(from: input) else {
            showToast("Не удалось распознать ссылку", error: true)
            return
        }

        do {
            // Local directory: every valid config inside and every supported audio file
            // (recursively) are imported together.
            if let directory = LibraryStore.existingDirectory(url) {
                try await importDirectory(directory)
                return
            }
            // A SoundLink config (local .link or legacy .lp/.json or a direct config link) is imported as a
            // library/playlist config instead of being sent through audio extraction.
            if let configData = try await ConfigTransfer.loadConfigIfPresent(from: url) {
                try await importConfig(configData)
                return
            }
            let result = try await LinkExtractor.fetch(url: url)
            applyExtractResult(result)
        } catch is CancellationError {
            // ignore
        } catch {
            showToast(error.localizedDescription, error: true)
        }
    }

    private func applyExtractResult(_ result: ExtractResult) {
        switch result {
        case .track(let extracted):
            let (track, isNew) = addExtractedTrack(extracted)
            save()
            flushPendingSave()
            showToast(isNew ? "Добавлено: \(track.displayTitle)" : "Этот трек уже есть в библиотеке")
            presentPlaylistPicker(for: [track.id])
        case .playlist(let name, let items, _):
            guard !items.isEmpty else {
                showToast("В плейлисте нет треков", error: true)
                return
            }
            var ids: [UUID] = []
            var seen = Set<UUID>()
            for item in items {
                let (track, _) = addExtractedTrack(item)
                if seen.insert(track.id).inserted { ids.append(track.id) }
            }
            save()
            flushPendingSave()
            showToast("Треки из «\(name)»: \(ids.count) \(tracksWord(ids.count))")
            if suppressPlaylistPrompt {
                // Headless tests keep the old behaviour: create the playlist right away.
                createPlaylistAndAdd(named: name, trackIDs: ids)
            } else {
                // Same picker as for a single track: existing playlists (any number) and/or
                // a new playlist whose name field is pre-filled with the imported title.
                presentPlaylistPicker(for: ids, suggestedName: name)
            }
        }
    }

    // MARK: - Import from a room

    /// Adds tracks mirrored from a room queue to the library using the standard
    /// import rules: dedupe by canonical link, refresh missing metadata, toast,
    /// then open the usual "add to playlist" picker. Server-side uploads have no
    /// local audio and are skipped.
    @discardableResult
    func addRoomTracksToLibrary(_ tracks: [Track]) -> [UUID] {
        guard !tracks.isEmpty else { return [] }
        var ids: [UUID] = []
        var seen = Set<UUID>()
        var skipped = 0
        var newCount = 0
        for track in tracks {
            guard let extracted = LibraryStore.roomTrackExtract(track) else {
                skipped += 1
                continue
            }
            let (added, isNew) = addExtractedTrack(extracted)
            if isNew { newCount += 1 }
            if seen.insert(added.id).inserted { ids.append(added.id) }
        }
        guard !ids.isEmpty else {
            showToast("Загруженные в комнату файлы нельзя добавить в библиотеку", error: true)
            return []
        }
        save()
        flushPendingSave()

        let skippedNote = skipped > 0 ? ", пропущено загрузок: \(skipped)" : ""
        if ids.count == 1, let only = ids.first, let track = self.track(with: only) {
            if newCount == 0 {
                showToast("Этот трек уже есть в библиотеке\(skippedNote)")
            } else {
                showToast("Добавлено: \(track.displayTitle)\(skippedNote)")
            }
        } else if newCount == 0 {
            showToast("Эти треки уже есть в библиотеке\(skippedNote)")
        } else {
            showToast("Добавлено: \(ids.count) \(tracksWord(ids.count))\(skippedNote)")
        }
        presentPlaylistPicker(for: ids)
        return ids
    }

    /// Room rows share the Track schema; only relative server paths (uploads)
    /// cannot be played locally, so they never reach the library.
    private static func roomTrackExtract(_ track: Track) -> ExtractedTrack? {
        let link = track.sourceURL.trimmed
        guard !link.isEmpty, link.contains("://") else { return nil }
        if let source = track.source, source.caseInsensitiveCompare("Upload") == .orderedSame {
            return nil
        }
        return ExtractedTrack(
            title: track.title,
            artist: track.artist,
            duration: track.duration,
            sourceURL: link,
            streamURL: track.streamURL,
            thumbnailURL: track.thumbnailURL,
            source: track.source,
            isDirect: track.isDirect
        )
    }

    /// Returns the standardized URL when it points at an existing local directory.
    nonisolated static func existingDirectory(_ url: URL) -> URL? {
        guard url.isFileURL else { return nil }
        let standardized = url.standardizedFileURL
        var isDirectory: ObjCBool = false
        guard FileManager.default.fileExists(atPath: standardized.path, isDirectory: &isDirectory),
              isDirectory.boolValue else { return nil }
        return standardized
    }

    private func directoryDisplayName(_ directory: URL) -> String {
        let raw = directory.lastPathComponent.trimmed
        return raw.isEmpty || raw == "/" ? "Локальная папка" : raw
    }

    private func tracksWord(_ n: Int) -> String {
        let mod10 = n % 10
        let mod100 = n % 100
        if mod10 == 1 && mod100 != 11 { return "трек" }
        if (2...4).contains(mod10) && !(12...14).contains(mod100) { return "трека" }
        return "треков"
    }

    // MARK: - Config import (SoundLink .link / legacy .lp / .json)

    private struct ConfigBatchResult {
        var newTracks = 0
        var resolvedIDs: [UUID] = []
        var pickerIDs: [UUID] = []
        var playlistsTouched = 0
        var configsWithAutoPlaylists = 0
        var skipped = 0
        var changed = false
    }

    /// Applies one or several decoded configs to the library in a single pass: dedupes tracks
    /// by canonical link, auto-adds/merges playlists for library/playlist configs and
    /// accumulates tracks from plain track-list configs for the playlist picker.
    private func applyConfigs(_ configs: [ImportedConfig]) -> ConfigBatchResult {
        var result = ConfigBatchResult()
        var seenResolved = Set<UUID>()
        var seenPicker = Set<UUID>()

        for config in configs {
            var idMap: [UUID: UUID] = [:]
            var configResolved: [UUID] = []
            var seenConfig = Set<UUID>()

            for item in config.tracks {
                if LibraryStore.isLocalTrack(item), !LibraryStore.localFileExists(item) {
                    result.skipped += 1
                    continue
                }
                let extracted = ExtractedTrack(
                    title: item.title,
                    artist: item.artist,
                    duration: item.duration,
                    sourceURL: item.sourceURL,
                    streamURL: item.streamURL,
                    thumbnailURL: item.thumbnailURL,
                    source: item.source,
                    isDirect: item.isDirect,
                    artworkData: nil
                )
                let (track, isNew) = addExtractedTrack(extracted)
                if isNew {
                    result.newTracks += 1
                    result.changed = true
                }
                idMap[item.id] = track.id
                if seenConfig.insert(track.id).inserted { configResolved.append(track.id) }
                if seenResolved.insert(track.id).inserted { result.resolvedIDs.append(track.id) }
            }

            let autoPlaylists = config.kind == .library || config.kind == .playlist
            if autoPlaylists {
                result.configsWithAutoPlaylists += 1
                for imported in config.playlists {
                    let trimmedName = imported.name.trimmed
                    let name = trimmedName.isEmpty ? "Импортированный плейлист" : trimmedName
                    var mapped: [UUID] = []
                    var seen = Set<UUID>()
                    for oldID in imported.trackIDs {
                        guard let newID = idMap[oldID], seen.insert(newID).inserted else { continue }
                        mapped.append(newID)
                    }
                    if let i = library.playlists.firstIndex(where: { $0.name == name }) {
                        // Same-name playlist already exists: merge new tracks into it.
                        var existing = Set(library.playlists[i].trackIDs)
                        var merged = false
                        for id in mapped where existing.insert(id).inserted {
                            library.playlists[i].trackIDs.append(id)
                            merged = true
                        }
                        if merged {
                            result.playlistsTouched += 1
                            result.changed = true
                        }
                    } else {
                        library.playlists.append(Playlist(name: name, trackIDs: mapped))
                        result.playlistsTouched += 1
                        result.changed = true
                    }
                }
            } else {
                for id in configResolved where seenPicker.insert(id).inserted {
                    result.pickerIDs.append(id)
                }
            }
        }
        return result
    }

    /// Imports a single SoundLink config. Full-library and playlist configs auto-add/merge
    /// playlists by name; plain track lists open the playlist picker. Tracks are de-duplicated
    /// by canonical link, playlist refs by track ID, and missing local files are skipped.
    private func importConfig(_ data: Data) async throws {
        let config = try await Task.detached(priority: .userInitiated) {
            try ConfigTransfer.decode(data)
        }.value
        let result = applyConfigs([config])
        save()
        flushPendingSave()

        let autoPlaylists = config.kind == .library || config.kind == .playlist
        let skippedText = result.skipped > 0 ? ", пропущено битых ссылок: \(result.skipped)" : ""
        if autoPlaylists {
            if !result.changed {
                if result.skipped > 0 {
                    showToast("Новых треков нет, пропущено битых ссылок: \(result.skipped)", error: true)
                } else {
                    showToast("Конфиг уже в библиотеке — дубликаты не добавлены")
                }
                return
            }
            let playlistText = config.playlists.isEmpty ? "" : ", плейлистов: \(config.playlists.count)"
            showToast("Импортировано: \(result.resolvedIDs.count) \(tracksWord(result.resolvedIDs.count))\(playlistText)\(skippedText)")
            return
        }

        // Plain list of tracks (selected group export or a bare JSON array): add to the library,
        // then show the usual picker so the tracks can be put into existing/new playlists.
        if result.resolvedIDs.isEmpty {
            if result.skipped > 0 {
                showToast("Файлы не найдены — импортировать нечего", error: true)
            } else {
                showToast("В конфиге нет треков", error: true)
            }
            return
        }
        showToast("Импортировано: \(result.resolvedIDs.count) \(tracksWord(result.resolvedIDs.count))\(skippedText)")
        presentPlaylistPicker(for: result.resolvedIDs)
    }

    /// Imports a local directory: every valid config inside (recursively) plus every supported
    /// audio file (recursively). Multiple configs merge in one pass without duplicates; audio
    /// files are added too, so a mixed folder of music and configs ends up fully in the app.
    /// A folder without configs keeps the classic behaviour (folder playlist prompt).
    private func importDirectory(_ directory: URL) async throws {
        let configs = await Task.detached(priority: .userInitiated) {
            ConfigTransfer.loadLocalConfigs(in: directory)
        }.value
        if configs.isEmpty {
            let result = try await LinkExtractor.fetch(url: directory)
            applyExtractResult(result)
            return
        }

        let audioURLs = await Task.detached(priority: .utility) {
            LinkExtractor.audioFiles(in: directory)
        }.value
        var result = applyConfigs(configs)
        var resolvedSet = Set(result.resolvedIDs)

        var audioIDs: [UUID] = []
        var seenAudio = Set<UUID>()
        for file in audioURLs {
            guard case .track(let extracted) = try await LinkExtractor.fetch(url: file) else { continue }
            let (track, isNew) = addExtractedTrack(extracted)
            if isNew {
                result.newTracks += 1
                result.changed = true
            }
            if seenAudio.insert(track.id).inserted {
                audioIDs.append(track.id)
                if resolvedSet.insert(track.id).inserted {
                    result.resolvedIDs.append(track.id)
                }
            }
        }
        save()
        flushPendingSave()

        let hadAutoPlaylists = result.configsWithAutoPlaylists > 0
        let folderName = directoryDisplayName(directory)
        var pickerTracks: [UUID] = []
        var suggestedName = ""
        if !result.pickerIDs.isEmpty {
            // Plain track-list configs (selected-tracks shares) keep their picker; audio files
            // from the same folder join that prompt.
            var seen = Set(result.pickerIDs)
            pickerTracks = result.pickerIDs
            for id in audioIDs where seen.insert(id).inserted { pickerTracks.append(id) }
        } else if !hadAutoPlaylists {
            pickerTracks = audioIDs
            suggestedName = folderName
        }

        let skippedText = result.skipped > 0 ? ", пропущено битых ссылок: \(result.skipped)" : ""
        if !result.changed {
            if result.skipped > 0 {
                showToast("Новых треков нет, пропущено битых ссылок: \(result.skipped)", error: true)
            } else {
                showToast("Папка уже в библиотеке — дубликаты не добавлены")
            }
        } else {
            var parts = ["Импортировано: \(result.resolvedIDs.count) \(tracksWord(result.resolvedIDs.count))"]
            if result.playlistsTouched > 0 { parts.append("плейлистов: \(result.playlistsTouched)") }
            parts.append("конфигов: \(configs.count)")
            showToast(parts.joined(separator: ", ") + skippedText)
        }

        if !pickerTracks.isEmpty {
            presentPlaylistPicker(for: pickerTracks, suggestedName: suggestedName)
        }
    }

    // MARK: - Config export (share as JSON file)

    /// Builds the JSON config for one of the three export scopes. A playlist export may
    /// contain several playlists: tracks are the deduplicated union in playlist order.
    /// Snapshotting happens on the main actor; JSON assembly and encoding run off it.
    func exportConfigData(for request: ConfigExportRequest) async -> Data? {
        await waitUntilLoaded()
        let snapshot = library
        return await Task.detached(priority: .userInitiated) {
            LibraryStore.encodeExportData(request: request, library: snapshot)
        }.value
    }

    nonisolated private static func encodeExportData(request: ConfigExportRequest, library: Library) -> Data? {
        switch request {
        case .library:
            return try? ConfigTransfer.encode(kind: .library, tracks: library.tracks, playlists: library.playlists)
        case .playlists(let playlistIDs):
            var seenPlaylistIDs = Set<UUID>()
            let playlists = playlistIDs
                .filter { seenPlaylistIDs.insert($0).inserted }
                .compactMap { id in library.playlists.first { $0.id == id } }
            guard !playlists.isEmpty else { return nil }
            var trackByID: [UUID: Track] = [:]
            trackByID.reserveCapacity(library.tracks.count)
            for track in library.tracks { trackByID[track.id] = track }
            var seenTracks = Set<UUID>()
            var tracks: [Track] = []
            var clean: [Playlist] = []
            for playlist in playlists {
                var seenIDs = Set<UUID>()
                let ids = playlist.trackIDs.filter { seenIDs.insert($0).inserted }
                let playlistTracks = ids.compactMap { trackByID[$0] }
                for item in playlistTracks where seenTracks.insert(item.id).inserted {
                    tracks.append(item)
                }
                clean.append(Playlist(
                    id: playlist.id,
                    name: playlist.name,
                    trackIDs: playlistTracks.map(\.id),
                    createdAt: playlist.createdAt
                ))
            }
            return try? ConfigTransfer.encode(kind: .playlist, tracks: tracks, playlists: clean)
        case .tracks(let ids):
            let requested = Set(ids)
            var trackByID: [UUID: Track] = [:]
            for track in library.tracks where requested.contains(track.id) {
                trackByID[track.id] = track
            }
            var seen = Set<UUID>()
            var tracks: [Track] = []
            for id in ids where seen.insert(id).inserted {
                if let track = trackByID[id] { tracks.append(track) }
            }
            return try? ConfigTransfer.encode(kind: .tracks, tracks: tracks, playlists: [])
        }
    }

    func exportLibraryToFile() {
        Task { @MainActor [weak self] in
            guard let self else { return }
            guard let data = await self.exportConfigData(for: .library) else {
                self.showToast("Не удалось подготовить конфиг", error: true)
                return
            }
            self.presentExportSavePanel(data: data, suggestedName: "SoundLink.\(ConfigTransfer.fileExtension)")
        }
    }

    func exportPlaylistToFile(_ playlistID: UUID) {
        Task { @MainActor [weak self] in
            guard let self else { return }
            guard let playlist = self.library.playlists.first(where: { $0.id == playlistID }),
                  let data = await self.exportConfigData(for: .playlists([playlistID])) else {
                self.showToast("Не удалось подготовить конфиг", error: true)
                return
            }
            self.presentExportSavePanel(data: data, suggestedName: self.exportFileName(playlist.name))
        }
    }

    /// Exports all Shift-selected playlists as one `.link` config and clears the batch
    /// selection after the file has actually been saved.
    func exportSelectedPlaylistsToFile() {
        let selected = selectedPlaylistsInOrder
        guard !selected.isEmpty else {
            showToast("Не удалось подготовить конфиг", error: true)
            return
        }
        let ids = selected.map(\.id)
        let suggestedName: String
        if selected.count == 1 {
            suggestedName = exportFileName(selected[0].name)
        } else {
            suggestedName = "SoundLink — Выбранные плейлисты.\(ConfigTransfer.fileExtension)"
        }
        Task { @MainActor [weak self] in
            guard let self else { return }
            guard let data = await self.exportConfigData(for: .playlists(ids)) else {
                self.showToast("Не удалось подготовить конфиг", error: true)
                return
            }
            self.presentExportSavePanel(data: data, suggestedName: suggestedName) { [weak self] in
                self?.clearPlaylistSelection()
            }
        }
    }

    func exportTracksToFile(_ trackIDs: [UUID]) {
        guard !trackIDs.isEmpty else { return }
        Task { @MainActor [weak self] in
            guard let self, let data = await self.exportConfigData(for: .tracks(trackIDs)) else { return }
            self.presentExportSavePanel(data: data, suggestedName: "SoundLink — Выбранные треки.\(ConfigTransfer.fileExtension)")
        }
    }

    private func exportFileName(_ base: String) -> String {
        let invalid = CharacterSet(charactersIn: "/:\\?%*|\"<>")
        let cleaned = base.components(separatedBy: invalid).joined(separator: " ").trimmed
        let safe = cleaned.isEmpty ? "Плейлист" : cleaned
        return "SoundLink — \(safe).\(ConfigTransfer.fileExtension)"
    }

    /// Custom `.link` document type (JSON inside) used by the export save panel.
    private static let configContentType: UTType = {
        if let declared = UTType("com.soundlink.config"),
           declared.tags[.filenameExtension]?.contains(ConfigTransfer.fileExtension) == true {
            return declared
        }
        return UTType(filenameExtension: ConfigTransfer.fileExtension, conformingTo: .json) ?? .json
    }()

    /// `NSSavePanel` may append the allowed extension even when the suggested name already
    /// contains it (`config.link.link`). Collapse repeated native extensions before writing.
    private static func normalizedExportURL(_ url: URL) -> URL {
        let expected = ConfigTransfer.fileExtension.lowercased()
        let originalExtension = url.pathExtension
        guard originalExtension.lowercased() == expected else { return url }
        var stem = url.deletingPathExtension()
        while stem.pathExtension.lowercased() == expected {
            stem = stem.deletingPathExtension()
        }
        return stem.appendingPathExtension(originalExtension)
    }

    private func presentExportSavePanel(data: Data, suggestedName: String, onSuccess: (() -> Void)? = nil) {
        let url: URL
        if let override = ProcessInfo.processInfo.environment["LINKPLAY_SAVE_PANEL_PATH"]?.trimmed, !override.isEmpty {
            // Dev hook: lets headless UI tests exercise the real export path without a modal panel.
            url = Self.normalizedExportURL(URL(fileURLWithPath: override))
        } else {
            let panel = NSSavePanel()
            panel.title = "Поделиться"
            panel.prompt = "Сохранить"
            panel.nameFieldStringValue = suggestedName
            panel.allowedContentTypes = [Self.configContentType, .json]
            panel.canCreateDirectories = true
            panel.isExtensionHidden = false
            guard panel.runModal() == .OK, let panelURL = panel.url else { return }
            url = Self.normalizedExportURL(panelURL)
        }
        do {
            try data.write(to: url, options: .atomic)
            showToast("Сохранено: \(url.lastPathComponent)")
            onSuccess?()
        } catch {
            showToast("Не удалось сохранить файл: \(error.localizedDescription)", error: true)
        }
    }

    @discardableResult
    private func addExtractedTrack(_ e: ExtractedTrack) -> (track: Track, isNew: Bool) {
        ensureTrackIndices()
        let linkKey = LibraryStore.canonicalLinkKey(e.sourceURL)
        if let index = trackIndexByLink[linkKey], library.tracks.indices.contains(index),
           LibraryStore.canonicalLinkKey(library.tracks[index].sourceURL) == linkKey {
            // Refresh missing metadata for an already known link.
            var existing = library.tracks[index]
            let previousThumbnail = existing.thumbnailURL
            if existing.title.trimmed.isEmpty || existing.title == "Без названия", !e.title.trimmed.isEmpty {
                existing.title = e.title
            }
            if existing.artist.trimmed.isEmpty, !e.artist.trimmed.isEmpty { existing.artist = e.artist }
            if existing.duration == nil { existing.duration = e.duration }
            if existing.thumbnailURL == nil { existing.thumbnailURL = e.thumbnailURL }
            if existing.source == nil { existing.source = e.source }
            if existing.streamURL == nil { existing.streamURL = e.streamURL }
            // Upgrade a VK track link that lacked its access key to the fuller canonical link.
            if let newPage = URL(string: e.sourceURL), VKMusic.isVKTrackLink(newPage),
               existing.sourceURL.count < e.sourceURL.count {
                existing.sourceURL = e.sourceURL
            }
            library.tracks[index] = existing
            if existing.thumbnailURL != previousThumbnail {
                var previous = existing
                previous.thumbnailURL = previousThumbnail
                ArtworkStore.shared.removeArtwork(for: previous)
            }
            let newKey = LibraryStore.canonicalLinkKey(existing.sourceURL)
            if newKey != linkKey {
                if trackIndexByLink[linkKey] == index { trackIndexByLink.removeValue(forKey: linkKey) }
                trackIndexByLink[newKey] = index
            }
            searchKeysByID[existing.id] = LibraryStore.searchKey(for: existing)
            return (existing, false)
        }
        let track = Track(
            title: e.title,
            artist: e.artist,
            duration: e.duration,
            sourceURL: e.sourceURL,
            streamURL: e.streamURL,
            thumbnailURL: e.thumbnailURL,
            source: e.source,
            isDirect: e.isDirect
        )
        if let artworkData = e.artworkData, track.thumbnailURL == nil {
            ArtworkStore.shared.saveEmbedded(data: artworkData, for: track)
        }
        library.tracks.append(track)
        let index = library.tracks.count - 1
        trackIndexByID[track.id] = index
        trackIndexByLink[linkKey] = index
        searchKeysByID[track.id] = LibraryStore.searchKey(for: track)
        return (track, true)
    }

    // MARK: - Multi-selection

    /// Toggles selection of a track by its number in the list.
    /// With `extendRange` (Shift-click) selects the whole range from the last clicked track.
    func toggleSelection(of trackID: UUID, in tracks: [Track], extendRange: Bool = false) {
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

    func selectTracks(_ ids: Set<UUID>) {
        selectedTrackIDs = ids
        selectionAnchorID = nil
    }

    func clearSelection() {
        selectedTrackIDs.removeAll()
        selectionAnchorID = nil
    }

    /// Drops selected IDs that are no longer present in the current view.
    func pruneSelection(keeping visibleIDs: Set<UUID>) {
        let pruned = selectedTrackIDs.intersection(visibleIDs)
        if pruned != selectedTrackIDs {
            selectedTrackIDs = pruned
        }
        if let anchor = selectionAnchorID, !visibleIDs.contains(anchor) {
            selectionAnchorID = nil
        }
    }

    /// Selected track IDs in the order they appear in the current view. Cached per view and
    /// selection revision so per-row bulk actions and header buttons stay O(1) after a change.
    func orderedSelectedTrackIDs() -> [UUID] {
        let view = trackListView
        if let cached = cachedSelectedOrder,
           cached.viewRevision == view.revision,
           cached.selectionRevision == selectionRevision {
            return cached.ids
        }
        var ids: [UUID] = []
        if !selectedTrackIDs.isEmpty {
            ids.reserveCapacity(min(selectedTrackIDs.count, view.rows.count))
            for row in view.rows where selectedTrackIDs.contains(row.id) {
                ids.append(row.id)
            }
        }
        cachedSelectedOrder = (view.revision, selectionRevision, ids)
        return ids
    }

    /// Track IDs a row action applies to: the whole selection in list order when this row is
    /// part of a multi-selection, otherwise just this row.
    func actionTrackIDs(for trackID: UUID) -> [UUID] {
        guard selectedTrackIDs.contains(trackID), selectedTrackIDs.count > 1 else { return [trackID] }
        let ordered = orderedSelectedTrackIDs()
        return ordered.count > 1 ? ordered : [trackID]
    }

    // MARK: - Playlist picker

    func presentPlaylistPicker(for trackIDs: [UUID], suggestedName: String = "") {
        guard !suppressPlaylistPrompt, !trackIDs.isEmpty else { return }
        pendingPlaylistPrompt = PlaylistPrompt(trackIDs: trackIDs, suggestedNewName: suggestedName)
    }

    /// Creates a new playlist and immediately adds the given tracks to it.
    @discardableResult
    func createPlaylistAndAdd(named name: String, trackIDs: [UUID]) -> Playlist {
        let playlist = createPlaylist(named: name)
        addTracks(trackIDs, to: playlist.id)
        return playlist
    }

    /// Applies the "add to playlist" picker: adds tracks to every selected existing playlist
    /// and, when a name was entered, also creates a new playlist from it in the same step.
    func applyPlaylistPicker(trackIDs: [UUID], toPlaylistIDs playlistIDs: Set<UUID>, newPlaylistName: String) {
        ensureTrackIndices()
        let valid = Set(trackIDs.filter { trackIndexByID[$0] != nil })
        guard !valid.isEmpty else { return }

        let orderedIDs = trackIDs.filter { valid.contains($0) }
        var created: Playlist?
        let name = newPlaylistName.trimmed
        if !name.isEmpty {
            let playlist = Playlist(name: uniquePlaylistName(name), trackIDs: [])
            library.playlists.append(playlist)
            created = playlist
        }

        let targetIDs = Set(library.playlists.map(\.id)).intersection(playlistIDs)
        var targets = library.playlists.filter { targetIDs.contains($0.id) }
        if let created { targets.append(created) }
        guard !targets.isEmpty else {
            // Nothing checked and no new name: the tracks simply stay in the library.
            showToast(valid.count == 1 ? "Трек остался в библиотеке" : "Треки остались в библиотеке")
            return
        }

        var totalAdded = 0
        var namesWithAdds: [String] = []
        for target in targets {
            guard let i = library.playlists.firstIndex(where: { $0.id == target.id }) else { continue }
            var seen = Set(library.playlists[i].trackIDs)
            let before = library.playlists[i].trackIDs.count
            for id in orderedIDs where seen.insert(id).inserted {
                library.playlists[i].trackIDs.append(id)
            }
            let added = library.playlists[i].trackIDs.count - before
            if added > 0 {
                totalAdded += added
                namesWithAdds.append(library.playlists[i].name)
            }
        }

        // A picker opened from a room keeps the room open after adding.
        if let created, selectedRoomID == nil { selectedPlaylistID = created.id }
        save()

        if let created {
            if namesWithAdds.count > 1 {
                showToast("Плейлист «\(created.name)» и ещё \(namesWithAdds.count - 1): \(totalAdded) \(tracksWord(totalAdded))")
            } else {
                showToast("Плейлист «\(created.name)»: \(totalAdded) \(tracksWord(totalAdded))")
            }
        } else if namesWithAdds.count > 1 {
            showToast("Добавлено в плейлисты (\(namesWithAdds.count)): \(totalAdded)")
        } else if let only = namesWithAdds.first {
            showToast("Добавлено в «\(only)»: \(totalAdded)")
        } else {
            showToast("Уже в выбранных плейлистах")
        }
    }

    // MARK: - Track editing

    func presentTrackEditor(for trackID: UUID) {
        guard trackIndex(for: trackID) != nil else { return }
        pendingTrackEdit = TrackEditPrompt(trackID: trackID)
    }

    /// Saves a manual title/artist edit. Returns the updated track when something changed.
    @discardableResult
    func updateTrackMetadata(trackID: UUID, title: String, artist: String) -> Track? {
        guard let i = trackIndex(for: trackID) else { return nil }
        var updated = library.tracks[i]
        let newTitle = title.trimmed
        let newArtist = artist.trimmed
        guard updated.title != newTitle || updated.artist != newArtist else { return nil }
        updated.title = newTitle
        updated.artist = newArtist
        library.tracks[i] = updated
        searchKeysByID[trackID] = LibraryStore.searchKey(for: updated)
        save()
        showToast("Трек обновлён")
        return updated
    }

    // MARK: - Playlists

    /// A plain click opens a playlist and drops any batch selection; Shift-click toggles just
    /// that playlist in the batch selection without changing the open playlist (pointwise,
    /// not a range).
    func handlePlaylistClick(_ id: UUID, toggleSelection: Bool) {
        guard library.playlists.contains(where: { $0.id == id }) else { return }
        if toggleSelection {
            togglePlaylistSelection(id)
        } else {
            selectedRoomID = nil
            selectedStreamID = nil
            clearPlaylistSelection()
            selectedPlaylistID = id
        }
    }

    /// Opens (or closes) the room panel; exclusive with playlist views.
    func openRoom(_ id: String?) {
        if id != nil {
            clearSelection()
            clearPlaylistSelection()
            // Setting the playlist selection first: its didSet clears any room.
            if selectedPlaylistID != nil { selectedPlaylistID = nil }
        }
        if id != nil { selectedStreamID = nil }
        selectedRoomID = id
        if id == nil { selectedStreamID = nil }
        invalidateViewCache()
    }

    /// Opens (or closes) the live-stream panel; exclusive with rooms/playlists.
    func openStream(_ id: String?) {
        if id != nil {
            clearSelection()
            clearPlaylistSelection()
            if selectedPlaylistID != nil { selectedPlaylistID = nil }
            selectedRoomID = nil
        }
        selectedStreamID = id
        invalidateViewCache()
    }

    func togglePlaylistSelection(_ id: UUID) {
        guard library.playlists.contains(where: { $0.id == id }) else { return }
        if selectedPlaylistIDs.contains(id) {
            selectedPlaylistIDs.remove(id)
        } else {
            selectedPlaylistIDs.insert(id)
        }
    }

    func clearPlaylistSelection() {
        if !selectedPlaylistIDs.isEmpty { selectedPlaylistIDs.removeAll() }
    }

    /// Batch-selected playlists in sidebar order.
    var selectedPlaylistsInOrder: [Playlist] {
        library.playlists.filter { selectedPlaylistIDs.contains($0.id) }
    }

    @discardableResult
    func createPlaylist(named name: String) -> Playlist {
        var base = name.trimmed
        if base.isEmpty { base = "Новый плейлист" }
        let finalName = uniquePlaylistName(base)
        let playlist = Playlist(name: finalName, trackIDs: [])
        library.playlists.append(playlist)
        selectedPlaylistID = playlist.id
        save()
        return playlist
    }

    private func uniquePlaylistName(_ base: String) -> String {
        let names = Set(library.playlists.map(\.name))
        if !names.contains(base) { return base }
        var i = 2
        while names.contains("\(base) \(i)") { i += 1 }
        return "\(base) \(i)"
    }

    func renamePlaylist(_ id: UUID, to newName: String) {
        let name = newName.trimmed
        guard !name.isEmpty, let i = library.playlists.firstIndex(where: { $0.id == id }) else { return }
        library.playlists[i].name = name
        save()
    }

    /// Reorders playlists by dropping the dragged playlist onto another row. The dragged
    /// playlist takes the target's position (moving down lands after the target, moving up
    /// lands before it), matching standard list reordering.
    func movePlaylist(_ id: UUID, to targetID: UUID) {
        guard id != targetID,
              let from = library.playlists.firstIndex(where: { $0.id == id }),
              let to = library.playlists.firstIndex(where: { $0.id == targetID }) else { return }
        let moved = library.playlists.remove(at: from)
        library.playlists.insert(moved, at: to)
        save()
    }

    func deletePlaylist(_ id: UUID) {
        library.playlists.removeAll { $0.id == id }
        selectedPlaylistIDs.remove(id)
        if selectedPlaylistID == id {
            selectedPlaylistID = nil
        }
        save()
        showToast("Плейлист удалён")
    }

    /// Deletes the playlist together with every track it contained — the full
    /// "Удалить из библиотеки" action from the sidebar context menu. Returns the
    /// removed track ids so the caller can stop playback of a deleted current
    /// track before the model change lands.
    @discardableResult
    func deletePlaylistFromLibrary(_ id: UUID) -> Set<UUID> {
        guard let index = library.playlists.firstIndex(where: { $0.id == id }) else { return [] }
        let playlist = library.playlists.remove(at: index)
        selectedPlaylistIDs.remove(id)
        if selectedPlaylistID == id {
            selectedPlaylistID = nil
        }
        let trackIDs = Set(playlist.trackIDs)
        if !trackIDs.isEmpty {
            removeFromLibrary(trackIDs)
        }
        save()
        if trackIDs.isEmpty {
            showToast("Плейлист «\(playlist.name)» удалён из библиотеки")
        } else {
            showToast("Плейлист «\(playlist.name)» и его треки (\(trackIDs.count)) удалены из библиотеки")
        }
        return trackIDs
    }

    func addTracks(_ trackIDs: [UUID], to playlistID: UUID) {
        guard let i = library.playlists.firstIndex(where: { $0.id == playlistID }) else { return }
        ensureTrackIndices()
        var seen = Set(library.playlists[i].trackIDs)
        var toAdd: [UUID] = []
        for id in trackIDs where trackIndexByID[id] != nil && !seen.contains(id) {
            seen.insert(id)
            toAdd.append(id)
        }
        guard !toAdd.isEmpty else {
            showToast("Уже в плейлисте «\(library.playlists[i].name)»")
            return
        }
        library.playlists[i].trackIDs.append(contentsOf: toAdd)
        save()
        showToast("Добавлено в «\(library.playlists[i].name)»: \(toAdd.count)")
    }

    func removeTrack(_ trackID: UUID, fromPlaylist playlistID: UUID) {
        guard let i = library.playlists.firstIndex(where: { $0.id == playlistID }) else { return }
        library.playlists[i].trackIDs.removeAll { $0 == trackID }
        save()
    }

    /// Removes several tracks from a playlist (bulk "Удалить" in a playlist view).
    func removeTracks(_ trackIDs: Set<UUID>, fromPlaylist playlistID: UUID) {
        guard !trackIDs.isEmpty,
              let i = library.playlists.firstIndex(where: { $0.id == playlistID }) else { return }
        let before = library.playlists[i].trackIDs.count
        library.playlists[i].trackIDs.removeAll { trackIDs.contains($0) }
        let removed = before - library.playlists[i].trackIDs.count
        guard removed > 0 else { return }
        save()
        if removed > 1 {
            showToast("Убрано из «\(library.playlists[i].name)»: \(removed)")
        }
    }

    func moveTrack(in playlistID: UUID, at index: Int, offset: Int) {
        guard let i = library.playlists.firstIndex(where: { $0.id == playlistID }) else { return }
        var ids = library.playlists[i].trackIDs
        let target = index + offset
        guard ids.indices.contains(index), ids.indices.contains(target) else { return }
        ids.swapAt(index, target)
        library.playlists[i].trackIDs = ids
        save()
    }

    func removeTrackFromLibrary(_ trackID: UUID) {
        removeTracksFromLibrary([trackID])
    }

    /// Deletes several tracks from the library and from every playlist.
    func removeTracksFromLibrary(_ trackIDs: Set<UUID>) {
        guard !trackIDs.isEmpty else { return }
        removeFromLibrary(trackIDs)
        save()
        if trackIDs.count == 1 {
            showToast("Трек удалён из библиотеки")
        } else {
            showToast("Удалено \(trackIDs.count) \(tracksWord(trackIDs.count)) из библиотеки")
        }
    }

    /// Removes a local track whose file no longer exists and explains why in a toast.
    @discardableResult
    func removeBrokenLocalTrack(_ trackID: UUID) -> Bool {
        guard let track = track(with: trackID) else { return false }
        removeFromLibrary([trackID])
        save()
        showToast("Файл не найден — «\(track.displayTitle)» удалён из библиотеки", error: true)
        return true
    }

    private func removeFromLibrary(_ trackIDs: Set<UUID>) {
        let removedArtwork = library.tracks.filter { trackIDs.contains($0.id) }
        library.tracks.removeAll { trackIDs.contains($0.id) }
        for i in library.playlists.indices {
            library.playlists[i].trackIDs.removeAll { trackIDs.contains($0) }
        }
        selectedTrackIDs.subtract(trackIDs)
        if let anchor = selectionAnchorID, trackIDs.contains(anchor) { selectionAnchorID = nil }
        rebuildTrackIndices()
        for track in removedArtwork {
            ArtworkStore.shared.removeArtwork(for: track)
        }
        pruneArtworkCache()
        onTracksRemoved?(trackIDs)
    }

    private func pruneArtworkCache() {
        let keys = Set(library.tracks.map { ArtworkStore.cacheKey(for: $0) })
        ArtworkStore.shared.pruneOrphans(keeping: keys)
    }

    // MARK: - Toast

    func showToast(_ text: String, error: Bool = false) {
        toastTask?.cancel()
        let item = Toast(text: text, isError: error)
        toast = item
        toastTask = Task { [weak self] in
            let delay: Double = error ? 6.0 : 3.2
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            guard !Task.isCancelled else { return }
            if self?.toast?.id == item.id { self?.toast = nil }
        }
    }
}
