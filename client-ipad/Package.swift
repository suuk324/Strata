// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "LumaDeskProtocolTests",
    platforms: [
        .macOS(.v13),
        .iOS(.v16)
    ],
    products: [
        .library(name: "LumaDeskProtocol", targets: ["LumaDeskProtocol"])
    ],
    targets: [
        .target(
            name: "LumaDeskProtocol",
            path: "Sources/Protocol"
        ),
        .testTarget(
            name: "GoldenVectorTests",
            dependencies: ["LumaDeskProtocol"],
            path: "Tests"
        )
    ]
)
