"""A certificate authority that lives for one recording or one replay.

The key never leaves a private temporary directory, which is removed with the
authority, and nothing installs the certificate anywhere: only a client that is
handed it trusts it.
"""

from __future__ import annotations

import base64
import hashlib
import ipaddress
import os
import re
import secrets
import ssl
import subprocess
import tempfile
import threading
from pathlib import Path

_HOST_NAME = re.compile(r"^[A-Za-z0-9._-]{1,253}$")

_CA_CONFIG = """[req]
distinguished_name = name
x509_extensions = v3
prompt = no
[name]
CN = Aux page recorder {serial}
[v3]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
"""

_REQUEST_CONFIG = """[req]
distinguished_name = name
prompt = no
[name]
CN = recorded site
"""

_LEAF_EXTENSIONS = """basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = serverAuth
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid
subjectAltName = {san}
"""


class AuthorityError(Exception):
    """`openssl` is missing or refused a certificate."""


def subject_alt_name(host: str) -> str | None:
    """The certificate name for `host`, or `None` when it is not a host."""
    try:
        return f"IP:{ipaddress.ip_address(host)}"
    except ValueError:
        return f"DNS:{host}" if _HOST_NAME.match(host) else None


class _Secret:
    """A private key that `openssl` and `ssl` read by path and that no
    directory lists, so nothing is left behind when this process is killed."""

    def __init__(self, data: str) -> None:
        if hasattr(os, "memfd_create"):
            self.descriptor = os.memfd_create("aux-archive-key")
        else:
            self.descriptor, name = tempfile.mkstemp()
            os.unlink(name)
        os.write(self.descriptor, data.encode("ascii"))

    def path(self) -> str:
        # Where opening the path shares the descriptor, reading starts here.
        os.lseek(self.descriptor, 0, os.SEEK_SET)
        return f"/dev/fd/{self.descriptor}"

    def close(self) -> None:
        os.close(self.descriptor)


def _new_key() -> _Secret:
    return _Secret(_openssl("ecparam", "-name", "prime256v1", "-genkey", "-noout"))


class LocalAuthority:
    def __init__(self) -> None:
        self._directory = tempfile.TemporaryDirectory(prefix="aux-archive-ca-")
        root = Path(self._directory.name)
        self.ca_path = root / "ca.pem"
        self._contexts: dict[str, ssl.SSLContext] = {}
        self._lock = threading.Lock()
        self._ca_key = _new_key()
        self._leaf_key = _new_key()
        config = root / "ca.cnf"
        config.write_text(_CA_CONFIG.format(serial=secrets.token_hex(8)))
        _openssl(
            "req", "-x509", "-new", "-sha256", "-days", "2",
            "-key", self._ca_key.path(), "-config", config, "-out", self.ca_path,
            secrets_read=[self._ca_key],
        )

    def __enter__(self) -> "LocalAuthority":
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()

    def close(self) -> None:
        if self._directory is not None:
            self._directory.cleanup()
            self._directory = None
            self._ca_key.close()
            self._leaf_key.close()

    def client_context(self) -> ssl.SSLContext:
        """Trusts this authority and nothing else."""
        return ssl.create_default_context(cafile=str(self.ca_path))

    def server_context(self, host: str) -> ssl.SSLContext:
        """Serves `host` under a certificate this authority signs."""
        with self._lock:
            found = self._contexts.get(host)
            if found is None:
                found = self._contexts[host] = self._issue(host)
            return found

    def _issue(self, host: str) -> ssl.SSLContext:
        san = subject_alt_name(host)
        if san is None:
            raise AuthorityError(f"not a host name: {host!r}")
        stem = self.ca_path.parent / hashlib.sha256(host.encode()).hexdigest()
        config, extensions, request, chain = (
            stem.with_suffix(suffix) for suffix in (".cnf", ".ext", ".csr", ".pem")
        )
        config.write_text(_REQUEST_CONFIG)
        extensions.write_text(_LEAF_EXTENSIONS.format(san=san))
        _openssl(
            "req", "-new", "-key", self._leaf_key.path(), "-config", config,
            "-out", request, secrets_read=[self._leaf_key],
        )
        _openssl(
            "x509", "-req", "-sha256", "-days", "2",
            "-in", request, "-CA", self.ca_path, "-CAkey", self._ca_key.path(),
            "-set_serial", f"0x{secrets.token_hex(16)}",
            "-extfile", extensions, "-out", chain,
            secrets_read=[self._ca_key],
        )
        chain.write_bytes(chain.read_bytes() + self.ca_path.read_bytes())
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(chain, self._leaf_key.path())
        context.set_alpn_protocols(["http/1.1"])
        return context

    def spki_sha256(self) -> list[str]:
        """Public key pins of the authority and of the key its sites use, in
        the form a browser's `--ignore-certificate-errors-spki-list` takes."""
        public_keys = (
            _openssl("x509", "-in", self.ca_path, "-pubkey", "-noout"),
            _openssl(
                "ec", "-in", self._leaf_key.path(), "-pubout",
                secrets_read=[self._leaf_key],
            ),
        )
        pins = []
        for pem in public_keys:
            body = "".join(
                line for line in pem.splitlines() if not line.startswith("-----")
            )
            digest = hashlib.sha256(base64.b64decode(body)).digest()
            pins.append(base64.b64encode(digest).decode("ascii"))
        return pins


def _openssl(*arguments: object, secrets_read: list[_Secret] | None = None) -> str:
    try:
        done = subprocess.run(
            ["openssl", *map(str, arguments)],
            pass_fds=[secret.descriptor for secret in secrets_read or []],
            check=True,
            capture_output=True,
            text=True,
            timeout=60,
        )
    except (OSError, subprocess.SubprocessError) as error:
        detail = getattr(error, "stderr", "") or ""
        raise AuthorityError(f"openssl {arguments[0]} failed: {error} {detail}") from error
    return done.stdout
