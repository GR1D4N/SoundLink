import SwiftUI
import AppKit

/// Broadcaster control panel: share link, capture source, level/network
/// indicators, mute, end-stream button and the stream chat (the broadcaster
/// writes under the stream title, highlighted as host).
struct StreamControlView: View {
    @Environment(StreamsStore.self) private var streams
    @Environment(LibraryStore.self) private var store

    let streamID: String

    @State private var draft = ""
    @FocusState private var draftFocused: Bool

    private var savedStream: SavedStream? {
        streams.saved.first { $0.id == streamID }
    }

    private var title: String {
        streams.info?.name ?? savedStream?.name ?? "Трансляция"
    }

    private var headerStatus: String {
        if streams.isSwitchingSource { return "Переключаем аудиоисточник…" }
        if !streams.isCapturing { return "Аудиоисточник не запущен" }
        if !streams.isBroadcasting { return "Нет соединения с сервером" }
        return ""
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider().overlay(Color.white.opacity(0.08))
            HStack(alignment: .top, spacing: 0) {
                ScrollView {
                    VStack(alignment: .leading, spacing: 20) {
                        shareSection
                        sourceSection
                        indicatorsSection
                        actionSection
                    }
                    .padding(22)
                }
                .scrollIndicators(.hidden)
                .frame(width: 400)

                Divider().overlay(Color.white.opacity(0.08))

                chatColumn
            }
        }
        .frame(width: 900, height: 640)
        .background(Color.black)
        .onAppear { draftFocused = false }
    }

    // MARK: - Header

    private var header: some View {
        ZStack {
            HStack(spacing: 12) {
                Image(systemName: "dot.radiowaves.left.and.right")
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(Theme.accent)
                    .frame(width: 38, height: 38)
                    .glassCircle(tint: Theme.accentTint)
                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 8) {
                        Text(title)
                            .font(.system(size: 16, weight: .bold, design: .rounded))
                            .foregroundStyle(Theme.text)
                            .lineLimit(1)
                        liveBadge
                    }
                    if !headerStatus.isEmpty {
                        Text(headerStatus)
                            .font(.system(size: 11.5))
                            .foregroundStyle(streams.isSwitchingSource ? Theme.textSecondary : Theme.danger)
                            .lineLimit(1)
                    }
                }
                Spacer()
                Button {
                    endStream()
                } label: {
                    HStack(spacing: 6) {
                        Image(systemName: "stop.fill")
                            .font(.system(size: 10, weight: .bold))
                        Text("Закончить трансляцию")
                            .font(.system(size: 13, weight: .semibold))
                    }
                    .foregroundStyle(.white)
                    .padding(.horizontal, 16)
                    .frame(height: 36)
                    .glassCapsule(tint: Theme.danger.opacity(0.45), interactive: true)
                    .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .focusEffectDisabled()
            }

            // Centered and prominent listener counter.
            HStack(spacing: 7) {
                Image(systemName: "person.2.fill")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(Theme.accent)
                Text("СЛУШАЮТ")
                    .font(.system(size: 10.5, weight: .semibold))
                    .tracking(0.7)
                    .foregroundStyle(Theme.textSecondary)
                Text("\(streams.listeners)")
                    .font(.system(size: 16, weight: .bold, design: .rounded))
                    .monospacedDigit()
                    .foregroundStyle(Theme.text)
            }
            .padding(.horizontal, 14)
            .frame(height: 32)
            .glassCapsule()
            .allowsHitTesting(false)
        }
        .padding(.horizontal, 20)
        .frame(height: 72)
    }

    private var liveBadge: some View {
        HStack(spacing: 5) {
            Circle()
                .fill(streams.isBroadcasting ? Theme.success : Theme.danger)
                .frame(width: 7, height: 7)
            Text(streams.isBroadcasting ? "LIVE" : "OFFLINE")
                .font(.system(size: 10, weight: .bold))
                .foregroundStyle(streams.isBroadcasting ? Theme.success : Theme.danger)
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .background(Capsule().fill(Color.white.opacity(0.07)))
    }

    // MARK: - Left column

    private var shareSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            fieldLabel("Поделиться")
            HStack(spacing: 8) {
                Text(savedStream?.shareURL ?? "")
                    .font(.system(size: 11.5, weight: .medium, design: .monospaced))
                    .foregroundStyle(Theme.text)
                    .lineLimit(2)
                    .textSelection(.enabled)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .insetField(10)
                Button {
                    streams.copyInvite()
                    store.showToast("Ссылка на трансляцию скопирована")
                } label: {
                    Image(systemName: "doc.on.doc")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.text)
                        .frame(width: 36, height: 36)
                        .glassCircle(interactive: true)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .focusEffectDisabled()
                .help("Скопировать ссылку")
            }
        }
    }

    private var sourceSection: some View {
        VStack(alignment: .leading, spacing: 8) {
            fieldLabel("Источник")
            VStack(spacing: 4) {
                if streams.sources.isEmpty {
                    Text("Нет доступных аудиовходов")
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.textTertiary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 10)
                        .frame(height: 34)
                } else {
                    ForEach(streams.sources) { source in
                        sourceRow(source)
                    }
                }
            }
            .padding(8)
            .insetField(12)
        }
    }

    private func sourceRow(_ source: AudioInputSource) -> some View {
        let selected = streams.selectedSourceID == source.id
        return Button {
            streams.changeSource(source.id)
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
                if selected {
                    Text("в эфире")
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(Theme.accent)
                }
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

    private var indicatorsSection: some View {
        VStack(alignment: .leading, spacing: 12) {
            fieldLabel("Индикаторы")
            VStack(spacing: 12) {
                levelRow
                networkRow
            }
            .padding(14)
            .insetField(12)
        }
    }

    private var levelRow: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("Звук")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Theme.textSecondary)
                Spacer()
                if streams.isSwitchingSource {
                    Text("…")
                        .font(.system(size: 10.5, weight: .medium))
                        .foregroundStyle(Theme.textSecondary)
                } else if !streams.isCapturing {
                    Text("НЕТ СИГНАЛА")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(Theme.danger)
                } else if streams.isMuted {
                    Text("MUTE")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(Theme.danger)
                } else {
                    Text("\(Int(streams.level * 100))%")
                        .font(.system(size: 10.5, weight: .medium))
                        .monospacedDigit()
                        .foregroundStyle(Theme.textTertiary)
                }
            }
            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    Capsule().fill(Color.white.opacity(0.10))
                    Capsule()
                        .fill(
                            LinearGradient(
                                colors: [Theme.success, Theme.accent],
                                startPoint: .leading,
                                endPoint: .trailing
                            )
                        )
                        .frame(width: max(2, geo.size.width * (streams.isMuted ? 0 : streams.level)))
                }
            }
            .frame(height: 7)
        }
    }

    private var networkRow: some View {
        HStack(spacing: 10) {
            Circle()
                .fill(streams.isBroadcasting ? Theme.success : Theme.danger)
                .frame(width: 8, height: 8)
            VStack(alignment: .leading, spacing: 1) {
                Text(streams.isBroadcasting ? "Подключено к серверу" : "Нет соединения")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Theme.text)
                Text(streams.isBroadcasting
                     ? "\(streams.bitrateKbps) кбит/с"
                     : "переподключаемся…")
                    .font(.system(size: 10.5))
                    .foregroundStyle(Theme.textTertiary)
                    .monospacedDigit()
            }
            Spacer()
            Image(systemName: "antenna.radiowaves.left.and.right")
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(streams.isBroadcasting ? Theme.success : Theme.textTertiary)
        }
    }

    private var actionSection: some View {
        HStack(spacing: 10) {
            Button {
                streams.toggleMute()
            } label: {
                HStack(spacing: 7) {
                    Image(systemName: streams.isMuted ? "mic.slash.fill" : "mic.fill")
                        .font(.system(size: 12, weight: .semibold))
                    Text(streams.isMuted ? "Unmute" : "Mute")
                        .font(.system(size: 13, weight: .semibold))
                }
                .foregroundStyle(streams.isMuted ? Theme.danger : Theme.text)
                .padding(.horizontal, 18)
                .frame(height: 38)
                .glassCapsule(tint: streams.isMuted ? Theme.danger.opacity(0.35) : nil, interactive: true)
                .contentShape(Capsule())
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .help(streams.isMuted ? "Возобновить передачу звука" : "Перестать передавать звук")

            Spacer()

            Button {
                streams.toggleMonitoring()
            } label: {
                HStack(spacing: 7) {
                    Image(systemName: streams.isMonitoring ? "speaker.wave.2.fill" : "speaker.wave.2")
                        .font(.system(size: 12, weight: .semibold))
                    Text(streams.isMonitoring ? "Остановить проверку" : "Проверить звук")
                        .font(.system(size: 13, weight: .semibold))
                }
                .foregroundStyle(streams.isMonitoring ? Theme.accent : Theme.text)
                .padding(.horizontal, 18)
                .frame(height: 38)
                .glassCapsule(tint: streams.isMonitoring ? Theme.accentTint : nil, interactive: true)
                .contentShape(Capsule())
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .disabled(!streams.isCapturing)
            .opacity(streams.isCapturing ? 1 : 0.45)
            .help(streams.isMonitoring ? "Выключить прослушивание источника" : "Услышать звук из выбранного аудиоисточника")
        }
    }

    // MARK: - Chat column

    private var chatColumn: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "bubble.left.and.bubble.right.fill")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(Theme.accent)
                Text("Чат")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(Theme.text)
                Spacer()
            }
            .padding(.horizontal, 18)
            .padding(.top, 14)
            .padding(.bottom, 8)

            if streams.isChatKicked {
                ChatKickedBanner()
            }

            messageList

            VStack(spacing: 6) {
                HStack(spacing: 8) {
                    HStack(spacing: 10) {
                        TextField("Сообщение…", text: $draft)
                            .textFieldStyle(.plain)
                            .font(.system(size: 13))
                            .foregroundStyle(Theme.text)
                            .focused($draftFocused)
                            .onSubmit { send() }
                            .onChange(of: draft) { _, newValue in
                                let clamped = streams.clampChatDraft(newValue)
                                if clamped != newValue { draft = clamped }
                            }
                            .padding(.horizontal, 14)
                            .frame(height: 40)
                            .glassCapsule(tint: draftFocused ? Theme.accent.opacity(0.18) : nil)
                            .overlay(
                                Capsule().strokeBorder(draftFocused ? Theme.accent.opacity(0.7) : Color.clear, lineWidth: 1)
                            )
                        Button(action: send) {
                            Image(systemName: "arrow.up.circle.fill")
                                .font(.system(size: 24, weight: .semibold))
                                .foregroundStyle(sendDisabled ? Theme.textTertiary : Theme.accent)
                        }
                        .buttonStyle(.plain)
                        .focusEffectDisabled()
                        .disabled(sendDisabled)
                        .help(streams.isChatKicked
                              ? "Чат отключён за спам — переподключитесь вручную"
                              : streams.isChatCoolingDown ? "Подождите окончания кулдауна" : "Отправить")
                    }
                    if draftChars > Self.chatCounterThreshold {
                        Text("\(draftChars)/\(StreamsStore.chatMaxChars)")
                            .font(.system(size: 11, weight: .medium))
                            .monospacedDigit()
                            .foregroundStyle(draftAtLimit ? Theme.danger : Theme.textTertiary)
                    }
                }
                if let status = streams.chatStatus {
                    Text(status)
                        .font(.system(size: 11.5))
                        .foregroundStyle(Theme.danger)
                        .lineLimit(2)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            .padding(.horizontal, 16)
            .padding(.top, 8)
            .padding(.bottom, 14)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var messageList: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 3) {
                    if streams.chat.isEmpty {
                        Text("Сообщений пока нет. Ник стримера — название трансляции.")
                            .font(.system(size: 12.5))
                            .foregroundStyle(Theme.textTertiary)
                            .padding(.horizontal, 16)
                            .padding(.top, 18)
                    }
                    ForEach(streams.chat) { message in
                        ChatMessageRow(
                            message: message,
                            own: streams.isOwn(message),
                            onDelete: { streams.deleteChatMessage(message.id) }
                        )
                        .id(message.id)
                    }
                    Color.clear.frame(height: 1).id("control-chat-bottom")
                }
                .padding(.horizontal, 10)
                .padding(.top, 2)
            }
            .scrollIndicators(.hidden)
            .onChange(of: streams.chat.count) { _, _ in
                withAnimation(.easeOut(duration: 0.15)) {
                    proxy.scrollTo("control-chat-bottom", anchor: .bottom)
                }
            }
            .onAppear { proxy.scrollTo("control-chat-bottom", anchor: .bottom) }
        }
    }

    // MARK: - Helpers

    private func fieldLabel(_ text: String) -> some View {
        Text(text.uppercased())
            .font(.system(size: 10.5, weight: .semibold))
            .tracking(0.8)
            .foregroundStyle(Theme.textTertiary)
    }

    private func send() {
        let value = draft
        guard !value.trimmed.isEmpty, streams.canSendChat, !draftAtLimit else { return }
        draft = ""
        streams.sendChat(value)
    }

    private var draftChars: Int { draft.unicodeScalars.count }
    private var draftAtLimit: Bool { draftChars >= StreamsStore.chatMaxChars }
    private static var chatCounterThreshold: Int { StreamsStore.chatMaxChars * 9 / 10 }
    private var sendDisabled: Bool {
        draft.trimmed.isEmpty || !streams.canSendChat || draftAtLimit
    }

    private func endStream() {
        Task {
            let failure = await streams.stopBroadcast()
            if let failure {
                store.showToast("Трансляция завершена локально, сервер вернул ошибку: \(failure)", error: true)
            } else {
                store.showToast("Трансляция завершена, комната удалена")
            }
        }
    }
}
