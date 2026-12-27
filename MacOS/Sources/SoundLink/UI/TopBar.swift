import SwiftUI
import AppKit

struct TopBar: View {
    @Environment(LibraryStore.self) private var store
    @Environment(RoomsStore.self) private var rooms
    @FocusState private var linkFocused: Bool

    private var canSubmit: Bool {
        !store.linkInput.trimmed.isEmpty && !store.isAdding
    }

    var body: some View {
        @Bindable var store = store

        ZStack {
            WindowDragArea()

            HStack(spacing: 12) {
                Text("SoundLink")
                    .font(.system(size: 17, weight: .bold, design: .rounded))
                    .foregroundStyle(Theme.text)
                    .padding(.leading, 66)
                    .frame(width: 232, alignment: .leading)

                GlassGroup(spacing: 10) {
                    HStack(spacing: 10) {
                        HStack(spacing: 8) {
                            Button(action: choosePath) {
                                Image(systemName: "link")
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(Theme.textTertiary)
                                    .frame(width: 24, height: 28)
                                    .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .focusEffectDisabled()
                            .help("Выбрать файл или папку")
                            .accessibilityLabel("Выбрать файл или папку")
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
                        .frame(maxWidth: .infinity)
                        .glassCapsule(tint: linkFocused ? Theme.accent.opacity(0.20) : nil)
                        .overlay(
                            Capsule()
                                .strokeBorder(linkFocused ? Theme.accent.opacity(0.85) : Color.clear, lineWidth: 1.2)
                        )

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
                .frame(maxWidth: .infinity)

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
            }
            .padding(.horizontal, 12)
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
                // A room invite link joins the room instead of importing it as tracks.
                if let link = RoomLink.parse(item), !link.serverURL.isEmpty {
                    do {
                        let room = try await rooms.join(link: link)
                        store.openRoom(room.id)
                        store.showToast("Комната «\(room.name)» подключена")
                    } catch {
                        store.showToast(error.localizedDescription, error: true)
                    }
                    continue
                }
                await store.importLink(item)
            }
        }
    }

    /// Opens Finder's standard open panel so a file or folder path can be chosen without
    /// typing it. The field always holds only the most recent input: choosing paths in the
    /// panel replaces whatever was pasted or typed before instead of merging with it, so a
    /// previous link never stacks on top of the new one in the single-line field.
    private func choosePath() {
        let panel = NSOpenPanel()
        panel.title = "Выберите файл или папку"
        panel.message = "Можно выбрать один или несколько файлов и папок"
        panel.prompt = "Выбрать"
        panel.canChooseFiles = true
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = true
        panel.canCreateDirectories = false
        guard panel.runModal() == .OK else { return }
        let selected = panel.urls.map(\.path).filter { !$0.isEmpty }
        guard !selected.isEmpty else { return }
        store.linkInput = selected.joined(separator: "\n")
        store.linkFocusRequest = UUID()
    }
}
