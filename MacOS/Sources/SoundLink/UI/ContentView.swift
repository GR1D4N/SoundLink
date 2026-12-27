import SwiftUI
import AppKit
import UniformTypeIdentifiers

struct ContentView: View {
    @Environment(LibraryStore.self) private var store
    @Environment(AudioPlayer.self) private var player
    @Environment(RoomsStore.self) private var rooms
    @State private var promptCameFromSelection = false
    @State private var keyMonitor: Any?

    private var selectionCount: Int { store.selectedTrackIDs.count }

    var body: some View {
        Group {
            if store.selectedRoomID != nil {
                RoomView()
            } else if store.selectedStreamID != nil {
                StreamView()
            } else {
                libraryView
            }
        }
        .onAppear { installKeyMonitor() }
        .onDisappear { removeKeyMonitor() }
    }

    @ViewBuilder
    private var libraryView: some View {
        @Bindable var store = store
        let view = store.trackListView
        let tracks = view.tracks
        let totalDuration = view.totalDuration

        ZStack {
            VStack(spacing: 0) {
                header(tracks: tracks, totalDuration: totalDuration)

                if tracks.isEmpty {
                    Spacer(minLength: 0)
                    emptyState
                    Spacer(minLength: 0)
                } else {
                    ScrollViewReader { proxy in
                        ScrollView {
                            LazyVStack(spacing: 2) {
                                Color.clear
                                    .frame(height: 0)
                                    .id("list-top")
                                ForEach(view.rows) { row in
                                    TrackRow(
                                        track: tracks[row.index],
                                        index: row.index,
                                        tracks: tracks,
                                        isCurrent: player.currentTrack?.id == row.id,
                                        isPlaying: player.isPlaying && player.currentTrack?.id == row.id
                                    )
                                }
                            }
                            .padding(.horizontal, 14)
                            .padding(.top, 4)
                            // Leave room above the floating player bar when scrolled to the end.
                            .padding(.bottom, 124)
                        }
                        .scrollIndicators(.automatic)
                        .onAppear { proxy.scrollTo("list-top", anchor: .top) }
                        .onChange(of: store.selectedPlaylistID) { _, _ in
                            proxy.scrollTo("list-top", anchor: .top)
                        }
                        .onChange(of: store.appliedSearchQuery) { _, _ in
                            proxy.scrollTo("list-top", anchor: .top)
                        }
                    }
                }
            }
        }
        .onChange(of: store.viewRevision) { _, _ in
            // Keep the selection in sync with what is actually visible in this view.
            store.pruneSelectionToVisible()
        }
        .onChange(of: store.pendingPlaylistPrompt) { oldValue, newValue in
            if oldValue != nil, newValue == nil, promptCameFromSelection {
                promptCameFromSelection = false
                store.clearSelection()
            }
        }
        .sheet(item: $store.pendingTrackEdit) { prompt in
            if let track = store.track(with: prompt.trackID) {
                TrackEditorView(track: track)
                    .environment(store)
                    .environment(player)
                    .presentationBackground(Color.black)
            }
        }
    }

    private func header(tracks: [Track], totalDuration: Double) -> some View {
        HStack(alignment: .bottom, spacing: 16) {
            VStack(alignment: .leading, spacing: 6) {
                Text(store.currentTitle)
                    .font(.system(size: 28, weight: .bold, design: .rounded))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                Text(metaText(tracks: tracks, totalDuration: totalDuration))
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(Theme.textSecondary)
                    .lineLimit(1)
            }

            Spacer(minLength: 12)

            if selectionCount > 0 {
                selectionBar(tracks: tracks)
            } else if !tracks.isEmpty {
                Button {
                    player.shuffleAndPlay(tracks)
                } label: {
                    Image(systemName: "shuffle")
                        .font(.system(size: 14, weight: .bold))
                        .foregroundStyle(Theme.accent)
                        .frame(width: 42, height: 42)
                        .glassCircle(tint: Theme.accent.opacity(0.16), interactive: true)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .focusEffectDisabled()
                .help("Перемешать и включить")
            }
        }
        .padding(.horizontal, 24)
        .padding(.top, 24)
        .padding(.bottom, 16)
    }

    // MARK: - Selection actions

    private func selectionBar(tracks: [Track]) -> some View {
        let inPlaylist = store.selectedPlaylistID != nil
        return HStack(spacing: 8) {
            HStack(spacing: 6) {
                Image(systemName: "checkmark.circle.fill")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Theme.accent)
                Text("Выбрано: \(selectionCount)")
                    .font(.system(size: 12.5, weight: .semibold))
                    .monospacedDigit()
                    .foregroundStyle(Theme.text)
            }
            .padding(.horizontal, 12)
            .frame(height: 36)
            .glassCapsule(tint: Theme.accentTint)

            Button {
                let ids = store.orderedSelectedTrackIDs()
                promptCameFromSelection = true
                store.presentPlaylistPicker(for: ids)
            } label: {
                selectionActionLabel(icon: "text.badge.plus", title: "В плейлист", tint: Theme.text)
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .help("Добавить выбранные треки в плейлист")

            Button {
                store.exportTracksToFile(store.orderedSelectedTrackIDs())
            } label: {
                selectionActionLabel(icon: "square.and.arrow.up", title: "Поделиться", tint: Theme.text)
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .help("Экспортировать выбранные треки в .link-файл")

            Button {
                deleteSelected()
            } label: {
                selectionActionLabel(icon: "trash", title: inPlaylist ? "Убрать" : "Удалить", tint: Theme.text)
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .help(inPlaylist ? "Убрать выбранные треки из плейлиста" : "Удалить выбранные треки из библиотеки")

            Button {
                store.clearSelection()
            } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 11, weight: .bold))
                    .foregroundStyle(Theme.textSecondary)
                    .frame(width: 30, height: 34)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .help("Снять выделение")
        }
    }

    private func selectionActionLabel(icon: String, title: String, tint: Color) -> some View {
        HStack(spacing: 6) {
            Image(systemName: icon)
                .font(.system(size: 11, weight: .semibold))
            Text(title)
                .font(.system(size: 12.5, weight: .semibold))
        }
        .foregroundStyle(tint)
        .padding(.horizontal, 14)
        .frame(height: 36)
        .glassCapsule(interactive: true)
        .contentShape(Capsule())
    }

    private func deleteSelected() {
        Self.deleteSelectedTracks(store: store, player: player)
    }

    @MainActor
    private static func deleteSelectedTracks(store: LibraryStore, player: AudioPlayer) {
        let ids = store.selectedTrackIDs
        guard !ids.isEmpty else { return }
        if let playlistID = store.selectedPlaylistID {
            store.removeTracks(ids, fromPlaylist: playlistID)
            store.clearSelection()
        } else {
            if let current = player.currentTrack?.id, ids.contains(current) {
                player.stop()
            }
            store.removeTracksFromLibrary(ids)
        }
    }

    // MARK: - Keyboard: Delete removes selected tracks, Esc clears selection

    private func installKeyMonitor() {
        guard keyMonitor == nil else { return }
        let store = store
        let player = player
        let rooms = rooms
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { event in
            // Let text fields, sheets, alerts and menus handle their own keys.
            guard let window = event.window,
                  window.sheetParent == nil,
                  window.attachedSheet == nil,
                  NSApp.modalWindow == nil,
                  !(window.firstResponder is NSTextView) else { return event }

            switch event.keyCode {
            case 51, 117: // Delete / Backspace and Forward Delete
                // Rooms remove tracks through the server, so only the library reacts.
                guard store.selectedRoomID == nil, !store.selectedTrackIDs.isEmpty else { return event }
                Task { @MainActor in
                    Self.deleteSelectedTracks(store: store, player: player)
                }
                return nil
            case 53: // Esc
                let hasLibrarySelection = !store.selectedTrackIDs.isEmpty || !store.selectedPlaylistIDs.isEmpty
                guard hasLibrarySelection || !rooms.selectedTrackIDs.isEmpty else { return event }
                Task { @MainActor in
                    store.clearSelection()
                    store.clearPlaylistSelection()
                    rooms.clearSelection()
                }
                return nil
            default:
                return event
            }
        }
    }

    private func removeKeyMonitor() {
        if let monitor = keyMonitor {
            NSEvent.removeMonitor(monitor)
            keyMonitor = nil
        }
    }

    // MARK: - Header meta

    private func metaText(tracks: [Track], totalDuration: Double) -> String {
        guard !store.appliedSearchQuery.isEmpty else {
            return TimeFormat.tracksMeta(count: tracks.count, duration: totalDuration)
        }
        return "Найдено: \(TimeFormat.tracksMeta(count: tracks.count, duration: totalDuration))"
    }

    @ViewBuilder
    private var emptyState: some View {
        let searching = !store.appliedSearchQuery.isEmpty
        let inPlaylist = store.selectedPlaylistID != nil

        VStack(spacing: 14) {
            ZStack {
                Circle()
                    .fill(Theme.elevated)
                    .frame(width: 76, height: 76)
                    .overlay(Circle().strokeBorder(Color.white.opacity(0.12), lineWidth: 1))
                Image(systemName: searching ? "magnifyingglass" : (inPlaylist ? "music.note.list" : "link"))
                    .font(.system(size: 26, weight: .semibold))
                    .foregroundStyle(Theme.textTertiary)
            }

            Text(title(searching: searching, inPlaylist: inPlaylist))
                .font(.system(size: 17, weight: .semibold))
                .foregroundStyle(Theme.text)

            Text(subtitle(searching: searching, inPlaylist: inPlaylist))
                .font(.system(size: 13))
                .foregroundStyle(Theme.textSecondary)
                .multilineTextAlignment(.center)
                .lineSpacing(3)
                .frame(maxWidth: 380)
        }
        .padding(.horizontal, 24)
    }

    private func title(searching: Bool, inPlaylist: Bool) -> String {
        if searching { return "Ничего не найдено" }
        if inPlaylist { return "Плейлист пока пуст" }
        return "Библиотека пуста"
    }

    private func subtitle(searching: Bool, inPlaylist: Bool) -> String {
        if searching {
            if let playlist = store.selectedPlaylist, inPlaylist {
                return "В плейлисте «\(playlist.name)» нет треков по этому запросу.\nПоиск идёт только по выбранному плейлисту."
            }
            return "Попробуйте изменить запрос"
        }
        if inPlaylist {
            return "Перетащите треки сюда или в любую часть окна, либо добавьте через контекстное меню"
        }
        return "Вставьте ссылку на трек или плейлист в строку сверху\nи нажмите +"
    }
}
