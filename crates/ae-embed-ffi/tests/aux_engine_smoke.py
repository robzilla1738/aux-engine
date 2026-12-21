"""Load libaux_engine and check ABI 3, contract 2, host roundtrip, and 1+2.

The dylib path is the first argument. If that file is missing, this script
prints a skip line and exits 0. The Rust test treats that skip as a failure
when cargo should already have built the cdylib.
"""

import ctypes
import sys

OK = 0


def main() -> int:
    if len(sys.argv) != 2:
        print("skip: cdylib path was not provided")
        return 0
    path = sys.argv[1]
    try:
        library = ctypes.CDLL(path)
    except OSError as error:
        print(f"skip: cdylib not found at {path}: {error}")
        return 0

    library.aux_engine_abi_version.restype = ctypes.c_uint32
    library.aux_engine_abi_version.argtypes = []
    version = library.aux_engine_abi_version()
    if version != 3:
        print(f"abi version {version} != 3")
        return 1

    library.aux_engine_contract_version.restype = ctypes.c_uint16
    library.aux_engine_contract_version.argtypes = []
    if library.aux_engine_contract_version() != 2:
        print("host contract version is not 2")
        return 1

    library.aux_engine_host_roundtrip.restype = ctypes.c_int32
    library.aux_engine_host_roundtrip.argtypes = [
        ctypes.POINTER(ctypes.c_uint8),
        ctypes.c_size_t,
        ctypes.POINTER(ctypes.c_size_t),
    ]
    summary = (ctypes.c_uint8 * 256)()
    summary_len = ctypes.c_size_t(0)
    status = library.aux_engine_host_roundtrip(summary, 256, ctypes.byref(summary_len))
    if status != 0:
        print(f"host roundtrip status {status}")
        return 1
    text = bytes(summary[: summary_len.value]).decode()
    for needle in (
        '"value":"3"',
        '"stale_rejected":true',
        '"lost":true',
        '"recovered":true',
        '"revoked":true',
    ):
        if needle not in text:
            print(f"host roundtrip missing {needle}: {text}")
            return 1

    library.aux_engine_eval.restype = ctypes.c_int32
    library.aux_engine_eval.argtypes = [
        ctypes.POINTER(ctypes.c_uint8),
        ctypes.c_size_t,
        ctypes.POINTER(ctypes.c_uint8),
        ctypes.c_size_t,
        ctypes.POINTER(ctypes.c_size_t),
    ]
    expression = b"1+2"
    expression_buffer = (ctypes.c_uint8 * len(expression)).from_buffer_copy(expression)
    output = (ctypes.c_uint8 * 16)()
    written = ctypes.c_size_t(0)
    status = library.aux_engine_eval(
        expression_buffer,
        len(expression),
        output,
        16,
        ctypes.byref(written),
    )
    if status != OK:
        print(f"eval status {status}")
        return 1
    value = bytes(output[: written.value])
    if value != b"3":
        print(f"eval value {value!r}")
        return 1
    print(f"version={version} value={value.decode('utf-8')}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
