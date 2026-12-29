import SwiftUI
import AppKit
import UniformTypeIdentifiers

struct RootView: View {
    @Environment(LibraryStore.self) private var store
    @Environment(AudioPlayer.self) private var player
    @Environment(RoomsStore.self) private var rooms
    @Environment(StreamsStore.self) private var streams
    @State private var isDropTargeted = false

    var body: some View {
        @Bindable var store = store
        @Bindable var streams = streams

        ZStack(alignment: .top) {
            AmbientBackground()

            VStack(spacing: 0) {
                TopBar()

                // The track list runs all the way to the bottom edge and scrolls behind the
                // floating Liquid Glass player bar, which stays on top of it.
                ZStack(alignment: .bottom) {
                    HStack(alignment: .top, spacing: 12) {
                        SidebarView()
                            .frame(width: 232)
                            .glassRounded(cornerRadius: 24)
                            .padding(.bottom, 110)

                        ContentView()
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                            // A live-stream chat ends at the player bar instead of
                            // sliding underneath it. Other views intentionally
                            // scroll behind the floating glass panel.
                            .padding(.bottom, store.selectedStreamID != nil ? PlayerBarLayout.overlayHeight : 12)
                    }
                    .padding(.horizontal, 12)
                    .padding(.top, 2)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)

                    PlayerBar()
                        .glassRounded(cornerRadius: 28)
                        // The glass surface itself is not hit-testable, so rows scrolling
                        // behind the bar would react to hover and clicks "through" it.
                        // Claim the whole bar area (and every button inside it) instead.
                        .contentShape(Rectangle())
                        .padding(.horizontal, 12)
                        .padding(.bottom, PlayerBarLayout.bottomMargin)
                }
            }

            if isDropTargeted {
                RoundedRectangle(cornerRadius: 28, style: .continuous)
                    .strokeBorder(Theme.accent, style: StrokeStyle(lineWidth: 2, dash: [9, 6]))
                    .padding(6)
                    .allowsHitTesting(false)
                    .zIndex(8)

                HStack(spacing: 8) {
                    Image(systemName: "arrow.down.doc.fill")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.accent)
                    Text("Отпустите, чтобы добавить")
                        .font(.system(size: 12.5, weight: .semibold))
                        .foregroundStyle(Theme.text)
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 10)
                .glassCapsule(tint: Theme.accentTint)
                .padding(.top, 72)
                .allowsHitTesting(false)
                .zIndex(9)
            }

            if let toast = store.toast {
                ToastView(toast: toast)
                    .padding(.top, 72)
                    .padding(.horizontal, 24)
                    .transition(.move(edge: .top).combined(with: .opacity))
                    .zIndex(10)
            }

            // Frontmost AppKit layer that claims playlist drags for sidebar reordering
            // before the window-wide track/file target below can highlight or propose copy.
            PlaylistReorderDropLayer(store: store)
        }
        .animation(.spring(response: 0.34, dampingFraction: 0.86), value: store.toast)
        .animation(.easeOut(duration: 0.15), value: isDropTargeted)
        .onDrop(of: [DragPayload.trackType, UTType.fileURL, .data], isTargeted: Binding(
            get: { isDropTargeted },
            set: { newValue in
                // Never highlight for playlist reorder drags; the reorder layer handles them.
                isDropTargeted = newValue && !PlaylistDragSession.shared.isPlaylistDragActive
            }
        )) { providers in
            handleDrop(providers)
        }
        .onChange(of: player.errorMessage) { _, newValue in
            guard let message = newValue else { return }
            store.showToast(message, error: true)
            player.errorMessage = nil
        }
        .onChange(of: rooms.lastError) { _, newValue in
            guard let message = newValue else { return }
            rooms.lastError = nil
            store.showToast(message, error: true)
        }
        .onChange(of: streams.lastError) { _, newValue in
            guard let message = newValue else { return }
            streams.lastError = nil
            store.showToast(message, error: true)
        }
        .preferredColorScheme(.dark)
        .allowsHitTesting(store.isLibraryLoaded)
        .onAppear { [weak player] in
            let currentStore = store
            if let player {
                player.onBrokenLocalTrack = { [weak currentStore] track in
                    _ = currentStore?.removeBrokenLocalTrack(track.id)
                }
            }
            store.onTracksRemoved = { [weak player] ids in
                player?.forgetCachedStreamURLs(for: ids)
            }
            if let player {
                rooms.attach(player: player)
                streams.attach(player: player)
            }
            streams.onActiveStreamClosed = { [weak currentStore] id in
                guard let currentStore else { return }
                if currentStore.selectedStreamID == id {
                    currentStore.openStream(nil)
                }
            }
            DevHooks.runIfNeeded(store: store, player: self.player, rooms: rooms, streams: streams)
        }
        .sheet(item: $store.pendingPlaylistPrompt) { prompt in
            PlaylistPickerView(prompt: prompt)
                .environment(store)
                .environment(player)
                .presentationBackground(Color.black)
        }
        .sheet(item: $streams.sheet) { _ in
            StreamsSheetView()
                .environment(store)
                .environment(player)
                .environment(rooms)
                .environment(streams)
                .presentationBackground(Color.black)
        }
    }

    @MainActor
    private func handleDrop(_ providers: [NSItemProvider]) -> Bool {
        guard !providers.isEmpty else { return false }
        if providers.contains(where: { $0.hasItemConformingToTypeIdentifier(DragPayload.playlistType.identifier) }) {
            if let targetID = PlaylistDropRegistry.shared.playlist(atScreenPoint: NSEvent.mouseLocation) {
                return DropHandler.movePlaylist(from: providers, to: targetID, store: store)
            }
            return false
        }
        if providers.contains(where: { $0.hasItemConformingToTypeIdentifier(DragPayload.trackType.identifier) }) {
            if let playlistID = PlaylistDropRegistry.shared.playlist(atScreenPoint: NSEvent.mouseLocation) {
                return DropHandler.addDroppedTracks(from: providers, to: playlistID, store: store)
            }
            return DropHandler.addDroppedTracksToDestination(from: providers, store: store)
        }
        // Finder may expose dragged files under their content type (`public.mp3`,
        // `public.plain-text`, ...), not only `public.file-url`, so let the loader inspect
        // every provider type and extract whatever file URL it carries.
        FileDropLoader.loadURLs(from: providers) { urls in
            _ = store.acceptDroppedFileURLs(urls)
        }
        return true
    }
}
