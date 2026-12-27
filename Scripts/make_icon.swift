#!/usr/bin/env swift
// Generates Resources/AppIcon.icns from vector drawing (run: swift Scripts/make_icon.swift)
import AppKit

let fm = FileManager.default
let root = URL(fileURLWithPath: fm.currentDirectoryPath)
let iconsetURL = root.appendingPathComponent("Resources/AppIcon.iconset")
let icnsURL = root.appendingPathComponent("Resources/AppIcon.icns")
try? fm.removeItem(at: iconsetURL)
try fm.createDirectory(at: iconsetURL, withIntermediateDirectories: true)

func tinted(_ image: NSImage, color: NSColor) -> NSImage {
    let out = NSImage(size: image.size)
    out.lockFocus()
    let rect = NSRect(origin: .zero, size: image.size)
    image.draw(in: rect)
    color.set()
    rect.fill(using: .sourceAtop)
    out.unlockFocus()
    return out
}

func renderIcon(pixelSize: Int) -> NSBitmapImageRep {
    let s = CGFloat(pixelSize)
    let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: pixelSize, pixelsHigh: pixelSize,
        bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
        colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0
    )!
    rep.size = NSSize(width: s, height: s)
    NSGraphicsContext.saveGraphicsState()
    let ctx = NSGraphicsContext(bitmapImageRep: rep)!
    NSGraphicsContext.current = ctx
    ctx.cgContext.setShouldAntialias(true)
    ctx.cgContext.interpolationQuality = .high

    let inset = s * 0.048
    let rect = NSRect(x: inset, y: inset, width: s - inset * 2, height: s - inset * 2)
    let radius = rect.width * 0.225
    let bgPath = NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius)

    // Soft drop shadow under the tile
    NSGraphicsContext.saveGraphicsState()
    let shadow = NSShadow()
    shadow.shadowOffset = NSSize(width: 0, height: -s * 0.014)
    shadow.shadowBlurRadius = s * 0.028
    shadow.shadowColor = NSColor.black.withAlphaComponent(0.38)
    shadow.set()
    NSColor(srgbRed: 0.36, green: 0.16, blue: 0.62, alpha: 1).setFill()
    bgPath.fill()
    NSGraphicsContext.restoreGraphicsState()

    // Main rose gradient (bright top-left -> deep bottom-right)
    let gradient = NSGradient(colors: [
        NSColor(srgbRed: 0.80, green: 0.63, blue: 1.00, alpha: 1),
        NSColor(srgbRed: 0.61, green: 0.36, blue: 1.00, alpha: 1),
        NSColor(srgbRed: 0.39, green: 0.16, blue: 0.78, alpha: 1)
    ])!
    gradient.draw(in: bgPath, angle: -55)

    // Glossy top highlight
    NSGraphicsContext.saveGraphicsState()
    bgPath.addClip()
    let gloss = NSGradient(colors: [
        NSColor.white.withAlphaComponent(0.28),
        NSColor.white.withAlphaComponent(0.0)
    ])!
    let glossRect = NSRect(x: rect.minX, y: rect.midY, width: rect.width, height: rect.height / 2)
    gloss.draw(in: glossRect, angle: -90)
    NSGraphicsContext.restoreGraphicsState()

    // Inner rim
    NSGraphicsContext.saveGraphicsState()
    let rim = NSBezierPath(roundedRect: rect.insetBy(dx: s * 0.004, dy: s * 0.004), xRadius: radius - s * 0.004, yRadius: radius - s * 0.004)
    rim.lineWidth = max(1, s * 0.006)
    NSColor.white.withAlphaComponent(0.22).setStroke()
    rim.stroke()
    NSGraphicsContext.restoreGraphicsState()

    // Glyph: chain link + play triangle in the center
    let config = NSImage.SymbolConfiguration(pointSize: s * 0.46, weight: .bold)
    if let rawSymbol = NSImage(systemSymbolName: "link", accessibilityDescription: "SoundLink")?.withSymbolConfiguration(config) {
        let glyph = tinted(rawSymbol, color: NSColor.white.withAlphaComponent(0.97))
        let gw = glyph.size.width
        let gh = glyph.size.height
        let glyphRect = NSRect(x: (s - gw) / 2, y: (s - gh) / 2 + s * 0.005, width: gw, height: gh)

        NSGraphicsContext.saveGraphicsState()
        let glyphShadow = NSShadow()
        glyphShadow.shadowOffset = NSSize(width: 0, height: -s * 0.012)
        glyphShadow.shadowBlurRadius = s * 0.03
        glyphShadow.shadowColor = NSColor.black.withAlphaComponent(0.28)
        glyphShadow.set()
        glyph.draw(in: glyphRect)
        NSGraphicsContext.restoreGraphicsState()
    }

    // Play triangle placed in the middle of the link
    let triSize = s * 0.15
    let cx = s * 0.508
    let cy = s * 0.485
    let tri = NSBezierPath()
    tri.move(to: NSPoint(x: cx - triSize * 0.36, y: cy + triSize * 0.5))
    tri.line(to: NSPoint(x: cx - triSize * 0.36, y: cy - triSize * 0.5))
    tri.line(to: NSPoint(x: cx + triSize * 0.55, y: cy))
    tri.close()
    tri.lineJoinStyle = .round
    tri.lineWidth = triSize * 0.16
    NSColor(srgbRed: 0.45, green: 0.20, blue: 0.86, alpha: 1).setFill()
    NSColor(srgbRed: 0.45, green: 0.20, blue: 0.86, alpha: 1).setStroke()
    tri.fill()
    tri.stroke()

    NSGraphicsContext.restoreGraphicsState()
    return rep
}

let variants: [(Int, String)] = [
    (16, "icon_16x16.png"),
    (32, "icon_16x16@2x.png"),
    (32, "icon_32x32.png"),
    (64, "icon_32x32@2x.png"),
    (128, "icon_128x128.png"),
    (256, "icon_128x128@2x.png"),
    (256, "icon_256x256.png"),
    (512, "icon_256x256@2x.png"),
    (512, "icon_512x512.png"),
    (1024, "icon_512x512@2x.png")
]

for (pixels, name) in variants {
    let rep = renderIcon(pixelSize: pixels)
    if let png = rep.representation(using: .png, properties: [:]) {
        try png.write(to: iconsetURL.appendingPathComponent(name))
    }
}

let task = Process()
task.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
task.arguments = ["-c", "icns", iconsetURL.path, "-o", icnsURL.path]
try task.run()
task.waitUntilExit()
print("AppIcon.icns written: \(task.terminationStatus == 0)")
