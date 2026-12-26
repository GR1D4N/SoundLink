// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "lutnya",
    platforms: [
        .macOS(.v15)
    ],
    products: [
        .executable(name: "lutnya", targets: ["lutnya"])
    ],
    targets: [
        .executableTarget(
            name: "lutnya",
            path: "Sources/lutnya"
        )
    ],
    swiftLanguageModes: [.v5]
)
