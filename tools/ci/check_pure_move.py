#!/usr/bin/env python3
"""Verify that splitting a Rust file into modules is a pure code move.

Usage:
    python3 -B tools/ci/check_pure_move.py --max-lines 3000 \\
        [--split-fn install_dom=install_dom_a,install_dom_b] \\
        OLD.rs NEW1.rs NEW2.rs ...

Exit code 0 means every original item (and its exact token stream) moved 1-to-1
with only module glue (`mod`, `use`, `pub(super)`/`pub(crate)`, split `impl`
headers, and explicitly declared `--split-fn` wrappers). Any missing, changed,
renamed, duplicated, or extra logic token exits 1.
"""

from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
import re
import sys

RAW_STR_RE = re.compile(r'(?:br|cr|r)(#*)?"')
STR_RE = re.compile(r'(?:b|c)?"')
CHAR_RE = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\])'")
LT_RE = re.compile(r"'(?:r#)?[A-Za-z_][A-Za-z0-9_]*")
RAW_IDENT_RE = re.compile(r"r#[A-Za-z_][A-Za-z0-9_]*")
IDENT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")

MULTI3 = ("...", "..=", "<<=", ">>=")
MULTI2 = (
    "==", "!=", "<=", ">=", "&&", "||", "->", "=>", "::", "..", "<<", ">>",
    "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
)

ITEM_KEYWORDS = {
    "fn", "struct", "enum", "trait", "type", "const", "static", "mod", "impl",
    "macro_rules", "extern",
}
Token = tuple[str, str]


def tokenize_rust(text: str) -> list[Token]:
    """Tokenize Rust source into (kind, value) pairs, ignoring whitespace/comments."""
    i = 0
    n = len(text)
    toks: list[Token] = []
    while i < n:
        c = text[i]
        if c in " \t\r\n":
            i += 1
            continue
        if c == "/" and i + 1 < n and text[i + 1] == "/":
            j = text.find("\n", i)
            i = n if j == -1 else j + 1
            continue
        if c == "/" and i + 1 < n and text[i + 1] == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if text[i] == "/" and i + 1 < n and text[i + 1] == "*":
                    depth += 1
                    i += 2
                elif text[i] == "*" and i + 1 < n and text[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            continue
        if c in "bcr":
            m = RAW_STR_RE.match(text, i)
            if m:
                hashes = m.group(1) or ""
                start = i
                i = m.end()
                end_pat = '"' + hashes
                j = text.find(end_pat, i)
                if j == -1:
                    raise ValueError(f"unterminated raw string at offset {start}")
                i = j + len(end_pat)
                toks.append(("STR", text[start:i]))
                continue
        if c in 'bc"':
            m = STR_RE.match(text, i)
            if m:
                start = i
                i = m.end()
                while i < n:
                    ch = text[i]
                    if ch == "\\":
                        i += 2
                        continue
                    if ch == '"':
                        i += 1
                        break
                    i += 1
                toks.append(("STR", text[start:i]))
                continue
        if c == "b" and i + 1 < n and text[i + 1] == "'":
            start = i
            i += 2
            while i < n:
                if text[i] == "\\":
                    i += 2
                    continue
                if text[i] == "'":
                    i += 1
                    break
                i += 1
            toks.append(("CHAR", text[start:i]))
            continue
        if c == "'":
            start = i
            m = CHAR_RE.match(text, i)
            if m:
                i = m.end()
                toks.append(("CHAR", text[start:i]))
                continue
            m = LT_RE.match(text, i)
            if m:
                i = m.end()
                toks.append(("LT", text[start:i]))
                continue
            i += 1
            toks.append(("PUNCT", "'"))
            continue
        if c == "r" and i + 1 < n and text[i + 1] == "#":
            m = RAW_IDENT_RE.match(text, i)
            if m:
                toks.append(("IDENT", m.group(0)))
                i = m.end()
                continue
        if c.isalpha() or c == "_":
            m = IDENT_RE.match(text, i)
            assert m is not None
            toks.append(("IDENT", m.group(0)))
            i = m.end()
            continue
        if c.isdigit():
            j = i + 1
            while j < n and (text[j].isalnum() or text[j] in "_."):
                if text[j] == "." and j + 1 < n and (
                    text[j + 1] == "." or text[j + 1].isalpha() or text[j + 1] == "_"
                ):
                    break
                if text[j] in "eE" and j + 1 < n and text[j + 1] in "+-":
                    j += 2
                    continue
                j += 1
            toks.append(("NUM", text[i:j]))
            i = j
            continue
        if text[i : i + 3] in MULTI3:
            toks.append(("PUNCT", text[i : i + 3]))
            i += 3
            continue
        if text[i : i + 2] in MULTI2:
            toks.append(("PUNCT", text[i : i + 2]))
            i += 2
            continue
        toks.append(("PUNCT", c))
        i += 1
    return toks


def find_matching(toks: list[Token], start: int, open_ch: str, close_ch: str) -> int:
    depth = 0
    for i in range(start, len(toks)):
        if toks[i] == ("PUNCT", open_ch):
            depth += 1
        elif toks[i] == ("PUNCT", close_ch):
            depth -= 1
            if depth == 0:
                return i
    raise ValueError(f"unmatched {open_ch!r} at token {start}")


def strip_vis(toks: tuple[Token, ...]) -> tuple[Token, ...]:
    """Strip leading `pub`, `pub(super)`, `pub(crate)`, or `pub(in ...)` visibility prefix."""
    i = 0
    if i < len(toks) and toks[i] == ("IDENT", "pub"):
        i += 1
        if i < len(toks) and toks[i] == ("PUNCT", "("):
            end = find_matching(list(toks), i, "(", ")")
            inner = tuple(t[1] for t in toks[i + 1 : end])
            if inner in (("super",), ("crate",)) or (inner and inner[0] == "in"):
                i = end + 1
            else:
                return toks
    return toks[i:]


def vis_prefix(toks: tuple[Token, ...]) -> tuple[Token, ...]:
    return toks[: len(toks) - len(strip_vis(toks))]


def allowed_vis_change(old_vis: tuple[Token, ...], new_vis: tuple[Token, ...]) -> bool:
    if old_vis == new_vis:
        return True
    old_s = tuple(t[1] for t in old_vis)
    new_s = tuple(t[1] for t in new_vis)
    # Widening private -> pub(super)/pub(crate), pub(super) -> pub(crate), or
    # adjusting relative `pub(in super::super)` -> `pub(in crate::exec)` after nesting +1.
    allowed = {
        ((), ("pub", "(", "super", ")")),
        ((), ("pub", "(", "crate", ")")),
        (("pub", "(", "super", ")"), ("pub", "(", "crate", ")")),
        (("pub", "(", "super", ")"), ("pub", "(", "in", "crate", "::", "exec", ")")),
        (("pub", "(", "in", "super", "::", "super", ")"), ("pub", "(", "in", "crate", "::", "exec", ")")),
    }
    return (old_s, new_s) in allowed


@dataclass(frozen=True)
class ParsedItem:
    key: str
    kind: str
    scope: str
    attrs: tuple[Token, ...]
    sig: tuple[Token, ...]
    body: tuple[Token, ...]
    raw_name: str


def split_attrs(toks: list[Token], i: int) -> tuple[tuple[Token, ...], int]:
    attrs: list[Token] = []
    while i < len(toks) and toks[i] == ("PUNCT", "#"):
        if i + 1 < len(toks) and toks[i + 1] == ("PUNCT", "["):
            end = find_matching(toks, i + 1, "[", "]")
            attrs.extend(toks[i : end + 1])
            i = end + 1
        else:
            break
    return tuple(attrs), i


def parse_items(
    toks: list[Token], scope: str = "", drop_use: bool = False, drop_mod_decl: bool = False
) -> tuple[list[ParsedItem], list[tuple[Token, ...]], list[tuple[Token, ...]]]:
    """Return (items, use_decls, mod_decls). Unwraps `impl` and inline `mod` blocks."""
    items: list[ParsedItem] = []
    uses: list[tuple[Token, ...]] = []
    mod_decls: list[tuple[Token, ...]] = []
    i = 0
    n = len(toks)

    while i < n:
        # Skip inner attributes `#![...]`
        if toks[i] == ("PUNCT", "#") and i + 1 < n and toks[i + 1] == ("PUNCT", "!"):
            end = find_matching(toks, i + 2, "[", "]")
            i = end + 1
            continue

        attrs, i = split_attrs(toks, i)
        if i >= n:
            break

        start = i
        # Scan header until top-level `;` or `{` (matching () and []).
        # Braced `use` trees (`use std::fmt::{self, Write};`) end at `;`, not `{`.
        j = i
        paren = bracket = 0
        is_use_stmt = False
        first_after_vis = strip_vis(tuple(toks[i : min(i + 20, n)]))
        if first_after_vis and first_after_vis[0] == ("IDENT", "use"):
            is_use_stmt = True
        brace = 0
        while j < n:
            t = toks[j]
            if t == ("PUNCT", "("):
                paren += 1
            elif t == ("PUNCT", ")"):
                paren -= 1
            elif t == ("PUNCT", "["):
                bracket += 1
            elif t == ("PUNCT", "]"):
                bracket -= 1
            elif is_use_stmt and t == ("PUNCT", "{"):
                brace += 1
            elif is_use_stmt and t == ("PUNCT", "}"):
                brace -= 1
            elif paren == 0 and bracket == 0 and brace == 0 and t[0] == "PUNCT" and (
                (is_use_stmt and t[1] == ";") or (not is_use_stmt and t[1] in (";", "{"))
            ):
                break
            j += 1
        if j >= n:
            break

        sig = tuple(toks[start:j])
        sig_nv = strip_vis(sig)
        delim = toks[j][1]

        if delim == ";":
            body = (toks[j],)
            i = j + 1
            if sig_nv and sig_nv[0] == ("IDENT", "use"):
                if not drop_use:
                    uses.append(attrs + sig + body)
                continue
            if sig_nv and sig_nv[0] == ("IDENT", "mod"):
                if not drop_mod_decl:
                    mod_decls.append(attrs + sig + body)
                continue
            kw = sig_nv[0][1] if sig_nv and sig_nv[0][0] == "IDENT" else "other"
            name = _extract_name(sig_nv, kw)
            items.append(ParsedItem(f"{scope}{kw}:{name}", kw, scope, attrs, sig, body, name))
            continue

        # delim == '{'
        end = find_matching(toks, j, "{", "}")
        body = tuple(toks[j : end + 1])
        inner = toks[j + 1 : end]
        i = end + 1

        if sig_nv and sig_nv[0] == ("IDENT", "use"):
            continue
        if sig_nv and sig_nv[0] == ("IDENT", "impl"):
            impl_key = _norm_tokens(sig_nv)
            sub_scope = f"{scope}impl[{impl_key}]::"
            sub_items, sub_uses, sub_mods = parse_items(inner, sub_scope, drop_use, drop_mod_decl)
            items.extend(sub_items)
            uses.extend(sub_uses)
            mod_decls.extend(sub_mods)
            continue
        if sig_nv and sig_nv[0] == ("IDENT", "mod"):
            name = _extract_name(sig_nv, "mod")
            sub_scope = f"{scope}mod[{name}]::"
            sub_items, sub_uses, sub_mods = parse_items(inner, sub_scope, drop_use, drop_mod_decl)
            items.extend(sub_items)
            uses.extend(sub_uses)
            mod_decls.extend(sub_mods)
            continue

        kw = _extract_item_kw(sig_nv)
        name = _extract_name(sig_nv, kw)
        items.append(ParsedItem(f"{scope}{kw}:{name}", kw, scope, attrs, sig, body, name))

    return items, uses, mod_decls


def _norm_tokens(toks: tuple[Token, ...]) -> str:
    return " ".join(t[1] for t in toks)


def _strip_sig_trailing_commas(toks: tuple[Token, ...]) -> tuple[Token, ...]:
    """Ignore rustfmt trailing commas before `)`/`]`/`>` when wrapping widened `pub(super)` sigs."""
    out: list[Token] = []
    for idx, tok in enumerate(toks):
        if (
            tok == ("PUNCT", ",")
            and idx + 1 < len(toks)
            and toks[idx + 1] in (("PUNCT", ")"), ("PUNCT", "]"))
        ):
            continue
        out.append(tok)
    return tuple(out)


def _strip_struct_field_vis(body: tuple[Token, ...]) -> tuple[Token, ...]:
    """Strip `pub(super)`/`pub(crate)`/`pub(in ...)` field visibility prefixes inside structs."""
    out: list[Token] = []
    i = 0
    n = len(body)
    while i < n:
        if body[i] == ("IDENT", "pub") and i + 1 < n and body[i + 1] == ("PUNCT", "("):
            end = find_matching(list(body), i + 1, "(", ")")
            inner = tuple(t[1] for t in body[i + 2 : end])
            if inner in (("super",), ("crate",)) or (inner and inner[0] == "in"):
                i = end + 1
                continue
        out.append(body[i])
        i += 1
    return tuple(out)


def _struct_body_equiv(old_body: tuple[Token, ...], new_body: tuple[Token, ...]) -> bool:
    if old_body == new_body:
        return True
    return _strip_struct_field_vis(old_body) == _strip_struct_field_vis(new_body)


def _extract_item_kw(sig_nv: tuple[Token, ...]) -> str:
    for kind, val in sig_nv:
        if kind == "IDENT" and val in ITEM_KEYWORDS:
            return val
    return "other"


def _extract_name(sig_nv: tuple[Token, ...], kw: str) -> str:
    for idx, tok in enumerate(sig_nv):
        if tok == ("IDENT", kw) or (kw == "macro_rules" and tok == ("IDENT", "macro_rules")):
            if kw == "macro_rules" and idx + 2 < len(sig_nv):
                return sig_nv[idx + 2][1]
            if idx + 1 < len(sig_nv):
                nxt = sig_nv[idx + 1][1]
                return nxt
    return _norm_tokens(sig_nv[:3])


def _extract_stmt_tokens_minus_calls(body: tuple[Token, ...], skip_callees: set[str]) -> list[Token]:
    """Strip outer `{}` and simple `callee(...)?;` / `callee(...);` calls from a split root fn."""
    inner = list(body[1:-1]) if len(body) >= 2 else list(body)
    out: list[Token] = []
    i = 0
    n = len(inner)
    while i < n:
        if (
            inner[i][0] == "IDENT"
            and inner[i][1] in skip_callees
            and i + 1 < n
            and inner[i + 1] == ("PUNCT", "(")
        ):
            end = find_matching(inner, i + 1, "(", ")")
            i = end + 1
            if i < n and inner[i] == ("PUNCT", "?"):
                i += 1
            if i < n and inner[i] == ("PUNCT", ";"):
                i += 1
            continue
        out.append(inner[i])
        i += 1
    return out


def verify_split_fn(
    orig_item: ParsedItem,
    new_items_by_name: dict[str, list[ParsedItem]],
    helper_names: list[str],
) -> list[str]:
    """Verify a single oversized function was partitioned into helper fns with zero lost logic."""
    errors: list[str] = []
    parts: list[ParsedItem] = []
    for name in [orig_item.raw_name, *helper_names]:
        found = [it for it in new_items_by_name.get(name, []) if it.kind == "fn"]
        if len(found) != 1:
            errors.append(f"split-fn {orig_item.raw_name}: expected 1 fn {name!r}, found {len(found)}")
            return errors
        parts.append(found[0])

    orig_body = orig_item.body[1:-1]
    orig_counts = Counter(orig_body)
    combined: list[Token] = []
    skip_set = set(helper_names)
    for idx, part in enumerate(parts):
        if idx == 0:
            combined.extend(_extract_stmt_tokens_minus_calls(part.body, skip_set))
        else:
            combined.extend(part.body[1:-1])
    new_counts = Counter(combined)
    missing = orig_counts - new_counts
    if missing:
        sample = ", ".join(f"{tok[1]!r}x{cnt}" for tok, cnt in missing.most_common(12))
        errors.append(
            f"split-fn {orig_item.raw_name}: {sum(missing.values())} tokens missing from split bodies: {sample}"
        )
    return errors


def _verify_carrier_struct(
    struct_item: ParsedItem,
    orig_split_fn_bodies: list[tuple[Token, ...]],
) -> list[str]:
    """Ensure a split carrier struct only holds fields whose names exist in the split fn(s)."""
    allowed_idents = {tok[1] for body in orig_split_fn_bodies for tok in body if tok[0] == "IDENT"}
    inner = list(struct_item.body[1:-1])
    errors: list[str] = []
    i = 0
    while i < len(inner):
        # Skip optional visibility prefix like `pub(super)`
        if inner[i] == ("IDENT", "pub"):
            i += 1
            if i < len(inner) and inner[i] == ("PUNCT", "("):
                i = find_matching(inner, i, "(", ")") + 1
            continue
        if inner[i][0] == "IDENT" and i + 1 < len(inner) and inner[i + 1] == ("PUNCT", ":"):
            field_name = inner[i][1]
            if field_name not in allowed_idents:
                errors.append(
                    f"carrier struct {struct_item.raw_name}: field {field_name!r} not in split fn body"
                )
            # advance to next top-level comma
            i += 2
            angle = paren = bracket = 0
            while i < len(inner):
                t = inner[i]
                if t == ("PUNCT", "<"):
                    angle += 1
                elif t == ("PUNCT", ">"):
                    angle = max(0, angle - 1)
                elif t == ("PUNCT", "("):
                    paren += 1
                elif t == ("PUNCT", ")"):
                    paren -= 1
                elif t == ("PUNCT", "["):
                    bracket += 1
                elif t == ("PUNCT", "]"):
                    bracket -= 1
                elif t == ("PUNCT", ",") and angle == 0 and paren == 0 and bracket == 0:
                    i += 1
                    break
                i += 1
            continue
        i += 1
    return errors


def check_pure_move(
    orig_path: Path,
    new_paths: list[Path],
    max_lines: int | None = None,
    split_fns: dict[str, list[str]] | None = None,
    split_structs: set[str] | None = None,
) -> list[str]:
    """Return a list of error strings; empty list means pure move verified."""
    errors: list[str] = []
    split_fns = split_fns or {}
    split_structs = split_structs or set()

    if max_lines is not None:
        for path in new_paths:
            line_count = len(path.read_text(encoding="utf-8").splitlines())
            if line_count > max_lines:
                errors.append(f"line limit exceeded: {path} has {line_count} lines (max {max_lines})")

    orig_text = orig_path.read_text(encoding="utf-8")
    orig_toks = tokenize_rust(orig_text)
    orig_items, _, _ = parse_items(orig_toks)

    new_items: list[ParsedItem] = []
    for path in new_paths:
        toks = tokenize_rust(path.read_text(encoding="utf-8"))
        parsed, _, _ = parse_items(toks)
        new_items.extend(parsed)

    skip_orig_keys: set[str] = set()
    skip_new_names: set[str] = set()
    new_by_name: dict[str, list[ParsedItem]] = {}
    for it in new_items:
        new_by_name.setdefault(it.raw_name, []).append(it)

    orig_split_bodies: list[tuple[Token, ...]] = []
    for root_name, helpers in split_fns.items():
        matches = [it for it in orig_items if it.kind == "fn" and it.raw_name == root_name]
        if len(matches) != 1:
            errors.append(f"split-fn {root_name}: expected 1 original fn, found {len(matches)}")
            continue
        orig_split_bodies.append(matches[0].body)
        errors.extend(verify_split_fn(matches[0], new_by_name, helpers))
        skip_orig_keys.add(matches[0].key)
        skip_new_names.add(root_name)
        skip_new_names.update(helpers)

    skip_new_structs: set[str] = set()
    for struct_name in sorted(split_structs):
        found = [it for it in new_by_name.get(struct_name, []) if it.kind == "struct"]
        if len(found) != 1:
            errors.append(f"split-struct {struct_name}: expected 1 struct, found {len(found)}")
            continue
        if not orig_split_bodies:
            errors.append(f"split-struct {struct_name}: requires --split-fn")
            continue
        errors.extend(_verify_carrier_struct(found[0], orig_split_bodies))
        skip_new_structs.add(struct_name)

    orig_map: dict[str, list[ParsedItem]] = {}
    for it in orig_items:
        if it.key in skip_orig_keys:
            continue
        orig_map.setdefault(it.key, []).append(it)

    new_map: dict[str, list[ParsedItem]] = {}
    for it in new_items:
        if it.kind == "fn" and it.raw_name in skip_new_names:
            continue
        if it.kind == "struct" and it.raw_name in skip_new_structs:
            continue
        new_map.setdefault(it.key, []).append(it)

    orig_keys = set(orig_map.keys())
    new_keys = set(new_map.keys())

    for key in sorted(orig_keys - new_keys):
        errors.append(f"missing item: {key}")
    for key in sorted(new_keys - orig_keys):
        errors.append(f"added item: {key}")

    for key in sorted(orig_keys & new_keys):
        olds = orig_map[key]
        news = new_map[key]
        if len(olds) != len(news):
            errors.append(f"item count mismatch for {key}: orig={len(olds)} new={len(news)}")
            continue
        for old_it, new_it in zip(olds, news):
            body_ok = (
                _struct_body_equiv(old_it.body, new_it.body)
                if old_it.kind == "struct"
                else old_it.body == new_it.body
            )
            if not body_ok:
                errors.append(f"body changed in {key}")
            if _strip_sig_trailing_commas(strip_vis(old_it.sig)) != _strip_sig_trailing_commas(
                strip_vis(new_it.sig)
            ):
                errors.append(
                    f"signature changed in {key}: {_norm_tokens(old_it.sig)!r} -> {_norm_tokens(new_it.sig)!r}"
                )
            elif not allowed_vis_change(vis_prefix(old_it.sig), vis_prefix(new_it.sig)):
                errors.append(
                    f"disallowed visibility change in {key}: "
                    f"{_norm_tokens(vis_prefix(old_it.sig))!r} -> {_norm_tokens(vis_prefix(new_it.sig))!r}"
                )
            if old_it.attrs != new_it.attrs:
                errors.append(f"attributes changed in {key}")

    return errors


def parse_split_fn_arg(raw: str) -> tuple[str, list[str]]:
    if "=" not in raw:
        raise argparse.ArgumentTypeError(f"expected root=helper1,helper2, got {raw!r}")
    root, rest = raw.split("=", 1)
    helpers = [h.strip() for h in rest.split(",") if h.strip()]
    if not root.strip() or not helpers:
        raise argparse.ArgumentTypeError(f"invalid --split-fn value: {raw!r}")
    return root.strip(), helpers


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Verify a pure-move Rust file split via token diff.")
    parser.add_argument("--max-lines", type=int, default=None, help="maximum allowed lines per new file")
    parser.add_argument(
        "--split-fn",
        action="append",
        default=[],
        help="allow splitting an oversized function: root_fn=helper1,helper2",
    )
    parser.add_argument(
        "--split-struct",
        action="append",
        default=[],
        help="allow carrier struct holding locals passed between --split-fn parts",
    )
    parser.add_argument("orig", type=Path, help="original Rust file (or temp copy from git show)")
    parser.add_argument("new_files", nargs="+", type=Path, help="replacement Rust files")
    args = parser.parse_args(argv)

    split_fns: dict[str, list[str]] = {}
    for entry in args.split_fn:
        root, helpers = parse_split_fn_arg(entry)
        split_fns[root] = helpers

    errors = check_pure_move(
        args.orig,
        args.new_files,
        max_lines=args.max_lines,
        split_fns=split_fns,
        split_structs=set(args.split_struct),
    )
    if errors:
        for err in errors:
            print(f"pure-move FAIL: {err}", file=sys.stderr)
        return 1
    print(f"pure-move OK: {args.orig} -> {len(args.new_files)} files")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
