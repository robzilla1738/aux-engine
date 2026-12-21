/// Smoke test for the Swift binding (compiles `AuxEngine.swift` in).
///
/// Usage: `swiftc -o /tmp/aux-swift-smoke bindings/swift/AuxEngine.swift
/// bindings/swift/main.swift -L target/debug -laux_engine && /tmp/aux-swift-smoke`.
/// Exits non-zero on any mismatch; prints `version=3 contract=2 value=3` on success.

import Foundation

private func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data((message + "\n").utf8))
    exit(1)
}

let engine = AuxEngine()
let version = engine.abiVersion()
guard version == ABI_VERSION else { fail("abi version \(version) != \(ABI_VERSION)") }
let contract = engine.contractVersion()
guard contract == CONTRACT_VERSION else {
    fail("contract version \(contract) != \(CONTRACT_VERSION)")
}
let summary: String
do {
    summary = try engine.hostRoundtrip()
} catch {
    fail("host roundtrip threw: \(error)")
}
for needle in ["\"value\":\"3\"", "\"stale_rejected\":true", "\"lost\":true", "\"recovered\":true", "\"revoked\":true"] {
    guard summary.contains(needle) else { fail("host roundtrip missing \(needle): \(summary)") }
}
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
print("version=\(version) contract=\(contract) value=\(value)")
