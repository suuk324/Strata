import CoreGraphics
import Foundation

/// Pure-Swift, deterministic touch/pointer/zoom/scroll/stylus math module (Strata v3.0).
/// Lives in `Sources/Protocol` so `swift test` verifies all 120Hz touch/pinch/scroll invariants on CI.

/// Shared non-linear pointer acceleration (MacBook / UU Remote ergonomics) with sub-pixel remainder tracking.
struct PointerAccelerator {
    private var remX: CGFloat = 0
    private var remY: CGFloat = 0

    mutating func reset() {
        remX = 0
        remY = 0
    }

    mutating func step(dx: CGFloat, dy: CGFloat, dt: CFTimeInterval, sensitivity: CGFloat) -> (Int16, Int16) {
        let safeDt = max(dt, 1.0 / 240.0)
        let speed = hypot(dx, dy) / CGFloat(safeDt) // pt/s
        let accel: CGFloat
        if speed < 120 {
            accel = 0.78
        } else if speed < 600 {
            let t = (speed - 120) / 480.0
            accel = 0.78 + t * 0.72 // smooth 0.78 -> 1.50
        } else {
            let t = min(1.0, (speed - 600) / 900.0)
            accel = 1.50 + t * 1.15 // flick across 2K/4K screen up to 2.65
        }
        let fx = dx * sensitivity * accel + remX
        let fy = dy * sensitivity * accel + remY
        let ix = Int(fx.rounded(.towardZero))
        let iy = Int(fy.rounded(.towardZero))
        remX = fx - CGFloat(ix)
        remY = fy - CGFloat(iy)
        return (Int16(clamping: ix), Int16(clamping: iy))
    }

    /// Linear high-precision relative mouse accumulator for FPS camera look (zero curve distortion).
    mutating func stepLinear(dx: CGFloat, dy: CGFloat, sensitivity: CGFloat) -> (Int16, Int16) {
        let fx = dx * sensitivity + remX
        let fy = dy * sensitivity + remY
        let ix = Int(fx.rounded(.towardZero))
        let iy = Int(fy.rounded(.towardZero))
        remX = fx - CGFloat(ix)
        remY = fy - CGFloat(iy)
        return (Int16(clamping: ix), Int16(clamping: iy))
    }
}

/// Sub-pixel fractional wheel accumulator so slow 120Hz ProMotion two-finger scrolling never drops deltas.
struct SubpixelScrollAccumulator {
    private var remX: CGFloat = 0
    private var remY: CGFloat = 0

    mutating func reset() {
        remX = 0
        remY = 0
    }

    /// Converts incremental touch travel `(dx, dy)` into Windows wheel ticks (120 = 1 notch; emits smooth 15-tick steps).
    mutating func step(
        dx: CGFloat,
        dy: CGFloat,
        naturalScrolling: Bool,
        gain: CGFloat = 3.2
    ) -> (Int16, Int16) {
        let sign: CGFloat = naturalScrolling ? 1.0 : -1.0
        remX += dx * gain * (-sign)
        remY += dy * gain * sign

        var emitX: Int = 0
        var emitY: Int = 0
        let stepThreshold: CGFloat = 12.0

        if abs(remX) >= stepThreshold {
            emitX = Int(remX.rounded(.towardZero))
            remX -= CGFloat(emitX)
        }
        if abs(remY) >= stepThreshold {
            emitY = Int(remY.rounded(.towardZero))
            remY -= CGFloat(emitY)
        }
        return (Int16(clamping: emitX), Int16(clamping: emitY))
    }
}

/// Deterministic 120Hz-safe anchored pinch-zoom & pan solver.
/// Uses total cumulative `pinchScale` against `anchorScale` (NEVER resets recognizer.scale = 1.0 per frame),
/// completely eliminating the 120Hz zoom-stuck-at-1.0x bug.
struct VirtualMouseGeometry {
    let canvas: CGSize
    let tipOffset: CGPoint

    func tip(for center: CGPoint) -> CGPoint {
        CGPoint(
            x: max(0, min(canvas.width, center.x + tipOffset.x)),
            y: max(0, min(canvas.height, center.y + tipOffset.y))
        )
    }

    func center(forTip tip: CGPoint) -> CGPoint {
        CGPoint(x: tip.x - tipOffset.x, y: tip.y - tipOffset.y)
    }

    func clampedCenter(_ center: CGPoint) -> CGPoint {
        self.center(forTip: tip(for: center))
    }
}

struct PinchZoomAnchor {
    let startZoom: Float
    let startPan: SIMD2<Float>
    let startCentroidNorm: CGPoint // [0, 1] in view bounds
    var startKeyboardShift: Float = 0

    /// Computes new `(zoom, panOffset)` keeping the desktop pixel under `startCentroidNorm` pinned to `currentCentroidNorm`.
    func evaluate(
        cumulativeScale: CGFloat,
        currentCentroidNorm: CGPoint,
        baseScale: SIMD2<Float>,
        keyboardShift: Float = 0,
        minZoom: Float = 1.0,
        maxZoom: Float = 5.0
    ) -> (zoom: Float, pan: SIMD2<Float>) {
        let rawZoom = startZoom * Float(max(cumulativeScale, 0.05))
        let nextZoom = max(minZoom, min(maxZoom, rawZoom))
        if nextZoom <= 1.001 {
            return (1.0, .zero)
        }

        // Convert normalized view coords [0..1] to Metal NDC [-1..1] (Y inverted)
        let startNdc = SIMD2<Float>(
            Float(startCentroidNorm.x * 2.0 - 1.0),
            Float(1.0 - startCentroidNorm.y * 2.0)
        )
        let curNdc = SIMD2<Float>(
            Float(currentCentroidNorm.x * 2.0 - 1.0),
            Float(1.0 - currentCentroidNorm.y * 2.0)
        )

        let ratio = nextZoom / max(startZoom, 0.01)
        let startOffset = startPan + SIMD2<Float>(0, startKeyboardShift)
        let nextPan = curNdc - (startNdc - startOffset) * ratio - SIMD2<Float>(0, keyboardShift)
        return (nextZoom, Self.clampPan(nextPan, zoom: nextZoom, baseScale: baseScale))
    }

    static func clampPan(_ pan: SIMD2<Float>, zoom: Float, baseScale: SIMD2<Float>) -> SIMD2<Float> {
        let maxX = max(0, baseScale.x * zoom - 1.0)
        let maxY = max(0, baseScale.y * zoom - 1.0)
        return SIMD2<Float>(
            max(-maxX, min(maxX, pan.x)),
            max(-maxY, min(maxY, pan.y))
        )
    }
}

enum TwoFingerIntent: Equatable {
    case undecided
    case pinchZoomPan
    case scroll
}

/// Arbitrates two-finger motion cleanly between pinch-zoom and parallel two-finger scroll.
struct TwoFingerGestureArbiter {
    private let startA: CGPoint
    private let startB: CGPoint
    private let startDist: CGFloat

    init(pointA: CGPoint, pointB: CGPoint) {
        self.startA = pointA
        self.startB = pointB
        self.startDist = hypot(pointA.x - pointB.x, pointA.y - pointB.y)
    }

    func classify(currentA: CGPoint, currentB: CGPoint) -> TwoFingerIntent {
        let curDist = hypot(currentA.x - currentB.x, currentA.y - currentB.y)
        let distDelta = abs(curDist - startDist)

        let vA = CGPoint(x: currentA.x - startA.x, y: currentA.y - startA.y)
        let vB = CGPoint(x: currentB.x - startB.x, y: currentB.y - startB.y)
        let magA = hypot(vA.x, vA.y)
        let magB = hypot(vB.x, vB.y)

        // Clear pinch spread / squeeze wins immediately
        if distDelta >= 14.0 {
            return .pinchZoomPan
        }

        // Parallel translation of both fingers -> scroll (dot product cos(theta) > 0.55)
        let avgTravel = (magA + magB) * 0.5
        if avgTravel >= 9.0 {
            let dot = vA.x * vB.x + vA.y * vB.y
            let denom = max(magA * magB, 0.001)
            let cosTheta = dot / denom
            if cosTheta > 0.55 && distDelta < 10.0 {
                return .scroll
            }
            if distDelta >= 10.0 {
                return .pinchZoomPan
            }
            return .scroll
        }
        return .undecided
    }
}

/// Maps iOS view-space coordinates into Windows normalized `[0, 65535]` coordinates with double-tap jitter lock.
struct DesktopCoordinateMapper {
    private var lastTapPoint: CGPoint?
    private var lastTapNorm: (UInt16, UInt16)?
    private var lastTapTime: CFTimeInterval = 0

    static func mapViewPoint(
        _ point: CGPoint,
        in viewSize: CGSize,
        renderedRectNormalized: CGRect
    ) -> (UInt16, UInt16) {
        guard viewSize.width > 0, viewSize.height > 0,
              renderedRectNormalized.width > 0, renderedRectNormalized.height > 0 else {
            return (32768, 32768)
        }
        let vx = point.x / viewSize.width
        let vy = point.y / viewSize.height
        let u = (vx - renderedRectNormalized.minX) / renderedRectNormalized.width
        let v = (vy - renderedRectNormalized.minY) / renderedRectNormalized.height
        let clampedU = max(0.0, min(1.0, u))
        let clampedV = max(0.0, min(1.0, v))
        return (
            UInt16((clampedU * 65535.0).rounded()),
            UInt16((clampedV * 65535.0).rounded())
        )
    }

    /// Stabilizes rapid double-taps within 220ms and 18pt so Windows folders/icons open reliably on touchscreens.
    mutating func mapTapWithDoubleTapLock(
        _ point: CGPoint,
        now: CFTimeInterval,
        in viewSize: CGSize,
        renderedRectNormalized: CGRect
    ) -> (UInt16, UInt16) {
        if let prevPt = lastTapPoint,
           let prevNorm = lastTapNorm,
           now - lastTapTime <= 0.24,
           hypot(point.x - prevPt.x, point.y - prevPt.y) <= 18.0 {
            lastTapTime = now
            return prevNorm
        }
        let mapped = Self.mapViewPoint(point, in: viewSize, renderedRectNormalized: renderedRectNormalized)
        lastTapPoint = point
        lastTapNorm = mapped
        lastTapTime = now
        return mapped
    }
}

/// Converts Apple Pencil force, altitude & azimuth into Win32 `POINTER_PEN_INFO` pressure (`0..=1024`) & tilt (`-90..=90`).
enum ApplePencilMath {
    static func mapPressure(force: CGFloat, maxForce: CGFloat) -> UInt16 {
        guard maxForce > 0 else { return 512 }
        let norm = max(0.0, min(1.0, force / maxForce))
        return UInt16((norm * 1024.0).rounded())
    }

    static func mapTiltDegrees(altitudeRad: CGFloat, azimuthUnitVector: CGVector) -> (Int8, Int8) {
        // altitude = pi/2 when perpendicular (0 deg tilt); 0 when flat (90 deg tilt)
        let tiltMagDeg = max(0.0, min(90.0, (CGFloat.pi * 0.5 - altitudeRad) * 180.0 / .pi))
        let tx = Int((azimuthUnitVector.dx * tiltMagDeg).rounded())
        let ty = Int((azimuthUnitVector.dy * tiltMagDeg).rounded())
        return (
            Int8(max(-90, min(90, tx))),
            Int8(max(-90, min(90, ty)))
        )
    }
}
