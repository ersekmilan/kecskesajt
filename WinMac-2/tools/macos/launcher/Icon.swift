import AppKit

for size in [16, 32, 128, 256, 512] {
    for scale in 1...2 {
        let pixels = size * scale
        let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels,
            bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
            colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        let ratio = CGFloat(pixels) / 100
        NSGraphicsContext.current!.cgContext.scaleBy(x: ratio, y: ratio)
        let tile = NSBezierPath(roundedRect: NSRect(x: 6, y: 6, width: 88, height: 88), xRadius: 21, yRadius: 21)
        NSGradient(starting: .init(srgbRed: 0.04, green: 0.06, blue: 0.13, alpha: 1),
                   ending: .init(srgbRed: 0.21, green: 0.25, blue: 0.53, alpha: 1))!.draw(in: tile, angle: 75)
        NSColor.white.setFill()
        NSBezierPath(ovalIn: NSRect(x: 57, y: 59, width: 15, height: 15)).fill()
        NSColor(srgbRed: 0.38, green: 0.95, blue: 0.77, alpha: 1).setFill()
        let peak = NSBezierPath()
        peak.move(to: NSPoint(x: 15, y: 28))
        for (x, y) in [(40, 69), (55, 45), (64, 57), (85, 28), (65, 28), (64, 37), (55, 25), (40, 48), (29, 28)] {
            peak.line(to: NSPoint(x: x, y: y))
        }
        peak.fill()
        NSGraphicsContext.restoreGraphicsState()
        let name = "icon_\(size)x\(size)" + (scale == 2 ? "@2x" : "") + ".png"
        try rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: CommandLine.arguments[1]).appendingPathComponent(name))
    }
}
