import SwiftUI

/// Modal for editing a track's title and artist. Works for any source; changes are stored in
/// `library.json` and reflected immediately in the list, player bar and Now Playing.
struct TrackEditorView: View {
    @Environment(LibraryStore.self) private var store
    @Environment(AudioPlayer.self) private var player

    let track: Track

    @State private var title: String
    @State private var artist: String
    @State private var didFinish = false
    @FocusState private var focusedField: Field?

    private enum Field: Hashable {
        case title
        case artist
    }

    init(track: Track) {
        self.track = track
        _title = State(initialValue: track.title)
        _artist = State(initialValue: track.artist)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header
                .padding(.bottom, 16)

            Divider().overlay(Theme.border)

            VStack(alignment: .leading, spacing: 14) {
                field(
                    label: "Название",
                    placeholder: "Название трека",
                    text: $title,
                    field: .title
                )
                .onSubmit { focusedField = .artist }

                field(
                    label: "Исполнитель",
                    placeholder: "Исполнитель",
                    text: $artist,
                    field: .artist
                )
                .onSubmit { save() }

                Text("Пустое название показывается как «Без названия», пустой исполнитель — «Неизвестный исполнитель».")
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.textTertiary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(22)

            Divider().overlay(Theme.border)

            footer
                .padding(.horizontal, 22)
                .padding(.vertical, 16)
        }
        .frame(width: 420)
        .background(AmbientBackground())
        .onAppear {
            focusedField = .title
        }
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
                Image(systemName: "pencil")
                    .font(.system(size: 17, weight: .semibold))
                    .foregroundStyle(Theme.accent)
            }
            VStack(alignment: .leading, spacing: 3) {
                Text("Редактировать трек")
                    .font(.system(size: 17, weight: .bold))
                    .foregroundStyle(Theme.text)
                Text(track.sourceLabel.map { "\(track.displayTitle) · \($0)" } ?? track.displayTitle)
                    .font(.system(size: 12.5))
                    .foregroundStyle(Theme.textSecondary)
                    .lineLimit(1)
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 22)
        .padding(.top, 22)
    }

    private func field(
        label: String,
        placeholder: String,
        text: Binding<String>,
        field: Field
    ) -> some View {
        VStack(alignment: .leading, spacing: 7) {
            Text(label)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(Theme.textTertiary)
            TextField(placeholder, text: text)
                .textFieldStyle(.plain)
                .font(.system(size: 13.5))
                .foregroundStyle(Theme.text)
                .focused($focusedField, equals: field)
                .focusEffectDisabled()
                .padding(.horizontal, 12)
                .frame(height: 36)
                .insetField(focused: focusedField == field)
        }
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
            .help("Закрыть без сохранения")

            Button {
                save()
            } label: {
                primaryLabel("Сохранить")
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .help("Сохранить название и исполнителя")
        }
    }

    private func primaryLabel(_ title: String) -> some View {
        GlassPrimaryButtonLabel(title: title)
    }

    private func secondaryLabel(_ title: String) -> some View {
        GlassSecondaryButtonLabel(title: title)
    }

    // MARK: - Actions

    private func save() {
        guard !didFinish else { return }
        didFinish = true
        if let updated = store.updateTrackMetadata(trackID: track.id, title: title, artist: artist) {
            player.applyMetadataUpdate(updated)
        }
        close()
    }

    private func close() {
        store.pendingTrackEdit = nil
    }
}
