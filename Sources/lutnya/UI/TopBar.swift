import SwiftUI

struct TopBar: View {
    @Environment(LibraryStore.self) private var store
    @FocusState private var linkFocused: Bool

    private var canSubmit: Bool {
        !store.linkInput.trimmed.isEmpty && !store.isAdding
    }

    var body: some View {
        @Bindable var store = store

        ZStack {
            WindowDragArea()

            HStack(spacing: 14) {
                HStack(spacing: 9) {
                    ZStack {
                        Circle()
                            .fill(
                                LinearGradient(
                                    colors: [Color(hex: 0xB79CFF), Color(hex: 0x6C4DFF)],
                                    startPoint: .topLeading,
                                    endPoint: .bottomTrailing
                                )
                            )
                        Image(systemName: "link")
                            .font(.system(size: 13, weight: .heavy))
                            .foregroundStyle(.white)
                    }
                    .frame(width: 30, height: 30)
                    .overlay(
                        Circle().strokeBorder(Color.white.opacity(0.34), lineWidth: 0.8)
                    )
                    .shadow(color: Color(hex: 0x6C4DFF).opacity(0.45), radius: 8, y: 3)

                    Text("lutnya")
                        .font(.system(size: 17, weight: .bold, design: .rounded))
                        .foregroundStyle(Theme.text)
                }
                .padding(.leading, 78)
                .fixedSize()

                Spacer(minLength: 12)

                GlassGroup(spacing: 10) {
                    HStack(spacing: 10) {
                        HStack(spacing: 8) {
                            Image(systemName: "link")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(Theme.textTertiary)
                            TextField("Ссылка, путь к файлу или папке…", text: $store.linkInput)
                                .textFieldStyle(.plain)
                                .font(.system(size: 13))
                                .foregroundStyle(Theme.text)
                                .focused($linkFocused)
                                .focusEffectDisabled()
                                .onSubmit { submit() }
                        }
                        .padding(.horizontal, 14)
                        .frame(height: 40)
                        .glassCapsule(tint: linkFocused ? Theme.accent.opacity(0.20) : nil)
                        .overlay(
                            Capsule()
                                .strokeBorder(linkFocused ? Theme.accent.opacity(0.85) : Color.clear, lineWidth: 1.2)
                        )
                        .frame(maxWidth: 600)

                        Button(action: submit) {
                            ZStack {
                                if store.isAdding {
                                    ProgressView()
                                        .controlSize(.small)
                                        .tint(.white)
                                } else {
                                    Image(systemName: "plus")
                                        .font(.system(size: 15, weight: .bold))
                                        .foregroundStyle(.white)
                                }
                            }
                            .frame(width: 40, height: 40)
                            .glassCircle(
                                tint: canSubmit ? Theme.accentTint : nil,
                                interactive: canSubmit
                            )
                            .contentShape(Circle())
                        }
                        .buttonStyle(.plain)
                        .focusEffectDisabled()
                        .disabled(!canSubmit)
                        .opacity(canSubmit ? 1 : 0.5)
                        .help("Добавить (Enter)")
                    }
                }

                Spacer(minLength: 12)

                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.textTertiary)
                    TextField(searchPlaceholder, text: $store.searchText)
                        .textFieldStyle(.plain)
                        .font(.system(size: 13))
                        .foregroundStyle(Theme.text)
                        .focusEffectDisabled()
                        .help(searchPlaceholder)
                    if !store.searchText.isEmpty {
                        Button {
                            store.searchText = ""
                        } label: {
                            Image(systemName: "xmark.circle.fill")
                                .font(.system(size: 12))
                                .foregroundStyle(Theme.textTertiary)
                        }
                        .buttonStyle(.plain)
                        .focusEffectDisabled()
                    }
                }
                .padding(.horizontal, 14)
                .frame(width: 216, height: 40)
                .glassCapsule()
                .padding(.trailing, 14)
            }
        }
        .frame(height: 64)
        .onChange(of: store.linkFocusRequest) { _, _ in
            linkFocused = true
        }
    }

    /// Reflects the current search scope: the whole library or only the selected playlist.
    private var searchPlaceholder: String {
        if let playlist = store.selectedPlaylist {
            let name = playlist.name.trimmed
            return name.isEmpty ? "Поиск в плейлисте" : "Поиск: \(name)"
        }
        return "Поиск по всем трекам"
    }

    private func submit() {
        let items = LibraryStore.linkInputItems(from: store.linkInput)
        guard !items.isEmpty, !store.isAdding else { return }
        store.linkInput = ""
        Task {
            for item in items {
                await store.importLink(item)
            }
        }
    }
}
