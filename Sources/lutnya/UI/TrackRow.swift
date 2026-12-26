import SwiftUI
import AppKit

struct TrackRow: View {
    @Environment(LibraryStore.self) private var store
    @Environment(AudioPlayer.self) private var player

    let track: Track
    let index: Int
    let tracks: [Track]
    let isCurrent: Bool
    let isPlaying: Bool

    @State private var hovering = false
    @State private var numberHovering = false

    private var inPlaylist: Bool { store.selectedPlaylistID != nil }
    private var isSelected: Bool { store.selectedTrackIDs.contains(track.id) }

    /// When this row belongs to the current selection, bulk actions apply to all selected tracks
    /// (in list order); otherwise only to this row.
    private var actionTrackIDs: [UUID] {
        let selected = store.selectedTrackIDs
        if selected.contains(track.id) {
            let ids = tracks.map(\.id).filter { selected.contains($0) }
            if ids.count > 1 { return ids }
        }
        return [track.id]
    }

    private var dragPayload: String {
        DragPayload.trackPayload(actionTrackIDs)
    }

    var body: some View {
        HStack(spacing: 12) {
            numberButton

            HStack(spacing: 12) {
                ArtworkView(track: track, size: 38, cornerRadius: 7)

                VStack(alignment: .leading, spacing: 2) {
                    Text(track.displayTitle)
                        .font(.system(size: 13.5, weight: .medium))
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
                player.play(track: track, queue: tracks)
            }

            Button {
                removeQuickly()
            } label: {
                Image(systemName: inPlaylist ? "minus" : "trash")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(Theme.textSecondary)
                    .frame(width: 26, height: 26)
                    .background(Circle().fill(Color.white.opacity(0.08)))
                    .overlay(Circle().strokeBorder(Color.white.opacity(0.12), lineWidth: 0.6))
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .help(inPlaylist ? "Убрать из плейлиста" : "Удалить из библиотеки")
            .opacity(hovering ? 1 : 0)
        }
        .padding(.horizontal, 12)
        .frame(height: 56)
        .background(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .fill(rowBackground)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(
                    isSelected ? Theme.accent.opacity(0.60) : Color.white.opacity(hovering ? 0.08 : 0),
                    lineWidth: 0.8
                )
        )
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
        .onDrag {
            DragPayload.itemProvider(trackIDs: actionTrackIDs)
        }
        .contextMenu { contextMenu }
        .animation(.easeOut(duration: 0.12), value: hovering)
        .animation(.easeOut(duration: 0.12), value: isSelected)
    }

    // MARK: - Number / selection slot

    /// Clicking the number selects the track (Shift-click selects a range);
    /// this is also where the "now playing" indicator lives.
    private var numberButton: some View {
        Button {
            toggleSelection()
        } label: {
            ZStack {
                if isSelected {
                    Circle()
                        .fill(
                            LinearGradient(
                                colors: [Theme.accent, Theme.accentStrong],
                                startPoint: .topLeading,
                                endPoint: .bottomTrailing
                            )
                        )
                        .frame(width: 22, height: 22)
                        .shadow(color: Theme.accent.opacity(0.55), radius: 6, y: 2)
                    Image(systemName: "checkmark")
                        .font(.system(size: 9, weight: .heavy))
                        .foregroundStyle(.white)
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
            .background(
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .fill(numberHovering && !isSelected ? Color.white.opacity(0.09) : Color.clear)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .onHover { numberHovering = $0 }
        .help(isSelected ? "Снять выделение" : "Выделить трек (Shift — выбрать диапазон)")
    }

    private func toggleSelection() {
        // Move keyboard focus off any text field so Delete/Esc act on the track selection.
        NSApp.keyWindow?.makeFirstResponder(nil)
        let extend = NSEvent.modifierFlags.contains(.shift)
        store.toggleSelection(of: track.id, in: tracks, extendRange: extend)
    }

    private var rowBackground: Color {
        if isSelected { return Theme.accent.opacity(0.17) }
        if hovering { return Color.white.opacity(0.075) }
        if isCurrent { return Theme.accent.opacity(0.09) }
        return .clear
    }

    private func removeQuickly() {
        if let playlistID = store.selectedPlaylistID {
            store.removeTrack(track.id, fromPlaylist: playlistID)
        } else {
            deleteFromLibrary()
        }
    }

    private func deleteFromLibrary() {
        let ids = actionTrackIDs
        if let current = player.currentTrack?.id, ids.contains(current) {
            player.stop()
        }
        store.removeTracksFromLibrary(Set(ids))
    }

    @ViewBuilder
    private var contextMenu: some View {
        let bulk = actionTrackIDs
        Button {
            player.play(track: track, queue: tracks)
        } label: {
            Label("Слушать", systemImage: "play.fill")
        }

        Button {
            store.presentTrackEditor(for: track.id)
        } label: {
            Label("Редактировать трек…", systemImage: "pencil")
        }

        Menu(bulk.count > 1 ? "Добавить выбранные (\(bulk.count)) в плейлист" : "Добавить в плейлист") {
            let items = store.orderedPlaylists()
            if items.isEmpty {
                Text("Нет плейлистов")
            } else {
                ForEach(items) { playlist in
                    Button(playlist.name) {
                        store.addTracks(bulk, to: playlist.id)
                    }
                }
            }
        }

        if let playlistID = store.selectedPlaylistID,
           let playlist = store.library.playlists.first(where: { $0.id == playlistID }),
           let position = playlist.trackIDs.firstIndex(of: track.id) {
            Divider()
            if bulk.count == 1 {
                Button("Переместить вверх") {
                    store.moveTrack(in: playlistID, at: position, offset: -1)
                }
                .disabled(position == 0)
                Button("Переместить вниз") {
                    store.moveTrack(in: playlistID, at: position, offset: 1)
                }
                .disabled(position >= playlist.trackIDs.count - 1)
            }
            Button(bulk.count > 1 ? "Убрать выбранные из плейлиста (\(bulk.count))" : "Убрать из плейлиста") {
                if bulk.count > 1 {
                    store.removeTracks(Set(bulk), fromPlaylist: playlistID)
                    store.clearSelection()
                } else {
                    store.removeTrack(track.id, fromPlaylist: playlistID)
                }
            }
        }

        Divider()

        Button("Скопировать ссылку") {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(track.sourceURL, forType: .string)
            store.showToast("Ссылка скопирована")
        }

        Button(bulk.count > 1 ? "Удалить выбранные из библиотеки" : "Удалить из библиотеки", role: .destructive) {
            deleteFromLibrary()
        }
    }
}
