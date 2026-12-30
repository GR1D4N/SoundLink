import SwiftUI
import AppKit

/// Listener view of a live stream. The track list area becomes the stream chat:
/// first entry asks for a nickname, after login it shows messages (time / nick /
/// text) and an input row. Audio itself is owned by AudioPlayer.
struct StreamView: View {
    @Environment(StreamsStore.self) private var streams
    @Environment(LibraryStore.self) private var store
    @Environment(AudioPlayer.self) private var player

    @State private var nick = ""
    @State private var draft = ""
    @FocusState private var nickFocused: Bool
    @FocusState private var draftFocused: Bool

    private var savedStream: SavedStream? {
        guard let id = store.selectedStreamID else { return nil }
        return streams.saved.first { $0.id == id }
    }

    private var title: String {
        streams.info?.name ?? savedStream?.name ?? "Трансляция"
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider().overlay(Color.white.opacity(0.07))
            if streams.needsLogin {
                loginPanel
            } else {
                chatPanel
            }
        }
        // RootView reserves the floating player bar's height for this view, so
        // the message field aligns with the panel and never goes underneath it.
        .padding(.bottom, 2)
        .onAppear {
            if streams.needsLogin { nickFocused = true }
        }
        .onChange(of: streams.activeStreamID) { _, newValue in
            // The stream disappeared (ended/deleted/local playback): leave the
            // chat view and show «Все треки».
            if newValue == nil {
                store.openStream(nil)
            }
        }
    }

    // MARK: - Header

    private var header: some View {
        HStack(alignment: .bottom, spacing: 16) {
            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 10) {
                    Text(title)
                        .font(.system(size: 28, weight: .bold, design: .rounded))
                        .foregroundStyle(Theme.text)
                        .lineLimit(1)
                    liveBadge
                }
            }
            Spacer(minLength: 12)
            Text("СЛУШАЮТ: \(streams.listeners)")
                .font(.system(size: 10.5, weight: .semibold))
                .tracking(0.8)
                .foregroundStyle(Theme.textTertiary)
                .lineLimit(1)
        }
        .padding(.horizontal, 24)
        .padding(.top, 24)
        .padding(.bottom, 16)
    }

    private var liveBadge: some View {
        let isLive = streams.live
        return HStack(spacing: 5) {
            Circle()
                .fill(isLive ? Theme.success : Theme.textTertiary)
                .frame(width: 7, height: 7)
            Text(isLive ? "LIVE" : "ОЖИДАНИЕ")
                .font(.system(size: 10.5, weight: .bold))
                .foregroundStyle(isLive ? Theme.success : Theme.textTertiary)
        }
        .padding(.horizontal, 9)
        .padding(.vertical, 4)
        .background(Capsule().fill(Color.white.opacity(0.07)))
    }

    // MARK: - Login

    private var loginPanel: some View {
        VStack(spacing: 16) {
            Spacer(minLength: 0)
            VStack(spacing: 14) {
                ZStack {
                    Circle()
                        .fill(Theme.elevated)
                        .frame(width: 68, height: 68)
                        .overlay(Circle().strokeBorder(Color.white.opacity(0.12), lineWidth: 1))
                    Image(systemName: "bubble.left.and.bubble.right.fill")
                        .font(.system(size: 24, weight: .semibold))
                        .foregroundStyle(Theme.accent)
                }
                Text("Вход в чат трансляции")
                    .font(.system(size: 18, weight: .semibold))
                    .foregroundStyle(Theme.text)

                HStack(spacing: 8) {
                    // Balance the login button so the field (and the icon/title
                    // above) is centred without the button shifting it.
                    Color.clear
                        .frame(width: 74, height: 1)
                    TextField("NICKNAME", text: $nick)
                        .textFieldStyle(.plain)
                        .font(.system(size: 13.5))
                        .foregroundStyle(Theme.text)
                        .focused($nickFocused)
                        .onSubmit { submitLogin() }
                        .onChange(of: nick) { _, newValue in
                            // Nicknames are capped (server `MaxNickRunes`);
                            // pasting longer text clips it right away.
                            let clamped = StreamsStore.clampedNick(newValue)
                            if clamped != newValue { nick = clamped }
                        }
                        .padding(.horizontal, 14)
                        .padding(.trailing, nickChars >= StreamsStore.nickMaxChars - 3 ? 52 : 14)
                        .frame(height: 40)
                        .frame(maxWidth: .infinity)
                        .overlay(alignment: .trailing) {
                            if nickChars >= StreamsStore.nickMaxChars - 3 {
                                Text("\(nickChars)/\(StreamsStore.nickMaxChars)")
                                    .font(.system(size: 11, weight: .medium))
                                    .monospacedDigit()
                                    .foregroundStyle(Theme.textTertiary)
                                    .padding(.trailing, 14)
                            }
                        }
                        .insetField(11, focused: nickFocused)
                    Button {
                        submitLogin()
                    } label: {
                        ZStack {
                            Text("login")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(.white)
                            if streams.isLoggingIn {
                                ProgressView().controlSize(.small).tint(.white)
                            }
                        }
                        .frame(width: 74, height: 40)
                        .glassCapsule(tint: Theme.accentTint, interactive: true)
                        .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .focusEffectDisabled()
                    .disabled(streams.isLoggingIn || nick.trimmed.isEmpty)
                }
                .frame(maxWidth: .infinity)

                if let error = streams.loginError {
                    Label(error, systemImage: "exclamationmark.triangle.fill")
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.danger)
                        .multilineTextAlignment(.center)
                }
            }
            .padding(28)
            .frame(maxWidth: 460)
            .padding(.horizontal, 24)
            Spacer(minLength: 0)
        }
    }

    private func submitLogin() {
        let value = nick.trimmed
        guard !value.isEmpty, !streams.isLoggingIn else { return }
        Task {
            await streams.login(nick: value)
            if streams.loginError == nil {
                draftFocused = true
            }
        }
    }

    // MARK: - Chat

    private var chatPanel: some View {
        VStack(spacing: 0) {
            // §2.2: a spam-kicked chat reconnects only manually; audio keeps playing.
            if streams.isChatKicked {
                ChatKickedBanner()
            }
            // The live-listener recovery budget is spent: offer the manual rejoin.
            if streams.liveRecoveryFailed {
                HStack(spacing: 10) {
                    Image(systemName: "speaker.wave.2.slash.fill")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.danger)
                    Text("Звук трансляции потерян — автоматические переподключения исчерпаны")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(Theme.text)
                    Spacer()
                    Button {
                        streams.retryLiveAudio()
                    } label: {
                        Text("Подновить звук")
                            .font(.system(size: 11.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 12)
                            .frame(height: 28)
                            .glassCapsule(tint: Theme.accentTint, interactive: true)
                            .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .focusEffectDisabled()
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.white.opacity(0.05)))
                .padding(.horizontal, 16)
                .padding(.top, 10)
            }
            messageList
                .padding(.top, 12)
            inputArea
                .padding(.horizontal, 20)
                .padding(.top, 8)
                .padding(.bottom, 10)
        }
    }

    private var messageList: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 3) {
                    if streams.chat.isEmpty {
                        Text(streams.live ? "Сообщений пока нет — начните разговор" : "Эфир ещё не начался, но чат уже открыт")
                            .font(.system(size: 12.5))
                            .foregroundStyle(Theme.textTertiary)
                            .padding(.horizontal, 16)
                            .padding(.top, 18)
                    }
                    ForEach(streams.chat) { message in
                        ChatMessageRow(
                            message: message,
                            own: streams.isOwn(message)
                        )
                        .id(message.id)
                    }
                    Color.clear
                        .frame(height: 1)
                        .id("chat-bottom")
                }
                .padding(.horizontal, 14)
                .padding(.top, 2)
            }
            .scrollIndicators(.hidden)
            .onChange(of: streams.chat.count) { _, _ in
                withAnimation(.easeOut(duration: 0.15)) {
                    proxy.scrollTo("chat-bottom", anchor: .bottom)
                }
            }
            .onAppear { proxy.scrollTo("chat-bottom", anchor: .bottom) }
        }
    }

    private var inputArea: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                inputRow
                // §2.2: a counter appears as the draft approaches the hard limit.
                if draftChars > Self.chatCounterThreshold {
                    Text("\(draftChars)/\(StreamsStore.chatMaxChars)")
                        .font(.system(size: 11, weight: .medium))
                        .monospacedDigit()
                        .foregroundStyle(draftAtLimit ? Theme.danger : Theme.textTertiary)
                        .transition(.opacity)
                }
            }
            // Server rejection / live cooldown shown under the input.
            if let status = streams.chatStatus {
                Text(status)
                    .font(.system(size: 11.5))
                    .foregroundStyle(Theme.danger)
                    .lineLimit(2)
            }
        }
    }

    private var draftChars: Int { draft.unicodeScalars.count }
    private var draftAtLimit: Bool { draftChars >= StreamsStore.chatMaxChars }
    private var nickChars: Int { nick.unicodeScalars.count }
    /// Show the counter once the draft is within 10% of the limit.
    private static var chatCounterThreshold: Int { StreamsStore.chatMaxChars * 9 / 10 }

    private var sendDisabled: Bool {
        draft.trimmed.isEmpty || !streams.canSendChat || draftAtLimit
    }

    private var inputRow: some View {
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
                  : streams.isChatCoolingDown ? "Подождите окончания кулдауна" : "Отправить (Enter)")
        }
    }

    private func send() {
        let value = draft
        guard !value.trimmed.isEmpty, streams.canSendChat, !draftAtLimit else { return }
        draft = ""
        streams.sendChat(value)
    }
}

/// Banner shown while a spam-kicked chat stays deliberately disconnected; the
/// audio/listener is unaffected and reconnect is manual-only (§2.2).
struct ChatKickedBanner: View {
    @Environment(StreamsStore.self) private var streams

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "exclamationmark.bubble.fill")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(Theme.danger)
            Text("Чат временно отключён за спам — переподключение только вручную")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Theme.text)
            Spacer()
            Button {
                streams.reconnectChatFromKick()
            } label: {
                Text("Переподключить чат")
                    .font(.system(size: 11.5, weight: .semibold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 12)
                    .frame(height: 28)
                    .glassCapsule(tint: Theme.accentTint, interactive: true)
                    .contentShape(Capsule())
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .background(RoundedRectangle(cornerRadius: 10, style: .continuous).fill(Color.white.opacity(0.05)))
        .padding(.horizontal, 16)
        .padding(.top, 10)
    }
}

/// One chat line: time / nick / text. The broadcaster's nick is larger and
/// purple so streamer messages stand out.
struct ChatMessageRow: View {
    let message: StreamChatMessage
    let own: Bool
    var onDelete: (() -> Void)? = nil

    @State private var hovering = false

    private static let timeFormatter: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "HH:mm"
        return f
    }()

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(Self.timeFormatter.string(from: message.date))
                .font(.system(size: 10.5, weight: .medium))
                .monospacedDigit()
                .foregroundStyle(Theme.textTertiary)
                .frame(width: 38, alignment: .leading)
            Text(message.nick)
                .font(.system(
                    size: message.host ? 14.5 : 12.5,
                    weight: message.host ? .bold : .semibold
                ))
                .foregroundStyle(message.host ? Theme.accent : (own ? Theme.text.opacity(0.9) : Theme.textSecondary))
                .lineLimit(1)
            Text(message.text)
                .font(.system(size: 13))
                .foregroundStyle(message.host ? Theme.text : Theme.text.opacity(0.88))
                .textSelection(.enabled)
            Spacer(minLength: 0)
            if let onDelete {
                Button(action: onDelete) {
                    Image(systemName: "trash")
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(hovering ? Theme.danger : Theme.textTertiary)
                        .frame(width: 24, height: 24)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .focusEffectDisabled()
                .opacity(hovering ? 1 : 0.28)
                .help("Удалить сообщение")
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .background(
            RoundedRectangle(cornerRadius: 9, style: .continuous)
                .fill(message.host ? Theme.accent.opacity(0.10) : Color.clear)
        )
        .onHover { hovering = $0 }
    }
}
