// swift-tools-version:5.9
// The HIDCast Rust core (hidcast-ffi) as a local Swift package.
// Run scripts/build-ios-core.sh first: it generates HidcastFFI.xcframework
// and Sources/HIDCastCore/hidcast_ffi.swift.
import PackageDescription

let package = Package(
    name: "HIDCastCore",
    platforms: [.iOS(.v17)],
    products: [
        .library(name: "HIDCastCore", targets: ["HIDCastCore"]),
    ],
    targets: [
        // Module name comes from the XCFramework's module map: hidcast_ffiFFI.
        .binaryTarget(name: "hidcast_ffiFFI", path: "HidcastFFI.xcframework"),
        .target(name: "HIDCastCore", dependencies: ["hidcast_ffiFFI"], path: "Sources/HIDCastCore"),
    ]
)
