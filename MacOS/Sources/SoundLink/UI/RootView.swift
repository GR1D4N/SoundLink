import SwiftUI
import AppKit
import UniformTypeIdentifiers

struct RootView: View {
    @Environment(LibraryStore.self) private var store
    @Environment(AudioPlayer.self) private var player
    @Environment(RoomsStore.self) private var rooms
    @Environment(StreamsStore.self) private var streams
    @State private var didRunDevHooks = false
    @State private var isDropTargeted = false

    var body: some View {
        @Bindable var store = store
        @Bindable var streams = streams

        ZStack(alignment: .top) {
            AmbientBackground()

            VStack(spacing: 0) {
                TopBar()

                // The track list runs all the way to the bottom edge and scrolls behind the
                // floating Liquid Glass player bar, which stays on top of it.
                ZStack(alignment: .bottom) {
                    HStack(alignment: .top, spacing: 12) {
                        SidebarView()
                            .frame(width: 232)
                            .glassRounded(cornerRadius: 24)
                            .padding(.bottom, 110)

                        ContentView()
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            // A live-stream chat ends at the player bar instead of
                            // sliding underneath it. Other views intentionally
                            // scroll behind the floating glass panel.
                            .padding(.bottom, store.selectedStreamID != nil ? PlayerBarLayout.overlayHeight : 12)
                    }
                    .padding(.horizontal, 12)
                    .padding(.top, 2)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)

                    PlayerBar()
                        .glassRounded(cornerRadius: 28)
                        .padding(.horizontal, 12)
                        .padding(.bottom, PlayerBarLayout.bottomMargin)
                }
            }

            if isDropTargeted {
                RoundedRectangle(cornerRadius: 28, style: .continuous)
                    .strokeBorder(Theme.accent, style: StrokeStyle(lineWidth: 2, dash: [9, 6]))
                    .padding(6)
                    .allowsHitTesting(false)
                    .zIndex(8)

                HStack(spacing: 8) {
                    Image(systemName: "arrow.down.doc.fill")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.accent)
                    Text("Отпустите, чтобы добавить")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(Theme.text)
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 10)
                .glassCapsule(tint: Theme.accentTint)
                .padding(.top, 72)
                .allowsHitTesting(false)
                .zIndex(9)
            }

            if let toast = store.toast {
                ToastView(toast: toast)
                    .padding(.top, 72)
                    .padding(.horizontal, 24)
                    .transition(.move(edge: .top).combined(with: .opacity))
                    .zIndex(10)
            }

            // Frontmost AppKit layer that claims playlist drags for sidebar reordering
            // before the window-wide track/file target below can highlight or propose copy.
            PlaylistReorderDropLayer(store: store)
        }
        .animation(.spring(response: 0.34, dampingFraction: 0.86), value: store.toast)
        .animation(.easeOut(duration: 0.15), value: isDropTargeted)
        .onDrop(of: [DragPayload.trackType, UTType.fileURL, .data], isTargeted: Binding(
            get: { isDropTargeted },
            set: { newValue in
                // Never highlight for playlist reorder drags; the reorder layer handles them.
                isDropTargeted = newValue && !PlaylistDragSession.shared.isPlaylistDragActive
            }
        )) { providers in
            handleDrop(providers)
        }
        .onChange(of: player.errorMessage) { _, newValue in
            guard let message = newValue else { return }
            store.showToast(message, error: true)
            player.errorMessage = nil
        }
        .onChange(of: rooms.lastError) { _, newValue in
            guard let message = newValue else { return }
            rooms.lastError = nil
            store.showToast(message, error: true)
        }
        .onChange(of: streams.lastError) { _, newValue in
            guard let message = newValue else { return }
            streams.lastError = nil
            store.showToast(message, error: true)
        }
        .preferredColorScheme(.dark)
        .allowsHitTesting(store.isLibraryLoaded)
        .onAppear { [weak player] in
            let currentStore = store
            if let player {
                player.onBrokenLocalTrack = { [weak currentStore] track in
                    _ = currentStore?.removeBrokenLocalTrack(track.id)
                }
            }
            store.onTracksRemoved = { [weak player] ids in
                player?.forgetCachedStreamURLs(for: ids)
            }
            if let player {
                rooms.attach(player: player)
                streams.attach(player: player)
            }
            streams.onActiveStreamClosed = { [weak currentStore] id in
                guard let currentStore else { return }
                if currentStore.selectedStreamID == id {
                    currentStore.openStream(nil)
                }
            }
            runDevHooksIfNeeded()
        }
        .sheet(item: $store.pendingPlaylistPrompt) { prompt in
            PlaylistPickerView(prompt: prompt)
                .environment(store)
                .environment(player)
                .presentationBackground(Color.black)
        }
        .sheet(item: $streams.sheet) { _ in
            StreamsSheetView()
                .environment(store)
                .environment(player)
                .environment(rooms)
                .environment(streams)
                .presentationBackground(Color.black)
        }
    }

    @MainActor
    private func handleDrop(_ providers: [NSItemProvider]) -> Bool {
        guard !providers.isEmpty else { return false }
        if providers.contains(where: { $0.hasItemConformingToTypeIdentifier(DragPayload.playlistType.identifier) }) {
            if let targetID = PlaylistDropRegistry.shared.playlist(atScreenPoint: NSEvent.mouseLocation) {
                return DropHandler.movePlaylist(from: providers, to: targetID, store: store)
            }
            return false
        }
        if providers.contains(where: { $0.hasItemConformingToTypeIdentifier(DragPayload.trackType.identifier) }) {
            if let playlistID = PlaylistDropRegistry.shared.playlist(atScreenPoint: NSEvent.mouseLocation) {
                return DropHandler.addDroppedTracks(from: providers, to: playlistID, store: store)
            }
            return DropHandler.addDroppedTracksToDestination(from: providers, store: store)
        }
        // Finder may expose dragged files under their content type (`public.mp3`,
        // `public.plain-text`, ...), not only `public.file-url`, so let the loader inspect
        // every provider type and extract whatever file URL it carries.
        FileDropLoader.loadURLs(from: providers) { urls in
            _ = store.acceptDroppedFileURLs(urls)
        }
        return true
    }

    // MARK: - Dev hooks (inactive unless env vars are set; used for headless smoke tests)

    private func runDevHooksIfNeeded() {
        guard !didRunDevHooks else { return }
        didRunDevHooks = true
        let env = ProcessInfo.processInfo.environment
        let snapshotPath = env["LINKPLAY_SNAPSHOT"]
        let testLinks: [String] = {
            if let links = env["LINKPLAY_TEST_LINKS"] {
                return links.split(separator: ",").map { String($0).trimmed }.filter { !$0.isEmpty }
            }
            if let single = env["LINKPLAY_TEST_LINK"] { return [single] }
            return []
        }()
        let autoplay = env["LINKPLAY_AUTOPLAY"] == "1"
        let quit = env["LINKPLAY_SNAPSHOT_QUIT"] != nil

        guard snapshotPath != nil || !testLinks.isEmpty || env["SOUNDLINK_ROOM_URL"] != nil || env["SOUNDLINK_STREAM_URL"] != nil || env["SOUNDLINK_DEV_AUTOSTREAM"] == "1" || env["SOUNDLINK_DEV_OPEN_CREATE"] == "1" else { return }

        let snapshotDelay = Double(env["LINKPLAY_SNAPSHOT_DELAY"] ?? "2.5") ?? 2.5
        let exportDelay = Double(env["LINKPLAY_EXPORT_DELAY"] ?? "3.0") ?? 3.0
        let snapshotSheet = env["LINKPLAY_SNAPSHOT_SHEET"] == "1"
        store.suppressPlaylistPrompt = env["LINKPLAY_NO_PROMPT"] == "1"

        Task { [store, player] in
            await store.waitUntilLoaded()
            if let raw = env["SOUNDLINK_ROOM_URL"], let link = RoomLink.parse(raw) {
                let rooms = self.rooms
                Task { @MainActor in
                    if let room = try? await rooms.join(link: link) {
                        store.openRoom(room.id)
                    }
                }
            }
            if let raw = env["SOUNDLINK_STREAM_URL"], let link = StreamLink.parse(raw) {
                let streams = self.streams
                if let stream = try? await streams.join(link: link) {
                    if !stream.isHost { store.openStream(stream.id) }
                    if let nick = env["SOUNDLINK_STREAM_NICK"], !nick.isEmpty {
                        await streams.login(nick: nick)
                        if let message = env["SOUNDLINK_STREAM_MESSAGE"], !message.isEmpty {
                            streams.sendChat(message)
                        }
                    }
                }
            }
            if env["SOUNDLINK_DEV_OPEN_CREATE"] == "1" {
                self.streams.presentCreate()
            }
            if env["SOUNDLINK_DEV_AUTOSTREAM"] == "1" {
                let streams = self.streams
                Task { @MainActor in
                    try? await Task.sleep(nanoseconds: 1_000_000_000)
                    let first = streams.selectedSourceID ?? streams.sources.first?.id
                    do {
                        let stream = try await streams.createStream(
                            serverRaw: "http://127.0.0.1:8090",
                            name: "Auto Stream Test",
                            sourceID: first
                        )
                        print("[dev] autostream \(stream.id) share=\(stream.shareURL) source=\(first ?? "nil")")
                        fflush(stdout)
                        try? await Task.sleep(nanoseconds: 800_000_000)
                        print("[dev] autostream selected=\(streams.selectedSourceID ?? "nil") sources=\(streams.sources.map(\.id))")
                        fflush(stdout)
                        if env["SOUNDLINK_DEV_AUTOSTREAM_MONITOR"] == "1" {
                            streams.toggleMonitoring()
                            print("[dev] autostream monitoring=\(streams.isMonitoring)")
                            fflush(stdout)
                        }
                        try? await Task.sleep(nanoseconds: 4_000_000_000)
                        let cycles = max(1, Int(env["SOUNDLINK_DEV_AUTOSTREAM_CYCLES"] ?? "1") ?? 1)
                        let pool = streams.sources
                        for cycle in 0..<cycles {
                            guard pool.count > 1 else { break }
                            let next = pool[(cycle + 1) % pool.count].id
                            print("[dev] autostream switching source -> \(next) (cycle \(cycle + 1))")
                            streams.changeSource(next)
                            try? await Task.sleep(nanoseconds: 2_500_000_000)
                            print("[dev] autostream cycle \(cycle + 1) capturing=\(streams.isCapturing) level=\(String(format: "%.2f", streams.level)) broadcasting=\(streams.isBroadcasting)")
                            fflush(stdout)
                            try? await Task.sleep(nanoseconds: 500_000_000)
                        }
                        print("[dev] autostream after switch level=\(String(format: "%.2f", streams.level)) broadcasting=\(streams.isBroadcasting) live=\(streams.live) capturing=\(streams.isCapturing)")
                        fflush(stdout)
                        if env["SOUNDLINK_DEV_AUTOSTREAM_QUIT"] == "1" {
                            _ = await streams.stopBroadcast(id: stream.id)
                            try? await Task.sleep(nanoseconds: 300_000_000)
                            exit(0)
                        }
                    } catch {
                        print("[dev] autostream failed: \(error)")
                        if env["SOUNDLINK_DEV_AUTOSTREAM_QUIT"] == "1" { exit(1) }
                    }
                }
            }
            for link in testLinks {
                await store.importLink(link)
            }
            if let name = env["LINKPLAY_SELECT_PLAYLIST"] {
                store.selectedPlaylistID = store.library.playlists.first { $0.name == name }?.id
            }
            if let names = env["LINKPLAY_SELECT_PLAYLISTS"] {
                store.clearPlaylistSelection()
                for raw in names.split(separator: ";") {
                    if let playlist = store.library.playlists.first(where: { $0.name == String(raw).trimmed }) {
                        store.togglePlaylistSelection(playlist.id)
                    }
                }
            }
            if let raw = env["LINKPLAY_DROP_PATHS"], !raw.isEmpty {
                let paths = raw.split(separator: ";").map { String($0).trimmed }.filter { !$0.isEmpty }
                _ = store.acceptDroppedFileURLs(paths.map { URL(fileURLWithPath: $0) })
            }
            if env["LINKPLAY_UI_EXPORT"] == "selected-playlists" {
                store.exportSelectedPlaylistsToFile()
            }
            if let search = env["LINKPLAY_SEARCH"] {
                store.setSearchImmediately(search)
            }
            if let list = env["LINKPLAY_SELECT_INDEXES"] {
                let indexes = Set(list.split(separator: ",").compactMap { Int(String($0).trimmed) })
                let ids = store.tracksInCurrentView.enumerated()
                    .filter { indexes.contains($0.offset) }
                    .map { $0.element.id }
                store.selectTracks(Set(ids))
            }
            if let list = env["LINKPLAY_PICKER_INDEXES"] {
                let indexes = Set(list.split(separator: ",").compactMap { Int(String($0).trimmed) })
                let ids = store.tracksInCurrentView.enumerated()
                    .filter { indexes.contains($0.offset) }
                    .map { $0.element.id }
                store.presentPlaylistPicker(for: ids)
            }
            if let choice = env["LINKPLAY_PICKER_CHOICE"], let prompt = store.pendingPlaylistPrompt {
                // Simulates the picker result: `existing:<name>` entries (repeat separated by `;`)
                // select any number of playlists, `new:<name>` fills/creates a new playlist.
                try? await Task.sleep(nanoseconds: 300_000_000)
                // Mirrors the picker: the field starts pre-filled with the imported playlist's
                // name and keeps it when existing playlists are selected. `nonew` clears it,
                // `new:` / `new:<name>` keeps or overrides the pre-filled name.
                var selected = Set<UUID>()
                var newName = prompt.suggestedNewName
                var forceNoNew = false
                for raw in choice.split(separator: ";") {
                    let token = String(raw).trimmed
                    if token == "nonew" {
                        forceNoNew = true
                    } else if token.hasPrefix("new:") {
                        let value = String(token.dropFirst(4))
                        newName = value.isEmpty ? prompt.suggestedNewName : value
                    } else if token.hasPrefix("existing:"),
                              let target = store.library.playlists.first(where: { $0.name == String(token.dropFirst(9)) }) {
                        selected.insert(target.id)
                    }
                }
                if forceNoNew { newName = "" }
                store.applyPlaylistPicker(trackIDs: prompt.trackIDs, toPlaylistIDs: selected, newPlaylistName: newName)
                store.pendingPlaylistPrompt = nil
            }
            if let rawIndex = env["LINKPLAY_EDIT_INDEX"], let index = Int(rawIndex),
               env["LINKPLAY_EDIT_TITLE"] == nil, env["LINKPLAY_EDIT_ARTIST"] == nil {
                let view = store.tracksInCurrentView
                if view.indices.contains(index) {
                    store.presentTrackEditor(for: view[index].id)
                }
            }
            if autoplay, let first = store.tracksInCurrentView.first {
                player.play(track: first, queue: store.tracksInCurrentView)
            }
            if let actionList = env["LINKPLAY_ACTION"], !actionList.isEmpty {
                let actionDelay = Double(env["LINKPLAY_ACTION_DELAY"] ?? "2") ?? 2
                for rawAction in actionList.split(separator: ",") {
                    let action = String(rawAction).trimmed
                    try? await Task.sleep(nanoseconds: UInt64(actionDelay * 1_000_000_000))
                    switch action {
                    case "pause": player.pause()
                    case "resume": player.resume()
                    case "next": player.next()
                    case "prev": player.previous()
                    case "repeat": player.toggleRepeat()
                    case "mute": player.toggleMute()
                    case "playall": player.playAll(store.tracksInCurrentView)
                    case "shuffle": player.shuffleAndPlay(store.tracksInCurrentView)
                    case "delselection":
                        let ids = store.selectedTrackIDs
                        if !ids.isEmpty {
                            if let playlistID = store.selectedPlaylistID {
                                store.removeTracks(ids, fromPlaylist: playlistID)
                                store.clearSelection()
                            } else {
                                if let current = player.currentTrack?.id, ids.contains(current) { player.stop() }
                                store.removeTracksFromLibrary(ids)
                            }
                        }
                    default:
                        if action.hasPrefix("seek:"), let seconds = Double(action.dropFirst(5)) {
                            player.seek(to: seconds)
                        }
                    }
                }
            }

            if let rawIndex = env["LINKPLAY_EDIT_INDEX"], let index = Int(rawIndex),
               env["LINKPLAY_EDIT_TITLE"] != nil || env["LINKPLAY_EDIT_ARTIST"] != nil {
                let view = store.tracksInCurrentView
                if view.indices.contains(index) {
                    let target = view[index]
                    let newTitle = env["LINKPLAY_EDIT_TITLE"] ?? target.title
                    let newArtist = env["LINKPLAY_EDIT_ARTIST"] ?? target.artist
                    if let updated = store.updateTrackMetadata(trackID: target.id, title: newTitle, artist: newArtist) {
                        player.applyMetadataUpdate(updated)
                    }
                }
            }

            if let configPath = env["LINKPLAY_EXPORT_CONFIG"] {
                let spec = env["LINKPLAY_EXPORT_CONFIG_KIND"] ?? "library"
                let request: ConfigExportRequest?
                if spec == "library" {
                    request = .library
                } else if spec == "playlists" {
                    let ids = store.selectedPlaylistsInOrder.map(\.id)
                    request = ids.isEmpty ? nil : .playlists(ids)
                } else if spec.hasPrefix("playlists:") {
                    let names = spec.dropFirst("playlists:".count).split(separator: ";").map { String($0).trimmed }
                    let ids = names.compactMap { name in store.library.playlists.first(where: { $0.name == name })?.id }
                    request = ids.isEmpty ? nil : .playlists(ids)
                } else if spec.hasPrefix("playlist:"),
                          let playlist = store.library.playlists.first(where: { $0.name == String(spec.dropFirst(9)) }) {
                    request = .playlists([playlist.id])
                } else if spec == "selection" {
                    request = .tracks(store.orderedSelectedTrackIDs())
                } else {
                    request = nil
                }
                if let request, let data = await store.exportConfigData(for: request) {
                    try? data.write(to: URL(fileURLWithPath: configPath))
                }
            }

            if let keyName = env["LINKPLAY_POST_KEY"] {
                try? await Task.sleep(nanoseconds: 500_000_000)
                let keyCode: UInt16
                let chars: String
                switch keyName.lowercased() {
                case "esc": keyCode = 53; chars = "\u{1B}"
                case "return": keyCode = 36; chars = "\r"
                case "delete": keyCode = 51; chars = "\u{7F}"
                case "forwarddelete": keyCode = 117; chars = String(UnicodeScalar(0xF728)!)
                default: keyCode = 0; chars = ""
                }
                if keyCode != 0,
                   let window = NSApp.mainWindow ?? NSApp.keyWindow,
                   let event = NSEvent.keyEvent(
                    with: .keyDown,
                    location: .zero,
                    modifierFlags: [],
                    timestamp: ProcessInfo.processInfo.systemUptime,
                    windowNumber: window.windowNumber,
                    context: nil,
                    characters: chars,
                    charactersIgnoringModifiers: chars,
                    isARepeat: false,
                    keyCode: keyCode
                   ) {
                    // Selecting a track number resigns text-field focus in the real UI;
                    // mirror that here before posting the synthetic key event.
                    window.makeFirstResponder(nil)
                    NSApp.postEvent(event, atStart: false)
                }
            }

            if let snapshotPath {
                try? await Task.sleep(nanoseconds: UInt64(snapshotDelay * 1_000_000_000))
                await MainActor.run {
                    Self.writeSnapshot(to: snapshotPath, sheet: snapshotSheet)
                    let current = player.currentTrack?.displayTitle ?? "nil"
                    let queue = player.queue.map(\.displayTitle).joined(separator: " | ")
                    let playlistSelection = store.selectedPlaylistsInOrder.map(\.name).joined(separator: ", ")
                    let linkDraft = store.linkInput.replacingOccurrences(of: "\n", with: " | ")
                    print("[dev] snapshot -> \(snapshotPath) | tracks=\(store.library.tracks.count) playlists=\(store.library.playlists.count) current=\(current) playing=\(player.isPlaying) loading=\(player.isLoading) t=\(String(format: "%.1f", player.currentTime))/\(String(format: "%.1f", player.duration)) error=\(player.errorMessage ?? "nil") toast=\(store.toast?.text ?? "nil") queue=\(player.queue.count) [\(queue)] vol=\(String(format: "%.2f", player.volume)) repeat=\(player.isRepeatEnabled) sel=\(store.selectedTrackIDs.count) prompt=\(store.pendingPlaylistPrompt != nil) view=\(store.tracksInCurrentView.count) psel=[\(playlistSelection)] link=[\(linkDraft)] stream=\(streams.info?.name ?? "nil") live=\(streams.live) chat=\(streams.chat.count) nick=\(streams.loginNick ?? "nil") sconn=\(streams.connection.rawValue) sview=\(store.selectedStreamID ?? "nil")")
                    fflush(stdout)
                    if quit {
                        store.flushPendingSaveAndWait()
                        fflush(stdout)
                        exit(0)
                    }
                }
            }

            if let exportPath = env["LINKPLAY_EXPORT_LIBRARY"] {
                try? await Task.sleep(nanoseconds: UInt64(exportDelay * 1_000_000_000))
                await MainActor.run {
                    store.flushPendingSaveAndWait()
                    if let data = try? Data(contentsOf: AppPaths.libraryURL) {
                        try? data.write(to: URL(fileURLWithPath: exportPath))
                    }
                    if quit {
                        fflush(stdout)
                        exit(0)
                    }
                }
            }
        }
    }

    @MainActor
    private static func writeSnapshot(to path: String, sheet: Bool) {
        let visible = NSApp.windows.filter { $0.isVisible }
        let window: NSWindow?
        if sheet {
            window = visible.first(where: { $0.sheetParent != nil }) ?? visible.first ?? NSApp.windows.first
        } else {
            window = visible.first(where: { $0.sheetParent == nil }) ?? visible.first ?? NSApp.windows.first
        }
        guard let window, let view = window.contentView,
              let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { return }
        view.cacheDisplay(in: view.bounds, to: rep)
        if let data = rep.representation(using: .png, properties: [:]) {
            try? data.write(to: URL(fileURLWithPath: path))
        }
    }
}
