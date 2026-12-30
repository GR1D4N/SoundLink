import SwiftUI

/// Shared geometry of the floating player bar so content can reserve exactly
/// the right amount of space above it.
enum PlayerBarLayout {
    static let height: CGFloat = 88
    static let bottomMargin: CGFloat = 12
    static var overlayHeight: CGFloat { height + bottomMargin }
}

/// Hover hint that can be switched off: in a room the player bar drops all
/// tooltips (the transport is shared, the icons already say what they do).
private struct PlayerHint: ViewModifier {
    let hidden: Bool
    let text: String

    func body(content: Content) -> some View {
        if hidden {
            content
        } else {
            content.help(text)
        }
    }
}

extension View {
    fileprivate func playerHint(_ text: String, hidden: Bool) -> some View {
        modifier(PlayerHint(hidden: hidden, text: text))
    }
}

struct PlayerBar: View {
    @Environment(AudioPlayer.self) private var player
    @Environment(RoomsStore.self) private var rooms
    @Environment(StreamsStore.self) private var streams

    /// Listener-only room: the bottom panel keeps just the track timer, the
    /// local volume slider and the local mute toggle. Everything that would
    /// send a command to the server (play/pause, next/prev, seek, repeat) is
    /// hidden. Mute/volume never leave the machine.
    private var isRoomLocked: Bool {
        rooms.activeRoomID != nil && !rooms.canControl
    }

    /// Live-stream listening: only pause/resume and the local volume remain.
    private var isLiveListening: Bool {
        streams.listeningStreamID != nil
    }

    /// While a room is open the transport is shared with everyone, and hover
    /// hints on «назад / пауза / вперёд» only add noise to the listening view —
    /// so the player bar shows no tooltips at all in a room.
    private var hintsHidden: Bool {
        rooms.activeRoomID != nil
    }

    var body: some View {
        @Bindable var player = player

        HStack(spacing: 18) {
            nowPlaying
                .frame(width: 330, alignment: .leading)

            Spacer(minLength: 0)

            VStack(spacing: 4) {
                if isLiveListening {
                    // Live stream: only the local volume control remains.
                    EmptyView()
                } else if isRoomLocked {
                    LockedProgressRow()
                } else {
                    controlsRow
                    PlayerProgressRow()
                }
            }
            .frame(maxWidth: 520)

            Spacer(minLength: 0)

            volumeControl
                .frame(width: 140, alignment: .trailing)
        }
        .padding(.horizontal, 22)
        .frame(height: PlayerBarLayout.height)
    }

    // MARK: - Left: current track

    @ViewBuilder
    private var nowPlaying: some View {
        HStack(spacing: 12) {
            if let track = player.currentTrack {
                ArtworkView(track: track, size: 50, cornerRadius: 8)
                VStack(alignment: .leading, spacing: 3) {
                    Text(track.displayTitle)
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(Theme.text)
                        .lineLimit(1)
                    HStack(spacing: 8) {
                        Text(track.displayArtist)
                            .font(.system(size: 12))
                            .foregroundStyle(Theme.textSecondary)
                            .lineLimit(1)
                        if isLiveListening {
                            Text("LIVE")
                                .font(.system(size: 11, weight: .bold))
                                .foregroundStyle(Theme.accent)
                                .lineLimit(1)
                                .fixedSize()
                        } else if let label = track.sourceLabel {
                            // Plain text in the artist style, aligned with the track card —
                            // no capsule background.
                            Text(label)
                                .font(.system(size: 12))
                                .foregroundStyle(Theme.accent)
                                .lineLimit(1)
                                .fixedSize()
                        }
                    }
                }
            } else {
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(Color.white.opacity(0.07))
                    .frame(width: 50, height: 50)
                    .overlay(
                        RoundedRectangle(cornerRadius: 10, style: .continuous)
                            .strokeBorder(Color.white.opacity(0.12), lineWidth: 0.8)
                    )
                    .overlay(
                        Image(systemName: "music.note")
                            .font(.system(size: 18, weight: .semibold))
                            .foregroundStyle(Theme.textTertiary)
                    )
                VStack(alignment: .leading, spacing: 3) {
                    Text("Ничего не играет")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(Theme.textSecondary)
                        .lineLimit(1)
                    Text("Выберите трек из библиотеки")
                        .font(.system(size: 12))
                        .foregroundStyle(Theme.textTertiary)
                        .lineLimit(1)
                }
            }
        }
    }

    // MARK: - Center: transport controls

    private var controlsRow: some View {
        GlassGroup(spacing: 10) {
            HStack(spacing: 16) {
                controlButton("backward.fill", size: 14, help: "Предыдущий") {
                    player.previous()
                }
                .disabled(player.currentTrack == nil)

                playPauseButton

                controlButton("forward.fill", size: 14, help: "Следующий") {
                    player.next()
                }
                .disabled(player.currentTrack == nil || player.queue.isEmpty)

                repeatButton
            }
        }
    }

    private var playPauseButton: some View {
        Button {
            player.togglePlayPause()
        } label: {
            ZStack {
                if player.isLoading {
                    ProgressView()
                        .controlSize(.small)
                        .tint(.white)
                        .scaleEffect(0.75)
                } else {
                    Image(systemName: player.isPlaying ? "pause.fill" : "play.fill")
                        .font(.system(size: 15, weight: .bold))
                        .foregroundStyle(.white)
                        .offset(x: player.isPlaying ? 0 : 1.5)
                }
            }
            .frame(width: 44, height: 44)
            .glassCircle(tint: Theme.accent.opacity(0.72), interactive: true)
            .shadow(color: Theme.accent.opacity(0.45), radius: 10, y: 3)
            .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .disabled(player.currentTrack == nil && player.queue.isEmpty)
        .playerHint(player.isPlaying ? "Пауза" : "Воспроизвести", hidden: hintsHidden)
    }

    /// Single repeat mode: toggles looping of the current track.
    private var repeatButton: some View {
        Button {
            player.toggleRepeat()
        } label: {
            Image(systemName: "repeat.1")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(player.isRepeatEnabled ? Theme.accent : Theme.textSecondary)
                .frame(width: 34, height: 34)
                .glassCircle(tint: player.isRepeatEnabled ? Theme.accentTint : nil, interactive: true)
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .playerHint(
            player.isRepeatEnabled ? "Повтор текущего трека включён" : "Повторять текущий трек",
            hidden: hintsHidden
        )
    }

    private func controlButton(_ icon: String, size: CGFloat, help: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: icon)
                .font(.system(size: size, weight: .semibold))
                .foregroundStyle(Theme.text.opacity(0.92))
                .frame(width: 36, height: 36)
                .glassCircle(interactive: true)
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .focusEffectDisabled()
        .playerHint(help, hidden: hintsHidden)
    }

    // MARK: - Right: volume

    private var volumeControl: some View {
        @Bindable var player = player
        return HStack(spacing: 7) {
            // Volume and mute are local-only and never reach the room server,
            // so they stay available even for listener-only rooms.
            Button {
                player.toggleMute()
            } label: {
                Image(systemName: volumeIcon)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(player.volume <= 0.001 ? Theme.textTertiary : Theme.text.opacity(0.9))
                    .frame(width: 30, height: 30)
                    .glassCircle(interactive: true)
                    .contentShape(Circle())
            }
            .buttonStyle(.plain)
            .focusEffectDisabled()
            .playerHint(
                player.volume <= 0.001 ? "Включить звук" : "Выключить звук",
                hidden: hintsHidden
            )
            Slider(value: $player.volume, in: 0...1)
                .controlSize(.small)
                .tint(Theme.accent)
        }
    }

    private var volumeIcon: String {
        if player.volume <= 0.001 { return "speaker.slash.fill" }
        if player.volume < 0.5 { return "speaker.wave.1.fill" }
        return "speaker.wave.2.fill"
    }
}

/// Read-only transport display for listener-only rooms: elapsed/total time plus
/// a non-interactive progress fill. No seek, pause or skip can be triggered here.
struct LockedProgressRow: View {
    @Environment(AudioPlayer.self) private var player

    private var fraction: Double {
        guard player.duration > 0, player.currentTime.isFinite else { return 0 }
        return min(max(player.currentTime / player.duration, 0), 1)
    }

    var body: some View {
        HStack(spacing: 8) {
            Text(TimeFormat.clock(player.currentTime))
                .font(.system(size: 11, weight: .medium))
                .monospacedDigit()
                .foregroundStyle(Theme.textTertiary)
                .frame(width: 40, alignment: .trailing)

            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    Capsule().fill(Color.white.opacity(0.12))
                    Capsule()
                        .fill(Theme.accent)
                        .frame(width: geo.size.width * fraction)
                }
            }
            .frame(height: 4)
            .allowsHitTesting(false)

            Text(TimeFormat.clock(player.duration))
                .font(.system(size: 11, weight: .medium))
                .monospacedDigit()
                .foregroundStyle(Theme.textTertiary)
                .frame(width: 40, alignment: .leading)
        }
    }
}

/// Isolated so periodic playback-time updates (4×/sec) only re-render this small row
/// instead of the entire player bar.
struct PlayerProgressRow: View {
    @Environment(AudioPlayer.self) private var player

    @State private var isScrubbing = false
    @State private var scrubValue: Double = 0

    private var progressBinding: Binding<Double> {
        Binding(
            get: { isScrubbing ? scrubValue : player.currentTime },
            set: { newValue in
                isScrubbing = true
                scrubValue = newValue
            }
        )
    }

    var body: some View {
        HStack(spacing: 8) {
            Text(TimeFormat.clock(isScrubbing ? scrubValue : player.currentTime))
                .font(.system(size: 11, weight: .medium))
                .monospacedDigit()
                .foregroundStyle(Theme.textTertiary)
                .frame(width: 40, alignment: .trailing)

            Slider(value: progressBinding, in: 0...max(player.duration, 0.01)) { editing in
                if editing {
                    if !isScrubbing {
                        scrubValue = player.currentTime
                        isScrubbing = true
                    }
                } else if isScrubbing {
                    let target = scrubValue
                    isScrubbing = false
                    player.seek(to: target)
                }
            }
            .controlSize(.small)
            .tint(Theme.accent)
            .disabled(player.currentTrack == nil || player.duration <= 0)

            Text(TimeFormat.clock(player.duration))
                .font(.system(size: 11, weight: .medium))
                .monospacedDigit()
                .foregroundStyle(Theme.textTertiary)
                .frame(width: 40, alignment: .leading)
        }
    }
}
