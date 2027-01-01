# Styling — aim for zero

The fleet's newest whole apps run on 12–48 lines of global CSS and a few `:host` blocks. The
ladder from SKILL.md doctrine #3, expanded:

1. **Layout primitives before any CSS**: `tuiCardLarge` (with `appearance="floating"`),
   `tuiHeader` with `hgroup tuiTitle` and `aside tuiAccessories` for page headers, `tuiCell`
   rows, `tuiForm="m"`, `tuiTitle`/`tuiSubtitle`, `tuiBadge`, `tuiAvatar` (large icons — not
   `tui-icon` with a `font-size`), `TuiNavigation` shells, `tuiTable`. _"Hand-centering a
   card's contents means you missed a primitive."_
   - **Illustrations are built from the same primitives.** A mock chat, notification, invoice
     or dashboard drawn for a marketing page is `tuiCardLarge="compact" appearance="floating"`
     around `tuiHeader` / `tuiCell` rows with `tuiAvatar`, `tuiTitle`/`tuiSubtitle`, `tuiBadge`
     and `tuiChip` — not a `BOX` constant, a literal `box-shadow` and per-element font rules.
   - **Type size comes from the element, not CSS.** `tuiHeader="h6"` (or `body-s`, `h2`, …)
     sizes any element, a `dd` or a price included; fine print is `<small>`. A
     `font: var(--tui-typography-…)` rule on an element a primitive can size gets deleted.
     `tuiHeader`, `tuiChip` and `tuiBadge` set the `font` shorthand on their own
     element, so `<b tuiChip>` loses its bold: nest it, `<code tuiChip><b>…</b></code>`.
     `tuiHeader` also sets `text-align: start`, so a centred heading keeps its own type rule.
2. **Appearances are the color system**: `appearance` (the names are in taiga.md) on
   buttons/badges/cells/notifications — never color classes on components that have appearances. `appearance=""`
   deliberately neutralizes chrome (e.g. accordion/drawer buttons). Custom appearances are
   built with Taiga's SCSS mixins in the theme sheet under
   `[tuiAppearance][data-appearance='…']`, not with bespoke selectors.
3. **Option providers restyle subtrees** —
   `providers: [tuiButtonOptionsProvider({ appearance: 'flat-grayscale', size: 'm' })]` on a header restyles every nav button, zero CSS. This is
   _the_ answer to "all the Xs in here should look like Y". A single element takes the
   option as its own attribute instead (`<tui-textfield tuiTextfieldSize="s">`), not a
   component-level provider written for one consumer.
4. **Design tokens** for one-off values: `var(--tui-…)` everywhere, shadows included
   (`box-shadow: var(--tui-shadow-small)`, never `0 1rem 2.5rem rgb(0 0 0 / 14%)`); define new knobs as CSS
   custom properties bound from the template (`[style.--gap.rem]`).
5. **`g-*` global utilities** (shared stylesheet only — never re-declared per app/component):
   layout (`g-page`, `g-form`, `g-table`, `g-aside`, `g-buttons`, a marketing site's
   `g-band`/`g-wrap` system) and text colors (`g-positive/negative/warning/info/primary/secondary/tertiary`)
   for things with no appearance input — `<tui-icon class="g-positive">`, never a
   `tui-icon { color: … }` rule in the component — and the selected state, `g-active`
   (`routerLinkActive="g-active"`, `[class.g-active]`): a selected button keeps its appearance
   instead of swapping it in an `[appearance]` ternary.
6. **`:host` layout CSS last**: `display: grid/flex`, `gap`, sizing. Modern CSS is expected —
   logical properties (`inline-size`, `margin-block`, `inset-inline-start`), `:has()`,
   `color-mix()`, `clamp()`, container queries, `dvh`. Fluid sizing via `min(36rem, 90vw)`.
   Taiga SCSS utils import into inline styles: `@use '@taiga-ui/styles/utils' as taiga` +
   `@include taiga.transition(...)`. A state class nests under its element
   (`.search { …; &._open { … } }`). A class names a state, never a part: a card's trailing
   row is a `<footer>` styled as `footer {}`, a number over its caption is a `tuiTitle`, not
   `._rules`, `._percent` or `li > span:last-child`.

**`tuiCardLarge` owns its stack.** Its column `gap` and `align-items: stretch` sit at specificity
0,3,0, so a component's `[tuiCardLarge] { gap; align-items: center }` silently loses. A card that
is one row carries the row primitive on itself, `<div tuiCardLarge="compact" tuiHeader="body-s">`,
which the stack rule skips; content that must centre keeps a plain `:host` box. The stack also
pushes its last child to the bottom (`margin-block-start: auto`) and spaces a `> footer`, so a
card's closing row is a `<footer>` that takes both, never a `margin: 0 !important` against them.
**That `<footer>` holds buttons alone.** Taiga gives each button directly in it a `0.25rem` bottom
margin, so a button beside an input there sits 4px above it. A row of fields with the button that
acts on them is a `<form>` or `<div>` with one global class (ops-server's `.g-controls`: a
wrapping flex row, `align-items: center`), never a style copied per page.

**Floating cards in the light theme pool their shadows.** Large cards close together
(`appearance="floating"`, `--tui-shadow-medium`) blur into a grey wash between them. Where cards
sit on `--tui-background-base-alt`, drop the shadow on cards,
`[tuiCardLarge] { --tui-shadow-medium: none }`, and let a darker light `base-alt` carry the
contrast.

**Cards stacked on a page take their gap from one global rule.** `tuiCardLarge` has no outer
margin and expects its parent to space it, so a page's cards one after another touch and their
shadows overlap. Each page adding its own `[tuiCardLarge] + [tuiCardLarge]` margin is the
copy-per-page bug. Space a routed page's cards once, in the global stylesheet:
`router-outlet + * > [tuiCardLarge] + [tuiCardLarge] { margin-block-start: 1rem }`. Leave
stacked cards as direct children of the block-flow page host. Put side-by-side cards in a
separate grid container with its own `gap`; the selector matches adjacent cards by DOM position,
not by layout.

**Space with margins, not a flex column.** A page is block flow. The element that needs room
takes a margin (`header { margin-block-end: 1.25rem }`, `form { margin-block-start: 2rem }`).
`:host { display: flex; flex-direction: column; gap }` is for a stack of like rows, never just to
put space between a header and what follows it. A routed page declares no
`:host { display: block }`, width or padding: the shell's seam,
`router-outlet ::ng-deep + * { display: block; inline-size: min(100%, …); margin-inline: auto }`,
sets all of them once.

**A list's gutter is `--tui-padding-inline` plus `tuiCellStretch`.** Set
`--tui-padding-inline: 0.5rem` on the element holding the rows and put `tuiCellStretch` on each
`[tuiCell]`. The row's hover background bleeds into the gutter while its text stays aligned with
the header above. A `margin-inline: -0.5rem` on the list paired with padding on every row is
the same thing done by hand.

**iOS zooms the page into a focused field whose text is under 16px**, and Taiga's `m` and `s`
textfields are 14px. Load this rule once per app, whatever field size it uses. Share the rule
across apps in the same workspace without pulling in their themes:

```scss
@supports (-webkit-touch-callout: none) {
  :root body :is(input, textarea):not(:where([type='checkbox'], [type='file'], [type='radio'], [type='range'])) {
    font-size: max(16px, 1em);
  }
}
```

`:root body` outranks Taiga's `font: inherit` on its inputs, which loads later. Never stop the zoom
with `maximum-scale` or `user-scalable=no` in the viewport tag: an app installed to the Home Screen
honours them for pinch-zoom too, and Android Chrome does everywhere.

Responsive: **no `@media` for the app-standard mobile swap.** CSS: `tui-root._mobile &` /
`:host-context(tui-root._mobile)`. TS/template: `inject(TUI_BREAKPOINT)` / `WA_IS_MOBILE` +
`@if` — render **one DOM**, restyled or swapped per breakpoint; duplicated `.desktop`/`.mobile`
DOM pairs get rewritten (the CSS-only responsive table: cells carry `[attr.data-label]`, mobile
restyles with `td[data-label]::before { content: attr(data-label) ': ' }`). A component that
must diverge from the app threshold uses its own `@media` with a comment saying so.

**A child carries no layout for its parent.** Where a reusable component sits (a resizer's
`inset-inline`) is the parent's rule, not a `side="start"` variant on the child; a shell that
wants its routed pages to flow into its card says so once,
`::ng-deep > :last-child { display: contents }`, not through a `g-*` class every page puts on
its host. The same goes for the side gutter. A row component carries no inline padding; the
column gives its children `inline-size: min(100% - 2rem, 56rem); margin-inline: auto`. When the
padding moves out of a row, grep for every host that renders it, since each one now owes the row
a gutter. Hiding an element on phones is `display: none` under
`:host-context(tui-root._mobile)`; an `@if` on the breakpoint is for branches that differ.

A scroll container — computed `overflow` of `hidden`, `auto` or `scroll`, as `tui-scrollbar`
is — has a zero automatic minimum as a grid item, and on its main axis as a flex item, so a
zero `min-*-size` on that axis is noise. `overflow: clip` is not one and keeps its content-based
minimum. Never `outline: none` — the focus ring stays.

`::ng-deep`: tolerated only at shell seams (piercing `tui-scrollbar` internals, a shell laying
out its routed child, styling `[innerHTML]` content) — never component-to-component.
`!important`: `g-*` utilities and documented Taiga-collision one-offs only. Both are review
flags otherwise.
