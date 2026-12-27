import SwiftUI

/// Sheet for creating a playlist, styled like the other create windows (room / stream).
struct PlaylistCreateView: View {
    @Environment(LibraryStore.self) private var store
    @Environment(\.dismiss) private var dismiss

    @State private var name = ""
    @State private var didCreate = false
    @FocusState private var nameFocused: Bool

    private var canCreate: Bool {
        !didCreate && !name.trimmed.isEmpty
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider().overlay(Color.white.opacity(0.08))
            VStack(alignment: .leading, spacing: 8) {
                TextField("название плейлиста", text: $name)
                    .textFieldStyle(.plain)
                    .font(.system(size: 13.5))
                    .foregroundStyle(Theme.text)
                    .focused($nameFocused)
                    .focusEffectDisabled()
                    .onSubmit { create() }
                    .padding(.horizontal, 14)
                    .frame(height: 40)
                    .insetField(11, focused: nameFocused)
            }
            .padding(26)
            Divider().overlay(Color.white.opacity(0.08))
            footer
        }
        .frame(width: 440, height: 240)
        .background(Color.black)
        .onAppear { nameFocused = true }
    }

    private var header: some View {
        HStack(spacing: 12) {
            Image(systemName: "music.note.list")
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(Theme.accent)
                .frame(width: 40, height: 40)
                .glassCircle(tint: Theme.accentTint)
            VStack(alignment: .leading, spacing: 2) {
                Text("Новый плейлист")
                    .font(.system(size: 16, weight: .bold, design: .rounded))
                    .foregroundStyle(Theme.text)
            }
            Spacer()
        }
        .padding(.horizontal, 24)
        .frame(height: 72)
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
            Button { create() } label: {
                GlassPrimaryButtonLabel(title: "Создать")
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .keyboardShortcut(.defaultAction)
            .disabled(!canCreate)
        }
        .padding(.horizontal, 24)
        .frame(height: 68)
    }

    private func create() {
        guard canCreate else { return }
        didCreate = true
        store.createPlaylist(named: name)
        dismiss()
    }
}
