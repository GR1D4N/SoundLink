import SwiftUI
import AppKit
import UniformTypeIdentifiers

/// Tracks the actual on-screen frames of playlist rows without propagating layout
/// preferences through SwiftUI. A window-wide track drop asks which playlist row (if any)
/// is under the pointer; hidden/scrolled-out rows are ignored via `visibleRect`.
@MainActor
final class PlaylistDropRegistry {
    static let shared = PlaylistDropRegistry()

    private let views = NSHashTable<PlaylistDropMarkerView>.weakObjects()

    func register(_ view: PlaylistDropMarkerView) {
        views.add(view)
    }

    func unregister(_ view: PlaylistDropMarkerView) {
        views.remove(view)
    }

    func playlist(atScreenPoint point: NSPoint) -> UUID? {
        for view in views.allObjects {
            guard let window = view.window, let playlistID = view.playlistID else { continue }
            let inWindow = window.convertPoint(fromScreen: point)
            let local = view.convert(inWindow, from: nil)
            guard view.bounds.contains(local), view.visibleRect.contains(local) else { continue }
            return playlistID
        }
        return nil
    }
}

final class PlaylistDropMarkerView: NSView {
    var playlistID: UUID?

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        let registry = PlaylistDropRegistry.shared
        if window == nil {
            registry.unregister(self)
        } else {
            registry.register(self)
        }
    }
}

/// Invisible, non-hit-testable marker placed behind a playlist row so drops can be mapped
/// to the exact playlist under the pointer without per-row GeometryReader preferences.
struct PlaylistDropMarker: NSViewRepresentable {
    let playlistID: UUID

    func makeNSView(context: Context) -> PlaylistDropMarkerView {
        let view = PlaylistDropMarkerView()
        view.playlistID = playlistID
        return view
    }

    func updateNSView(_ nsView: PlaylistDropMarkerView, context: Context) {
        nsView.playlistID = playlistID
    }

    static func dismantleNSView(_ nsView: PlaylistDropMarkerView, coordinator: ()) {
        PlaylistDropRegistry.shared.unregister(nsView)
    }
}

/// Tracks the playlist drag started by a sidebar row. While it is active the window-wide
/// track/file drop target stays silent (no highlight frame) and the reorder drop layer
/// claims the drag instead, so reordering playlists shows neither the drop frame nor the
/// "+" copy badge and never re-renders the glass overlays mid-drag.
@MainActor
final class PlaylistDragSession {
    static let shared = PlaylistDragSession()

    private(set) var isPlaylistDragActive = false
    private var endMonitor: Any?

    func begin() {
        isPlaylistDragActive = true
        installEndMonitorIfNeeded()
    }

    func end() {
        isPlaylistDragActive = false
        if let endMonitor {
            NSEvent.removeMonitor(endMonitor)
            self.endMonitor = nil
        }
    }

    /// A drag session always ends with a mouse-up (drop or cancel); clearing the flag one
    /// runloop turn later lets `performDragOperation` run first.
    private func installEndMonitorIfNeeded() {
        guard endMonitor == nil else { return }
        endMonitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseUp, .rightMouseUp]) { [weak self] event in
            DispatchQueue.main.async {
                MainActor.assumeIsolated { self?.end() }
            }
            return event
        }
    }
}

/// Transparent window-wide layer that becomes the AppKit drag destination for internal
/// playlist drags. Because it registers only the playlist UTI and proposes `.move`, the
/// system shows no "+" copy badge, the SwiftUI window-wide target never highlights, and
/// the drop resolves to the playlist row under the pointer via `PlaylistDropRegistry`.
final class PlaylistReorderDropView: NSView {
    /// Called on drop with the dragged playlist's id; returns whether the drag was handled.
    var onPerformDrop: (@MainActor (UUID) -> Bool)?

    private static let pasteboardType = NSPasteboard.PasteboardType(DragPayload.playlistType.identifier)

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        registerForDraggedTypes([Self.pasteboardType])
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        registerForDraggedTypes([Self.pasteboardType])
    }

    /// Only claim the hit-test chain while a playlist drag is in flight so ordinary
    /// clicks, hovers and track/Finder drags pass straight through to the SwiftUI
    /// content underneath.
    override func hitTest(_ point: NSPoint) -> NSView? {
        guard NSApp.currentEvent?.type == .leftMouseDragged else { return nil }
        return PlaylistDragSession.shared.isPlaylistDragActive ? self : nil
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation { .move }
    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation { .move }
    override func prepareForDragOperation(_ sender: NSDraggingInfo) -> Bool { true }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        // The playlist id travels as a lazy data representation on the drag pasteboard;
        // for an in-process drag a synchronous read resolves it. Fall back to enumerating
        // the dragging items' providers if the pasteboard hands over nothing.
        if let data = sender.draggingPasteboard.data(forType: Self.pasteboardType),
           let text = String(data: data, encoding: .utf8),
           let draggedID = DragPayload.parsePlaylistID(from: text) {
            return onPerformDrop?(draggedID) ?? false
        }
        var draggedID: UUID?
        sender.enumerateDraggingItems(options: [], for: self, classes: [NSPasteboardItem.self], searchOptions: [:]) { item, _, stop in
            guard let pasteboardItem = item.item as? NSPasteboardItem else { return }
            guard let data = pasteboardItem.data(forType: Self.pasteboardType),
                  let text = String(data: data, encoding: .utf8),
                  let id = DragPayload.parsePlaylistID(from: text) else { return }
            draggedID = id
            stop.pointee = true
        }
        guard let draggedID else { return false }
        return onPerformDrop?(draggedID) ?? false
    }

    override func concludeDragOperation(_ sender: NSDraggingInfo?) {
        PlaylistDragSession.shared.end()
    }

    override func draggingEnded(_ sender: NSDraggingInfo) {
        PlaylistDragSession.shared.end()
    }
}

struct PlaylistReorderDropLayer: NSViewRepresentable {
    let store: LibraryStore

    func makeNSView(context: Context) -> PlaylistReorderDropView {
        let view = PlaylistReorderDropView()
        let store = self.store
        view.onPerformDrop = { draggedID in
            guard let targetID = PlaylistDropRegistry.shared.playlist(atScreenPoint: NSEvent.mouseLocation) else {
                return false
            }
            store.movePlaylist(draggedID, to: targetID)
            return true
        }
        return view
    }

    func updateNSView(_ nsView: PlaylistReorderDropView, context: Context) {}
}

enum DropHandler {
    @MainActor
    static func addDroppedTracks(from providers: [NSItemProvider], to playlistID: UUID, store: LibraryStore) -> Bool {
        loadTrackIDs(from: providers) { ids in
            store.addTracks(ids, to: playlistID)
        }
    }

    /// Window-wide track drop: adds to the currently open playlist, otherwise asks where
    /// the dropped tracks should go (the playlist picker) so a drop anywhere works.
    @MainActor
    static func addDroppedTracksToDestination(from providers: [NSItemProvider], store: LibraryStore) -> Bool {
        loadTrackIDs(from: providers) { [weak store] ids in
            guard let store else { return }
            if let playlistID = store.selectedPlaylistID {
                store.addTracks(ids, to: playlistID)
            } else {
                store.presentPlaylistPicker(for: ids)
            }
        }
    }

    @MainActor
    static func movePlaylist(from providers: [NSItemProvider], to targetID: UUID, store: LibraryStore) -> Bool {
        guard let provider = providers.first(where: {
            $0.hasItemConformingToTypeIdentifier(DragPayload.playlistType.identifier)
        }) else { return false }
        provider.loadDataRepresentation(forTypeIdentifier: DragPayload.playlistType.identifier) { data, _ in
            guard let data,
                  let text = String(data: data, encoding: .utf8),
                  let draggedID = DragPayload.parsePlaylistID(from: text) else { return }
            Task { @MainActor in
                store.movePlaylist(draggedID, to: targetID)
            }
        }
        return true
    }

    @MainActor
    private static func loadTrackIDs(from providers: [NSItemProvider], onLoad: @escaping @MainActor ([UUID]) -> Void) -> Bool {
        guard let provider = providers.first(where: { $0.hasItemConformingToTypeIdentifier(DragPayload.trackType.identifier) }) else { return false }
        provider.loadDataRepresentation(forTypeIdentifier: DragPayload.trackType.identifier) { data, _ in
            guard let data, let text = String(data: data, encoding: .utf8) else { return }
            let ids = DragPayload.parseTrackIDs(from: text)
            guard !ids.isEmpty else { return }
            Task { @MainActor in
                onLoad(ids)
            }
        }
        return true
    }
}

struct SidebarView: View {
    @Environment(LibraryStore.self) private var store
    @Environment(RoomsStore.self) private var rooms
    @Environment(StreamsStore.self) private var streams

    @State private var showNewPlaylist = false
    @State private var showRoomCreate = false

    var body: some View {
        GeometryReader { geo in
            ScrollView {
                VStack(alignment: .leading, spacing: 2) {
                    sectionLabel("Библиотека")
                        .frame(maxWidth: .infinity, alignment: .center)

                    SidebarItem(
                        icon: "music.note.list",
                        title: "ALL TRACK’S",
                        count: store.library.tracks.count,
                        isSelected: store.selectedPlaylistID == nil && store.selectedRoomID == nil && store.selectedStreamID == nil
                    ) {
                        streams.leaveActive()
                        store.openRoom(nil)
                        store.clearPlaylistSelection()
                        store.selectedPlaylistID = nil
                    }
                    .padding(.top, 2)
                    .contextMenu {
                        Button {
                            store.exportLibraryToFile()
                        } label: {
                            Label("Поделиться", systemImage: "square.and.arrow.up")
                        }
                    }

                    HStack {
                        sectionLabel("Playlist’s")
                        Spacer()
                        Button {
                            showNewPlaylist = true
                        } label: {
                            Image(systemName: "plus")
                                .font(.system(size: 11, weight: .bold))
                                .foregroundStyle(Theme.text.opacity(0.9))
                                .frame(width: 24, height: 24)
                                .glassCircle(interactive: true)
                                .contentShape(Circle())
                        }
                        .buttonStyle(.plain)
                        .focusEffectDisabled()
                        .help("Новый плейлист")
                    }
                    .padding(.top, 18)

                    if !store.selectedPlaylistIDs.isEmpty {
                        playlistSelectionBar
                            .padding(.top, 4)
                            .padding(.bottom, 4)
                    }

                    if !store.library.playlists.isEmpty {
                        ForEach(store.library.playlists) { playlist in
                            PlaylistSidebarRow(playlist: playlist)
                        }
                        .padding(.top, 2)
                    }

                    // MARK: ROOM'S

                    HStack {
                        sectionLabel("ROOM’S")
                        Spacer()
                        Button {
                            showRoomCreate = true
                        } label: {
                            Image(systemName: "plus")
                                .font(.system(size: 11, weight: .bold))
                                .foregroundStyle(Theme.text.opacity(0.9))
                                .frame(width: 24, height: 24)
                                .glassCircle(interactive: true)
                                .contentShape(Circle())
                        }
                        .buttonStyle(.plain)
                        .focusEffectDisabled()
                        .help("Новая комната")
                    }
                    .padding(.top, 18)

                    if !rooms.saved.isEmpty {
                        ForEach(rooms.saved) { room in
                            RoomSidebarRow(room: room)
                        }
                        .padding(.top, 2)
                    }

                    // MARK: STREAM’S

                    HStack {
                        sectionLabel("STREAM’S")
                        Spacer()
                        Button {
                            streams.presentCreate()
                        } label: {
                            Image(systemName: "plus")
                                .font(.system(size: 11, weight: .bold))
                                .foregroundStyle(Theme.text.opacity(0.9))
                                .frame(width: 24, height: 24)
                                .glassCircle(interactive: true)
                                .contentShape(Circle())
                        }
                        .buttonStyle(.plain)
                        .focusEffectDisabled()
                        .help("Новая трансляция")
                    }
                    .padding(.top, 18)

                    if !streams.saved.isEmpty {
                        ForEach(streams.saved) { stream in
                            StreamSidebarRow(stream: stream)
                        }
                        .padding(.top, 2)
                    }
                }
                .padding(.horizontal, 10)
                .padding(.top, 16)
                .padding(.bottom, 20)
                .frame(minHeight: geo.size.height, alignment: .top)
            }
            .scrollIndicators(.hidden)
        }
        .sheet(isPresented: $showNewPlaylist) {
            PlaylistCreateView()
                .environment(store)
                .presentationBackground(Color.black)
        }
        .sheet(isPresented: $showRoomCreate) {
            RoomCreateView()
                .environment(store)
                .environment(rooms)
                .presentationBackground(Color.black)
        }
    }

    /// Compact batch-export bar shown above the playlist rows while Shift-selected playlists exist.
    private var playlistSelectionBar: some View {
        let count = store.selectedPlaylistIDs.count
        return HStack(spacing: 2) {
            HStack(spacing: 5) {
                Image(systemName: "checkmark.circle.fill")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(Theme.accent)
                Text("Выбрано: \(count)")
                    .font(.system(size: 11.5, weight: .semibold))
                    .monospacedDigit()
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
            }
            .layoutPriority(1)

            Spacer(minLength: 2)

            Button {
                store.exportSelectedPlaylistsToFile()
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "square.and.arrow.up")
                        .font(.system(size: 10, weight: .semibold))
                    Text("Экспорт")
                        .font(.system(size: 11, weight: .semibold))
                        .fixedSize(horizontal: true, vertical: false)
                }
                .foregroundStyle(Theme.text)
                .padding(.horizontal, 9)
                .frame(height: 26)
                .glassCapsule(interactive: true)
                .contentShape(Capsule())
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .fixedSize(horizontal: true, vertical: false)
            .help("Экспортировать выбранные плейлисты в один конфиг .link")

            Button {
                store.clearPlaylistSelection()
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 10, weight: .bold))
                    .foregroundStyle(Theme.textSecondary)
                    .frame(width: 22, height: 26)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .help("Снять выделение (Esc)")
        }
        .padding(.leading, 8)
        .padding(.trailing, 2)
        .frame(height: 34)
        .glassRounded(cornerRadius: 13, tint: Theme.accent.opacity(0.28))
    }

    private func sectionLabel(_ text: String) -> some View {
        Text(text.uppercased())
            .font(.system(size: 10.5, weight: .semibold))
            .tracking(0.8)
            .foregroundStyle(Theme.textTertiary)
            .padding(.horizontal, 10)
            .padding(.bottom, 4)
    }
}

struct SidebarItem: View {
    let icon: String
    let title: String
    let count: Int?
    let isSelected: Bool
    let action: () -> Void

    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 9) {
                Image(systemName: icon)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(isSelected ? Theme.accent : Theme.textSecondary)
                    .frame(width: 16)
                Text(title)
                    .font(.system(size: 13, weight: isSelected ? .semibold : .medium))
                    .foregroundStyle(isSelected ? Theme.text : Theme.textSecondary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if let count {
                    Text("\(count)")
                        .font(.system(size: 11, weight: .medium))
                        .monospacedDigit()
                        .foregroundStyle(Theme.textTertiary)
                }
            }
            .padding(.horizontal, 10)
            .frame(height: 36)
            .background(
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .fill(isSelected ? Theme.accentSoft : (hovering ? Theme.hover : Color.clear))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .stroke(isSelected ? Theme.accent.opacity(0.55) : Color.clear, lineWidth: 0.8)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .onHover { hovering = $0 }
    }
}

struct PlaylistSidebarRow: View {
    @Environment(LibraryStore.self) private var store
    @Environment(StreamsStore.self) private var streams
    @Environment(AudioPlayer.self) private var player
    let playlist: Playlist

    @State private var hovering = false
    @State private var showRename = false
    @State private var renameText = ""

    private var isSelected: Bool { store.selectedPlaylistID == playlist.id }
    private var isBulkSelected: Bool { store.selectedPlaylistIDs.contains(playlist.id) }

    private var rowBackground: Color {
        if isSelected { return Theme.accentSoft }
        if isBulkSelected { return Theme.accent.opacity(0.11) }
        if hovering { return Theme.hover }
        return .clear
    }

    private var rowBorder: Color {
        if isBulkSelected { return Theme.accent.opacity(0.45) }
        return .clear
    }

    var body: some View {
        HStack(spacing: 9) {
            Image(systemName: isBulkSelected ? "checkmark.circle.fill" : "music.note.list")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(isBulkSelected || isSelected ? Theme.accent : Theme.textSecondary)
                .frame(width: 16)
            Text(playlist.name)
                .font(.system(size: 13, weight: isSelected || isBulkSelected ? .semibold : .medium))
                .foregroundStyle(isSelected ? Theme.text : Theme.textSecondary)
                .lineLimit(1)
            Spacer(minLength: 4)
            Text("\(playlist.trackIDs.count)")
                .font(.system(size: 11, weight: .medium))
                .monospacedDigit()
                .foregroundStyle(Theme.textTertiary)
        }
        .padding(.horizontal, 10)
        .frame(height: 36)
        .background(
            RoundedRectangle(cornerRadius: 11, style: .continuous)
                .fill(rowBackground)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 11, style: .continuous)
                .stroke(rowBorder, lineWidth: 0.8)
        )
        .contentShape(Rectangle())
        .onTapGesture {
            handleClick()
        }
        .onHover { hovering = $0 }
        .background(PlaylistDropMarker(playlistID: playlist.id))
        .onDrag {
            PlaylistDragSession.shared.begin()
            return DragPayload.playlistItemProvider(id: playlist.id)
        }
        .contextMenu {
            Button {
                store.exportPlaylistToFile(playlist.id)
            } label: {
                Label("Поделиться", systemImage: "square.and.arrow.up")
            }
            Button("Переименовать") {
                renameText = playlist.name
                showRename = true
            }
            Divider()
            Button("Удалить плейлист", role: .destructive) {
                store.deletePlaylist(playlist.id)
            }
            Button("Удалить из библиотеки", role: .destructive) {
                // The playlist and every track it holds leave the library; stop
                // the player first when its current track is among them.
                let trackIDs = Set(playlist.trackIDs)
                if let current = player.currentTrack?.id, trackIDs.contains(current) {
                    player.stop()
                }
                store.deletePlaylistFromLibrary(playlist.id)
            }
        }
        .alert("Переименовать плейлист", isPresented: $showRename) {
            TextField("Название", text: $renameText)
            Button("Сохранить") {
                store.renamePlaylist(playlist.id, to: renameText)
            }
            Button("Отмена", role: .cancel) {}
        } message: {
            Text("Введите новое название")
        }
    }

    private func handleClick() {
        let shift = NSEvent.modifierFlags.contains(.shift)
        if shift {
            // Shift-click is pointwise (toggle only this playlist), so leave the open
            // playlist alone and make sure Esc reaches the window key monitor.
            NSApp.keyWindow?.makeFirstResponder(nil)
        }
        if !shift { streams.leaveActive() }
        store.handlePlaylistClick(playlist.id, toggleSelection: shift)
    }

}

/// Sidebar row of a saved room: name, server/live hints and a context menu
/// (copy invite, reconnect, leave/forget).
struct RoomSidebarRow: View {
    @Environment(LibraryStore.self) private var store
    @Environment(RoomsStore.self) private var rooms
    @Environment(StreamsStore.self) private var streams
    let room: SavedRoom

    @State private var hovering = false

    private var isSelected: Bool { store.selectedRoomID == room.id }
    private var isLive: Bool { rooms.activeRoomID == room.id && rooms.connection == .online }

    var body: some View {
        Button {
            open()
        } label: {
            HStack(spacing: 9) {
                Image(systemName: room.hostToken != nil ? "person.wave.2.fill" : "person.3.fill")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(isSelected || isLive ? Theme.accent : Theme.textSecondary)
                    .frame(width: 16)
                VStack(alignment: .leading, spacing: 0) {
                    Text(room.name)
                        .font(.system(size: 13, weight: isSelected ? .semibold : .medium))
                        .foregroundStyle(isSelected ? Theme.text : Theme.textSecondary)
                        .lineLimit(1)
                }
                Spacer(minLength: 4)
                if isLive {
                    Circle()
                        .fill(Theme.success)
                        .frame(width: 6, height: 6)
                }
            }
            .padding(.horizontal, 10)
            .frame(height: 36)
            .background(
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .fill(isSelected ? Theme.accentSoft : (hovering ? Theme.hover : Color.clear))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .stroke(isSelected ? Theme.accent.opacity(0.55) : Color.clear, lineWidth: 0.8)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .onHover { hovering = $0 }
        .contextMenu {
            Button {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(room.shareURL, forType: .string)
                store.showToast("Ссылка-приглашение скопирована")
            } label: {
                Label("Скопировать ссылку", systemImage: "link")
            }
            Button {
                open()
            } label: {
                Label("Переподключиться", systemImage: "arrow.clockwise")
            }
            Divider()
            if room.hostToken != nil {
                Button("Удалить комнату", role: .destructive) {
                    if store.selectedRoomID == room.id { store.openRoom(nil) }
                    Task {
                        if let failure = await rooms.forget(room) {
                            store.showToast("Не удалось удалить комнату на сервере: \(failure)", error: true)
                        } else {
                            store.showToast("Комната удалена на сервере")
                        }
                    }
                }
            } else {
                Button("Забыть комнату", role: .destructive) {
                    if store.selectedRoomID == room.id { store.openRoom(nil) }
                    Task { _ = await rooms.forget(room) }
                }
            }
        }
    }

    private func open() {
        streams.leaveActive()
        store.openRoom(room.id)
        if rooms.activeRoomID != room.id {
            var updated = room
            updated.lastJoinedAt = Date()
            rooms.activate(updated)
        } else if rooms.connection != .online {
            // Auto-retries are bounded; clicking the room retries immediately.
            rooms.reconnect()
        }
    }
}

/// Sidebar row of a live stream: highlights the broadcaster's control room and
/// the stream currently playing, with invite/leave/end actions in the menu.
struct StreamSidebarRow: View {
    @Environment(LibraryStore.self) private var store
    @Environment(StreamsStore.self) private var streams
    let stream: SavedStream

    @State private var hovering = false

    private var isSelected: Bool {
        store.selectedStreamID == stream.id || streams.controlStreamID == stream.id
    }

    private var isLive: Bool {
        if streams.controlStreamID == stream.id || streams.activeStreamID == stream.id {
            return streams.live
        }
        return false
    }

    var body: some View {
        Button {
            open()
        } label: {
            HStack(spacing: 9) {
                Image(systemName: stream.isHost ? "dot.radiowaves.left.and.right" : "headphones")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(isSelected || isLive ? Theme.accent : Theme.textSecondary)
                    .frame(width: 16)
                Text(stream.name)
                    .font(.system(size: 13, weight: isSelected ? .semibold : .medium))
                    .foregroundStyle(isSelected ? Theme.text : Theme.textSecondary)
                    .lineLimit(1)
                Spacer(minLength: 4)
                if isLive {
                    Circle()
                        .fill(Theme.success)
                        .frame(width: 6, height: 6)
                }
            }
            .padding(.horizontal, 10)
            .frame(height: 36)
            .background(
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .fill(isSelected ? Theme.accentSoft : (hovering ? Theme.hover : Color.clear))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .stroke(isSelected ? Theme.accent.opacity(0.55) : Color.clear, lineWidth: 0.8)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .onHover { hovering = $0 }
        .contextMenu {
            Button {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(stream.shareURL, forType: .string)
                store.showToast("Ссылка на трансляцию скопирована")
            } label: {
                Label("Скопировать ссылку", systemImage: "link")
            }
            if stream.isHost {
                Button {
                    open()
                } label: {
                    Label("Окно управления", systemImage: "slider.horizontal.3")
                }
            }
            Divider()
            if stream.isHost {
                Button("Закончить трансляцию", role: .destructive) {
                    if store.selectedStreamID == stream.id { store.openStream(nil) }
                    Task {
                        if let failure = await streams.stopBroadcast(id: stream.id) {
                            store.showToast("Трансляция завершена локально, сервер вернул ошибку: \(failure)", error: true)
                        } else {
                            store.showToast("Трансляция завершена, комната удалена")
                        }
                    }
                }
            } else {
                Button("Выход") {
                    if store.selectedStreamID == stream.id { store.openStream(nil) }
                    Task { _ = await streams.forget(stream) }
                }
            }
        }
    }

    private func open() {
        if stream.isHost {
            streams.open(stream)
            return
        }
        store.openStream(stream.id)
        streams.open(stream)
    }
}
