"""Smoke test for the ``aux_engine`` Python binding.

Usage: ``python3 bindings/python/smoke.py <libaux_engine.dylib>``.
Exits non-zero on any mismatch; prints ``version=3 contract=2 value=3`` on success.
"""

import sys

sys.path.insert(0, "bindings/python")

from aux_engine import ABI_VERSION, CONTRACT_VERSION, AuxEngine


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: smoke.py <libaux_engine.dylib>")
        return 2
    engine = AuxEngine.open(sys.argv[1])
    version = engine.abi_version()
    contract = engine.contract_version()
    if contract != CONTRACT_VERSION:
        print(f"contract version {contract} != {CONTRACT_VERSION}")
        return 1
    summary = engine.host_roundtrip()
    for needle in (
        '"value":"3"',
        '"stale_rejected":true',
        '"history_typed":true',
        '"lost":true',
        '"recovered":true',
        '"revoked":true',
    ):
        if needle not in summary:
            print(f"host roundtrip missing {needle}: {summary}")
            return 1
    value = engine.evaluate("1+2")
    if value != "3":
        print(f"eval value {value!r} != '3'")
        return 1
    quoted = engine.evaluate('"a"')
    if quoted != "a":
        print(f"eval quoted {quoted!r} != 'a'")
        return 1
    try:
        engine.evaluate("nope")
    except Exception:
        pass
    else:
        print("exception should have raised")
        return 1
    print(f"version={version} contract={contract} value={value}")
    if version != ABI_VERSION:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
