#!/usr/bin/env python3
"""Generate `crates/ae-js-vm/src/intl/cldr49/data.rs` from CLDR 49.

The generator downloads the release-49 CLDR XML sources recorded in the output
header, resolves CLDR inheritance/aliases, and emits only the tables the Intl
layer needs as a supplement over ICU4X 2.4's compiled data:

  * named compound unit patterns (`speed-kilometer-per-hour` &c.) for the
    locales whose ICU4X unit data has no composed compound patterns;
  * English flexible day-period names and hour rules (ICU's rule resolution:
    midnight suppressed, noon at hour 12);
  * cardinal plural rules for locales whose rules ICU4X 2.4 does not compile;
  * calendar type display names for `Intl.DisplayNames`;
  * CLDR `calendarPreferenceData` region ordering (`Intl.Locale#getCalendars`);
  * CLDR `miscPatterns` range patterns for number ranges.

Run from the repository root:

    python3 tools/intl/gen_cldr49_intl.py

No network access happens at runtime; this is a development-time generator and
its output is committed.
"""

from __future__ import annotations

import re
import sys
import urllib.request
import xml.etree.ElementTree as ET
from pathlib import Path

CLDR_TAG = "release-49"
BASE = f"https://raw.githubusercontent.com/unicode-org/cldr/{CLDR_TAG}"
OUT = Path("crates/ae-js-vm/src/intl/cldr49/data.rs")
NUMBER_RS = Path("crates/ae-js-vm/src/intl/number.rs")

# Locales whose named compound unit patterns are generated. ICU4X 2.4 ships no
# composed compound unit patterns at all; these are the ECMA-402 locales the
# conformance corpus exercises. Every other locale keeps ICU4X's component
# composition.
UNIT_LOCALES = {
    "en": "en",
    "de": "de",
    "ja": "ja",
    "ko": "ko",
    "zh-Hant": "zh_Hant",
}

# Locales checked for a `miscPatterns` range override; root is always included.
RANGE_LOCALES = [
    "root", "en", "de", "fr", "es", "it", "pt", "pt_PT", "ja", "ko", "zh",
    "zh_Hant", "ru", "ar", "hi", "th", "vi", "pl", "tr", "nl", "sv", "da",
    "fi", "nb", "he", "id", "cs", "el", "uk", "ro", "hu", "bg", "sk", "ca",
]

PLURAL_LOCALES = ["gv", "kw", "se", "sma"]

_cache: dict[str, str] = {}


def fetch(path: str) -> str:
    if path not in _cache:
        with urllib.request.urlopen(f"{BASE}/{path}", timeout=60) as response:
            _cache[path] = response.read().decode("utf-8")
    return _cache[path]


def rs(text: str) -> str:
    """A Rust string literal for `text`."""
    escaped = (
        text.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\r", "\\r")
        .replace("\t", "\\t")
    )
    return f'"{escaped}"'


def sanctioned_units() -> set[str]:
    source = NUMBER_RS.read_text(encoding="utf-8")
    block = source.split("pub(crate) const SANCTIONED_UNITS", 1)[1].split("];", 1)[0]
    return set(re.findall(r'"([^"]+)"', block))


def map_unit(cldr_type: str, sanctioned: set[str]) -> str | None:
    """ECMA-402 name for a CLDR compound unit type, if it is expressible."""
    for index, ch in enumerate(cldr_type):
        if ch != "-":
            continue
        candidate = cldr_type[index + 1:]
        if "-per-" not in candidate:
            continue
        numerator, denominator = candidate.split("-per-", 1)
        if numerator in sanctioned and denominator in sanctioned:
            return candidate
    return None


# ---------------------------------------------------------------------------
# Units


def load_units(name: str) -> dict[str, ET.Element]:
    root = ET.fromstring(fetch(f"common/main/{name}.xml"))
    units = root.find("units")
    assert units is not None, name
    return {block.get("type"): block for block in units.findall("unitLength")}


def unit_pattern(
    blocks: dict[str, dict[str, ET.Element]],
    requesting: str,
    current: str,
    width: str,
    unit: str,
    count: str,
    depth: int = 0,
) -> str | None:
    """Resolve a CLDR unit pattern through locale/width inheritance."""
    if depth > 8:
        return None
    block = blocks[current].get(width)
    if block is None:
        if current == "root":
            return None
        return unit_pattern(blocks, requesting, "root", width, unit, count, depth + 1)
    alias = block.find("alias")
    if alias is not None:
        target = re.search(r"@type='([^']+)'", alias.get("path", ""))
        if target is None:
            return None
        target_width = target.group(1)
        if alias.get("source") == "locale":
            # `alias source="locale"` resolves the path in the locale that
            # requested the block (root's long/narrow redirect to its short).
            return unit_pattern(
                blocks, requesting, requesting, target_width, unit, count, depth + 1
            )
        return unit_pattern(blocks, requesting, "root", target_width, unit, count, depth + 1)
    for candidate in dict.fromkeys([count, "other"]):
        element = block.find(f"unit[@type='{unit}']/unitPattern[@count='{candidate}']")
        if element is None or element.text is None or element.text.strip() == "↑↑↑":
            continue
        return element.text
    if current != "root":
        return unit_pattern(blocks, requesting, "root", width, unit, count, depth + 1)
    return None


def generate_units(sanctioned: set[str]) -> list[tuple[str, str, str, str, str]]:
    blocks = {"root": load_units("root")}
    for key, name in UNIT_LOCALES.items():
        blocks[key] = load_units(name)

    # Every CLDR unit type in any generated locale that names a sanctioned
    # compound unit, e.g. `speed-kilometer-per-hour` -> `kilometer-per-hour`.
    units: dict[str, str] = {}
    for key in blocks:
        for width in ("long", "short", "narrow"):
            block = blocks[key].get(width)
            if block is None:
                continue
            for element in block.findall("unit"):
                mapped = map_unit(element.get("type", ""), sanctioned)
                if mapped is not None:
                    units[element.get("type")] = mapped

    rows: list[tuple[str, str, str, str, str]] = []
    counts = ["zero", "one", "two", "few", "many", "other"]
    for key in UNIT_LOCALES:
        for cldr_type, mapped in sorted(units.items()):
            for width in ("long", "short", "narrow"):
                for count in counts:
                    pattern = unit_pattern(blocks, key, key, width, cldr_type, count)
                    if pattern is not None:
                        rows.append((key, mapped, width, count, pattern))
    return rows


# ---------------------------------------------------------------------------
# Day periods


def generate_day_periods() -> tuple[list[tuple[str, str, str, str]], list[int]]:
    en = ET.fromstring(fetch("common/main/en.xml"))
    periods = en.find("dates/calendars/calendar/dayPeriods")
    assert periods is not None
    context = periods.find("dayPeriodContext[@type='format']")
    assert context is not None
    names: dict[str, dict[str, str]] = {}
    for width in ("wide", "abbreviated", "narrow"):
        block = context.find(f"dayPeriodWidth[@type='{width}']")
        assert block is not None, width
        names[width] = {
            element.get("type"): element.text or ""
            for element in block.findall("dayPeriod")
            if element.get("alt") is None
        }

    keys = ["morning1", "noon", "afternoon1", "evening1", "night1"]
    table = [
        (key, names["wide"][key], names["abbreviated"][key], names["narrow"][key])
        for key in keys
    ]

    # Rule selection follows ICU's DayPeriodRules (dayperiodrules.cpp and
    # smpdtfmt.cpp): ranges drive the hour table, "at" rules set noon, and
    # midnight is suppressed ("ICU 57 output of 'midnight' is temporarily
    # suppressed") so the containing range name is used instead.
    supplemental = ET.fromstring(fetch("common/supplemental/dayPeriods.xml"))
    rules = None
    for group in supplemental.findall("dayPeriodRuleSet/dayPeriodRules"):
        if "en" in group.get("locales", "").split():
            rules = group
            break
    assert rules is not None
    hours: list[str | None] = [None] * 24
    has_noon = False
    for rule in rules.findall("dayPeriodRule"):
        kind = rule.get("type")
        if rule.get("at") is not None:
            if kind == "noon" and rule.get("at") == "12:00":
                has_noon = True
            continue
        start = int(rule.get("from", "0").split(":")[0])
        before = int(rule.get("before", "24").split(":")[0]) % 24
        hour = start
        while hour != before:
            hours[hour] = kind
            hour = (hour + 1) % 24
    assert all(hours), hours
    if has_noon:
        hours[12] = "noon"
    index = {key: position for position, key in enumerate(keys)}
    return table, [index[key] for key in hours]


# ---------------------------------------------------------------------------
# Plurals

REL_RE = re.compile(
    r"^(n|i|v|w|f|t)\s*(?:%\s*(\d+))?\s*(not\s+in|not\s+within|!=|=|is|in|within)\s*(.+)$"
)


def relation_to_rust(relation: str) -> str:
    match = REL_RE.match(relation)
    assert match, relation
    operand, modulo, operator, values = match.groups()
    negate = operator in ("!=", "not in", "not within")
    float_operand = operand == "n"
    lhs = f"o.{operand}"
    if modulo:
        lhs = f"({lhs} % {modulo}{'.0' if float_operand else ''})"
    branches = []
    for item in values.split(","):
        item = item.strip()
        if ".." in item:
            low, high = item.split("..", 1)
            low = f"{low}.0" if float_operand else f"{low}u64"
            high = f"{high}.0" if float_operand else f"{high}u64"
            branches.append(f"({low}..={high}).contains(&{lhs})")
        else:
            branches.append(f"{lhs} == {item}{'.0' if float_operand else 'u64'}")
    expression = " || ".join(branches)
    if negate:
        return f"!({expression})"
    return expression if len(branches) == 1 else f"({expression})"


def condition_to_rust(expression: str) -> str | None:
    expression = expression.split("@", 1)[0].strip()
    if not expression:
        return None
    groups = []
    for group in re.split(r"\s+or\s+", expression):
        relations = [relation_to_rust(r.strip()) for r in re.split(r"\s+and\s+", group)]
        joined = " && ".join(relations)
        groups.append(joined if len(relations) == 1 else f"({joined})")
    return groups[0] if len(groups) == 1 else " || ".join(groups)


def strip_outer_parens(text: str) -> str:
    """Removes one pair of parentheses that encloses the whole expression."""
    if not (text.startswith("(") and text.endswith(")")):
        return text
    depth = 0
    for index, ch in enumerate(text):
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
            if depth == 0:
                return text[1:-1] if index == len(text) - 1 else text
    return text


def plural_ident(locale: str) -> str:
    return "plural_" + re.sub(r"[^a-z0-9]+", "_", locale.lower())


def generate_plurals() -> list[tuple[str, list[tuple[str, str]]]]:
    document = ET.fromstring(fetch("common/supplemental/plurals.xml"))
    rule_sets: dict[str, dict[str, str]] = {}
    for group in document.findall(".//pluralRules"):
        for locale in group.get("locales", "").split():
            rule_sets[locale] = {
                rule.get("count"): rule.text or "" for rule in group.findall("pluralRule")
            }
    order = ["zero", "one", "two", "few", "many", "other"]
    result = []
    for locale in PLURAL_LOCALES:
        rules = rule_sets.get(locale)
        if rules is None:
            print(f"warning: no CLDR cardinal rules for {locale}", file=sys.stderr)
            continue
        result.append((locale, [(count, rules[count]) for count in order if count in rules]))
    return result


# ---------------------------------------------------------------------------
# Calendar names and preferences


def generate_calendar_names() -> list[tuple[str, str, str]]:
    en = ET.fromstring(fetch("common/main/en.xml"))
    rows = []
    for element in en.findall("localeDisplayNames/types/type"):
        if element.get("key") != "calendar":
            continue
        if element.get("alt") is not None or element.get("scope") is not None:
            continue
        rows.append(("en", element.get("type"), element.text or ""))
    return sorted(rows, key=lambda row: row[1])


def generate_calendar_preferences() -> list[tuple[str, list[str]]]:
    document = ET.fromstring(fetch("common/supplemental/supplementalData.xml"))
    rows = []
    for element in document.findall(".//calendarPreferenceData/calendarPreference"):
        calendars = [
            "gregory" if name == "gregorian" else name
            for name in element.get("ordering", "").split()
        ]
        for region in element.get("territories", "").split():
            rows.append((region, calendars))
    return sorted(rows, key=lambda row: row[0])


# ---------------------------------------------------------------------------
# Number range patterns


def generate_range_patterns() -> list[tuple[str, str]]:
    rows = []
    for name in dict.fromkeys(RANGE_LOCALES):
        document = ET.fromstring(fetch(f"common/main/{name}.xml"))
        patterns = document.find("numbers/miscPatterns[@numberSystem='latn']")
        if patterns is None:
            continue
        element = patterns.find("pattern[@type='range']")
        if element is None or element.text is None or element.text.strip() == "↑↑↑":
            continue
        locale = "und" if name == "root" else name.replace("_", "-")
        rows.append((locale, element.text))
    return rows


# ---------------------------------------------------------------------------


def main() -> None:
    sanctioned = sanctioned_units()
    units = generate_units(sanctioned)
    day_periods, hour_table = generate_day_periods()
    plurals = generate_plurals()
    calendar_names = generate_calendar_names()
    preferences = generate_calendar_preferences()
    ranges = generate_range_patterns()

    lines = [
        "// @generated by tools/intl/gen_cldr49_intl.py",
        "//",
        "// Source: Unicode CLDR 49.0.0 (release-49).",
        f"//   {BASE}/common/main/{{root,en,de,ja,ko,zh_Hant}}.xml (units, dayPeriods)",
        f"//   {BASE}/common/main/{{root,en,de,fr,es,it,pt,pt_PT,ja,ko,zh,zh_Hant,ru,ar,hi,th,vi,pl,tr,nl,sv,da,fi,nb,he,id,cs,el,uk,ro,hu,bg,sk,ca}}.xml (miscPatterns)",
        f"//   {BASE}/common/supplemental/dayPeriods.xml",
        f"//   {BASE}/common/supplemental/plurals.xml",
        f"//   {BASE}/common/supplemental/supplementalData.xml",
        "//",
        "// Do not edit by hand; regenerate and commit the output.",
        "#![allow(clippy::manual_is_multiple_of, clippy::nonminimal_bool)]",
        "",
        "/// A CLDR named compound unit pattern: `locale` is a CLDR data locale,",
        "/// `unit` an ECMA-402 sanctioned unit (`x-per-y`), `width` a",
        "/// `unitDisplay` value, and `count` a CLDR plural category.",
        "pub(crate) struct UnitPattern {",
        "    pub locale: &'static str,",
        "    pub unit: &'static str,",
        "    pub width: &'static str,",
        "    pub count: &'static str,",
        "    pub pattern: &'static str,",
        "}",
        "",
        "pub(crate) const UNIT_PATTERNS: &[UnitPattern] = &[",
    ]
    for locale, unit, width, count, pattern in units:
        lines.append(
            "    UnitPattern { locale: %s, unit: %s, width: %s, count: %s, pattern: %s },"
            % (rs(locale), rs(unit), rs(width), rs(count), rs(pattern))
        )
    lines += ["];", ""]

    lines += [
        "/// A CLDR flexible day-period name at the three `B` field widths.",
        "pub(crate) struct DayPeriodName {",
        "    pub wide: &'static str,",
        "    pub abbreviated: &'static str,",
        "    pub narrow: &'static str,",
        "}",
        "",
        "pub(crate) const DAY_PERIODS: &[DayPeriodName] = &[",
    ]
    for key, wide, abbreviated, narrow in day_periods:
        lines.append(f"    // {key}")
        lines.append(
            "    DayPeriodName { wide: %s, abbreviated: %s, narrow: %s },"
            % (rs(wide), rs(abbreviated), rs(narrow))
        )
    lines += ["];", ""]
    lines += [
        "/// Locales with generated flexible day-period names.",
        "pub(crate) const DAY_PERIOD_LOCALES: &[&str] = &[\"en\"];",
        "",
        "/// Languages whose plural rules the supplement provides (ICU4X 2.4",
        "/// omits these from its compiled cardinal data).",
        "pub(crate) const SUPPLEMENTED_LANGUAGES: &[&str] = &[",
        "    " + ", ".join(rs(locale) for locale, _ in plurals) + ",",
        "];",
        "",
        "/// The `DAY_PERIODS` index for each hour of the day (`B` selection).",
        "pub(crate) const DAY_PERIOD_HOURS: [usize; 24] = [",
        "    " + ", ".join(str(index) for index in hour_table) + ",",
        "];",
        "",
        "/// Plural operand values, from the formatted digits (CLDR `n,i,v,w,f,t`).",
        "#[allow(dead_code)] // the generated rules use the subset the data needs",
        "#[derive(Clone, Copy, Debug)]",
        "pub(crate) struct Operands {",
        "    pub n: f64,",
        "    pub i: u64,",
        "    pub v: u64,",
        "    pub w: u64,",
        "    pub f: u64,",
        "    pub t: u64,",
        "}",
        "",
    ]

    for locale, rules in plurals:
        ident = plural_ident(locale)
        lines.append(f"// CLDR {locale} cardinal rules (CLDR 49 plurals.xml):")
        for count, expression in rules:
            lines.append(f"//   {count}: {expression.strip() or '(unconditional)'}")
        lines.append(f"fn {ident}(o: &Operands) -> &'static str {{")
        for count, expression in rules:
            if count == "other":
                continue
            condition = condition_to_rust(expression)
            if condition is None:
                continue
            lines.append(f"    if {strip_outer_parens(condition)} {{")
            lines.append(f"        return {rs(count)};")
            lines.append("    }")
        lines.append('    "other"')
        lines += ["}", ""]

    lines += [
        "/// Evaluates the generated cardinal rule set for `locale`.",
        "pub(crate) fn plural_category(locale: &str, o: &Operands) -> Option<&'static str> {",
        "    match locale {",
    ]
    for locale, _ in plurals:
        lines.append(f"        {rs(locale)} => Some({plural_ident(locale)}(o)),")
    lines += ["        _ => None,", "    }", "}", ""]

    lines += [
        "/// The categories present in the generated rule set for `locale`.",
        "pub(crate) fn plural_categories(locale: &str) -> Option<&'static [&'static str]> {",
        "    match locale {",
    ]
    for locale, rules in plurals:
        categories = ", ".join(rs(count) for count, _ in rules)
        lines.append(f"        {rs(locale)} => Some(&[{categories}]),")
    lines += ["        _ => None,", "    }", "}", ""]

    lines += [
        "/// A CLDR calendar type display name.",
        "pub(crate) struct CalendarName {",
        "    pub locale: &'static str,",
        "    pub calendar: &'static str,",
        "    pub name: &'static str,",
        "}",
        "",
        "pub(crate) const CALENDAR_NAMES: &[CalendarName] = &[",
    ]
    for locale, calendar, name in calendar_names:
        lines.append(
            "    CalendarName { locale: %s, calendar: %s, name: %s },"
            % (rs(locale), rs(calendar), rs(name))
        )
    lines += ["];", ""]

    lines += [
        "/// CLDR `calendarPreferenceData` ordering for a region.",
        "pub(crate) struct CalendarPreference {",
        "    pub region: &'static str,",
        "    pub calendars: &'static [&'static str],",
        "}",
        "",
        "pub(crate) const CALENDAR_PREFERENCES: &[CalendarPreference] = &[",
    ]
    for region, calendars in preferences:
        joined = ", ".join(rs(name) for name in calendars)
        lines.append(
            f"    CalendarPreference {{ region: {rs(region)}, calendars: &[{joined}] }},"
        )
    lines += ["];", ""]

    lines += [
        "/// CLDR `miscPatterns` number range patterns (`{0}`/`{1}`).",
        "pub(crate) const RANGE_PATTERNS: &[(&str, &str)] = &[",
    ]
    for locale, pattern in ranges:
        lines.append(f"    ({rs(locale)}, {rs(pattern)}),")
    lines += ["];", ""]

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text("\n".join(lines), encoding="utf-8")
    print(
        f"wrote {OUT}: {len(units)} unit patterns, {len(day_periods)} day periods, "
        f"{len(plurals)} plural sets, {len(calendar_names)} calendar names, "
        f"{len(preferences)} region preferences, {len(ranges)} range patterns"
    )


if __name__ == "__main__":
    main()
