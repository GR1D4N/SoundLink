import SwiftUI

/// Modal shown when tracks are added (via link or bulk action): pick any number of existing
/// playlists and/or enter a name to create a new playlist in the same step.
struct PlaylistPickerView: View {
    @Environment(LibraryStore.self) private var store
    let prompt: LibraryStore.PlaylistPrompt

    @State private var selectedPlaylistIDs: Set<UUID> = []
    @State private var newName: String
    @State private var hoveringID: UUID?
    @State private var didApply = false
    @FocusState private var newNameFocused: Bool

    init(prompt: LibraryStore.PlaylistPrompt) {
        self.prompt = prompt
        _newName = State(initialValue: prompt.suggestedNewName)
    }

    private var promptedTracks: [Track] {
        prompt.trackIDs.compactMap { store.track(with: $0) }
    }

    private var subtitle: String {
        if promptedTracks.count == 1, let track = promptedTracks.first {
            return "«\(track.displayTitle)»"
        }
        return "Треков: \(prompt.trackIDs.count)"
    }

    var body: some View {
        let items = store.orderedPlaylists()

        VStack(alignment: .leading, spacing: 0) {
            header
                .padding(.bottom, 16)

            Divider().overlay(Theme.border)

            if items.isEmpty {
                emptyListState
            } else {
                ScrollView {
                    LazyVStack(spacing: 2) {
                        ForEach(items) { playlist in
                            playlistRow(playlist)
                        }
                    }
                    .padding(8)
                }
                .scrollIndicators(.hidden)
                .frame(maxHeight: 252)
                .padding(.bottom, 6)
            }

            Divider().overlay(Theme.border)

            newPlaylistRow
                .padding(.top, 14)

            footer
                .padding(.top, 16)
        }
        .padding(22)
        .frame(width: 440)
        .background(AmbientBackground())
    }

    private var header: some View {
        HStack(alignment: .center, spacing: 12) {
            ZStack {
                RoundedRectangle(cornerRadius: 13, style: .continuous)
                    .fill(Theme.accentSoft)
                    .frame(width: 44, height: 44)
                    .overlay(
                        RoundedRectangle(cornerRadius: 13, style: .continuous)
                            .strokeBorder(Color.white.opacity(0.18), lineWidth: 0.8)
                    )
                Image(systemName: "text.badge.plus")
                    .font(.system(size: 17, weight: .semibold))
                    .foregroundStyle(Theme.accent)
            }
            VStack(alignment: .leading, spacing: 3) {
                Text("Добавить в плейлист")
                    .font(.system(size: 17, weight: .bold))
                    .foregroundStyle(Theme.text)
                Text(subtitle)
                    .font(.system(size: 12.5))
                    .foregroundStyle(Theme.textSecondary)
                    .lineLimit(1)
            }
            Spacer(minLength: 0)
        }
    }

    private var emptyListState: some View {
        VStack(spacing: 8) {
            Image(systemName: "music.note.list")
                .font(.system(size: 22, weight: .semibold))
                .foregroundStyle(Theme.textTertiary)
            Text("Плейлистов пока нет")
                .font(.system(size: 13.5, weight: .semibold))
                .foregroundStyle(Theme.text)
            Text("Введите название нового плейлиста ниже — треки сразу попадут в него.")
                .font(.system(size: 12))
                .foregroundStyle(Theme.textSecondary)
                .multilineTextAlignment(.center)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 26)
        .padding(.horizontal, 20)
    }

    private func playlistRow(_ playlist: Playlist) -> some View {
        let isSelected = selectedPlaylistIDs.contains(playlist.id)
        let isHovered = hoveringID == playlist.id

        return Button {
            if isSelected {
                selectedPlaylistIDs.remove(playlist.id)
            } else {
                selectedPlaylistIDs.insert(playlist.id)
            }
        } label: {
            HStack(spacing: 9) {
                Image(systemName: "music.note.list")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(isSelected ? Theme.accent : Theme.textSecondary)
                    .frame(width: 16)
                Text(playlist.name)
                    .font(.system(size: 13, weight: isSelected ? .semibold : .medium))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                Spacer(minLength: 8)
                Text("\(playlist.trackIDs.count)")
                    .font(.system(size: 11, weight: .medium))
                    .monospacedDigit()
                    .foregroundStyle(Theme.textTertiary)
                Image(systemName: "checkmark.circle.fill")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(Theme.accent)
                    .opacity(isSelected ? 1 : 0)
            }
            .padding(.horizontal, 10)
            .frame(height: 34)
            .background(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .fill(isSelected ? Theme.accentSoft : (isHovered ? Theme.hover : Color.clear))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .stroke(isSelected ? Theme.accent.opacity(0.55) : Color.clear, lineWidth: 1)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .onHover { hoveringID = $0 ? playlist.id : (hoveringID == playlist.id ? nil : hoveringID) }
    }

    private var newPlaylistRow: some View {
        HStack(spacing: 8) {
            Image(systemName: "plus")
                .font(.system(size: 11, weight: .bold))
                .foregroundStyle(Theme.accent)
            TextField("Новый плейлист", text: $newName)
                .textFieldStyle(.plain)
                .font(.system(size: 13))
                .foregroundStyle(Theme.text)
                .focused($newNameFocused)
                .focusEffectDisabled()
                .onSubmit { apply() }
            if !newName.isEmpty {
                Button {
                    newName = ""
                    newNameFocused = true
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.textTertiary)
                }
                .buttonStyle(.plain)
                .focusEffectDisabled()
                .help("Очистить название")
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 34)
        .insetField(focused: newNameFocused)
    }

    private var footer: some View {
        HStack(spacing: 10) {
            Spacer()
            Button {
                close()
            } label: {
                secondaryLabel("Отмена")
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .keyboardShortcut(.cancelAction)
            .help("Закрыть без добавления в плейлист")

            Button {
                apply()
            } label: {
                primaryLabel("Добавить")
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .keyboardShortcut(.defaultAction)
        }
    }

    private func primaryLabel(_ title: String) -> some View {
        GlassPrimaryButtonLabel(title: title)
    }

    private func secondaryLabel(_ title: String) -> some View {
        GlassSecondaryButtonLabel(title: title)
    }

    // MARK: - Actions

    private func apply() {
        guard !didApply else { return }
        didApply = true
        store.applyPlaylistPicker(
            trackIDs: prompt.trackIDs,
            toPlaylistIDs: selectedPlaylistIDs,
            newPlaylistName: newName
        )
        close()
    }

    private func close() {
        store.pendingPlaylistPrompt = nil
    }
}
