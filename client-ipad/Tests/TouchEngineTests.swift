import CoreGraphics
import XCTest
@testable import LumaDeskProtocol

final class TouchEngineTests: XCTestCase {
    func testVirtualMouseTipReachesEveryPhysicalCorner() {
        let canvas = CGSize(width: 844, height: 390)
        let geometry = VirtualMouseGeometry(canvas: canvas, tipOffset: CGPoint(x: -7, y: -67))
        let corners = [CGPoint.zero, CGPoint(x: canvas.width, y: 0),
                       CGPoint(x: 0, y: canvas.height), CGPoint(x: canvas.width, y: canvas.height)]
        for corner in corners {
            let center = geometry.center(forTip: corner)
            XCTAssertEqual(geometry.tip(for: center), corner)
            XCTAssertEqual(geometry.clampedCenter(center), center)
        }
        XCTAssertEqual(geometry.clampedCenter(CGPoint(x: 2000, y: 2000)),
                       CGPoint(x: canvas.width + 7, y: canvas.height + 67))
    }

    func testPinchAnchorCompensatesForKeyboardShift() {
        let anchor = PinchZoomAnchor(startZoom: 2, startPan: .zero,
                                     startCentroidNorm: CGPoint(x: 0.5, y: 0.5), startKeyboardShift: 0.25)
        let result = anchor.evaluate(cumulativeScale: 1, currentCentroidNorm: CGPoint(x: 0.5, y: 0.5),
                                     baseScale: SIMD2<Float>(1, 1), keyboardShift: 0.5)
        XCTAssertEqual(result.pan.y, -0.25, accuracy: 0.001)
    }

    func test120HzCumulativePinchZoomDoesNotDeadlockAt1x() {
        let anchor = PinchZoomAnchor(
            startZoom: 1.0,
            startPan: .zero,
            startCentroidNorm: CGPoint(x: 0.5, y: 0.5)
        )
        let baseScale = SIMD2<Float>(1.0, 1.0)

        // Simulate 120Hz incremental tiny steps building up cumulative scale from 1.0 -> 2.4
        var latestZoom: Float = 1.0
        for step in 1...140 {
            let cumulative = 1.0 + CGFloat(step) * 0.01
            let res = anchor.evaluate(
                cumulativeScale: cumulative,
                currentCentroidNorm: CGPoint(x: 0.5, y: 0.5),
                baseScale: baseScale
            )
            latestZoom = res.zoom
        }
        XCTAssertGreaterThan(latestZoom, 2.35)
        XCTAssertLessThanOrEqual(latestZoom, 5.0)
    }

    func testSubpixelScrollAccumulatorPreservesSlow120HzDrags() {
        var accum = SubpixelScrollAccumulator()
        var totalY: Int = 0
        // 30 frames of tiny 0.5pt motion at 120Hz should accumulate cleanly instead of truncating to 0
        for _ in 0..<30 {
            let (_, wy) = accum.step(dx: 0, dy: 0.5, naturalScrolling: true, gain: 3.2)
            totalY += Int(wy)
        }
        XCTAssertGreaterThanOrEqual(totalY, 36)
    }

    func testTwoFingerArbiterSeparatesPinchFromParallelScroll() {
        let arbiter = TwoFingerGestureArbiter(
            pointA: CGPoint(x: 100, y: 200),
            pointB: CGPoint(x: 200, y: 200)
        )
        // Parallel downward drag -> scroll
        XCTAssertEqual(
            arbiter.classify(currentA: CGPoint(x: 100, y: 218), currentB: CGPoint(x: 200, y: 218)),
            .scroll
        )
        // Outward spread -> pinchZoomPan
        XCTAssertEqual(
            arbiter.classify(currentA: CGPoint(x: 82, y: 200), currentB: CGPoint(x: 218, y: 200)),
            .pinchZoomPan
        )
    }

    func testDoubleTapJitterLockStabilizesDesktopCoords() {
        var mapper = DesktopCoordinateMapper()
        let viewSize = CGSize(width: 1000, height: 500)
        let rect = CGRect(x: 0, y: 0, width: 1, height: 1)

        let first = mapper.mapTapWithDoubleTapLock(CGPoint(x: 500, y: 250), now: 10.0, in: viewSize, renderedRectNormalized: rect)
        let second = mapper.mapTapWithDoubleTapLock(CGPoint(x: 508, y: 255), now: 10.12, in: viewSize, renderedRectNormalized: rect)
        XCTAssertEqual(first.0, second.0)
        XCTAssertEqual(first.1, second.1)

        // Farther tap after timeout unlocks normally
        let third = mapper.mapTapWithDoubleTapLock(CGPoint(x: 800, y: 250), now: 10.50, in: viewSize, renderedRectNormalized: rect)
        XCTAssertNotEqual(first.0, third.0)
    }

    func testApplePencilPressureAndTiltClamping() {
        XCTAssertEqual(ApplePencilMath.mapPressure(force: 0, maxForce: 4.16), 0)
        XCTAssertEqual(ApplePencilMath.mapPressure(force: 2.08, maxForce: 4.16), 512)
        XCTAssertEqual(ApplePencilMath.mapPressure(force: 9.0, maxForce: 4.16), 1024)

        let perpendicular = ApplePencilMath.mapTiltDegrees(altitudeRad: .pi / 2, azimuthUnitVector: CGVector(dx: 1, dy: 0))
        XCTAssertEqual(perpendicular.0, 0)
        XCTAssertEqual(perpendicular.1, 0)

        let tilted = ApplePencilMath.mapTiltDegrees(altitudeRad: .pi / 4, azimuthUnitVector: CGVector(dx: 1, dy: 0))
        XCTAssertEqual(tilted.0, 45)
        XCTAssertEqual(tilted.1, 0)
    }
}
