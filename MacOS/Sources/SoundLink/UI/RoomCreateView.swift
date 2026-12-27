import SwiftUI
import AppKit

/// Sheet for creating a room: name, server, music sources (links + local
/// playlists) and the access mode switch (shared control vs host-only).
struct RoomCreateView: View {
    @Environment(RoomsStore.self) private var rooms
    @Environment(LibraryStore.self) private var store
    @Environment(\.dismiss) private var dismiss

    @State private var name = ""
    @State private var server = ""
    @State private var sources = ""
    @State private var selectedPlaylists = Set<UUID>()
    @State private var collaborative = true
    @State private var creating = false
    @State private var errorMessage: String?
    @State private var serverChecking = false
    @State private var serverInfo: String?
    @State private var createdShareURL: String?

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider().overlay(Color.white.opacity(0.08))
            ScrollView {
                VStack(alignment: .leading, spacing: 22) {
                    if let share = createdShareURL {
                        createdPanel(share)
                    } else {
                        nameSection
                        serverSection
                        sourcesSection
                        playlistsSection
                        accessSection
                        if let errorMessage {
                            Label(errorMessage, systemImage: "exclamationmark.triangle.fill")
                                .font(.system(size: 12.5, weight: .medium))
                                .foregroundStyle(Theme.danger)
                        }
                    }
                }
                .padding(26)
            }
            Divider().overlay(Color.white.opacity(0.08))
            footer
        }
        .frame(width: 560, height: 640)
        .background(Color.black)
        .onAppear { server = rooms.lastServerURL }
    }

    private var header: some View {
        HStack(spacing: 12) {
            Image(systemName: "person.3.fill")
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(Theme.accent)
                .frame(width: 40, height: 40)
                .glassCircle(tint: Theme.accentTint)
            VStack(alignment: .leading, spacing: 2) {
                Text("Новая комната")
                    .font(.system(size: 16, weight: .bold, design: .rounded))
                    .foregroundStyle(Theme.text)
                Text("Общий плейлист и синхронное воспроизведение")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.textSecondary)
            }
            Spacer()
        }
        .padding(.horizontal, 24)
        .frame(height: 72)
    }

    // MARK: - Sections

    private var nameSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            fieldLabel("Название комнаты")
            TextField("Вечерний микс", text: $name)
                .textFieldStyle(.plain)
                .font(.system(size: 13.5))
                .foregroundStyle(Theme.text)
                .padding(.horizontal, 14)
                .frame(height: 40)
                .insetField(11)
        }
    }

    private var serverSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            fieldLabel("Сервер", hint: "адрес SoundLink-сервера, куда попадёт комната")
            HStack(spacing: 8) {
                TextField("https://soundlink.example.com", text: $server)
                    .textFieldStyle(.plain)
                    .font(.system(size: 13.5))
                    .foregroundStyle(Theme.text)
                    .padding(.horizontal, 14)
                    .frame(height: 40)
                    .frame(maxWidth: .infinity)
                    .insetField(11)
                Button {
                    checkServer()
                } label: {
                    if serverChecking {
                        ProgressView().controlSize(.small).tint(.white).frame(width: 34, height: 34)
                    } else {
                        Image(systemName: "antenna.radiowaves.left.and.right")
                            .font(.system(size: 12, weight: .semibold))
                            .foregroundStyle(Theme.text)
                            .frame(width: 34, height: 34)
                            .glassCapsule(interactive: true)
                    }
                }
                .buttonStyle(.plain)
                .help("Проверить сервер")
            }
            if let serverInfo {
                Text(serverInfo)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(Theme.success)
            }
        }
    }

    private var sourcesSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            fieldLabel("Источники музыки", hint: "ссылки на треки, плейлисты и конфиги .link — по одной в строке; локальные пути не поддерживаются")
            TextEditor(text: $sources)
                .font(.system(size: 13))
                .foregroundStyle(Theme.text)
                .scrollContentBackground(.hidden)
                .padding(.horizontal, 8)
                .padding(.vertical, 6)
                .frame(height: 96)
                .insetField(11)
        }
    }

    private var playlistsSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            fieldLabel("Локальные плейлисты", hint: "треки выбранных плейлистов загрузятся в комнату")
            if store.library.playlists.isEmpty {
                Text("Плейлистов пока нет — добавьте треки в библиотеку")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.textTertiary)
                    .padding(.vertical, 6)
            } else {
                VStack(spacing: 6) {
                    ForEach(store.library.playlists) { playlist in
                        playlistRow(playlist)
                    }
                }
                .padding(10)
                .insetField(12)
            }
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
    }

    private var accessSection: some View {
        VStack(alignment: .leading, spacing: 10) {
            fieldLabel("Настройки доступа")
            Toggle(isOn: $collaborative) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Общий доступ")
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(Theme.text)
                    Text(collaborative
                         ? "Любой участник со ссылкой может добавлять треки, переключать и перематывать"
                         : "Управляет только создатель (host token), остальные — только слушают")
                        .font(.system(size: 11.5))
                        .foregroundStyle(Theme.textSecondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .toggleStyle(.switch)
            .tint(Theme.accentStrong)
        }
        .padding(14)
        .insetField(12)
    }

    private func createdPanel(_ share: String) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            Label("Комната создана", systemImage: "checkmark.circle.fill")
                .font(.system(size: 15, weight: .bold))
                .foregroundStyle(Theme.success)
            Text("Отправьте эту ссылку участникам — она открывает комнату сразу с аудиопотоком сервера. Секрет находится после «#» и не уходит на сервер при обычном переходе по ссылке.")
                .font(.system(size: 12.5))
                .foregroundStyle(Theme.textSecondary)
            Text(share)
                .font(.system(size: 12.5, weight: .medium, design: .monospaced))
                .foregroundStyle(Theme.text)
                .textSelection(.enabled)
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
                .insetField(11)
            HStack(spacing: 10) {
                Button {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(share, forType: .string)
                } label: {
                    GlassSecondaryButtonLabel(title: "Скопировать ссылку")
                }
                .buttonStyle(.plain)
            }
        }
    }

    // MARK: - Footer

    private var footer: some View {
        HStack {
            if createdShareURL == nil {
                Button { dismiss() } label: {
                    GlassSecondaryButtonLabel(title: "Отмена")
                }
                .buttonStyle(.plain)
                .disabled(creating)
            }
            Spacer()
            if createdShareURL != nil {
                Button { dismiss() } label: {
                    GlassPrimaryButtonLabel(title: "Слушать")
                }
                .buttonStyle(.plain)
                .help("Комната уже открыта — закрыть окно")
            } else {
                Button {
                    create()
                } label: {
                    ZStack {
                        GlassPrimaryButtonLabel(title: "Создать комнату")
                        if creating {
                            ProgressView().controlSize(.small).tint(.white)
                        }
                    }
                    .opacity(creating ? 0.6 : 1)
                }
                .buttonStyle(.plain)
                .disabled(creating || name.trimmed.isEmpty || server.trimmed.isEmpty)
            }
        }
        .padding(.horizontal, 24)
        .frame(height: 68)
    }

    private func fieldLabel(_ text: String, hint: String? = nil) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(text.uppercased())
                .font(.system(size: 10.5, weight: .semibold))
                .tracking(0.8)
                .foregroundStyle(Theme.textTertiary)
            if let hint {
                Text(hint)
                    .font(.system(size: 11))
                    .foregroundStyle(Theme.textSecondary.opacity(0.8))
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    // MARK: - Actions

    private func checkServer() {
        let base = server
        serverChecking = true
        errorMessage = nil
        Task {
            do {
                let info = try await rooms.probeServer(base)
                serverInfo = "OK: \(info["name"] as? String ?? "SoundLink Server") v\(info["version"] as? String ?? "?")"
            } catch {
                serverInfo = nil
                errorMessage = error.localizedDescription
            }
            serverChecking = false
        }
    }

    private func create() {
        creating = true
        errorMessage = nil
        // Rooms live on the server: local paths/files cannot be opened there.
        let sourceList = sources.split(whereSeparator: \.isNewline)
            .map { String($0).trimmed }
            .filter { !$0.isEmpty }
        if let local = sourceList.first(where: RoomsStore.isLocalPath) {
            errorMessage = "Локальные пути не поддерживаются в комнатах: «\(local)». Вставьте ссылку или конфиг .link"
            creating = false
            return
        }
        let pickedPlaylists = store.library.playlists.filter { selectedPlaylists.contains($0.id) }
        let idMap = Dictionary(uniqueKeysWithValues: store.library.tracks.map { ($0.id, $0) })
        var localTracks: [Track] = []
        var localFiles: [UUID: URL] = [:]
        var skippedLocal = 0
        for playlist in pickedPlaylists {
            for trackID in playlist.trackIDs {
                guard let track = idMap[trackID] else { continue }
                if LibraryStore.isLocalTrack(track) {
                    if let file = LibraryStore.localFileURL(for: track),
                       LibraryStore.localFileExists(track) {
                        localFiles[track.id] = file
                        localTracks.append(track)
                    } else {
                        skippedLocal += 1
                    }
                } else {
                    localTracks.append(track)
                }
            }
        }
        Task {
            do {
                let room = try await rooms.createRoom(
                    serverRaw: server,
                    name: name,
                    collaborative: collaborative,
                    sources: sourceList,
                    localTracks: localTracks,
                    localFiles: localFiles,
                    library: store
                )
                if let storeError = rooms.lastError {
                    errorMessage = storeError
                    rooms.lastError = nil
                }
                if skippedLocal > 0 {
                    errorMessage = "Пропущено локальных файлов: \(skippedLocal) (нет на диске)"
                }
                createdShareURL = room.shareURL
                // Land in the new room right away: the main window switches to
                // it behind the sheet, so closing the sheet shows the room.
                store.openRoom(room.id)
                store.showToast("Комната «\(room.name)» создана")
            } catch {
                errorMessage = error.localizedDescription
            }
            creating = false
        }
    }
}
