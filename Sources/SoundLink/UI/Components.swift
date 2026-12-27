import SwiftUI
import AppKit

/// Invisible area that lets the user drag the window by the custom top bar.
struct WindowDragArea: NSViewRepresentable {
    func makeNSView(context: Context) -> DragView { DragView() }
    func updateNSView(_ nsView: DragView, context: Context) {}

    final class DragView: NSView {
        override var acceptsFirstResponder: Bool { false }
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

        override func mouseDown(with event: NSEvent) {
            guard let window else { return }
            if event.clickCount == 2 {
                window.performZoom(nil)
            } else {
                window.performDrag(with: event)
            }
        }
    }
}

struct ArtworkView: View {
    let track: Track
    var size: CGFloat = 38
    var cornerRadius: CGFloat = 7

    @State private var image: NSImage?

    var body: some View {
        ZStack {
            LinearGradient(
                colors: [Color(hex: 0x26262E), Color(hex: 0x16161A)],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )
            if let image {
                Image(nsImage: image)
                    .resizable()
                    .scaledToFill()
            } else {
                Image(systemName: "music.note")
                    .font(.system(size: size * 0.36, weight: .semibold))
                    .foregroundStyle(Theme.textTertiary)
            }
        }
        .frame(width: size, height: size)
        .clipShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
        .overlay(
            LinearGradient(
                colors: [Color.white.opacity(0.22), Color.clear, Color.black.opacity(0.14)],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )
            .clipShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
            .allowsHitTesting(false)
        )
        .overlay(
            RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                .strokeBorder(
                    LinearGradient(
                        colors: [Color.white.opacity(0.38), Color.white.opacity(0.06)],
                        startPoint: .topLeading,
                        endPoint: .bottomTrailing
                    ),
                    lineWidth: 0.8
                )
        )
        .shadow(color: .black.opacity(0.28), radius: 6, y: 3)
        .task(id: "\(track.id.uuidString)-\(track.thumbnailURL ?? "")") {
            image = await ArtworkStore.shared.image(for: track)
        }
    }
}

struct ToastView: View {
    let toast: LibraryStore.Toast

    var body: some View {
        HStack(spacing: 9) {
            Image(systemName: toast.isError ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(toast.isError ? Theme.danger : Theme.success)
            Text(toast.text)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(Theme.text)
                .lineLimit(2)
                .multilineTextAlignment(.leading)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 11)
        .glassCapsule(tint: toast.isError ? Theme.danger.opacity(0.30) : Theme.accentTint.opacity(0.65))
        .frame(maxWidth: 560)
    }
}
