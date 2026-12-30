import SwiftUI
import AppKit

/// Active room panel: header with the shared shuffle control and selection
/// actions, permission-aware add-link field and the synchronized queue. All
/// controls send commands to the server; the local player mirrors the
/// authoritative transport.
struct RoomView: View {
    @Environment(RoomsStore.self) private var rooms
    @Environment(AudioPlayer.self) private var player
    @Environment(LibraryStore.self) private var store

    @State private var showClearQueueConfirm = false
    @State private var showQueuePicker = false

    private var selectionCount: Int { rooms.selectedTrackIDs.count }

    var body: some View {
        @Bindable var rooms = rooms
        let tracks = rooms.queueTracks

        VStack(spacing: 0) {
            header(tracks: tracks)
            if rooms.canControl {
                addLinkField
                    .padding(.horizontal, 24)
                    .padding(.bottom, 12)
            }
            if tracks.isEmpty {
                Spacer(minLength: 0)
                emptyState
                Spacer(minLength: 0)
            } else {
                ScrollView {
                    LazyVStack(spacing: 2) {
                        Color.clear.frame(height: 0).id("room-top")
                        ForEach(tracks.indices, id: \.self) { index in
                            let track = tracks[index]
                            RoomTrackRow(
                                track: track,
                                index: index,
                                isCurrent: rooms.snapshot?.playback.trackID == track.serverID,
                                isPlaying: rooms.snapshot?.playback.status == "playing"
                                    && rooms.snapshot?.playback.trackID == track.serverID,
                                canEdit: rooms.canControl
                            )
                        }
                    }
                    .padding(.horizontal, 14)
                    .padding(.top, 2)
                    .padding(.bottom, 124)
                }
                .scrollIndicators(.hidden)
            }
        }
        .onDisappear { rooms.clearSelection() }
        .sheet(isPresented: $showQueuePicker) {
            RoomQueuePickerView()
                .environment(store)
                .environment(rooms)
                .presentationBackground(Color.black)
        }
        .sheet(isPresented: $showClearQueueConfirm) {
            RoomClearQueueConfirmView(count: rooms.queueTracks.count) {
                rooms.clearQueue()
            }
            .environment(rooms)
            .environment(store)
            .presentationBackground(Color.black)
        }
    }

    // MARK: - Header

    private func header(tracks: [Track]) -> some View {
        HStack(alignment: .bottom, spacing: 16) {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 9) {
                    Text(rooms.snapshot?.name ?? rooms.activeRoom?.name ?? "Комната")
                        .font(.system(size: 28, weight: .bold, design: .rounded))
                        .foregroundStyle(Theme.text)
                        .lineLimit(1)
                    statusBadge
                }
                Text(metaLine(tracks: tracks))
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(Theme.textSecondary)
                    .lineLimit(1)
            }

            Spacer(minLength: 12)

            if selectionCount > 0 {
                selectionBar
            } else if !tracks.isEmpty, rooms.canControl {
                HStack(spacing: 8) {
                    Button {
                        showClearQueueConfirm = true
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "trash")
                                .font(.system(size: 11, weight: .semibold))
                            Text("Очистить очередь")
                                .font(.system(size: 12.5, weight: .semibold))
                        }
                        .foregroundStyle(Theme.text)
                        .padding(.horizontal, 14)
                        .frame(height: 36)
                        .glassCapsule(interactive: true)
                        .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .focusEffectDisabled()
                    .help("Удалить все треки из очереди комнаты на сервере")

                    Button {
                        rooms.shuffle()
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
        }
        .padding(.horizontal, 24)
        .padding(.top, 24)
        .padding(.bottom, 16)
    }

    // MARK: - Selection actions

    private var selectionBar: some View {
        HStack(spacing: 8) {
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
                addSelectionToLibrary()
            } label: {
                selectionActionLabel(icon: "text.badge.plus", title: "В библиотеку")
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .help("Добавить выбранные треки в библиотеку")

            if rooms.canControl {
                Button {
                    removeSelected()
                } label: {
                    selectionActionLabel(icon: "trash", title: "Удалить")
                }
                .buttonStyle(.plain)
                .focusEffectDisabled()
                .help("Удалить выбранные треки на сервере")
            }

            Button {
                rooms.clearSelection()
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

    private func selectionActionLabel(icon: String, title: String) -> some View {
        HStack(spacing: 6) {
            Image(systemName: icon)
                .font(.system(size: 11, weight: .semibold))
            Text(title)
                .font(.system(size: 12.5, weight: .semibold))
        }
        .foregroundStyle(Theme.text)
        .padding(.horizontal, 14)
        .frame(height: 36)
        .glassCapsule(interactive: true)
        .contentShape(Capsule())
    }

    private func addSelectionToLibrary() {
        let tracks = rooms.selectedTracksInQueue()
        rooms.clearSelection()
        store.addRoomTracksToLibrary(tracks)
    }

    private func removeSelected() {
        let ids = rooms.selectedTracksInQueue().map(\.id)
        rooms.clearSelection()
        rooms.removeTracks(ids)
    }

    @ViewBuilder
    private var statusBadge: some View {
        let connected = rooms.connection == .online
        HStack(spacing: 5) {
            Circle()
                .fill(connected ? Theme.success : Theme.textTertiary)
                .frame(width: 7, height: 7)
            Text(connected ? "live" : (rooms.connection == .connecting ? "подключение…" : "офлайн"))
                .font(.system(size: 10.5, weight: .bold))
                .foregroundStyle(connected ? Theme.success : Theme.textTertiary)
        }
        .padding(.horizontal, 9)
        .padding(.vertical, 4)
        .background(Capsule().fill(Color.white.opacity(0.07)))
    }

    private func metaLine(tracks: [Track]) -> String {
        var parts: [String] = [TimeFormat.tracksMeta(count: tracks.count, duration: tracks.compactMap(\.duration).reduce(0, +))]
        if rooms.listeners > 0 { parts.append("слушают: \(rooms.listeners)") }
        return parts.joined(separator: " · ")
    }

    // MARK: - Add link

    private var addLinkField: some View {
        RoomAddLinkField(onPickPlaylists: { showQueuePicker = true })
    }

    // MARK: - Empty

    private var emptyState: some View {
        VStack(spacing: 14) {
            ZStack {
                Circle()
                    .fill(Theme.elevated)
                    .frame(width: 76, height: 76)
                    .overlay(Circle().strokeBorder(Color.white.opacity(0.12), lineWidth: 1))
                Image(systemName: "person.3")
                    .font(.system(size: 26, weight: .semibold))
                    .foregroundStyle(Theme.textTertiary)
            }
            Text(rooms.canControl ? "В очереди комнаты пока пусто" : "Хост ещё ничего не добавил")
                .font(.system(size: 17, weight: .semibold))
                .foregroundStyle(Theme.text)
            Text(rooms.canControl
                 ? "Вставьте ссылку на трек, плейлист или конфиг SoundLink в поле выше — музыка заиграет для всех."
                 : "Как только появятся треки, они включатся здесь автоматически.")
                .font(.system(size: 13))
                .foregroundStyle(Theme.textSecondary)
                .multilineTextAlignment(.center)
                .lineSpacing(3)
                .frame(maxWidth: 380)
        }
        .padding(.horizontal, 24)
    }
}

/// Text field above the room queue: pasting a link sends it to the server,
/// which extracts and broadcasts the updated queue.
struct RoomAddLinkField: View {
    @Environment(RoomsStore.self) private var rooms
    var onPickPlaylists: () -> Void = {}
    @State private var text = ""
    @FocusState private var focused: Bool

    var body: some View {
        @Bindable var rooms = rooms
        HStack(spacing: 10) {
            Button(action: onPickPlaylists) {
                Image(systemName: "plus.circle")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(Theme.accent)
                    .frame(width: 20, height: 20)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .help("Добавить плейлисты в очередь…")
            TextField("Добавить в комнату: ссылка, плейлист или .link…", text: $text)
                .textFieldStyle(.plain)
                .font(.system(size: 13))
                .foregroundStyle(Theme.text)
                .focused($focused)
                .onSubmit { submit() }
            if rooms.isBusy {
                ProgressView().controlSize(.small).tint(.white)
            } else if !text.trimmed.isEmpty {
                Button(action: submit) {
                    Image(systemName: "arrow.up.circle.fill")
                        .font(.system(size: 16, weight: .semibold))
                        .foregroundStyle(Theme.accent)
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 14)
        .frame(height: 40)
        .glassCapsule(tint: focused ? Theme.accent.opacity(0.18) : nil)
        .overlay(
            Capsule().strokeBorder(focused ? Theme.accent.opacity(0.7) : Color.clear, lineWidth: 1)
        )
    }

    private func submit() {
        let value = text
        text = ""
        rooms.addLink(value)
    }
}

/// Row in the room queue. The number selects the row (Shift — range); clicking
/// the content plays it on the room transport (if allowed). The context menu can
/// copy the link, add to the library, or remove the track from the queue.
struct RoomTrackRow: View {
    @Environment(RoomsStore.self) private var rooms
    @Environment(LibraryStore.self) private var store

    let track: Track
    let index: Int
    let isCurrent: Bool
    let isPlaying: Bool
    let canEdit: Bool

    @State private var hovering = false

    private var isSelected: Bool { rooms.selectedTrackIDs.contains(track.id) }

    var body: some View {
        HStack(spacing: 12) {
            numberButton

            HStack(spacing: 12) {
                ArtworkView(track: track, size: 38, cornerRadius: 7)

                VStack(alignment: .leading, spacing: 2) {
                    Text(track.displayTitle)
                        .font(.system(size: 13.5, weight: isCurrent ? .semibold : .regular))
                        .foregroundStyle(isCurrent ? Theme.accent : Theme.text)
                        .lineLimit(1)
                    Text(track.displayArtist)
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.textSecondary)
                        .lineLimit(1)
                }

                Spacer(minLength: 12)

                if let label = track.sourceLabel {
                    Text(label)
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(Theme.text.opacity(0.78))
                        .padding(.horizontal, 8)
                        .padding(.vertical, 4)
                        .background(Capsule().fill(Color.white.opacity(0.085)))
                        .overlay(Capsule().strokeBorder(Color.white.opacity(0.13), lineWidth: 0.6))
                }

                Text(track.duration.map { TimeFormat.clock($0) } ?? "–:––")
                    .font(.system(size: 12, weight: .medium))
                    .monospacedDigit()
                    .foregroundStyle(Theme.textTertiary)
                    .frame(width: 44, alignment: .trailing)
            }
            .contentShape(Rectangle())
            .onTapGesture {
                if rooms.canControl {
                    rooms.playTrack(track.id)
                }
            }
        }
        .padding(.horizontal, 12)
        .frame(height: 56)
        .background(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .fill(rowBackground)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(isSelected ? Theme.accent.opacity(0.60) : Color.clear, lineWidth: 0.8)
        )
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
        .contextMenu { contextMenu }
        .animation(.easeOut(duration: 0.12), value: hovering)
        .animation(.easeOut(duration: 0.12), value: isSelected)
    }

    // MARK: - Number / selection slot

    /// Clicking the number selects the row (Shift-click selects a range).
    private var numberButton: some View {
        Button {
            toggleSelection()
        } label: {
            ZStack {
                if isSelected {
                    Image(systemName: "checkmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.accent)
                } else if isCurrent {
                    Image(systemName: isPlaying ? "speaker.wave.2.fill" : "speaker.fill")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.accent)
                } else {
                    Text("\(index + 1)")
                        .font(.system(size: 12, weight: .medium))
                        .monospacedDigit()
                        .foregroundStyle(Theme.textTertiary)
                }
            }
            .frame(width: 28, height: 34)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .help(isSelected ? "Снять выделение" : "Выделить трек (Shift — выбрать диапазон)")
    }

    private func toggleSelection() {
        // Move keyboard focus off any text field so Esc acts on the selection.
        NSApp.keyWindow?.makeFirstResponder(nil)
        let extend = NSEvent.modifierFlags.contains(.shift)
        rooms.toggleSelection(of: track.id, extendRange: extend)
    }

    private var rowBackground: Color {
        if isSelected { return Theme.accent.opacity(0.17) }
        if hovering { return Theme.hover }
        if isCurrent { return Theme.accentSoft }
        return .clear
    }

    // MARK: - Context menu

    @ViewBuilder
    private var contextMenu: some View {
        let bulk = rooms.actionTrackIDs(for: track.id)

        if rooms.canControl {
            Button {
                rooms.playTrack(track.id)
            } label: {
                Label("Слушать", systemImage: "play.fill")
            }
        }

        Button {
            addToLibrary(bulk)
        } label: {
            Label(
                bulk.count > 1 ? "Добавить треки (\(bulk.count))…" : "Добавить трек…",
                systemImage: "text.badge.plus"
            )
        }

        Divider()

        Button {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(track.sourceURL, forType: .string)
        } label: {
            Label("Скопировать ссылку трека", systemImage: "link")
        }

        if canEdit {
            Divider()
            Button("Убрать из комнаты", role: .destructive) {
                rooms.removeTrack(track.id)
            }
        }
    }

    /// Adds the clicked row — or the whole selection when the row is part of a
    /// multi-selection — to the library, opening the standard playlist picker.
    private func addToLibrary(_ ids: [UUID]) {
        let tracks = rooms.tracks(withIDs: ids)
        rooms.clearSelection()
        store.addRoomTracksToLibrary(tracks)
    }
}
