// Build the local app icon at native resolutions without an asset catalog.
import AppKit

let folder = URL(fileURLWithPath: CommandLine.arguments[1])
for points in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let size = points * scale
        guard let image = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size,
                bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0),
              let graphics = NSGraphicsContext(bitmapImageRep: image) else { exit(1) }
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = graphics
        let factor = CGFloat(size) / 128
        graphics.cgContext.scaleBy(x: factor, y: factor)
        let tile = NSBezierPath(roundedRect: NSRect(x: 10, y: 10, width: 108, height: 108),
                                xRadius: 25, yRadius: 25)
        NSGradient(starting: NSColor(srgbRed: 0.10, green: 0.29, blue: 0.35, alpha: 1),
                   ending: NSColor(srgbRed: 0.05, green: 0.08, blue: 0.14, alpha: 1))?.draw(in: tile, angle: -90)
        let wave = NSBezierPath()
        wave.move(to: NSPoint(x: 29, y: 83))
        wave.line(to: NSPoint(x: 46, y: 42))
        wave.line(to: NSPoint(x: 64, y: 72))
        wave.line(to: NSPoint(x: 82, y: 42))
        wave.line(to: NSPoint(x: 99, y: 83))
        wave.lineCapStyle = .round
        wave.lineJoinStyle = .round
        wave.lineWidth = 11
        NSColor(srgbRed: 0.45, green: 0.92, blue: 0.75, alpha: 1).setStroke()
        wave.stroke()
        NSGraphicsContext.restoreGraphicsState()
        let suffix = scale == 2 ? "@2x" : ""
        let file = folder.appendingPathComponent("icon_\(points)x\(points)\(suffix).png")
        try image.representation(using: .png, properties: [:])?.write(to: file)
    }
}
