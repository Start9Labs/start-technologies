# Recipes

Step lists that stitch the references together. Each step names where its rule lives.

**Add a routed page**

1. `routes/<name>/index.ts`: selectorless `@Component` + `export default class <Name>`
   (components.md).
2. Route entry: `{ path: '<name>', loadComponent: () => import('./routes/<name>') }`
   (routing.md).
3. Data via the app's service pattern and the three-arm `@if` (state.md); i18n every string in
   apps with i18n (conventions.md).

**Add a dialog** — overlays.md, Dialogs: a selectorless component in `routes/<feature>/dialog.ts`
with `injectContext`, a form per forms.md, its validation messages in the dialog's `providers`,
and long copy in `data` rather than the label.

**Add a form** — forms.md, top to bottom.

**Add a table page** — a `table[appX]` component with
`hostDirectives: [{ directive: TuiTableDirective, inputs: ['sorter'] }]`, or `<table tuiTable>`
with `th[tuiTh]`/`td[tuiTd]` (`@taiga-ui/addon-table`). Never hand-write cell padding, borders
or fonts.

- A body `th[tuiTd]` sticks to the inline start on its own, so it is the row header of a table
  that scrolls sideways (pair it with `<th tuiTh [sticky]="true">`); a column that shouldn't
  stick is `td[tuiTd]`. `tuiTable` needs `border-collapse: separate`, so never re-collapse it.
- **A card around a table marks a named section.** Use one when the table has a title of its own
  (`tuiCardLarge` > `header[tuiHeader]` with the title and its action > table: StartTunnel's
  Servers and Clients), sits beside other sections, or belongs to a record or form. A table that
  is the page's main content, under the page's own title, sits on the page with its filters and
  paging (StartWRT's Security Profiles). Never nest a card in a card to hold a table.
- `@for (… track item.id)`; `[tuiSkeleton]` while loading; row actions in a `tuiDropdown` with
  `<tui-data-list *tuiDropdown="let close">` (overlays.md).
- On mobile, cells label themselves (`[attr.data-label]`) and restyle under
  `:host-context(tui-root._mobile)` (styling.md, Responsive) — never a second DOM.

**Create a reusable control component** — components.md, Selectors.

**Add an app to a workspace / stand up a new repo** — bootstrap.md. Copy the newest sibling,
not the oldest; the repo-root `FRONTEND.md` may name it. Give the new app its `FRONTEND.md`
(SKILL.md).

**Restyle something** — walk the ladder in styling.md and stop at the first rung that works.
If you're about to write CSS, say which rungs you ruled out and why.

**Add an i18n string** — conventions.md.

**Add a backend endpoint** — extend the abstract `ApiService` and both `LiveApiService` and
`MockApiService` (skipping the mock breaks the mock dev server), with types from the generated
bindings or shared schemas, plus whatever else the app's `FRONTEND.md` or `AGENTS.md` lists for
a new endpoint.
