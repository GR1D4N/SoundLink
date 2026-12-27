import SwiftUI
import AppKit

@main
struct SoundLinkApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @State private var store = LibraryStore()
    @State private var player = AudioPlayer()
    @State private var rooms = RoomsStore()
    @State private var streams = StreamsStore()

    var body: some Scene {
        Window("SoundLink", id: "main") {
            RootView()
                .environment(store)
                .environment(player)
                .environment(rooms)
                .environment(streams)
                .frame(minWidth: 980, minHeight: 620)
                .onOpenURL { url in
                    // soundlink://join?server=…&path=/r/<id>&token=… deep links.
                    Task { @MainActor in await joinVia(url) }
                }
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 1180, height: 760)
        .commands {
            CommandGroup(replacing: .newItem) {}
            CommandMenu("Воспроизведение") {
                Button("Воспроизвести / Пауза") { player.togglePlayPause() }
                Divider()
                Button("Следующий трек") { player.next() }
                    .keyboardShortcut(.rightArrow, modifiers: .command)
                Button("Предыдущий трек") { player.previous() }
                    .keyboardShortcut(.leftArrow, modifiers: .command)
            }
        }
    }

    @MainActor
    private func joinVia(_ url: URL) async {
        if let link = StreamLink.parse(url.absoluteString) {
            do {
                let stream = try await streams.join(link: link)
                if !stream.isHost { store.openStream(stream.id) }
                store.showToast("Трансляция «\(stream.name)» подключена")
                return
            } catch StreamError.notFound where link.universal {
                // universal /j link resolved to a room, fall through
            } catch {
                store.showToast(error.localizedDescription, error: true)
                return
            }
        }
        guard let link = RoomLink.parse(url.absoluteString) else { return }
        do {
            let room = try await rooms.join(link: link)
            store.openRoom(room.id)
            store.showToast("Комната «\(room.name)» подключена")
        } catch {
            store.showToast(error.localizedDescription, error: true)
        }
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.regular)
        NSApp.appearance = NSAppearance(named: .darkAqua)
        NSApp.activate(ignoringOtherApps: true)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }
}
