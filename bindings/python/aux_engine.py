"""Typed ``ctypes`` wrapper for ``libaux_engine`` (C ABI version 3).

The Rust crate ``ae-embed-ffi`` builds the ``cdylib``; this module binds its
four exported symbols (``aux_engine_abi_version``,
``aux_engine_contract_version``, ``aux_engine_host_roundtrip``, and
``aux_engine_eval``) exactly as ``bindings/c/aux_engine.h`` declares them. Every status code mirrors the C
header, and evaluation retries a truncated caller buffer once with the exact
size the engine reports.

Spec: Aux Engine SPEC §21 (versioned C ABI ``libaux_engine``).
"""

from __future__ import annotations

import ctypes
from dataclasses import dataclass

ABI_VERSION = 3
CONTRACT_VERSION = 2

OK = 0
NULL_POINTER = 1
INVALID_UTF8 = 2
TRUNCATED = 3
EVAL_ERROR = 4
INVALID_LENGTH = 5
CONTRACT_ERROR = 6

ABI_VERSION_SYMBOL = "aux_engine_abi_version"
CONTRACT_VERSION_SYMBOL = "aux_engine_contract_version"
HOST_ROUNDTRIP_SYMBOL = "aux_engine_host_roundtrip"
EVAL_SYMBOL = "aux_engine_eval"


class AuxEngineError(Exception):
    """A failed ``libaux_engine`` call carrying its C status code."""

    def __init__(self, status: int, message: str) -> None:
        super().__init__(f"{message} (status {status})")
        self.status = status


@dataclass(frozen=True)
class AuxEngine:
    """An opened ``libaux_engine`` cdylib."""

    library: ctypes.CDLL

    @staticmethod
    def open(path: str) -> "AuxEngine":
        """Opens the cdylib at ``path`` and pins the two ABI signatures."""
        library = ctypes.CDLL(path)
        library.aux_engine_abi_version.restype = ctypes.c_uint32
        library.aux_engine_abi_version.argtypes = []
        library.aux_engine_contract_version.restype = ctypes.c_uint16
        library.aux_engine_contract_version.argtypes = []
        library.aux_engine_host_roundtrip.restype = ctypes.c_int32
        library.aux_engine_host_roundtrip.argtypes = [
            ctypes.POINTER(ctypes.c_uint8),
            ctypes.c_size_t,
            ctypes.POINTER(ctypes.c_size_t),
        ]
        library.aux_engine_eval.restype = ctypes.c_int32
        library.aux_engine_eval.argtypes = [
            ctypes.POINTER(ctypes.c_uint8),
            ctypes.c_size_t,
            ctypes.POINTER(ctypes.c_uint8),
            ctypes.c_size_t,
            ctypes.POINTER(ctypes.c_size_t),
        ]
        return AuxEngine(library)

    def contract_version(self) -> int:
        """Host contract version the library implements."""
        return int(self.library.aux_engine_contract_version())

    def abi_version(self) -> int:
        """Returns the engine ABI version (must equal ``ABI_VERSION``)."""
        version = int(self.library.aux_engine_abi_version())
        if version != ABI_VERSION:
            raise AuxEngineError(OK, f"abi version {version} != {ABI_VERSION}")
        return version

    def host_roundtrip(self) -> str:
        """Drives the ae_embed host contract once and returns its JSON summary."""
        return self._host_roundtrip(256)

    def _host_roundtrip(self, capacity: int) -> str:
        output = (ctypes.c_uint8 * capacity)()
        written = ctypes.c_size_t(0)
        status = int(
            self.library.aux_engine_host_roundtrip(output, capacity, ctypes.byref(written))
        )
        if status == TRUNCATED:
            return self._host_roundtrip(int(written.value))
        if status != OK:
            raise AuxEngineError(status, "host contract roundtrip failed")
        return bytes(output[: int(written.value)]).decode("utf-8")

    def evaluate(self, expression: str) -> str:
        """Evaluates one UTF-8 JavaScript expression and returns its value."""
        payload = expression.encode("utf-8")
        return self._eval(payload, 64)

    def _eval(self, payload: bytes, capacity: int) -> str:
        expression = (ctypes.c_uint8 * len(payload)).from_buffer_copy(payload)
        output = (ctypes.c_uint8 * capacity)()
        written = ctypes.c_size_t(0)
        status = int(
            self.library.aux_engine_eval(
                expression, len(payload), output, capacity, ctypes.byref(written)
            )
        )
        if status == TRUNCATED:
            return self._eval(payload, int(written.value))
        if status != OK:
            raise AuxEngineError(status, "evaluation failed")
        return bytes(output[: int(written.value)]).decode("utf-8")
