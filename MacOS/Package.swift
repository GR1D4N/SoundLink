// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "SoundLink",
    platforms: [
        .macOS(.v15)
    ],
    products: [
        .executable(name: "SoundLink", targets: ["SoundLink"])
    ],
    targets: [
        .executableTarget(
            name: "SoundLink",
            path: "Sources/SoundLink"
        ),
        .testTarget(
            name: "SoundLinkTests",
            dependencies: ["SoundLink"],
            path: "Tests/SoundLinkTests"
        )
    ],
    swiftLanguageModes: [.v5]
)
