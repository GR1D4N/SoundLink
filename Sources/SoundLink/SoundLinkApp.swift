import SwiftUI
import AppKit

@main
struct SoundLinkApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate
    @State private var store = LibraryStore()
    @State private var player = AudioPlayer()

    var body: some Scene {
        Window("SoundLink", id: "main") {
            RootView()
                .environment(store)
                .environment(player)
                .frame(minWidth: 980, minHeight: 620)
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
