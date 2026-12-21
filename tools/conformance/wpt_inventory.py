#!/usr/bin/env python3
"""Discover the whole WPT corpus denominator without changing exclusions.

Spec: Aux Engine SPEC §1 (WPT overall and per-directory pass rates) and §24
(conformance suites, wpt.fyi output). This module discovers every standard WPT
top-level directory under a pinned checkout and classifies every manifest test
item, including variants (`.any.js` globals, module variants, query/fragment
variants, HTTPS variants and worker/serviceworker variants). It never edits
`wpt-exclusions.toml`: excluded top-level directories are reported explicitly
and kept outside the audited included denominator, while the whole-corpus
count still includes them.

Classification uses the WPT checkout's own `tools/manifest/sourcefile.py` when
that tree is present (`classifier = "wpt-manifest"`); a small built-in parser
with the same filename/markup rules is used for synthetic fixture corpora and
as a deterministic fallback (`classifier = "builtin"`). Every item is a
manifest test item (testharness, reftest, crashtest, print-reftest, manual,
wdspec, aamtest, conformancechecker, visual or test262); support files and
spec metadata are not part of the test denominator.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
from collections import Counter, defaultdict
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path
from typing import Any
from html.parser import HTMLParser

TEST_TYPES = (
    "testharness",
    "reftest",
    "crashtest",
    "print-reftest",
    "manual",
    "wdspec",
    "aamtest",
    "conformancechecker",
    "visual",
    "test262",
)

_REFERENCE_RE = re.compile(r"(^|[\-_])(not)?ref[0-9]*([\-_]|$)")
_META_JS_RE = re.compile(r"^//\s*META:\s*(\w+)=(.*)$")
_META_PY_RE = re.compile(r"^#\s*META:\s*(\w+)=(.*)$")

# Mirrors tools/manifest/sourcefile.py::_any_variants. Values are either a
# concrete suffix or the longhand expansion for a grouped global token.
_ANY_VARIANTS: dict[str, dict[str, Any]] = {
    "window": {"suffix": ".any.html"},
    "window-module": {},
    "serviceworker": {"force_https": True},
    "serviceworker-module": {"force_https": True},
    "sharedworker": {},
    "sharedworker-module": {},
    "dedicatedworker": {"suffix": ".any.worker.html"},
    "dedicatedworker-module": {"suffix": ".any.worker-module.html"},
    "worker": {
        "longhand": {"dedicatedworker", "sharedworker", "serviceworker"},
    },
    "worker-module": {},
    "shadowrealm-in-window": {},
    "shadowrealm-in-shadowrealm": {},
    "shadowrealm-in-dedicatedworker": {},
    "shadowrealm-in-sharedworker": {},
    "shadowrealm-in-serviceworker": {
        "force_https": True,
        "suffix": ".https.any.shadowrealm-in-serviceworker.html",
    },
    "shadowrealm-in-audioworklet": {
        "force_https": True,
        "suffix": ".https.any.shadowrealm-in-audioworklet.html",
    },
    "shadowrealm": {
        "longhand": {
            "shadowrealm-in-window",
            "shadowrealm-in-shadowrealm",
            "shadowrealm-in-dedicatedworker",
            "shadowrealm-in-sharedworker",
            "shadowrealm-in-serviceworker",
            "shadowrealm-in-audioworklet",
        },
    },
    "jsshell": {"suffix": ".any.js"},
}

_BUILTIN_MARKUP_EXTENSIONS = {".html", ".htm", ".xht", ".xhtml", ".xml", ".svg"}
_BUILTIN_CANDIDATE_SUFFIXES = (
    _BUILTIN_MARKUP_EXTENSIONS | {".js", ".py"}
)


class InventoryError(Exception):
    """Fatal inventory argument or corpus failure."""


def _rel_parts(rel_path: str) -> list[str]:
    return [part for part in rel_path.split("/") if part]


def _split_name(rel_path: str) -> dict[str, Any]:
    parts = _rel_parts(rel_path)
    filename = parts[-1] if parts else ""
    dirname = "/".join(parts[:-1])
    name, ext = os.path.splitext(filename)
    type_flag: str | None = None
    meta_flags: list[str]
    if "-" in name:
        type_meta = name.rsplit("-", 1)[1].split(".")
        type_flag = type_meta[0]
        meta_flags = type_meta[1:]
    else:
        meta_flags = name.split(".")[1:]
    return {
        "dir_path": dirname,
        "filename": filename,
        "name": name,
        "ext": ext.lower(),
        "type_flag": type_flag,
        "meta_flags": meta_flags,
    }


def _name_is_non_test(rel_path: str) -> bool:
    parts = _rel_parts(rel_path)
    if not parts:
        return True
    info = _split_name(rel_path)
    dirname = info["dir_path"]
    filename = info["filename"]
    if dirname == "":
        return True
    if parts[0] == "common":
        return True
    if any(part in ("resources", "support", "tools") for part in parts[1:]):
        return True
    if tuple(parts[:2]) in (("css21", "archive"), ("css", "common")):
        return True
    if tuple(parts[:3]) == ("css", "CSS2", "archive"):
        return True
    if (
        filename.startswith("MANIFEST")
        or filename == "META.yml"
        or filename == "WEB_FEATURES.yml"
        or filename.startswith(".")
        or filename.endswith(".headers")
        or filename.endswith(".ini")
    ):
        return True
    return False


def _markup_type(path: str) -> str | None:
    ext = os.path.splitext(path)[1].lower()
    if ext in (".html", ".htm"):
        return "html"
    if ext in (".xhtml", ".xht", ".xml"):
        return "xhtml"
    if ext == ".svg":
        return "svg"
    return None


def _name_is_reference(rel_path: str) -> bool:
    info = _split_name(rel_path)
    return "/reference/" in "/" + rel_path or bool(_REFERENCE_RE.search(info["name"]))


def _parse_script_metadata(text: str, regex: re.Pattern[str]) -> list[tuple[str, str]]:
    metadata: list[tuple[str, str]] = []
    for line in text.splitlines():
        match = regex.match(line)
        if not match:
            break
        metadata.append((match.group(1), match.group(2)))
    return metadata


def _parse_variants(value: str) -> set[str]:
    if value == "":
        return {"window", "dedicatedworker"}
    globals_: set[str] = set()
    for item in value.split(","):
        globals_ |= _get_any_variants(item.strip())
    return globals_


def _get_any_variants(item: str) -> set[str]:
    data = _ANY_VARIANTS.get(item)
    if data is None:
        return set()
    longhand = data.get("longhand")
    if longhand:
        return set(longhand)
    return {item}


def _global_suffixes(value: str) -> set[tuple[str, bool]]:
    result: set[tuple[str, bool]] = set()
    for global_type in _parse_variants(value):
        if global_type not in _ANY_VARIANTS:
            continue
        data = _ANY_VARIANTS[global_type]
        suffix = data.get("suffix", f".any.{global_type}.html")
        result.add((suffix, global_type == "jsshell"))
    return result


def _global_variant_url(rel_url: str, suffix: str) -> str:
    url = rel_url.replace(".any.", ".")
    if ".https." in url and suffix.startswith(".https."):
        url = url.replace(".https.", ".")
    elif ".h2." in url and suffix.startswith(".h2."):
        url = url.replace(".h2.", ".")
    if url.endswith(".js"):
        return url[: -len(".js")] + suffix
    return url + suffix


class _HtmlMetadata(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=False)
        self.testharness = False
        self.testdriver = False
        self.references: list[tuple[str, str]] = []
        self.css_flags: set[str] = set()
        self.spec_links: set[str] = set()
        self.variants: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        local_tag = tag.rsplit(":", 1)[-1].lower()
        mapping = {key.lower().rsplit(":", 1)[-1]: (value or "") for key, value in attrs}
        if local_tag == "script":
            src = mapping.get("src", "")
            if src == "/resources/testharness.js":
                self.testharness = True
            if src == "/resources/testdriver.js" or src.startswith("/resources/testdriver.js?"):
                self.testdriver = True
        elif local_tag == "link":
            rel = mapping.get("rel", "")
            href = mapping.get("href", "").strip()
            if rel == "match" and "href" in mapping:
                self.references.append((href, "=="))
            elif rel in ("match", "mismatch") and "href" in mapping:
                if rel == "mismatch":
                    self.references.append((href, "!="))
            if rel == "help" and href:
                self.spec_links.add(href)
        elif local_tag == "meta":
            name = mapping.get("name", "")
            content = mapping.get("content", "")
            if name == "flags":
                self.css_flags.update(content.split())
            elif name == "variant":
                self.variants.append(content)

    def handle_startendtag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        self.handle_starttag(tag, attrs)


def _html_metadata(path: Path) -> _HtmlMetadata | None:
    parser = _HtmlMetadata()
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    try:
        parser.feed(text)
        parser.close()
    except Exception:
        return None
    return parser


def _test_variants_from_metadata(metadata: list[tuple[str, str]]) -> list[str]:
    variants = [value for key, value in metadata if key == "variant"]
    if not variants:
        return [""]
    for variant in variants:
        if variant != "":
            if variant[0] not in ("#", "?"):
                raise ValueError(f"invalid test variant {variant!r}")
    return variants


def _builtin_classify(corpus_root: Path, rel_path: str) -> list[dict[str, Any]]:
    info = _split_name(rel_path)
    dirname = info["dir_path"]
    filename = info["filename"]
    ext = info["ext"]
    type_flag = info["type_flag"]
    meta_flags = info["meta_flags"]
    parts = _rel_parts(rel_path)

    if _name_is_non_test(rel_path):
        return []

    dir_parts = parts[:-1]

    def make_item(item_type: str, url: str, **fields: Any) -> dict[str, Any]:
        item = {"type": item_type, "source": rel_path, "url": url}
        item.update({key: value for key, value in fields.items() if value is not None and value is not False})
        return item

    url = "/" + rel_path
    if type_flag == "manual":
        return [make_item("manual", url)]
    if parts[0] == "conformance-checkers" and type_flag in ("is-valid", "no-valid"):
        return [make_item("conformancechecker", url)]
    if parts[0] == "conformance-checkers":
        return []
    is_webdriver = (
        (parts[0] == "webdriver" and len(parts) > 1)
        or (tuple(parts[:2]) == ("infrastructure", "webdriver") and len(parts) > 2)
    ) and filename not in ("__init__.py", "conftest.py") and filename.endswith(".py")
    if is_webdriver:
        return [make_item("wdspec", url)]
    is_aamtest = "aamtests" in dir_parts and filename not in ("__init__.py", "conftest.py") and filename.endswith(".py")
    if is_aamtest:
        return [make_item("aamtest", url)]
    if type_flag == "visual":
        return [make_item("visual", url)]
    markup = _markup_type(filename)
    if markup is not None and (type_flag == "crash" or "crashtests" in dir_parts):
        return [make_item("crashtest", url)]
    if markup is not None and (type_flag == "print" or "print" in dir_parts):
        return [make_item("print-reftest", url)]
    if "any" in meta_flags and ext == ".js":
        text = (corpus_root / rel_path).read_text(encoding="utf-8", errors="replace")
        metadata = _parse_script_metadata(text, _META_JS_RE)
        globals_value = next((value for key, value in metadata if key == "global"), "")
        variants = _test_variants_from_metadata(metadata)
        items = []
        for suffix, jsshell in sorted(_global_suffixes(globals_value)):
            base = _global_variant_url(rel_path, suffix)
            for variant in variants:
                items.append(
                    make_item(
                        "testharness",
                        "/" + base + variant,
                        jsshell=jsshell,
                        testdriver=None,
                    )
                )
        return items
    if "worker" in meta_flags and ext == ".js":
        text = (corpus_root / rel_path).read_text(encoding="utf-8", errors="replace")
        metadata = _parse_script_metadata(text, _META_JS_RE)
        variants = _test_variants_from_metadata(metadata)
        test_url = rel_path[: -len(".worker.js")] + ".worker.html" if rel_path.endswith(".worker.js") else rel_path.replace(".worker.js", ".worker.html")
        return [make_item("testharness", "/" + test_url + variant) for variant in variants]
    if "window" in meta_flags and ext == ".js":
        text = (corpus_root / rel_path).read_text(encoding="utf-8", errors="replace")
        metadata = _parse_script_metadata(text, _META_JS_RE)
        variants = _test_variants_from_metadata(metadata)
        test_url = rel_path[: -len(".window.js")] + ".window.html" if rel_path.endswith(".window.js") else rel_path.replace(".window.js", ".window.html")
        return [make_item("testharness", "/" + test_url + variant) for variant in variants]
    if "extension" in meta_flags and ext == ".js":
        text = (corpus_root / rel_path).read_text(encoding="utf-8", errors="replace")
        metadata = _parse_script_metadata(text, _META_JS_RE)
        variants = _test_variants_from_metadata(metadata)
        test_url = rel_path[: -len(".extension.js")] + ".extension.html" if rel_path.endswith(".extension.js") else rel_path.replace(".extension.js", ".extension.html")
        return [make_item("testharness", "/" + test_url + variant) for variant in variants]
    if "test262" in dir_parts and ext == ".js":
        text = (corpus_root / rel_path).read_text(encoding="utf-8", errors="replace")
        if text.lstrip().startswith("/*---"):
            return [make_item("test262", url)]
        return []
    if markup is None:
        return []
    parsed = _html_metadata(corpus_root / rel_path)
    if parsed is None:
        return []
    reference = _name_is_reference(rel_path)
    if parsed.css_flags & {"animated", "font", "history", "interact", "paged", "speech", "userstyle"} and not reference:
        return [make_item("manual", url)]
    if parsed.testharness:
        variants = parsed.variants or [""]
        return [make_item("testharness", url + variant, testdriver=parsed.testdriver) for variant in variants]
    if parsed.references:
        variants = parsed.variants or [""]
        return [make_item("reftest", url + variant, testdriver=parsed.testdriver) for variant in variants]
    if markup is not None and parsed.spec_links and not reference and ext in _BUILTIN_MARKUP_EXTENSIONS:
        return [make_item("visual", url)]
    return []


def _candidate_suffix(rel_path: str) -> bool:
    info = _split_name(rel_path)
    ext = info["ext"]
    if ext in _BUILTIN_MARKUP_EXTENSIONS:
        return True
    if ext == ".js":
        meta_flags = info["meta_flags"]
        if any(flag in ("any", "worker", "window", "extension") for flag in meta_flags):
            return True
        if "test262" in _rel_parts(rel_path)[:-1]:
            return True
        return False
    if ext == ".py":
        parts = _rel_parts(rel_path)
        return (
            parts[0] == "webdriver"
            or tuple(parts[:2]) == ("infrastructure", "webdriver")
            or "aamtests" in parts[:-1]
        )
    return False


def _candidate_paths(corpus_root: Path) -> list[str]:
    patterns: list[str] = []
    root = str(corpus_root)
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(name for name in dirnames if name != ".git" and not name.startswith("."))
        rel_dir = os.path.relpath(dirpath, root)
        if rel_dir == ".":
            rel_prefix = ""
        else:
            rel_prefix = rel_dir.replace(os.sep, "/") + "/"
        for filename in sorted(filenames):
            rel_path = rel_prefix + filename
            if _name_is_non_test(rel_path):
                continue
            if not _candidate_suffix(rel_path):
                continue
            patterns.append(rel_path)
    patterns.sort()
    return patterns


def _serialize_official_item(item: Any) -> dict[str, Any] | None:
    item_type = getattr(item, "item_type", None)
    if item_type not in TEST_TYPES:
        return None
    source = getattr(item, "path", "")
    source = source.replace(os.sep, "/")
    url = getattr(item, "url", None)
    if url is None:
        url = "/" + source
    result: dict[str, Any] = {
        "type": item_type,
        "source": source,
        "url": url,
    }
    for attr in ("https", "h2", "subdomain", "websocket_h3", "jsshell", "testdriver", "viewport_size", "dpi", "timeout"):
        value = getattr(item, attr, None)
        if value is not None and value is not False:
            result[attr] = value
    features = getattr(item, "testdriver_features", None)
    if features:
        result["testdriver_features"] = sorted(str(part) for part in features)
    return result


_OFFICIAL_SOURCEFILE: Any = None
_OFFICIAL_ROOT: str = ""


def _official_worker_init(tools_dir: str, corpus_root: str) -> None:
    global _OFFICIAL_SOURCEFILE, _OFFICIAL_ROOT
    if tools_dir not in sys.path:
        sys.path.insert(0, tools_dir)
    import localpaths  # type: ignore  # noqa: F401
    from manifest.sourcefile import SourceFile  # type: ignore

    _OFFICIAL_SOURCEFILE = SourceFile
    _OFFICIAL_ROOT = corpus_root


def _official_worker_batch(batch: list[str]) -> tuple[list[dict[str, Any]], int, int, list[dict[str, str]]]:
    items: list[dict[str, Any]] = []
    support = 0
    spec = 0
    errors: list[dict[str, str]] = []
    for rel_path in batch:
        try:
            source = _OFFICIAL_SOURCEFILE(_OFFICIAL_ROOT, rel_path, "/")
            item_type, manifest_items = source.manifest_items()
            if item_type == "support":
                support += 1
                continue
            if item_type == "spec":
                spec += 1
                continue
            for item in manifest_items:
                serialized = _serialize_official_item(item)
                if serialized is not None:
                    items.append(serialized)
                else:
                    support += 1
        except Exception as error:  # classification failures are surfaced, never dropped
            errors.append({"path": rel_path, "error": f"{type(error).__name__}: {error}"})
    return items, support, spec, errors


def classify_corpus(
    corpus_root: Path,
    *,
    classifier: str = "auto",
    jobs: int | None = None,
) -> dict[str, Any]:
    """Return the full item inventory and top-level directory breakdown."""
    corpus_root = Path(corpus_root)
    if not corpus_root.is_dir():
        raise InventoryError(f"WPT corpus root does not exist: {corpus_root}")
    tools_dir = corpus_root / "tools"
    official_available = (tools_dir / "localpaths.py").is_file() and (
        tools_dir / "manifest" / "sourcefile.py"
    ).is_file()
    chosen = classifier
    if classifier == "auto":
        chosen = "wpt-manifest" if official_available else "builtin"
    if chosen == "wpt-manifest" and not official_available:
        raise InventoryError("wpt-manifest classifier requested but corpus tools/manifest is absent")
    if chosen not in ("wpt-manifest", "builtin"):
        raise InventoryError(f"unknown classifier '{classifier}'")

    candidates = _candidate_paths(corpus_root)
    items: list[dict[str, Any]] = []
    errors: list[dict[str, str]] = []
    support_count = 0
    spec_count = 0

    if chosen == "wpt-manifest":
        worker_count = jobs or max(1, min(12, os.cpu_count() or 1))
        batch_size = 500
        batches = [candidates[index : index + batch_size] for index in range(0, len(candidates), batch_size)]
        try:
            import multiprocessing

            context = multiprocessing.get_context("fork")
            with ProcessPoolExecutor(
                max_workers=worker_count,
                mp_context=context,
                initializer=_official_worker_init,
                initargs=(str(tools_dir), str(corpus_root)),
            ) as pool:
                for batch_items, batch_support, batch_spec, batch_errors in pool.map(
                    _official_worker_batch, batches
                ):
                    items.extend(batch_items)
                    support_count += batch_support
                    spec_count += batch_spec
                    errors.extend(batch_errors)
        except (ImportError, OSError) as setup_error:
            raise InventoryError(
                f"cannot initialize WPT manifest classifier: {type(setup_error).__name__}: {setup_error}"
            ) from setup_error
    else:
        for rel_path in candidates:
            try:
                produced = _builtin_classify(corpus_root, rel_path)
                items.extend(produced)
                if not produced:
                    support_count += 1
            except Exception as error:
                errors.append({"path": rel_path, "error": f"{type(error).__name__}: {error}"})

    # Stable item identity: type + manifest URL + source path.
    deduplicated: dict[tuple[str, str, str], dict[str, Any]] = {}
    for item in items:
        key = (str(item["type"]), str(item["url"]), str(item["source"]))
        deduplicated[key] = item
    ordered_items = [deduplicated[key] for key in sorted(deduplicated)]

    all_top_dirs = sorted(
        entry.name
        for entry in corpus_root.iterdir()
        if entry.is_dir() and not entry.name.startswith(".")
    )
    by_dir_type: dict[str, Counter[str]] = defaultdict(Counter)
    for item in ordered_items:
        parts = _rel_parts(item["source"])
        top = parts[0] if len(parts) > 1 else "."
        by_dir_type[top][item["type"]] += 1
    test_dirs = sorted(by_dir_type)
    type_counts = Counter(item["type"] for item in ordered_items)
    digest_basis = "\n".join(
        f"{item['type']}\t{item['url']}\t{item['source']}" for item in ordered_items
    )
    result = {
        "schema": "aux-engine/conformance/wpt-inventory/1",
        "classifier": chosen,
        "corpus_root": str(corpus_root),
        "candidate_files": len(candidates),
        "item_count": len(ordered_items),
        "type_counts": dict(sorted(type_counts.items())),
        "all_top_level_directories": all_top_dirs,
        "standard_top_level_directories": test_dirs,
        "non_test_directories": sorted(set(all_top_dirs) - set(test_dirs)),
        "by_directory": {
            directory: dict(sorted(counts.items()))
            for directory, counts in sorted(by_dir_type.items())
        },
        "items_digest": hashlib.sha256(digest_basis.encode("utf-8")).hexdigest(),
        "support_files_classified": support_count,
        "spec_items_classified": spec_count,
        "classification_errors": sorted(errors, key=lambda row: (row["path"], row["error"])),
        "items": ordered_items,
    }
    return result


def parse_exclusions(path: Path) -> dict[str, Any]:
    """Parse the audited `wpt-exclusions.toml` manifest without editing it."""
    text = Path(path).read_text(encoding="utf-8")
    entries: list[dict[str, str]] = []
    schema_version: int | None = None
    current: dict[str, str] | None = None
    for line_number, raw_line in enumerate(text.splitlines(), 1):
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line == "[[exclusion]]":
            if current is not None:
                raise InventoryError(f"{path}:{line_number}: unterminated exclusion entry")
            current = {}
            continue
        if "=" not in line:
            raise InventoryError(f"{path}:{line_number}: expected key = value")
        key, raw_value = (part.strip() for part in line.split("=", 1))
        if raw_value.startswith('"') and raw_value.endswith('"'):
            value = raw_value[1:-1]
        else:
            value = raw_value
        if current is None:
            if key == "schema_version":
                try:
                    schema_version = int(value)
                except ValueError as error:
                    raise InventoryError(f"{path}:{line_number}: invalid schema_version") from error
            continue
        current[key] = value
        if "directory" in current and "reason" in current:
            entries.append({"directory": current["directory"], "reason": current["reason"]})
            current = None
    if current is not None:
        raise InventoryError(f"{path}: incomplete exclusion entry")
    if schema_version != 1:
        raise InventoryError(f"{path}: expected schema_version = 1")
    directories = [entry["directory"] for entry in entries]
    if len(set(directories)) != len(directories):
        raise InventoryError(f"{path}: duplicate exclusion directory")
    for entry in entries:
        if not entry["directory"] or not entry["reason"]:
            raise InventoryError(f"{path}: exclusion entry missing directory or reason")
    return {
        "schema_version": schema_version,
        "entries": sorted(entries, key=lambda entry: entry["directory"]),
        "directories": sorted(directories),
        "sha256": hashlib.sha256(text.encode("utf-8")).hexdigest(),
    }


def load_exclusions(
    corpus_root: Path,
    exclusions_path: Path,
    inventory: dict[str, Any],
) -> dict[str, Any]:
    parsed = parse_exclusions(exclusions_path)
    inventory_dirs = set(inventory["all_top_level_directories"])
    missing = [directory for directory in parsed["directories"] if directory not in inventory_dirs]
    included_dirs = [
        directory
        for directory in inventory["standard_top_level_directories"]
        if directory not in parsed["directories"]
    ]
    excluded_items = sum(
        sum(counts.values())
        for directory, counts in inventory["by_directory"].items()
        if directory in parsed["directories"]
    )
    excluded_items = int(excluded_items)
    included_items = inventory["item_count"] - excluded_items
    per_directory: dict[str, dict[str, Any]] = {}
    for directory in inventory["standard_top_level_directories"]:
        counts = inventory["by_directory"].get(directory, {})
        excluded = directory in parsed["directories"]
        per_directory[directory] = {
            "excluded": excluded,
            "total": sum(counts.values()),
            "types": dict(sorted(counts.items())),
        }
    return {
        "exclusion_manifest": parsed,
        "excluded_directories": parsed["directories"],
        "included_directories": included_dirs,
        "missing_exclusion_directories": sorted(missing),
        "excluded_items": excluded_items,
        "included_items": included_items,
        "per_directory": per_directory,
    }


def summarize_inventory(
    inventory: dict[str, Any],
    exclusions: dict[str, Any],
) -> dict[str, Any]:
    type_totals = Counter(inventory["type_counts"])
    excluded_type_counts: Counter[str] = Counter()
    included_type_counts: Counter[str] = Counter()
    excluded_dirs = set(exclusions["excluded_directories"])
    for directory, counts in inventory["by_directory"].items():
        target = excluded_type_counts if directory in excluded_dirs else included_type_counts
        target.update(counts)
    return {
        "schema": "aux-engine/conformance/wpt-denominator/1",
        "classifier": inventory["classifier"],
        "corpus_root": inventory["corpus_root"],
        "corpus_revision": inventory.get("corpus_revision"),
        "items_digest": inventory["items_digest"],
        "whole_corpus": {
            "all_top_level_directories": len(inventory["all_top_level_directories"]),
            "standard_top_level_directories": len(inventory["standard_top_level_directories"]),
            "standard_directories": inventory["standard_top_level_directories"],
            "non_test_directories": inventory["non_test_directories"],
            "test_items": inventory["item_count"],
            "by_type": dict(sorted(type_totals.items())),
        },
        "exclusions": {
            "manifest_sha256": exclusions["exclusion_manifest"]["sha256"],
            "excluded_directories": exclusions["excluded_directories"],
            "excluded_items": exclusions["excluded_items"],
            "excluded_by_type": dict(sorted(excluded_type_counts.items())),
        },
        "included": {
            "directories": exclusions["included_directories"],
            "test_items": exclusions["included_items"],
            "by_type": dict(sorted(included_type_counts.items())),
        },
        "per_directory": exclusions["per_directory"],
        "support_files_classified": inventory["support_files_classified"],
        "spec_items_classified": inventory["spec_items_classified"],
        "classification_errors": inventory["classification_errors"],
    }


def _corpus_revision(corpus_root: Path) -> str | None:
    git_dir = corpus_root / ".git"
    if not git_dir.exists():
        # Worktrees/copies may still have a git file.
        if not (corpus_root / ".git").is_file():
            return None
    head = corpus_root / ".git" / "HEAD"
    try:
        if head.is_file():
            text = head.read_text(encoding="utf-8").strip()
            if text.startswith("ref: "):
                ref_path = corpus_root / ".git" / text[5:].strip()
                if ref_path.is_file():
                    return ref_path.read_text(encoding="utf-8").strip()
            elif re.fullmatch(r"[0-9a-f]{40}", text):
                return text
    except OSError:
        pass
    return None


def discover(
    corpus_root: Path,
    exclusions_path: Path,
    *,
    classifier: str = "auto",
    jobs: int | None = None,
    include_items: bool = False,
) -> dict[str, Any]:
    inventory = classify_corpus(corpus_root, classifier=classifier, jobs=jobs)
    inventory["corpus_revision"] = _corpus_revision(Path(corpus_root))
    exclusions = load_exclusions(Path(corpus_root), Path(exclusions_path), inventory)
    summary = summarize_inventory(inventory, exclusions)
    summary["exclusion_notes"] = exclusions["exclusion_manifest"]["entries"]
    if include_items:
        summary["items"] = inventory["items"]
    return summary


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--corpus-root", default=".corpora/wpt")
    parser.add_argument("--exclusions", default="wpt-exclusions.toml")
    parser.add_argument("--out", default="")
    parser.add_argument("--classifier", choices=("auto", "wpt-manifest", "builtin"), default="auto")
    parser.add_argument("--jobs", type=int, default=0)
    parser.add_argument("--include-items", action="store_true")
    args = parser.parse_args(argv)
    try:
        summary = discover(
            Path(args.corpus_root),
            Path(args.exclusions),
            classifier=args.classifier,
            jobs=args.jobs or None,
            include_items=args.include_items,
        )
    except (InventoryError, OSError, ValueError) as error:
        print(f"wpt-inventory: {error}", file=sys.stderr)
        return 2
    text = json.dumps(summary, indent=2, sort_keys=True) + "\n"
    if args.out:
        out_path = Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(text)
    whole = summary["whole_corpus"]
    included = summary["included"]
    exclusions = summary["exclusions"]
    print(
        "wpt-inventory: "
        f"{whole['test_items']} test items in {whole['standard_top_level_directories']} standard directories "
        f"({len(exclusions['excluded_directories'])} excluded, {exclusions['excluded_items']} excluded items, "
        f"{included['test_items']} included items), classifier={summary['classifier']}",
        file=sys.stderr,
    )
    if summary["classification_errors"]:
        print(
            f"wpt-inventory: {len(summary['classification_errors'])} classification errors",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
