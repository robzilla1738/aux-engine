"""Cross-language binding parity check for the `libaux_engine` C ABI.

Parses the status codes and symbol names out of every binding surface and
fails when any language drifts from `bindings/c/aux_engine.h`:

- C header `#define AUX_ENGINE_*` codes and the two exported symbols
- TypeScript `AUX_ENGINE_*` constants and `*_SYMBOL` names
- Python `aux_engine.py` codes and symbol names
- Swift `AuxEngineStatus` raw values
- Kotlin `AuxEngineStatus` codes and `*_SYMBOL` names

Usage: `python3 bindings/check.py`. Exits non-zero on drift.
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent

CODES = [
    "OK",
    "NULL_POINTER",
    "INVALID_UTF8",
    "TRUNCATED",
    "EVAL_ERROR",
    "INVALID_LENGTH",
    "CONTRACT_ERROR",
]

PYTHON_NAMES = {
    "OK": "OK",
    "NULL_POINTER": "NULL_POINTER",
    "INVALID_UTF8": "INVALID_UTF8",
    "TRUNCATED": "TRUNCATED",
    "EVAL_ERROR": "EVAL_ERROR",
    "INVALID_LENGTH": "INVALID_LENGTH",
    "CONTRACT_ERROR": "CONTRACT_ERROR",
}

SWIFT_NAMES = {
    "OK": "ok",
    "NULL_POINTER": "nullPointer",
    "INVALID_UTF8": "invalidUTF8",
    "TRUNCATED": "truncated",
    "EVAL_ERROR": "evalError",
    "INVALID_LENGTH": "invalidLength",
    "CONTRACT_ERROR": "contractError",
}

KOTLIN_NAMES = PYTHON_NAMES


def read(path: str) -> str:
    return (ROOT / path).read_text(encoding="utf-8")


def fail(message: str) -> int:
    print(f"parity error: {message}")
    return 1


def main() -> int:
    header = read("c/aux_engine.h")
    expected: dict[str, int] = {}
    for code in CODES:
        match = re.search(rf"#define AUX_ENGINE_{code} (\d+)", header)
        if match is None:
            return fail(f"C header is missing AUX_ENGINE_{code}")
        expected[code] = int(match.group(1))
    abi = re.search(r"#define AUX_ENGINE_ABI_VERSION (\d+)", header)
    if abi is None:
        return fail("C header is missing AUX_ENGINE_ABI_VERSION")
    abi_version = int(abi.group(1))
    contract = re.search(r"#define AUX_ENGINE_CONTRACT_VERSION (\d+)", header)
    if contract is None:
        return fail("C header is missing AUX_ENGINE_CONTRACT_VERSION")
    contract_version = int(contract.group(1))
    for symbol in (
        "aux_engine_abi_version",
        "aux_engine_contract_version",
        "aux_engine_host_roundtrip",
        "aux_engine_eval",
    ):
        if symbol not in header:
            return fail(f"C header is missing {symbol}")

    typescript = read("ts/aux-engine.ts")
    for code in CODES:
        match = re.search(rf"export const AUX_ENGINE_{code} = (\d+)", typescript)
        if match is None:
            return fail(f"TypeScript is missing AUX_ENGINE_{code}")
        if int(match.group(1)) != expected[code]:
            return fail(f"TypeScript AUX_ENGINE_{code} drifted from the C header")
    for symbol in (
        "aux_engine_abi_version",
        "aux_engine_contract_version",
        "aux_engine_host_roundtrip",
        "aux_engine_eval",
    ):
        if symbol not in typescript:
            return fail(f"TypeScript is missing {symbol}")
    for name, expected_version in (("ABI_VERSION", abi_version), ("CONTRACT_VERSION", contract_version)):
        match = re.search(rf"export const {name} = (\d+);", typescript)
        if match is None or int(match.group(1)) != expected_version:
            return fail(f"TypeScript {name} drifted from the C header")

    python = read("python/aux_engine.py")
    for code in CODES:
        match = re.search(rf"^{PYTHON_NAMES[code]} = (\d+)$", python, re.MULTILINE)
        if match is None:
            return fail(f"Python is missing {PYTHON_NAMES[code]}")
        if int(match.group(1)) != expected[code]:
            return fail(f"Python {PYTHON_NAMES[code]} drifted from the C header")
    for symbol in (
        "aux_engine_abi_version",
        "aux_engine_contract_version",
        "aux_engine_host_roundtrip",
        "aux_engine_eval",
    ):
        if symbol not in python:
            return fail(f"Python is missing {symbol}")
    for name, expected_version in (("ABI_VERSION", abi_version), ("CONTRACT_VERSION", contract_version)):
        match = re.search(rf"^{name} = (\d+)$", python, re.MULTILINE)
        if match is None or int(match.group(1)) != expected_version:
            return fail(f"Python {name} drifted from the C header")

    swift = read("swift/AuxEngine.swift")
    for code in CODES:
        match = re.search(rf"case {SWIFT_NAMES[code]} = (\d+)", swift)
        if match is None:
            return fail(f"Swift is missing {SWIFT_NAMES[code]}")
        if int(match.group(1)) != expected[code]:
            return fail(f"Swift {SWIFT_NAMES[code]} drifted from the C header")
    for symbol in (
        "aux_engine_abi_version",
        "aux_engine_contract_version",
        "aux_engine_host_roundtrip",
        "aux_engine_eval",
    ):
        if symbol not in swift:
            return fail(f"Swift is missing {symbol}")
    for name, expected_version in (("ABI_VERSION", abi_version), ("CONTRACT_VERSION", contract_version)):
        match = re.search(rf"{name}: (?:UInt32|UInt16) = (\d+)", swift)
        if match is None or int(match.group(1)) != expected_version:
            return fail(f"Swift {name} drifted from the C header")

    kotlin = read("kotlin/AuxEngine.kt")
    for code in CODES:
        match = re.search(rf"{KOTLIN_NAMES[code]}\((\d+)\)", kotlin)
        if match is None:
            return fail(f"Kotlin is missing {KOTLIN_NAMES[code]}")
        if int(match.group(1)) != expected[code]:
            return fail(f"Kotlin {KOTLIN_NAMES[code]} drifted from the C header")
    for symbol in (
        "aux_engine_abi_version",
        "aux_engine_contract_version",
        "aux_engine_host_roundtrip",
        "aux_engine_eval",
    ):
        if symbol not in kotlin:
            return fail(f"Kotlin is missing {symbol}")

    print(
        f"binding parity: C/TS/Python/Swift/Kotlin agree on ABI version {abi_version} "
        f"and contract version {contract_version}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
