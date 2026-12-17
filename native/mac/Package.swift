// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "DroidHub",
    platforms: [
        .macOS(.v13)
    ],
    products: [
        .executable(name: "DroidHub", targets: ["DroidHub"])
    ],
    targets: [
        .executableTarget(
            name: "DroidHub",
            path: "Sources/DroidHub"
        )
    ]
)
