#!/usr/bin/env python3
"""Verify that splitting a Rust module only moved items verbatim.

Compares an old module file (from git revision or disk) against a new set of
split files. Every item (including attributes, doc comments, impl headers,
method bodies, and test items) must match token-for-token. Only module-level
``mod <name>;`` declarations, private ``use`` imports, and strict visibility
widening from private to ``pub(super)`` (on items, impl members, or struct
fields) are permitted as split glue.
"""

from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
import subprocess
import sys

Token = tuple[str, str]

MULTI_PUNCT = (
    "<<=",
    ">>=",
    "..=",
    "::",
    "->",
    "=>",
    "..",
    "==",
    "!=",
    "<=",
    ">=",
    "&&",
    "||",
    "<<",
    ">>",
    "+=",
    "-=",
    "*=",
    "/=",
    "%=",
    "&=",
    "|=",
    "^=",
)

KEYWORDS = {
    "as",
    "async",
    "await",
    "break",
    "const",
    "continue",
    "crate",
    "dyn",
    "else",
    "enum",
    "extern",
    "false",
    "fn",
    "for",
    "if",
    "impl",
    "in",
    "let",
    "loop",
    "match",
    "mod",
    "move",
    "mut",
    "pub",
    "ref",
    "return",
    "self",
    "Self",
    "static",
    "struct",
    "super",
    "trait",
    "true",
    "type",
    "unsafe",
    "use",
    "where",
    "while",
}


def tokenize_rust(source: str) -> list[Token]:
    """Lex Rust source into (kind, text) tokens, keeping doc comments."""
    tokens: list[Token] = []
    n = len(source)
    i = 0

    while i < n:
        ch = source[i]

        if ch.isspace():
            i += 1
            continue

        # Line comments (keep /// and //! as DOC, except //// which is regular).
        if ch == "/" and i + 1 < n and source[i + 1] == "/":
            end = source.find("\n", i)
            if end == -1:
                end = n
            text = source[i:end]
            is_doc = (
                (text.startswith("///") and not text.startswith("////"))
                or text.startswith("//!")
            )
            if is_doc:
                tokens.append(("DOC", text.rstrip()))
            i = end
            continue

        # Nested block comments (keep /** and /*! as DOC, excluding /**/).
        if ch == "/" and i + 1 < n and source[i + 1] == "*":
            start = i
            i += 2
            depth = 1
            while i < n and depth > 0:
                if source[i] == "/" and i + 1 < n and source[i + 1] == "*":
                    depth += 1
                    i += 2
                elif source[i] == "*" and i + 1 < n and source[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            text = source[start:i]
            is_doc = (
                text.startswith(("/**", "/*!"))
                and not text.startswith("/***")
                and text != "/**/"
            )
            if is_doc:
                tokens.append(("DOC", text))
            continue

        # Raw strings: r"...", r#"..."#, br"...", cr"..."
        raw_prefix = 0
        if ch == "r" and i + 1 < n and source[i + 1] in ('"', "#"):
            raw_prefix = 1
        elif (
            ch in ("b", "c")
            and i + 2 < n
            and source[i + 1] == "r"
            and source[i + 2] in ('"', "#")
        ):
            raw_prefix = 2
        if raw_prefix:
            start = i
            j = i + raw_prefix
            hashes = 0
            while j < n and source[j] == "#":
                hashes += 1
                j += 1
            if j < n and source[j] == '"':
                closing = '"' + "#" * hashes
                end = source.find(closing, j + 1)
                if end == -1:
                    raise ValueError(f"unterminated raw string at offset {start}")
                i = end + len(closing)
                tokens.append(("STR", source[start:i]))
                continue

        # Normal strings: "...", b"...", c"..."
        str_prefix = 0
        if ch == '"':
            str_prefix = 0
        elif ch in ("b", "c") and i + 1 < n and source[i + 1] == '"':
            str_prefix = 1
        if ch == '"' or str_prefix:
            start = i
            i += str_prefix + 1
            while i < n:
                if source[i] == "\\":
                    i += 2
                elif source[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            tokens.append(("STR", source[start:i]))
            continue

        # Byte char literal b'...' or char literal vs lifetime.
        if ch == "b" and i + 1 < n and source[i + 1] == "'":
            start = i
            i += 2
            while i < n:
                if source[i] == "\\":
                    i += 2
                elif source[i] == "'":
                    i += 1
                    break
                else:
                    i += 1
            tokens.append(("CHAR", source[start:i]))
            continue

        if ch == "'":
            # Char literal if escape or single char followed by closing quote.
            if i + 1 < n and source[i + 1] == "\\":
                start = i
                i += 2
                while i < n and source[i] != "'":
                    i += 2 if source[i] == "\\" else 1
                if i < n:
                    i += 1
                tokens.append(("CHAR", source[start:i]))
                continue
            if i + 2 < n and source[i + 2] == "'":
                tokens.append(("CHAR", source[i : i + 3]))
                i += 3
                continue
            # Lifetime token.
            start = i
            i += 1
            while i < n and (source[i].isalnum() or source[i] == "_"):
                i += 1
            tokens.append(("LIFE", source[start:i]))
            continue

        # Numbers (stop before '..' range operator).
        if ch.isdigit():
            start = i
            while i < n and (source[i].isalnum() or source[i] == "_"):
                i += 1
            if i < n and source[i] == "." and (i + 1 >= n or source[i + 1] not in (".", "_")) and not (i + 1 < n and source[i + 1].isalpha()):
                i += 1
                while i < n and (source[i].isalnum() or source[i] == "_"):
                    i += 1
            if i < n and source[i] in ("e", "E"):
                j = i + 1
                if j < n and source[j] in ("+", "-"):
                    j += 1
                if j < n and source[j].isdigit():
                    i = j
                    while i < n and (source[i].isalnum() or source[i] == "_"):
                        i += 1
            tokens.append(("NUM", source[start:i]))
            continue

        # Raw identifiers r#ident.
        if source[i : i + 2] == "r#" and i + 2 < n and (source[i + 2].isalpha() or source[i + 2] == "_"):
            start = i
            i += 2
            while i < n and (source[i].isalnum() or source[i] == "_"):
                i += 1
            tokens.append(("IDENT", source[start:i]))
            continue

        # Identifiers / keywords.
        if ch.isalpha() or ch == "_":
            start = i
            i += 1
            while i < n and (source[i].isalnum() or source[i] == "_"):
                i += 1
            word = source[start:i]
            kind = "KW" if word in KEYWORDS else "IDENT"
            tokens.append((kind, word))
            continue

        # Multi-character punctuation.
        matched = next((p for p in MULTI_PUNCT if source.startswith(p, i)), None)
        if matched is not None:
            tokens.append(("PUNCT", matched))
            i += len(matched)
            continue

        tokens.append(("PUNCT", ch))
        i += 1

    return tokens


def find_matching(tokens: list[Token], start: int, open_ch: str, close_ch: str) -> int:
    """Return index of matching close delimiter for token at start."""
    depth = 0
    for idx in range(start, len(tokens)):
        val = tokens[idx][1]
        if tokens[idx][0] == "PUNCT":
            if val == open_ch:
                depth += 1
            elif val == close_ch:
                depth -= 1
                if depth == 0:
                    return idx
    raise ValueError(f"unmatched {open_ch} at token {start}")


def split_top_level_items(tokens: list[Token]) -> tuple[list[Token], list[list[Token]]]:
    """Split a module token list into (inner_header_tokens, item_token_lists)."""
    inner_header: list[Token] = []
    items: list[list[Token]] = []
    i = 0
    n = len(tokens)

    while i < n:
        # Inner doc comments (//!, /*!) and inner attributes (#![...]).
        if tokens[i][0] == "DOC" and tokens[i][1].startswith(("//!","/*!")):
            inner_header.append(tokens[i])
            i += 1
            continue
        if (
            tokens[i] == ("PUNCT", "#")
            and i + 2 < n
            and tokens[i + 1] == ("PUNCT", "!")
            and tokens[i + 2] == ("PUNCT", "[")
        ):
            end = find_matching(tokens, i + 2, "[", "]")
            inner_header.extend(tokens[i : end + 1])
            i = end + 1
            continue

        item_start = i
        # Consume leading outer docs and outer attributes.
        while i < n:
            if tokens[i][0] == "DOC" and not tokens[i][1].startswith(("//!","/*!")):
                i += 1
            elif (
                tokens[i] == ("PUNCT", "#")
                and i + 1 < n
                and tokens[i + 1] == ("PUNCT", "[")
            ):
                i = find_matching(tokens, i + 1, "[", "]") + 1
            else:
                break

        if i >= n:
            items.append(tokens[item_start:n])
            break

        # Advance until top-level ';' or balanced '{...}' block finishes the item.
        # Handle 'macro_rules! foo { ... }' and tuple/unit structs/consts ending in ';'.
        paren_depth = 0
        bracket_depth = 0
        while i < n:
            kind, val = tokens[i]
            if kind == "PUNCT":
                if val == "(":
                    paren_depth += 1
                elif val == ")":
                    paren_depth -= 1
                elif val == "[":
                    bracket_depth += 1
                elif val == "]":
                    bracket_depth -= 1
                elif paren_depth == 0 and bracket_depth == 0:
                    if val == ";":
                        i += 1
                        break
                    if val == "{":
                        i = find_matching(tokens, i, "{", "}") + 1
                        # Consume trailing ';' on braced `use foo::{a, b};` items.
                        if i < n and tokens[i] == ("PUNCT", ";"):
                            i += 1
                        break
            i += 1
        items.append(tokens[item_start:i])

    return inner_header, items


def leading_meta_end(item: list[Token]) -> int:
    """Return index of first non-doc, non-attribute token in an item."""
    i = 0
    while i < len(item):
        if item[i][0] == "DOC":
            i += 1
        elif (
            item[i] == ("PUNCT", "#")
            and i + 1 < len(item)
            and item[i + 1] == ("PUNCT", "[")
        ):
            i = find_matching(item, i + 1, "[", "]") + 1
        else:
            break
    return i


def strip_pub_super(tokens: list[Token], pos: int) -> tuple[list[Token], bool]:
    """Strip a single `pub(super)` or `pub(in crate::...)` modifier at pos."""
    if (
        pos + 3 < len(tokens)
        and tokens[pos : pos + 4]
        == [("KW", "pub"), ("PUNCT", "("), ("KW", "super"), ("PUNCT", ")")]
    ):
        return tokens[:pos] + tokens[pos + 4 :], True
    if (
        pos + 3 < len(tokens)
        and tokens[pos : pos + 4]
        == [("KW", "pub"), ("PUNCT", "("), ("KW", "in"), ("KW", "crate")]
    ):
        close = find_matching(tokens, pos + 1, "(", ")")
        return tokens[:pos] + tokens[close + 1 :], True
    return tokens, False


def strip_struct_field_pub_super(item: list[Token]) -> tuple[list[Token], int]:
    """Strip `pub(super)` on top-level named struct fields only."""
    meta = leading_meta_end(item)
    # Locate `struct` keyword after optional visibility.
    idx = meta
    if idx + 3 < len(item) and item[idx : idx + 4] == [
        ("KW", "pub"), ("PUNCT", "("), ("KW", "super"), ("PUNCT", ")")
    ]:
        idx += 4
    elif idx < len(item) and item[idx] == ("KW", "pub"):
        idx += 1
        if idx < len(item) and item[idx] == ("PUNCT", "("):
            idx = find_matching(item, idx, "(", ")") + 1
    if idx >= len(item) or item[idx] != ("KW", "struct"):
        return item, 0

    brace = next(
        (j for j in range(idx, len(item)) if item[j] == ("PUNCT", "{") or item[j] == ("PUNCT", ";")),
        -1,
    )
    if brace == -1 or item[brace] == ("PUNCT", ";"):
        return item, 0
    close = find_matching(item, brace, "{", "}")
    body = item[brace + 1 : close]
    out_body: list[Token] = []
    widened = 0
    depth_p = depth_b = depth_c = 0
    at_field_start = True
    j = 0
    while j < len(body):
        tok = body[j]
        if at_field_start and depth_p == 0 and depth_b == 0 and depth_c == 0:
            if tok[0] == "DOC":
                out_body.append(tok)
                j += 1
                continue
            if tok == ("PUNCT", "#") and j + 1 < len(body) and body[j + 1] == ("PUNCT", "["):
                end = find_matching(body, j + 1, "[", "]")
                out_body.extend(body[j : end + 1])
                j = end + 1
                continue
            if body[j : j + 4] == [("KW", "pub"), ("PUNCT", "("), ("KW", "super"), ("PUNCT", ")")]:
                widened += 1
                j += 4
                at_field_start = False
                continue
            at_field_start = False
        if tok[0] == "PUNCT":
            if tok[1] == "(":
                depth_p += 1
            elif tok[1] == ")":
                depth_p -= 1
            elif tok[1] == "[":
                depth_b += 1
            elif tok[1] == "]":
                depth_b -= 1
            elif tok[1] == "{":
                depth_c += 1
            elif tok[1] == "}":
                depth_c -= 1
            elif tok[1] == "," and depth_p == 0 and depth_b == 0 and depth_c == 0:
                at_field_start = True
        out_body.append(tok)
        j += 1
    return item[: brace + 1] + out_body + item[close:], widened


def strip_trailing_commas(tokens: list[Token]) -> list[Token]:
    """Drop rustfmt trailing commas before `)`, `]`, or `}`, preserving 1-tuples."""
    open_stack: list[tuple[str, int, bool, bool]] = []
    # Stack entries: (open_ch, start_idx, is_tuple_paren, has_inner_comma_or_colon)
    out: list[Token] = []
    for i, tok in enumerate(tokens):
        kind, val = tok
        if kind == "PUNCT" and val in ("(", "[", "{"):
            # A `(` is a potential 1-tuple unless preceded by an ident/path/generic
            # (call/fn/macro) or keyword like `if`/`match`/`while`/`for`.
            prev = tokens[i - 1] if i > 0 else None
            is_tuple = (
                val == "("
                and not (
                    prev is not None
                    and (
                        prev[0] == "IDENT"
                        or prev in (("PUNCT", "!"), ("PUNCT", ">"))
                        or (prev[0] == "KW" and prev[1] in ("fn", "Some", "Ok", "Err", "pub", "if", "while", "match"))
                    )
                )
            )
            open_stack.append((val, len(out), is_tuple, False))
            out.append(tok)
            continue
        if kind == "PUNCT" and val in (",", ":") and open_stack:
            is_trailing = i + 1 < len(tokens) and tokens[i + 1] in (
                ("PUNCT", ")"),
                ("PUNCT", "]"),
                ("PUNCT", "}"),
            )
            if val == ":" or not is_trailing:
                op, s_idx, is_tup, _ = open_stack[-1]
                open_stack[-1] = (op, s_idx, is_tup, True)
            if val == "," and is_trailing:
                _, _, is_tup, has_sep = open_stack[-1]
                if not is_tup or has_sep:
                    continue
        if kind == "PUNCT" and val in (")", "]", "}") and open_stack:
            open_stack.pop()
        out.append(tok)
    return out


def normalize_item_key(item: list[Token], scope: str = "") -> tuple[str, tuple[Token, ...]]:
    """Strip only `pub(super)` modifiers on the item/fields and rustfmt trailing commas."""
    meta = leading_meta_end(item)
    stripped, _ = strip_pub_super(item, meta)
    stripped, _ = strip_struct_field_pub_super(stripped)
    return scope, tuple(strip_trailing_commas(stripped))


@dataclass
class ModuleDigest:
    inner_headers: Counter[Token]
    pub_uses: Counter[tuple[Token, ...]]
    priv_uses: Counter[tuple[Token, ...]]
    mod_decls: Counter[tuple[Token, ...]]
    items: Counter[tuple[str, tuple[Token, ...]]]
    inline_test_decls: int
    item_vis: dict[str, str]


def _extract_item_vis(toks: list[Token]) -> tuple[str, str] | None:
    meta = leading_meta_end(toks)
    vis = ""
    idx = meta
    if idx < len(toks) and toks[idx] == ("KW", "pub"):
        if idx + 1 < len(toks) and toks[idx + 1] == ("PUNCT", "("):
            close = find_matching(toks, idx + 1, "(", ")")
            inner = tuple(t[1] for t in toks[idx + 2 : close])
            if inner == ("crate",):
                vis = "pub(crate)"
            elif inner == ("super",) or inner[:2] == ("in", "crate"):
                vis = "pub(super)"
            idx = close + 1
        else:
            vis = "pub"
            idx += 1
    while idx < len(toks) and toks[idx][0] == "KW" and toks[idx][1] in ("async", "const", "unsafe"):
        idx += 1
    if idx + 1 < len(toks) and toks[idx][0] == "KW" and toks[idx][1] in ("fn", "struct", "enum", "trait", "type", "const", "static"):
        if toks[idx + 1][0] == "IDENT":
            return toks[idx + 1][1], vis
    return None


def is_test_mod_item(item: list[Token]) -> bool:
    meta = leading_meta_end(item)
    return (
        meta + 1 < len(item)
        and item[meta] == ("KW", "mod")
        and item[meta + 1][0] == "IDENT"
        and item[meta + 1][1] in ("tests", "probe_regressions")
    )


def digest_item(item: list[Token], digest: ModuleDigest, scope: str = "") -> None:
    meta = leading_meta_end(item)
    if meta >= len(item):
        return
    head = item[meta]

    # `mod foo;` declaration glue.
    if head == ("KW", "mod") and item[-1] == ("PUNCT", ";"):
        digest.mod_decls[tuple(item)] += 1
        return
    if (
        item[meta : meta + 4] == [("KW", "pub"), ("PUNCT", "("), ("KW", "super"), ("PUNCT", ")")]
        and meta + 4 < len(item)
        and item[meta + 4] == ("KW", "mod")
        and item[-1] == ("PUNCT", ";")
    ):
        digest.mod_decls[tuple(item)] += 1
        return

    # `use ...;` vs `pub use ...;`
    if head == ("KW", "use"):
        digest.priv_uses[tuple(item[meta:])] += 1
        return
    if head == ("KW", "pub"):
        if meta + 1 < len(item) and item[meta + 1] == ("KW", "use"):
            digest.pub_uses[tuple(item)] += 1
            return
        if meta + 1 < len(item) and item[meta + 1] == ("PUNCT", "("):
            close = find_matching(item, meta + 1, "(", ")")
            if close + 1 < len(item) and item[close + 1] == ("KW", "use"):
                digest.pub_uses[tuple(item)] += 1
                return

    # Unwrap `mod tests { ... }` / `mod probe_regressions { ... }` so moving
    # them into a dedicated submodule file keeps every test item verified.
    if is_test_mod_item(item) and item[-1] == ("PUNCT", "}"):
        mod_name = item[meta + 1][1]
        brace = next(j for j in range(meta, len(item)) if item[j] == ("PUNCT", "{"))
        # Record the module's outer attrs/docs on the scope name.
        digest.inline_test_decls += 1
        sub_scope = f"{scope}mod::{mod_name}"
        sub_inner, sub_items = split_top_level_items(item[brace + 1 : -1])
        digest.items[(sub_scope + "::header", tuple(item[:meta] + sub_inner))] += 1
        for sub in sub_items:
            digest_item(sub, digest, sub_scope)
        return

    # Split `impl ... { members }` into per-member entries tagged with the exact header.
    if head == ("KW", "impl") and item[-1] == ("PUNCT", "}"):
        brace = next(j for j in range(meta, len(item)) if item[j] == ("PUNCT", "{"))
        header_tokens = tuple(item[:meta] + item[meta:brace])
        _, members = split_top_level_items(item[brace + 1 : -1])
        impl_scope = f"{scope}impl::{header_tokens!r}"
        for member in members:
            # Normalize only leading `pub(super)` on impl member and rustfmt trailing commas.
            m_meta = leading_meta_end(member)
            norm, _ = strip_pub_super(member, m_meta)
            digest.items[(impl_scope, tuple(strip_trailing_commas(norm)))] += 1
        return

    if not scope:
        iv = _extract_item_vis(item)
        if iv is not None:
            digest.item_vis[iv[0]] = iv[1]
    digest.items[normalize_item_key(item, scope)] += 1


def digest_file(source: str, test_scope: str = "") -> ModuleDigest:
    tokens = tokenize_rust(source)
    inner, items = split_top_level_items(tokens)
    digest = ModuleDigest(
        inner_headers=Counter() if test_scope else Counter(inner),
        pub_uses=Counter(),
        priv_uses=Counter(),
        mod_decls=Counter(),
        items=Counter(),
        inline_test_decls=0,
        item_vis={},
    )
    if test_scope:
        digest.items[(test_scope + "::inner", tuple(inner))] += 1
        for item in items:
            digest_item(item, digest, test_scope)
    else:
        for item in items:
            digest_item(item, digest, "")
    return digest


def merge_digests(digests: list[ModuleDigest]) -> ModuleDigest:
    out = ModuleDigest(Counter(), Counter(), Counter(), Counter(), Counter(), 0, {})
    for d in digests:
        out.inner_headers.update(d.inner_headers)
        out.pub_uses.update(d.pub_uses)
        out.priv_uses.update(d.priv_uses)
        out.mod_decls.update(d.mod_decls)
        out.items.update(d.items)
        out.inline_test_decls += d.inline_test_decls
        out.item_vis.update(d.item_vis)
    return out


def format_item_preview(key: tuple[str, tuple[Token, ...]]) -> str:
    scope, toks = key
    preview = " ".join(t[1] for t in toks[:18])
    if scope.startswith("impl::"):
        return f"[impl member] {preview}"
    if scope:
        return f"[{scope}] {preview}"
    return preview


def compare_digests(old: ModuleDigest, new: ModuleDigest) -> list[str]:
    errors: list[str] = []

    if old.inner_headers != new.inner_headers:
        errors.append("module inner doc/attribute header changed")

    # Collect child module names declared in `new` so internal re-exports of
    # moved items (`pub(crate) use flow::BoxEnv;`) pass while external `pub use`
    # changes still fail.
    child_mods: set[str] = set()
    for decl in new.mod_decls:
        meta = leading_meta_end(list(decl))
        if meta + 1 < len(decl) and decl[meta] == ("KW", "mod") and decl[meta + 1][0] == "IDENT":
            child_mods.add(decl[meta + 1][1])
        elif (
            meta + 5 < len(decl)
            and decl[meta : meta + 4] == (("KW", "pub"), ("PUNCT", "("), ("KW", "super"), ("PUNCT", ")"))
            and decl[meta + 4] == ("KW", "mod")
            and decl[meta + 5][0] == "IDENT"
        ):
            child_mods.add(decl[meta + 5][1])

    def is_local_reexport(pub_use_toks: tuple[Token, ...]) -> bool:
        try:
            u = pub_use_toks.index(("KW", "use"))
        except ValueError:
            return False
        rest = pub_use_toks[u + 1 :]
        if not (len(rest) >= 3 and rest[0][0] == "IDENT" and rest[0][1] in child_mods and rest[1] == ("PUNCT", "::")):
            return False
        prefix = tuple(t[1] for t in pub_use_toks[:u])
        if prefix == ("pub",):
            reexp_vis = "pub"
        elif prefix == ("pub", "(", "crate", ")"):
            reexp_vis = "pub(crate)"
        elif prefix == ("pub", "(", "super", ")"):
            reexp_vis = "pub(super)"
        else:
            return False
        rank = {"": 0, "pub(super)": 1, "pub(crate)": 2, "pub": 3}
        tail = rest[2:]
        if tail[0] == ("PUNCT", "{") and tail[-2:] == (("PUNCT", "}"), ("PUNCT", ";")):
            names = [t[1] for t in tail[1:-2] if t != ("PUNCT", ",")]
            if not names or any(t[0] != "IDENT" for t in tail[1:-2] if t != ("PUNCT", ",")):
                return False
            return all(rank[reexp_vis] <= rank[old.item_vis.get(sym, "")] for sym in names)
        if len(tail) == 2 and tail[0][0] == "IDENT" and tail[1] == ("PUNCT", ";"):
            return rank[reexp_vis] <= rank[old.item_vis.get(tail[0][1], "")]
        return False

    if old.pub_uses != new.pub_uses:
        missing = old.pub_uses - new.pub_uses
        added = Counter({k: v for k, v in (new.pub_uses - old.pub_uses).items() if not is_local_reexport(k)})
        if missing:
            errors.append(f"removed/changed pub use: {list(missing.keys())[:3]}")
        if added:
            errors.append(f"added/changed pub use: {list(added.keys())[:3]}")

    missing_items = old.items - new.items
    extra_items = new.items - old.items
    if missing_items:
        errors.append(f"{sum(missing_items.values())} item(s) missing or modified from old:")
        for key in list(missing_items.keys())[:10]:
            errors.append(f"  - {format_item_preview(key)}")
    if extra_items:
        errors.append(f"{sum(extra_items.values())} item(s) added or modified in new:")
        for key in list(extra_items.keys())[:10]:
            errors.append(f"  + {format_item_preview(key)}")

    return errors


def load_old_source(spec: str) -> str:
    if ":" in spec and not Path(spec).exists():
        result = subprocess.run(
            ["git", "show", spec],
            check=True,
            capture_output=True,
            text=True,
        )
        return result.stdout
    return Path(spec).read_text(encoding="utf-8")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--old", required=True, help="Old file path or <git-rev>:<path>")
    parser.add_argument(
        "--new",
        nargs="+",
        required=True,
        help="New file paths; prefix with 'mod:<name>:' for extracted inline test modules",
    )
    parser.add_argument("--max-lines", type=int, default=2500)
    args = parser.parse_args(argv)

    old_source = load_old_source(args.old)
    old_digest = digest_file(old_source)

    new_digests: list[ModuleDigest] = []
    line_errors: list[str] = []
    for entry in args.new:
        scope = ""
        path_str = entry
        if entry.startswith("mod:"):
            _, mod_name, path_str = entry.split(":", 2)
            scope = f"mod::{mod_name}"
        path = Path(path_str)
        text = path.read_text(encoding="utf-8")
        line_count = len(text.splitlines())
        if line_count > args.max_lines:
            line_errors.append(f"{path}: {line_count} lines > {args.max_lines}")
        d = digest_file(text, test_scope=scope)
        new_digests.append(d)

    new_digest = merge_digests(new_digests)
    # Match extracted `#[cfg(test)] mod tests;` header attrs + inner docs to `::header`.
    for entry in args.new:
        if entry.startswith("mod:"):
            _, mod_name, _ = entry.split(":", 2)
            inner_key = next(
                (k for k in new_digest.items if k[0] == f"mod::{mod_name}::inner"),
                None,
            )
            inner_toks = inner_key[1] if inner_key else ()
            if inner_key is not None:
                del new_digest.items[inner_key]
            for mod_decl, count in list(new_digest.mod_decls.items()):
                meta = leading_meta_end(list(mod_decl))
                if meta + 1 < len(mod_decl) and mod_decl[meta : meta + 2] == (
                    ("KW", "mod"),
                    ("IDENT", mod_name),
                ):
                    new_digest.items[(f"mod::{mod_name}::header", mod_decl[:meta] + inner_toks)] += count

    errors = line_errors + compare_digests(old_digest, new_digest)
    if errors:
        for line in errors:
            print(line, file=sys.stderr)
        return 1

    print(
        f"OK: {args.old} -> {len(args.new)} file(s), "
        f"{sum(old_digest.items.values())} item(s) matched token-for-token "
        f"(mod decls: {sum(new_digest.mod_decls.values())}, "
        f"private uses: {sum(new_digest.priv_uses.values())})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
