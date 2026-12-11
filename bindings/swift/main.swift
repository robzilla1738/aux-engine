/// Smoke test for the Swift binding (compiles `AuxEngine.swift` in).
///
/// Usage: `swiftc -o /tmp/aux-swift-smoke bindings/swift/AuxEngine.swift
/// bindings/swift/main.swift -L target/debug -laux_engine && /tmp/aux-swift-smoke`.
/// Exits non-zero on any mismatch; prints `version=1 value=3` on success.

import Foundation

private func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data((message + "\n").utf8))
    exit(1)
}

let engine = AuxEngine()
let version = engine.abiVersion()
guard version == 1 else { fail("abi version \(version) != 1") }
let value: String
do {
    value = try engine.evaluate("1+2")
} catch {
    fail("evaluate threw: \(error)")
}
guard value == "3" else { fail("eval value \(value) != 3") }
do {
    _ = try engine.evaluate("nope")
    fail("exception should have thrown")
} catch {
    // Expected: the engine reports the ReferenceError as evalError.
}
print("version=\(version) value=\(value)")
