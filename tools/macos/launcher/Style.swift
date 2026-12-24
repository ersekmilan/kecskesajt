import SwiftUI

let mint = Color(red: 0.38, green: 0.95, blue: 0.77)
let ink = Color(red: 0.046, green: 0.057, blue: 0.083)
let slate = Color(red: 0.085, green: 0.102, blue: 0.14)

struct Panel<Content: View>: View {
    @ViewBuilder var content: () -> Content
    var body: some View {
        VStack(alignment: .leading, spacing: 14, content: content)
            .padding(20).frame(maxWidth: .infinity, alignment: .leading)
            .background(slate, in: RoundedRectangle(cornerRadius: 16))
            .overlay(RoundedRectangle(cornerRadius: 16).stroke(.white.opacity(0.065)))
    }
}

struct Primary: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label.font(.headline).foregroundStyle(ink)
            .padding(.horizontal, 22).frame(height: 42)
            .background(mint.opacity(configuration.isPressed ? 0.7 : 1), in: Capsule())
    }
}

// A layered mountain panorama drawn at the window's current size.
struct Skyline: View {
    var body: some View {
        Canvas { ctx, size in
            let w = size.width, h = size.height
            let sun = CGPoint(x: w * 0.78, y: h * 0.46)
            ctx.fill(Path(CGRect(origin: .zero, size: size)), with: .radialGradient(
                Gradient(colors: [mint, .teal, .indigo, slate]), center: sun, startRadius: 8, endRadius: w * 0.56))
            ctx.fill(Path(ellipseIn: CGRect(x: sun.x - 48, y: sun.y - 48, width: 96, height: 96)), with: .color(.white.opacity(0.88)))
            for layer in 0..<4 {
                var path = Path()
                path.move(to: CGPoint(x: 0, y: h))
                for i in 0...100 {
                    let x = Double(i) / 100
                    let phase = x * 17 + Double(layer) * 2
                    let wave = sin(phase) * 0.12 + cos(phase * 2.6) * 0.045 + sin(phase * 8) * 0.014
                    let y = 0.49 + Double(layer) * 0.13 + wave
                    path.addLine(to: CGPoint(x: x * w, y: h * y))
                }
                path.addLine(to: CGPoint(x: w, y: h))
                ctx.fill(path, with: .color(ink.opacity(0.3 + Double(layer) * 0.17)))
            }
        }.overlay(LinearGradient(colors: [slate, slate.opacity(0.88), .clear], startPoint: .leading, endPoint: .trailing))
    }
}
