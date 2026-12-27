// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "LinkPlay",
    platforms: [
        .macOS(.v15)
    ],
    products: [
        .executable(name: "LinkPlay", targets: ["LinkPlay"])
    ],
    targets: [
        .executableTarget(
            name: "LinkPlay",
            path: "Sources/LinkPlay"
        )
    ],
    swiftLanguageModes: [.v5]
)
