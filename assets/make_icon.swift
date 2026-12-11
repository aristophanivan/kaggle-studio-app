import AppKit
import CoreGraphics

let outputIcnsPath = CommandLine.arguments[1]
let fm = FileManager.default
try? fm.removeItem(atPath: outputIcnsPath)

func renderIcon(size: Int) -> Data {
    let s = CGFloat(size)
    let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil,
        pixelsWide: size,
        pixelsHigh: size,
        bitsPerSample: 8,
        samplesPerPixel: 4,
        hasAlpha: true,
        isPlanar: false,
        colorSpaceName: .deviceRGB,
        bytesPerRow: 0,
        bitsPerPixel: 0
    )!
    rep.size = NSSize(width: s, height: s)

    NSGraphicsContext.saveGraphicsState()
    let ctx = NSGraphicsContext(bitmapImageRep: rep)!
    NSGraphicsContext.current = ctx
    let cg = ctx.cgContext

    // macOS squircle margin
    let inset = s * 0.08
    let rect = CGRect(x: inset, y: inset, width: s - inset * 2, height: s - inset * 2)
    let radius = rect.width * 0.225
    let bgPath = CGPath(roundedRect: rect, cornerWidth: radius, cornerHeight: radius, transform: nil)

    // Subtle drop shadow
    cg.saveGState()
    cg.setShadow(offset: CGSize(width: 0, height: -s * 0.02), blur: s * 0.04, color: NSColor.black.withAlphaComponent(0.55).cgColor)
    cg.addPath(bgPath)
    cg.setFillColor(NSColor(red: 0.05, green: 0.06, blue: 0.09, alpha: 1.0).cgColor)
    cg.fillPath()
    cg.restoreGState()

    // Background gradient
    cg.saveGState()
    cg.addPath(bgPath)
    cg.clip()
    let bgColors = [
        NSColor(red: 0.09, green: 0.11, blue: 0.17, alpha: 1.0).cgColor,
        NSColor(red: 0.04, green: 0.05, blue: 0.08, alpha: 1.0).cgColor,
    ] as CFArray
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    let bgGrad = CGGradient(colorsSpace: colorSpace, colors: bgColors, locations: [0.0, 1.0])!
    cg.drawLinearGradient(
        bgGrad,
        start: CGPoint(x: rect.minX, y: rect.maxY),
        end: CGPoint(x: rect.maxX, y: rect.minY),
        options: []
    )

    // Subtle cyan/emerald ambient glow
    let glowCenter = CGPoint(x: rect.midX + rect.width * 0.12, y: rect.midY + rect.height * 0.14)
    let glowColors = [
        NSColor(red: 0.20, green: 0.78, blue: 0.96, alpha: 0.22).cgColor,
        NSColor(red: 0.20, green: 0.84, blue: 0.54, alpha: 0.08).cgColor,
        NSColor.clear.cgColor,
    ] as CFArray
    let glowGrad = CGGradient(colorsSpace: colorSpace, colors: glowColors, locations: [0.0, 0.45, 1.0])!
    cg.drawRadialGradient(
        glowGrad,
        startCenter: glowCenter,
        startRadius: 0,
        endCenter: glowCenter,
        endRadius: rect.width * 0.65,
        options: []
    )

    // Inner glass border
    cg.addPath(bgPath)
    cg.setStrokeColor(NSColor.white.withAlphaComponent(0.14).cgColor)
    cg.setLineWidth(max(1.0, s * 0.012))
    cg.strokePath()

    // Geometric "K" mark (sharp modern strokes)
    let kLeft = rect.minX + rect.width * 0.29
    let kBottom = rect.minY + rect.height * 0.26
    let kTop = rect.maxY - rect.height * 0.26
    let kMidY = rect.midY
    let kMidX = kLeft + rect.width * 0.13
    let kRight = rect.maxX - rect.width * 0.25
    let strokeW = max(1.8, rect.width * 0.105)

    let kPath = CGMutablePath()
    // Vertical stem
    kPath.move(to: CGPoint(x: kLeft, y: kTop))
    kPath.addLine(to: CGPoint(x: kLeft, y: kBottom))
    // Upper arm
    kPath.move(to: CGPoint(x: kRight, y: kTop))
    kPath.addLine(to: CGPoint(x: kLeft + strokeW * 0.25, y: kMidY - rect.height * 0.02))
    // Lower leg
    kPath.move(to: CGPoint(x: kMidX, y: kMidY + rect.height * 0.02))
    kPath.addLine(to: CGPoint(x: kRight, y: kBottom))

    let strokedK = kPath.copy(strokingWithWidth: strokeW, lineCap: .round, lineJoin: .round, miterLimit: 2)
    cg.saveGState()
    cg.setShadow(offset: CGSize(width: 0, height: 0), blur: s * 0.04, color: NSColor(red: 0.22, green: 0.80, blue: 0.92, alpha: 0.45).cgColor)
    cg.addPath(strokedK)
    cg.clip()
    let markColors = [
        NSColor(red: 0.42, green: 0.86, blue: 0.98, alpha: 1.0).cgColor,
        NSColor(red: 0.24, green: 0.86, blue: 0.56, alpha: 1.0).cgColor,
    ] as CFArray
    let markGrad = CGGradient(colorsSpace: colorSpace, colors: markColors, locations: [0.0, 1.0])!
    cg.drawLinearGradient(
        markGrad,
        start: CGPoint(x: kLeft, y: kTop),
        end: CGPoint(x: kRight, y: kBottom),
        options: []
    )
    cg.restoreGState()

    // Small status pulse dot in top-right corner of mark
    let dotR = rect.width * 0.052
    let dotCenter = CGPoint(x: rect.maxX - rect.width * 0.20, y: rect.maxY - rect.height * 0.20)
    let dotRect = CGRect(x: dotCenter.x - dotR, y: dotCenter.y - dotR, width: dotR * 2, height: dotR * 2)
    cg.setShadow(offset: .zero, blur: s * 0.03, color: NSColor(red: 0.24, green: 0.88, blue: 0.54, alpha: 0.8).cgColor)
    cg.setFillColor(NSColor(red: 0.26, green: 0.90, blue: 0.56, alpha: 1.0).cgColor)
    cg.fillEllipse(in: dotRect)

    cg.restoreGState()
    NSGraphicsContext.restoreGraphicsState()

    return rep.representation(using: .png, properties: [:])!
}

// Standard modern PNG-based Apple ICNS chunks
let chunks: [(String, Int)] = [
    ("icp4", 16),
    ("icp5", 32),
    ("ic11", 32),
    ("ic12", 64),
    ("ic07", 128),
    ("ic13", 256),
    ("ic08", 256),
    ("ic14", 512),
    ("ic09", 512),
    ("ic10", 1024),
]

var body = Data()
for (ostype, px) in chunks {
    let png = renderIcon(size: px)
    let typeBytes = ostype.data(using: .ascii)!
    var len = UInt32(8 + png.count).bigEndian
    body.append(typeBytes)
    withUnsafeBytes(of: &len) { body.append(contentsOf: $0) }
    body.append(png)
}

var icns = Data("icns".utf8)
var totalLen = UInt32(8 + body.count).bigEndian
withUnsafeBytes(of: &totalLen) { icns.append(contentsOf: $0) }
icns.append(body)

try! icns.write(to: URL(fileURLWithPath: outputIcnsPath))
print("Generated \(outputIcnsPath) (\(icns.count) bytes)")
