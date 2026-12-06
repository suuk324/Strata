import SwiftUI

/// Adaptive Apple iOS 26 Liquid Glass surface modifier with optical iOS 16–18 fallback.
/// Uses `#if compiler(>=6.2)` (not `#if swift(...)`) so CI on Xcode 16 (`macos-15-intel`)
/// compiles cleanly in Swift 5.9 mode while Xcode 26 automatically unlocks native `.glassEffect()`.
struct StrataGlassModifier<S: Shape>: ViewModifier {
    let shape: S
    let tint: Color
    let interactive: Bool
    let isDarkOverlay: Bool
    let shadowRadius: CGFloat

    init(
        shape: S,
        tint: Color = .clear,
        interactive: Bool = false,
        isDarkOverlay: Bool = true,
        shadowRadius: CGFloat = 14
    ) {
        self.shape = shape
        self.tint = tint
        self.interactive = interactive
        self.isDarkOverlay = isDarkOverlay
        self.shadowRadius = shadowRadius
    }

    func body(content: Content) -> some View {
        #if compiler(>=6.2)
        if #available(iOS 26.0, *) {
            if interactive {
                content.glassEffect(.regular.tint(tint).interactive(), in: shape)
            } else {
                content.glassEffect(.regular.tint(tint), in: shape)
            }
        } else {
            legacyOpticalGlass(content)
        }
        #else
        legacyOpticalGlass(content)
        #endif
    }

    @ViewBuilder
    private func legacyOpticalGlass(_ content: Content) -> some View {
        content
            .background(
                ZStack {
                    shape.fill(isDarkOverlay ? AnyShapeStyle(.ultraThinMaterial) : AnyShapeStyle(.regularMaterial))
                    shape.fill(
                        isDarkOverlay
                            ? Color(red: 0.09, green: 0.11, blue: 0.15).opacity(0.62)
                            : Color.white.opacity(0.68)
                    )
                    if tint != .clear {
                        shape.fill(tint)
                    }
                    // Subtle top specular sheen for Liquid Glass depth on iOS 16–18
                    shape.fill(
                        LinearGradient(
                            colors: [
                                Color.white.opacity(isDarkOverlay ? 0.16 : 0.36),
                                Color.white.opacity(0.02),
                                Color.clear,
                            ],
                            startPoint: .topLeading,
                            endPoint: .bottomTrailing
                        )
                    )
                }
            )
            .overlay(
                shape.strokeBorder(
                    LinearGradient(
                        colors: [
                            Color.white.opacity(isDarkOverlay ? 0.38 : 0.85),
                            Color.white.opacity(isDarkOverlay ? 0.14 : 0.35),
                            Color.white.opacity(isDarkOverlay ? 0.05 : 0.12),
                        ],
                        startPoint: .topLeading,
                        endPoint: .bottomTrailing
                    ),
                    lineWidth: 0.9
                )
            )
            .shadow(
                color: Color.black.opacity(isDarkOverlay ? 0.30 : 0.12),
                radius: shadowRadius,
                x: 0,
                y: shadowRadius * 0.42
            )
    }
}

extension View {
    /// Applies Strata's Liquid Glass treatment to a rounded rectangle surface.
    func strataLiquidGlass(
        cornerRadius: CGFloat = 18,
        tint: Color = .clear,
        interactive: Bool = false,
        dark: Bool = true,
        shadowRadius: CGFloat = 14
    ) -> some View {
        modifier(
            StrataGlassModifier(
                shape: RoundedRectangle(cornerRadius: cornerRadius, style: .continuous),
                tint: tint,
                interactive: interactive,
                isDarkOverlay: dark,
                shadowRadius: shadowRadius
            )
        )
    }

    /// Applies Strata's Liquid Glass treatment to a capsule surface (tab bars, pills, CTAs).
    func strataCapsuleGlass(
        tint: Color = .clear,
        interactive: Bool = false,
        dark: Bool = true,
        shadowRadius: CGFloat = 14
    ) -> some View {
        modifier(
            StrataGlassModifier(
                shape: Capsule(),
                tint: tint,
                interactive: interactive,
                isDarkOverlay: dark,
                shadowRadius: shadowRadius
            )
        )
    }

    /// Applies Strata's Liquid Glass treatment to a circular button (floating L/R mouse circles).
    func strataCircleGlass(
        tint: Color = .clear,
        interactive: Bool = true,
        dark: Bool = true,
        shadowRadius: CGFloat = 12
    ) -> some View {
        modifier(
            StrataGlassModifier(
                shape: Circle(),
                tint: tint,
                interactive: interactive,
                isDarkOverlay: dark,
                shadowRadius: shadowRadius
            )
        )
    }
}

/// iOS 16-compatible per-corner rounded rectangle (avoids iOS 17+ `UnevenRoundedRectangle`).
struct StrataCornerRoundedShape: Shape {
    var topLeading: CGFloat = 0
    var bottomLeading: CGFloat = 0
    var bottomTrailing: CGFloat = 0
    var topTrailing: CGFloat = 0

    func path(in rect: CGRect) -> Path {
        let w = rect.width
        let h = rect.height
        let tl = min(min(topLeading, h / 2), w / 2)
        let tr = min(min(topTrailing, h / 2), w / 2)
        let bl = min(min(bottomLeading, h / 2), w / 2)
        let br = min(min(bottomTrailing, h / 2), w / 2)

        var p = Path()
        p.move(to: CGPoint(x: rect.minX + tl, y: rect.minY))
        p.addLine(to: CGPoint(x: rect.maxX - tr, y: rect.minY))
        p.addArc(center: CGPoint(x: rect.maxX - tr, y: rect.minY + tr), radius: tr, startAngle: .degrees(-90), endAngle: .degrees(0), clockwise: false)
        p.addLine(to: CGPoint(x: rect.maxX, y: rect.maxY - br))
        p.addArc(center: CGPoint(x: rect.maxX - br, y: rect.maxY - br), radius: br, startAngle: .degrees(0), endAngle: .degrees(90), clockwise: false)
        p.addLine(to: CGPoint(x: rect.minX + bl, y: rect.maxY))
        p.addArc(center: CGPoint(x: rect.minX + bl, y: rect.maxY - bl), radius: bl, startAngle: .degrees(90), endAngle: .degrees(180), clockwise: false)
        p.addLine(to: CGPoint(x: rect.minX, y: rect.minY + tl))
        p.addArc(center: CGPoint(x: rect.minX + tl, y: rect.minY + tl), radius: tl, startAngle: .degrees(180), endAngle: .degrees(270), clockwise: false)
        p.closeSubpath()
        return p
    }
}
