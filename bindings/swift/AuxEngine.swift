/// Swift binding for `libaux_engine` (C ABI version 3, host contract 2).
///
/// The four C symbols come from `bindings/c/aux_engine.h` and are implemented
/// by the `ae-embed-ffi` crate. Status codes mirror the header exactly; the
/// Swift names are idiomatic while the wire values never drift (see
/// `bindings/check.py`).
///
/// Linking: add `libaux_engine.dylib` (macOS) or `libaux_engine.so` (Linux)
/// to the target and `import AuxEngine`.
///
/// Spec: Aux Engine SPEC §21 (generated Swift bindings).

import Foundation

/// Status codes returned by `aux_engine_eval`, mirroring `aux_engine.h`.
public enum AuxEngineStatus: Int32 {
    case ok = 0
    case nullPointer = 1
    case invalidUTF8 = 2
    case truncated = 3
    case evalError = 4
    case invalidLength = 5
    case contractError = 6
}

/// A failed `libaux_engine` call carrying its C status code.
public struct AuxEngineError: Error, CustomStringConvertible {
    public let status: AuxEngineStatus
    public let message: String

    public var description: String {
        return "\(message) (status \(status.rawValue))"
    }
}

/// ABI version returned by `aux_engine_abi_version`.
public let ABI_VERSION: UInt32 = 3
/// Host contract version returned by `aux_engine_contract_version`.
public let CONTRACT_VERSION: UInt16 = 2

@_silgen_name("aux_engine_abi_version")
private func cAuxEngineABIVersion() -> UInt32

@_silgen_name("aux_engine_contract_version")
private func cAuxEngineContractVersion() -> UInt16

@_silgen_name("aux_engine_host_roundtrip")
private func cAuxEngineHostRoundtrip(
    _ out: UnsafeMutablePointer<UInt8>?,
    _ capacity: Int,
    _ outLen: UnsafeMutablePointer<Int>?
) -> Int32

@_silgen_name("aux_engine_eval")
private func cAuxEngineEval(
    _ expression: UnsafePointer<UInt8>?,
    _ expressionLen: Int,
    _ out: UnsafeMutablePointer<UInt8>?,
    _ capacity: Int,
    _ outLen: UnsafeMutablePointer<Int>?
) -> Int32

/// One embedder session. Each `evaluate` call runs in a fresh realm.
public struct AuxEngine {
    public init() {}

    /// The engine ABI version. Must equal `ABI_VERSION` (3).
    public func abiVersion() -> UInt32 {
        return cAuxEngineABIVersion()
    }

    /// The host contract version. Must equal `CONTRACT_VERSION` (2).
    public func contractVersion() -> UInt16 {
        return cAuxEngineContractVersion()
    }

    /// Drives the `ae_embed` host contract once and returns its JSON summary.
    public func hostRoundtrip() throws -> String {
        var capacity = 256
        for _ in 0..<2 {
            var output = [UInt8](repeating: 0, count: capacity)
            var written = 0
            let status = output.withUnsafeMutableBufferPointer { outBuf in
                cAuxEngineHostRoundtrip(outBuf.baseAddress, outBuf.count, &written)
            }
            guard let code = AuxEngineStatus(rawValue: status) else {
                throw AuxEngineError(status: .contractError, message: "unknown status \(status)")
            }
            switch code {
            case .ok:
                let bytes = output.prefix(max(0, min(written, output.count)))
                guard let value = String(bytes: bytes, encoding: .utf8) else {
                    throw AuxEngineError(status: .invalidUTF8, message: "roundtrip is not UTF-8")
                }
                return value
            case .truncated:
                capacity = max(written, 1)
                continue
            case .nullPointer, .invalidUTF8, .evalError, .invalidLength, .contractError:
                throw AuxEngineError(status: code, message: "host contract roundtrip failed")
            }
        }
        throw AuxEngineError(status: .truncated, message: "roundtrip did not fit after retry")
    }

    /// Evaluates one JavaScript expression and returns its value string.
    public func evaluate(_ expression: String) throws -> String {
        let input = Array(expression.utf8)
        var capacity = max(input.count + 16, 64)
        for _ in 0..<2 {
            var output = [UInt8](repeating: 0, count: capacity)
            var written = 0
            let status = input.withUnsafeBufferPointer { inBuf in
                output.withUnsafeMutableBufferPointer { outBuf in
                    cAuxEngineEval(
                        inBuf.baseAddress, inBuf.count,
                        outBuf.baseAddress, outBuf.count,
                        &written
                    )
                }
            }
            guard let code = AuxEngineStatus(rawValue: status) else {
                throw AuxEngineError(status: .evalError, message: "unknown status \(status)")
            }
            switch code {
            case .ok:
                let bytes = output.prefix(max(0, min(written, output.count)))
                guard let value = String(bytes: bytes, encoding: .utf8) else {
                    throw AuxEngineError(status: .invalidUTF8, message: "value is not UTF-8")
                }
                return value
            case .truncated:
                capacity = max(written, 1)
                continue
            case .nullPointer, .invalidUTF8, .evalError, .invalidLength, .contractError:
                throw AuxEngineError(status: code, message: "evaluation failed")
            }
        }
        throw AuxEngineError(status: .truncated, message: "value did not fit after retry")
    }
}
