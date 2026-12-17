import AppKit
let a = CommandLine.arguments
let img = NSImage(contentsOfFile: a[1])!
let n = 1024
let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: n, pixelsHigh: n, bitsPerSample: 8, samplesPerPixel: 4,
                           hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
// Плашка в SVG 912 от 56 — вписываем в сетку macOS: 824 от 100.
let k = 824.0 / 912.0
let o = 100.0 - 56.0 * k
img.draw(in: NSRect(x: o, y: o, width: 1024 * k, height: 1024 * k))
NSGraphicsContext.restoreGraphicsState()
try! rep.representation(using: .png, properties: [:])!.write(to: URL(fileURLWithPath: a[2]))
