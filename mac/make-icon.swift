// Draws Mimetic's app icon (a silver liquid-metal drop on a dark squircle) into an .iconset folder.
// Usage: swift make-icon.swift out.iconset
import AppKit

let out = URL(fileURLWithPath: CommandLine.arguments[1])
try? FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)

func c(_ hex: UInt32, _ a: CGFloat = 1) -> CGColor {
    CGColor(srgbRed: CGFloat((hex >> 16) & 0xff) / 255, green: CGFloat((hex >> 8) & 0xff) / 255, blue: CGFloat(hex & 0xff) / 255, alpha: a)
}

func draw(_ px: Int) -> Data? {
    let s = CGFloat(px)
    guard let ctx = CGContext(data: nil, width: px, height: px, bitsPerComponent: 8, bytesPerRow: 0,
                              space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
    let space = CGColorSpace(name: CGColorSpace.sRGB)!
    // background squircle, inset like Apple's grid (about 10%)
    let bg = CGRect(x: s * 0.1, y: s * 0.1, width: s * 0.8, height: s * 0.8)
    let path = CGPath(roundedRect: bg, cornerWidth: s * 0.18, cornerHeight: s * 0.18, transform: nil)
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: -s * 0.01), blur: s * 0.03, color: c(0x000000, 0.45))
    ctx.addPath(path)
    ctx.setFillColor(c(0x14171b))
    ctx.fillPath()
    ctx.restoreGState()
    ctx.saveGState()
    ctx.addPath(path)
    ctx.clip()
    let bgGrad = CGGradient(colorsSpace: space, colors: [c(0x23282e), c(0x0d0f12)] as CFArray, locations: [0, 1])!
    ctx.drawLinearGradient(bgGrad, start: CGPoint(x: 0, y: bg.maxY), end: CGPoint(x: 0, y: bg.minY), options: [])
    ctx.restoreGState()
    // the drop
    let r = CGRect(x: s * 0.27, y: s * 0.27, width: s * 0.46, height: s * 0.46)
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: -s * 0.02), blur: s * 0.04, color: c(0x000000, 0.7))
    ctx.setFillColor(c(0x6b737c))
    ctx.fillEllipse(in: r)
    ctx.restoreGState()
    ctx.saveGState()
    ctx.addEllipse(in: r)
    ctx.clip()
    let g = CGGradient(colorsSpace: space, colors: [c(0xffffff), c(0xffffff), c(0xc9ced4), c(0x6b737c), c(0x2a2e33)] as CFArray,
                       locations: [0, 0.08, 0.24, 0.64, 1])!
    ctx.drawRadialGradient(g, startCenter: CGPoint(x: r.minX + r.width * 0.34, y: r.minY + r.height * 0.72), startRadius: 0,
                           endCenter: CGPoint(x: r.midX, y: r.midY), endRadius: r.width * 0.62, options: [.drawsAfterEndLocation])
    let rim = CGGradient(colorsSpace: space, colors: [c(0xffffff, 0), c(0xffffff, 0.25)] as CFArray, locations: [0.6, 1])!
    ctx.drawRadialGradient(rim, startCenter: CGPoint(x: r.midX, y: r.midY + r.height * 0.1), startRadius: 0,
                           endCenter: CGPoint(x: r.midX, y: r.midY + r.height * 0.1), endRadius: r.width * 0.56, options: [])
    ctx.restoreGState()
    guard let img = ctx.makeImage() else { return nil }
    return NSBitmapImageRep(cgImage: img).representation(using: .png, properties: [:])
}

for (name, px) in [("16x16", 16), ("16x16@2x", 32), ("32x32", 32), ("32x32@2x", 64), ("128x128", 128), ("128x128@2x", 256),
                   ("256x256", 256), ("256x256@2x", 512), ("512x512", 512), ("512x512@2x", 1024)] {
    try draw(px)?.write(to: out.appendingPathComponent("icon_\(name).png"))
}
