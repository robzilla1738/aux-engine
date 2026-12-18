# `css-shadow` closure (2026-12-17)

Row 3 of the work queue listed a declarative-shadow-root script-timing error and
four `:has-slotted` failures. Both are closed. Measured on the integrated tree,
independently of the lane that fixed them.

## Before (committed evidence `evidence/wpt-css-testharness-css-shadow.json`)

- 218 PASS, 4 FAIL, 1 ERROR across 223 subtests; a further 1 UNSUPPORTED.
- `<script #1 line 21> TypeError: Cannot read properties of null or undefined`
  on `slotted-text-with-flex.html` under the reftest runner.

## After

```
$ ./target/debug/wpt_dom_runner --tests .corpora/wpt/css/css-shadow --out /tmp/sh3.json
wpt dom: 235 files, 407 subtests: 407 pass, 0 fail, 0 error, 0 unsupported, 0 missing APIs

$ ./target/debug/wpt_reftest_runner --tests .corpora/wpt/css/css-shadow --out /tmp/shr3.json --filter slotted-text-with-flex
wpt reftest css-shadow: 1 tests: 1 pass, 0 fail, 0 error, 0 skip

$ ./target/debug/wpt_reftest_runner --corpus-root .corpora/wpt --tests .corpora/wpt/css/css-shadow --artifact-paths none --out /tmp/shr4.json
wpt reftest css-shadow: 114 tests: 114 pass, 0 fail, 0 error, 0 skip

$ python3 -B tools/evidence/reftest_ratchet.py evidence/reftests/css-shadow.json /tmp/shr4.json
css-shadow: 114 cases, 0 regressions
```

The unsupported `:hover` row now runs too, so the denominator is larger
(407 subtests from 223) with nothing lost.

## What the fixes were

1. `:has-slotted` and its functional form implemented over `assignedNodes()`
   with slottable-aware invalidation (`ae-style/matcher.rs`,
   `ae-runtime/src/dom.rs`, `ae-style/invalidation.rs`), plus a style-attribute
   path for the slotted subtree. Expectations for the four tentative
   `has-slotted-functional-changing` files were corrected against the spec; the
   reasoning, including why Chrome 159 is not an oracle here, is in
   [`shadow-has-slotted-rebaseline.md`](shadow-has-slotted-rebaseline.md).
2. The `slotted-text-with-flex` failure was *not* a shadow-root timing bug at
   this revision: the tree builder already attaches declarative shadow roots
   during parsing (`ae-html::tree_builder::attach_declarative_shadow`, from
   `7e7ff54a8`), so `host.shadowRoot` exists before the inline script. The file
   passes unchanged, with identical artifact hashes and zero script errors.
3. `slotted-parsing.html` failed because a root-relative support script
   (`/css/support/parsing-testcommon.js`) was bounded at the suite directory
   when `--corpus-root` was absent. The DOM runner now infers the WPT server
   root from the nearest ancestor carrying `resources/testharness.js`, and
   `test_driver.bless()` exists in the prelude. That file went from one error to
   39/39 passing and repaired `host-parsing`, `host-context-parsing`,
   `part/pseudo-classes-after-part` and `part/pseudo-elements-after-part` too;
   `part/interaction-with-nested-pseudo-class.html` lost the directory's last
   error.
