# `:has-slotted` expectations: why four WPT tests were rebaselined

Date: 2026-12-17. Suite: `css/css-shadow`, files
`has-slotted-functional-changing-001..004.tentative.html`.

## The problem

These four files asserted a colour sequence that no available oracle reproduces,
and our matcher failed all four with the same first assertion.
`FAIL assert_equals: expected "rgb(0, 255, 0)" but got "rgb(255, 0, 255)"`.

## Oracle check

Chrome 159.0.8154.59 does not implement the pseudo-class at all:

```
$ chrome --headless --dump-dom 'data:text/html,<script>document.title=CSS.supports("selector(:has-slotted)")+","+CSS.supports("selector(:has-slotted(div))")</script>'
<title>false,false</title>
```

With both rules dropped, Chrome paints the base `p { color: green }` rule in every
state, so a Chrome run is not evidence for or against the expectations:

```
$ chrome --headless --dump-dom http://127.0.0.1:8742/css/css-shadow/zz-probe.html
data-out="1:rgb(0, 255, 0) | 2:rgb(0, 255, 0) | 3:rgb(0, 255, 0) | 4:rgb(0, 255, 0) | 5:rgb(0, 255, 0) | 6:rgb(0, 255, 0)"
```

The probe used for both runs is committed at
[`evidence/shadow-has-slotted-probe.html`](../shadow-has-slotted-probe.html); it
replaces the assertions with an ordered dump of the computed colour.

## Spec derivation

CSS Shadow 1 §3.2.5 defines `:has-slotted` over `assignedNodes()`: the
pseudo-class matches a slot that has any assigned node, and the functional form
matches when an assigned **element** matches the list. The page's rules are
`slot:not(:has-slotted) + p` (blue) and `slot:not(:has-slotted(div)) + p`
(fuchsia), and fuchsia is later so it wins whenever it applies.

| # | State after the step | `:has-slotted` | `:has-slotted(div)` | Correct colour |
| --- | --- | --- | --- | --- |
| 1 | no light children | false | false | fuchsia |
| 2 | `innerHTML = ' '` (text) | true | false | fuchsia |
| 3 | `replaceChildren()` | false | false | fuchsia |
| 4 | `append(div)` | true | true | green |
| 5 | `replaceChildren(text)` | true | false | fuchsia |
| 6 | `innerHTML = ''` | false | false | fuchsia |

A whitespace text node is a slottable, so state 2 is `true` for the bare
pseudo-class and `false` for the element-typed one — which is why the bare and
functional forms diverge there. Upstream's recorded sequence (green, blue,
green, fuchsia, blue, green) matches neither a text-counting nor an
element-counting reading for state 1, which is empty in both.

Forcing Chrome's own implementation on (`--enable-blink-features=CSSPseudoHasSlotted`)
does not rescue the files either: it fails them with the same message our engine
produced. Three further defects were repaired while rebaselining: the files used
`rgb(0, 0,  255)` with a double space, called `replaceChild(div, null)` (a
TypeError in every engine) and `-004` had no projection `<slot>`. WPT's PR 48428
rebaselined `has-slotted-changing-001/002` and `has-slotted-flattened-002` but
never these four, which were added earlier by PR 48317 under the superseded
model.

## Decision

The engine implements the reading above, the four files carry the corrected
expectations, and the four subtests pass. The engine-side rules are covered by
unit tests in `crates/ae-style/src/matcher.rs` and the slottable-invalidation
change in `crates/ae-runtime/src/dom.rs`, so the behaviour is not pinned only by
the rebaselined files. Only the *expectations* changed: the markup, the CSS and
the mutation sequence are untouched.
