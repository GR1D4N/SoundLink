import SwiftUI

enum Theme {
    static let bg = Color(hex: 0x070812)
    static let panel = Color(hex: 0x111017)
    static let elevated = Color.white.opacity(0.10)
    static let hover = Color.white.opacity(0.075)
    static let selected = Color.white.opacity(0.13)
    static let border = Color.white.opacity(0.11)
    static let borderStrong = Color.white.opacity(0.20)
    static let text = Color.white.opacity(0.96)
    static let textSecondary = Color.white.opacity(0.62)
    static let textTertiary = Color.white.opacity(0.38)
    static let accent = Color(hex: 0xA58BFF)
    static let accentStrong = Color(hex: 0x7C5CFF)
    static let accentSoft = Color(hex: 0xA58BFF, opacity: 0.20)
    static let danger = Color(hex: 0xFF6B72)
    static let success = Color(hex: 0x5BE37D)

    /// Tinted glass used for selected rows and primary controls.
    static let accentTint = Color(hex: 0x7C5CFF).opacity(0.55)
}

/// Soft aurora backdrop behind the floating glass panels. Liquid Glass needs light and
/// color underneath it to refract, so the window is no longer flat black.
struct AmbientBackground: View {
    var body: some View {
        GeometryReader { geo in
            let w = geo.size.width
            let h = geo.size.height
            ZStack {
                LinearGradient(
                    colors: [Color(hex: 0x080A18), Color(hex: 0x0B0E1F), Color(hex: 0x060711)],
                    startPoint: .topLeading,
                    endPoint: .bottomTrailing
                )

                Circle()
                    .fill(Color(hex: 0x6B4DFF).opacity(0.42))
                    .frame(width: max(w * 0.62, 420), height: max(w * 0.62, 420))
                    .blur(radius: 130)
                    .offset(x: -w * 0.24, y: -h * 0.30)

                Circle()
                    .fill(Color(hex: 0x1CA7FF).opacity(0.24))
                    .frame(width: max(w * 0.52, 360), height: max(w * 0.52, 360))
                    .blur(radius: 140)
                    .offset(x: w * 0.34, y: h * 0.22)

                Circle()
                    .fill(Color(hex: 0xFF4F9A).opacity(0.17))
                    .frame(width: max(w * 0.44, 320), height: max(w * 0.44, 320))
                    .blur(radius: 140)
                    .offset(x: w * 0.08, y: h * 0.46)

                LinearGradient(
                    colors: [Color.white.opacity(0.05), Color.clear, Color.black.opacity(0.16)],
                    startPoint: .top,
                    endPoint: .bottom
                )
            }
        }
        .ignoresSafeArea()
    }
}

// MARK: - Liquid Glass helpers

@available(macOS 26.0, *)
func lutnyaGlass(tint: Color?, interactive: Bool) -> Glass {
    var glass = Glass.regular
    if let tint { glass = glass.tint(tint) }
    if interactive { glass = glass.interactive() }
    return glass
}

extension View {
    /// Floating Liquid Glass surface with a regular material fallback on macOS 15–25.
    @ViewBuilder
    func glassRounded(cornerRadius: CGFloat = 24, tint: Color? = nil, interactive: Bool = false) -> some View {
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        if #available(macOS 26.0, *) {
            self.glassEffect(lutnyaGlass(tint: tint, interactive: interactive), in: shape)
        } else {
            self
                .background(.ultraThinMaterial, in: shape)
                .overlay(shape.strokeBorder(Color.white.opacity(0.14), lineWidth: 1))
                .shadow(color: .black.opacity(0.35), radius: 18, y: 8)
        }
    }

    @ViewBuilder
    func glassCapsule(tint: Color? = nil, interactive: Bool = false) -> some View {
        if #available(macOS 26.0, *) {
            self.glassEffect(lutnyaGlass(tint: tint, interactive: interactive), in: Capsule())
        } else {
            self
                .background(.ultraThinMaterial, in: Capsule())
                .overlay(Capsule().strokeBorder(Color.white.opacity(0.14), lineWidth: 1))
        }
    }

    @ViewBuilder
    func glassCircle(tint: Color? = nil, interactive: Bool = false) -> some View {
        if #available(macOS 26.0, *) {
            self.glassEffect(lutnyaGlass(tint: tint, interactive: interactive), in: Circle())
        } else {
            self
                .background(.ultraThinMaterial, in: Circle())
                .overlay(Circle().strokeBorder(Color.white.opacity(0.14), lineWidth: 1))
        }
    }

    /// Inset field/control background used inside glass panels.
    func insetField(_ cornerRadius: CGFloat = 10, focused: Bool = false) -> some View {
        self
            .background(
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .fill(Color.white.opacity(0.075))
            )
            .overlay(
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .stroke(
                        focused ? Theme.accent.opacity(0.85) : Color.white.opacity(0.12),
                        lineWidth: 1
                    )
            )
    }

    /// Subtle top highlight to give glass controls a specular edge.
    func glassHighlight(_ cornerRadius: CGFloat = 24) -> some View {
        self.overlay(
            RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                .strokeBorder(
                    LinearGradient(
                        colors: [Color.white.opacity(0.32), Color.white.opacity(0.06), Color.white.opacity(0.12)],
                        startPoint: .topLeading,
                        endPoint: .bottomTrailing
                    ),
                    lineWidth: 0.8
                )
                .allowsHitTesting(false)
        )
    }
}

/// Groups nearby glass elements so they can blend/morph together on macOS 26.
struct GlassGroup<Content: View>: View {
    var spacing: CGFloat?
    @ViewBuilder var content: () -> Content

    var body: some View {
        if #available(macOS 26.0, *) {
            GlassEffectContainer(spacing: spacing) {
                content()
            }
        } else {
            content()
        }
    }
}

/// Primary tinted glass button label used for prominent actions.
struct GlassPrimaryButtonLabel: View {
    let title: String

    var body: some View {
        Text(title)
            .font(.system(size: 13, weight: .semibold))
            .foregroundStyle(.white)
            .padding(.horizontal, 18)
            .frame(height: 36)
            .glassCapsule(tint: Theme.accentTint, interactive: true)
            .contentShape(Capsule())
    }
}

/// Secondary neutral glass button label.
struct GlassSecondaryButtonLabel: View {
    let title: String

    var body: some View {
        Text(title)
            .font(.system(size: 13, weight: .semibold))
            .foregroundStyle(Theme.text.opacity(0.92))
            .padding(.horizontal, 18)
            .frame(height: 36)
            .glassCapsule(interactive: true)
            .contentShape(Capsule())
    }
}
