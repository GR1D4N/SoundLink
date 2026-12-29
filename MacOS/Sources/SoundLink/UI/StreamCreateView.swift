import SwiftUI
import AppKit

/// Root of the streams modal. Creation turns into the control panel in place,
/// so starting a broadcast never flashes two sheets.
struct StreamsSheetView: View {
    @Environment(StreamsStore.self) private var streams

    var body: some View {
        switch streams.sheet {
        case .create:
            StreamCreateView()
                .environment(streams)
        case .control(let id):
            StreamControlView(streamID: id)
                .environment(streams)
        case nil:
            EmptyView()
        }
    }
}

/// Sheet for starting a live stream: title, server address and the audio source
/// that will be captured and sent to the server.
struct StreamCreateView: View {
    @Environment(StreamsStore.self) private var streams
    @Environment(LibraryStore.self) private var store
    @Environment(\.dismiss) private var dismiss

    @State private var name = ""
    @State private var server = ""
    @State private var selectedSourceID: String?
    @State private var creating = false
    @State private var errorMessage: String?
    @State private var serverChecking = false
    @State private var serverStatus: ServerStatus?
    @FocusState private var nameFocused: Bool

    private struct ServerStatus {
        let text: String
        let isSuccess: Bool
    }

    private var sources: [AudioInputSource] { streams.sources }

    private var canStart: Bool {
        !creating && !name.trimmed.isEmpty && !server.trimmed.isEmpty && selectedSourceID != nil
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider().overlay(Color.white.opacity(0.08))
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    VStack(alignment: .leading, spacing: 8) {
                        TextField("НАЗВАНИЕ СТРИМА", text: $name)
                            .textFieldStyle(.plain)
                            .font(.system(size: 13.5))
                            .foregroundStyle(Theme.text)
                            .focused($nameFocused)
                            .padding(.horizontal, 14)
                            .frame(height: 40)
                            .insetField(11, focused: nameFocused)
                    }

                    serverSection

                    VStack(alignment: .leading, spacing: 8) {
                        fieldLabel("Источник")
                        sourceList
                    }

                    if let errorMessage {
                        Label(errorMessage, systemImage: "exclamationmark.triangle.fill")
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(Theme.danger)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .padding(26)
            }
            .scrollIndicators(.hidden)
            Divider().overlay(Color.white.opacity(0.08))
            footer
        }
        .frame(width: 560, height: 600)
        .background(Color.black)
        .onAppear {
            streams.refreshSources()
            selectedSourceID = streams.selectedSourceID ?? sources.first?.id
            nameFocused = true
        }
        .onChange(of: server) { _, _ in serverStatus = nil }
        .onChange(of: streams.sources) { _, list in
            if selectedSourceID == nil || !list.contains(where: { $0.id == selectedSourceID }) {
                selectedSourceID = list.first?.id
            }
        }
    }

    // MARK: - Sections

    private var header: some View {
        HStack(spacing: 12) {
            Image(systemName: "dot.radiowaves.left.and.right")
                .font(.system(size: 16, weight: .semibold))
                .foregroundStyle(Theme.accent)
                .frame(width: 40, height: 40)
                .glassCircle(tint: Theme.accentTint)
            VStack(alignment: .leading, spacing: 2) {
                Text("Новая трансляция")
                    .font(.system(size: 16, weight: .bold, design: .rounded))
                    .foregroundStyle(Theme.text)
            }
            Spacer()
        }
        .padding(.horizontal, 24)
        .frame(height: 72)
    }

    private var serverSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            fieldLabel("SOUNDLINK СЕРВЕР")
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
                .focusEffectDisabled()
                .help("Проверить сервер")
            }
            if let status = serverStatus {
                Text(status.text)
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(status.isSuccess ? Theme.success : Theme.danger)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private var sourceList: some View {
        VStack(spacing: 6) {
            if sources.isEmpty {
                HStack(spacing: 8) {
                    Image(systemName: "mic.slash")
                        .foregroundStyle(Theme.textTertiary)
                    Text("Аудиовходы не найдены — подключите микрофон или виртуальное устройство")
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.textTertiary)
                    Spacer()
                    Button("Обновить") {
                        streams.refreshSources()
                    }
                    .buttonStyle(.plain)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Theme.accent)
                }
                .padding(12)
            } else {
                ForEach(sources) { source in
                    sourceRow(source)
                }
            }
        }
        .padding(10)
        .insetField(12)
    }

    private func sourceRow(_ source: AudioInputSource) -> some View {
        let selected = selectedSourceID == source.id
        return Button {
            selectedSourceID = source.id
            streams.selectedSourceID = source.id
        } label: {
            HStack(spacing: 10) {
                Image(systemName: selected ? "record.circle.fill" : "circle")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(selected ? Theme.accent : Theme.textTertiary)
                Text(source.name)
                    .font(.system(size: 13, weight: selected ? .semibold : .regular))
                    .foregroundStyle(Theme.text)
                    .lineLimit(1)
                Spacer()
            }
            .padding(.horizontal, 10)
            .frame(height: 34)
            .background(
                RoundedRectangle(cornerRadius: 9, style: .continuous)
                    .fill(selected ? Theme.accentSoft : Color.clear)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
    }

    // MARK: - Footer

    private var footer: some View {
        HStack {
            Button {
                streams.sheet = nil
            } label: {
                GlassSecondaryButtonLabel(title: "Отмена")
            }
            .buttonStyle(.plain)
            .disabled(creating)
            Spacer()
            Button(action: start) {
                ZStack {
                    GlassPrimaryButtonLabel(title: "Start streaming")
                    if creating {
                        ProgressView().controlSize(.small).tint(.white)
                    }
                }
                .opacity(creating ? 0.6 : 1)
            }
            .buttonStyle(.plain)
            .disabled(!canStart)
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
        serverChecking = true
        serverStatus = nil
        Task {
            do {
                let info = try await streams.probeServer(server)
                serverStatus = ServerStatus(
                    text: "OK: \(info["name"] as? String ?? "SoundLink Server") v\(info["version"] as? String ?? "?")",
                    isSuccess: true
                )
            } catch {
                serverStatus = ServerStatus(text: error.localizedDescription, isSuccess: false)
            }
            serverChecking = false
        }
    }

    private func start() {
        creating = true
        errorMessage = nil
        let source = selectedSourceID
        Task {
            do {
                let created = try await streams.createStream(
                    serverRaw: server,
                    name: name,
                    sourceID: source
                )
                store.showToast("Трансляция «\(created.name)» началась")
                // `createStream` flips the sheet into the control panel.
            } catch {
                errorMessage = error.localizedDescription
            }
            creating = false
        }
    }
}
