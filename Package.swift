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
        )
    ],
    swiftLanguageModes: [.v5]
)
