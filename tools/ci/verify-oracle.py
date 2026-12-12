"""Verify a pinned ZIP and its installed files without changing either. SPEC §24."""

import hashlib
import os
from pathlib import Path
import stat
import sys
from zipfile import BadZipFile, ZipFile


def digest(stream):
    result = hashlib.sha256()
    for block in iter(lambda: stream.read(1024 * 1024), b""):
        result.update(block)
    return result.digest()


def verify(archive, expected):
    root = archive.parent.resolve()
    with archive.open("rb") as source:
        if digest(source).hex() != expected:
            raise ValueError("archive SHA-256 mismatch")
        with ZipFile(source) as package:
            for entry in package.infolist():
                path = root / entry.filename
                if root not in path.resolve().parents:
                    raise ValueError(f"file outside installation: {entry.filename}")
                mode = entry.external_attr >> 16
                if stat.S_ISLNK(mode):
                    matches = os.readlink(os.fsencode(path)) == package.read(entry)
                elif entry.is_dir():
                    matches = path.is_dir() and not path.is_symlink()
                elif path.is_symlink() or not path.is_file():
                    matches = False
                elif mode & stat.S_IXUSR and not os.access(path, os.X_OK):
                    matches = False
                else:
                    with package.open(entry) as pinned, path.open("rb") as installed:
                        matches = digest(pinned) == digest(installed)
                if not matches:
                    raise ValueError(f"installed oracle differs from pin: {entry.filename}")


if __name__ == "__main__":
    try:
        verify(Path(sys.argv[1]), sys.argv[2])
    except (OSError, ValueError, BadZipFile) as error:
        sys.exit(str(error))
