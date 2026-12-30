import SwiftUI

/// Sheet opened by the "+" in the room's link field: multi-select the user's
/// playlists and push all their tracks into the room queue as one list. The
/// local-playlist picker mirrors the one in the create-room window; local audio
/// is uploaded and link tracks go through a batched add on the store side.
struct RoomQueuePickerView: View {
    @Environment(LibraryStore.self) private var store
    @Environment(RoomsStore.self) private var rooms
    @Environment(\.dismiss) private var dismiss

    @State private var selectedPlaylists: Set<UUID> = []
    @State private var adding = false

    private var playlists: [Playlist] { store.library.playlists }
    private var canAdd: Bool { !adding && !selectedPlaylists.isEmpty && rooms.canControl }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider().overlay(Color.white.opacity(0.08))
            content
            Divider().overlay(Color.white.opacity(0.08))
            footer
        }
        .frame(width: 460, height: playlists.isEmpty ? 280 : 480)
        .background(Color.black)
    }

    private var header: some View {
        HStack(spacing: 12) {
            Image(systemName: "music.note.list")
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(Theme.accent)
                .frame(width: 40, height: 40)
                .glassCircle(tint: Theme.accentTint)
            VStack(alignment: .leading, spacing: 2) {
                Text("Плейлисты в очередь")
                    .font(.system(size: 16, weight: .bold, design: .rounded))
                    .foregroundStyle(Theme.text)
                Text("Выбранные плейлисты добавятся в комнату одним списком")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.textSecondary)
            }
            Spacer()
        }
        .padding(.horizontal, 24)
        .frame(height: 72)
    }

    @ViewBuilder
    private var content: some View {
        if playlists.isEmpty {
            VStack(spacing: 10) {
                Image(systemName: "music.note.list")
                    .font(.system(size: 26, weight: .semibold))
                    .foregroundStyle(Theme.textTertiary)
                Text("В библиотеке нет плейлистов")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(Theme.text)
                Text("Создайте плейлист — затем он появится здесь.")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.textSecondary)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            ScrollView {
                LazyVStack(spacing: 4) {
                    ForEach(playlists) { playlist in
                        playlistRow(playlist)
                    }
                }
                .padding(16)
            }
            .scrollIndicators(.hidden)
        }
    }

    private func playlistRow(_ playlist: Playlist) -> some View {
        let isSelected = selectedPlaylists.contains(playlist.id)
        return Button {
            if isSelected { selectedPlaylists.remove(playlist.id) }
            else { selectedPlaylists.insert(playlist.id) }
        } label: {
            HStack(spacing: 10) {
                Image(systemName: isSelected ? "checkmark.circle.fill" : "circle")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(isSelected ? Theme.accent : Theme.textTertiary)
                Text(playlist.name)
                    .font(.system(size: 13, weight: isSelected ? .semibold : .regular))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                Spacer()
                Text("\(playlist.trackIDs.count)")
                    .font(.system(size: 11.5, weight: .medium))
                    .monospacedDigit()
                    .foregroundStyle(Theme.textTertiary)
            }
            .padding(.horizontal, 10)
            .frame(height: 34)
            .background(
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .fill(isSelected ? Theme.accentSoft : Color.clear)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
    }

    private var footer: some View {
        HStack {
            Button { dismiss() } label: {
                GlassSecondaryButtonLabel(title: "Отмена")
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .keyboardShortcut(.cancelAction)
            Spacer()
            Button { add() } label: {
                ZStack {
                    GlassPrimaryButtonLabel(title: "Добавить")
                    if adding {
                        ProgressView().controlSize(.small).tint(.white)
                    }
                }
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .keyboardShortcut(.defaultAction)
            .disabled(!canAdd)
            .opacity(canAdd ? 1 : 0.5)
        }
        .padding(.horizontal, 24)
        .frame(height: 68)
    }

    // MARK: - Add

    /// Collects the picked playlists' tracks (deduped, preserving order), splits
    /// them into local files and links, and hands the batch to the store.
    private func add() {
        guard canAdd else { return }
        adding = true
        let picked = playlists.filter { selectedPlaylists.contains($0.id) }
        let idMap = Dictionary(uniqueKeysWithValues: store.library.tracks.map { ($0.id, $0) })
        var tracks: [Track] = []
        var localFiles: [UUID: URL] = [:]
        var skipped = 0
        var seen = Set<UUID>()
        for playlist in picked {
            for trackID in playlist.trackIDs {
                guard let track = idMap[trackID] else { continue }
                guard seen.insert(trackID).inserted else { continue }
                if LibraryStore.isLocalTrack(track) {
                    if let file = LibraryStore.localFileURL(for: track),
                       LibraryStore.localFileExists(track) {
                        localFiles[track.id] = file
                        tracks.append(track)
                    } else {
                        skipped += 1
                    }
                } else {
                    tracks.append(track)
                }
            }
        }
        let skippedLocal = skipped
        Task {
            let count = await rooms.addTracksToActiveRoom(tracks: tracks, localFiles: localFiles)
            if count > 0 {
                var message = "В очередь добавлено \(count) \(tracksWord(count))"
                if skippedLocal > 0 { message += ", пропущено локальных: \(skippedLocal)" }
                store.showToast(message)
                dismiss()
            }
            adding = false
        }
    }

    private func tracksWord(_ n: Int) -> String {
        switch n % 100 {
        case 1: return "трек"
        case 2...4: return "трека"
        default: return "треков"
        }
    }
}
