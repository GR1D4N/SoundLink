import SwiftUI
import AppKit

struct TopBar: View {
    @Environment(LibraryStore.self) private var store
    @Environment(RoomsStore.self) private var rooms
    @Environment(StreamsStore.self) private var streams
    @FocusState private var linkFocused: Bool
    @State private var showBuildVersion = false

    private var canSubmit: Bool {
        !store.linkInput.trimmed.isEmpty && !store.isAdding
    }

    /// Build string revealed under the app title on a triple click.
    private var buildVersionText: String {
        let info = Bundle.main.infoDictionary
        let short = info?["CFBundleShortVersionString"] as? String ?? "0.0.0"
        let build = info?["CFBundleVersion"] as? String ?? "0"
        return "\(short) (\(build))"
    }

    var body: some View {
        @Bindable var store = store

        ZStack {
            WindowDragArea()

            HStack(spacing: 12) {
                VStack(alignment: .center, spacing: 2) {
                    Text("SoundLink")
                        .font(.system(size: 17, weight: .bold, design: .rounded))
                        .foregroundStyle(Theme.text)
                    if showBuildVersion {
                        Text(buildVersionText)
                            .font(.system(size: 10.5, weight: .semibold))
                            .tracking(0.8)
                            .foregroundStyle(Theme.textTertiary)
                            .lineLimit(1)
                            .transition(.opacity)
                    }
                }
                .contentShape(Rectangle())
                .onTapGesture(count: 3) {
                    withAnimation(.easeOut(duration: 0.18)) {
                        showBuildVersion.toggle()
                    }
                }
                .help("Нажмите трижды, чтобы показать версию сборки")
                .frame(width: 232, alignment: .center)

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
                // A live-stream invite joins STREAM'S; checked before rooms
                // because both ///r/ and /s/ links end with a 12-char id.
                if let streamLink = StreamLink.parse(item) {
                    do {
                        let stream = try await streams.join(link: streamLink)
                        if !stream.isHost { store.openStream(stream.id) }
                        store.showToast("Трансляция «\(stream.name)» подключена")
                        continue
                    } catch StreamError.notFound where streamLink.universal {
                        // /j/<id> is universal: the server resolves it to a room
                        // when no live stream with this id exists.
                        if let roomLink = RoomLink.parse(item) {
                            do {
                                let room = try await rooms.join(link: roomLink)
                                store.openRoom(room.id)
                                store.showToast("Комната «\(room.name)» подключена")
                            } catch {
                                store.showToast(error.localizedDescription, error: true)
                            }
                            continue
                        }
                        store.showToast("Трансляция или комната не найдены", error: true)
                        continue
                    } catch {
                        store.showToast(error.localizedDescription, error: true)
                        continue
                    }
                }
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
