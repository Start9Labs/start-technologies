---
name: start9-frontend
description: Start9 house style for every Angular + Taiga UI web frontend whose source Start9 controls; a new Start9 web UI is Angular + Taiga unless someone specifies otherwise. Use BEFORE writing or reviewing any frontend code in these apps — components, templates, styles/CSS, forms, dialogs/toasts, routing, state, DI, i18n — and when bootstrapping a new Start9 web UI or upgrading Angular/Taiga. Includes doctrine, recipes, an antipattern catalog distilled from the fleet's refactor history, a verified Taiga 5 API reference, and the spec of the FRONTEND.md file each app keeps for its own facts.
---

# Start9 Frontend — Angular + Taiga UI house style

Canonical for **every Angular + Taiga web UI whose source Start9 controls**, distilled from
the fleet's codebases and from the refactor and review history that shaped them. A new Start9
web UI is Angular + Taiga unless someone specifies otherwise. Follow it and new code matches
the fleet; deviate and expect it to be rewritten in review. The skill holds no app's facts:
each app records them in its `FRONTEND.md` (below).

**Authority order: Taiga UI docs > this skill > neighboring code**, except where an app's
`FRONTEND.md` records a sanctioned divergence. The codebases are
mid-migration — _"matches existing repo patterns" is not a quality bar_; old code is often
exactly what this skill exists to eliminate. Never guess a Taiga API: verify against the
`taiga-ui-mcp` MCP server or `https://taiga-ui.dev/llms-full.txt`.

**House style does not expand visual scope.** Transport, data and lifecycle refactors preserve
existing presentation unless a visual change is requested or required for the feature. Keep
unrelated redesigns in a separate PR; do not turn touching a component into a styling migration.

## Reference files (read on demand — don't preload)

| File                            | Read when                                                                                               |
| ------------------------------- | ------------------------------------------------------------------------------------------------------- |
| `references/bootstrap.md`       | creating/touching app.config, main.ts, angular.json, icons, theming, or a new app/repo                  |
| `references/components.md`      | writing any component or template (selectors, hostDirectives, signal APIs, control flow)                |
| `references/styling.md`         | about to write ANY CSS (the escalation ladder, breakpoints, tokens)                                     |
| `references/di.md`              | providers, tokens, inject patterns, shared-library authoring                                            |
| `references/state.md`           | services, data flow, loading/error UX, API/RPC integration                                              |
| `references/forms.md`           | any form, validation, or submit flow                                                                    |
| `references/overlays.md`        | dialogs, confirms, toasts, dropdowns, hints, drawers                                                    |
| `references/routing.md`         | route files, guards, navigation, URL state                                                              |
| `references/conventions.md`     | i18n strings, file naming, folder structure, import order                                               |
| `references/antipatterns.md`    | reviewing code, refactoring, or upgrading Angular/Taiga (before→after catalog + verbatim review quotes) |
| `references/taiga.md`           | unsure of a Taiga 5 API; v4→v5 renames; need→primitive lookup table                                     |
| `references/upgrading-taiga.md` | bumping an app's Taiga version                                                                          |
| `references/recipes.md`         | step-by-step: new page, dialog, form, table, control component, endpoint                                |

Before writing a utility or component, check the shared libraries the app's `FRONTEND.md`
lists; it may already exist there.

## Per-app facts: `FRONTEND.md`

An Angular + Taiga app keeps a `FRONTEND.md` at its project root, beside its `src/`. A
repo-root `FRONTEND.md` holds what every app in that repo shares; an app's file adds to it and
wins where they differ. A single-app repo keeps one file, at the repo root. Read the repo-root
file and the app's file before working on the app. An app without one is still governed by
this skill; add the file in the first change that needs one of its facts.

It carries these sections, in this order, each only where the app has something to say:

- **Workspace** — install and prebuild steps, build-time config, how a new app joins, the
  icon setup; usually only in a repo-root file.
- **Change detection** — zone.js or zoneless.
- **Theme** — light, dark or both; what selects it; where the token sheet lives.
- **i18n** — whether the app translates; its dictionaries; the check command.
- **Backend** — transport, the API service and its error types, the action wrapper, the
  dev/mock backend and how to switch to it. Link the `ARCHITECTURE.md` that owns the transport.
- **Shared libraries** — what the app may consume and what to look for there first.
- **Verify** — the commands that make up the bar in doctrine 9.
- **Rules** — app-specific frontend rules and sanctioned divergences from this skill.

Stack versions are not repeated there: `package.json` is their record. Nor is anything the
app's `AGENTS.md` or a parent `FRONTEND.md` already says; link it.

```markdown
# FRONTEND.md — <app>

Facts the `start9-frontend` skill needs about <app>. Adds to <parent FRONTEND.md, if any>.

## Change detection

Zoneless.

## Theme

Dark, `provideTaiga({ mode: 'dark' })`. Tokens: `src/styles.scss`.

## i18n

None; strings are English literals.

## Backend

REST `/_api` on the same origin through `ApiService`; `MockApiService` when `useMocks`.

## Verify

`npm run check`, `npm run build`.
```

## Stack

`package.json` is the record of an app's Angular, Taiga, TypeScript and rxjs versions; read it
before relying on a version-specific API. Taiga is **pinned exact**. Whenever you work on an
app's UI, bump it to the latest release first, following `references/upgrading-taiga.md`.
Zoneless is the target state — write all new code zoneless-safe, whatever mode the app's
`FRONTEND.md` records.

## Doctrine

1. **Taiga does it all.** Components, layout, forms, dialogs, icons, theming, animation. If
   you're hand-rolling HTML/CSS/JS for something that feels generic, Taiga ships it — look it
   up first. "If you think Taiga can't do something, you're probably wrong."
2. **Never guess a Taiga API.** Taiga 5 is fast-moving and easy to hallucinate. Verify every
   component/directive/token against the docs before use.
3. **Configure the design system, don't fight it.** The escalation ladder for any visual need:
   ① a Taiga primitive/appearance → ② an option provider (root or component `providers`) →
   ③ a `--tui-*` design-token override in the theme sheet → ④ a shared `g-*` utility class →
   ⑤ a few lines of `:host` layout CSS. Reaching for ⑤ first means you missed ①–④.
4. **Delete code.** The canonical refactors are net-negative. The best version has fewer lines,
   fewer files, fewer wrappers, fewer names. Don't restate framework defaults, don't name
   single-use values, don't duplicate markup per breakpoint.
5. **Signals at the component boundary; RxJS composes once, in services.** Components read
   signals; services own streams and convert with `toSignal` at the edge. Data is never
   manually subscribed in a component.
6. **One source of truth per fact.** Nav links live in one object; validation messages in one
   provider map; sizes in option providers; colors in the theme sheet.
7. **Everything host-related goes in the decorator.** `host: {}` for classes/attrs/listeners/
   style bindings, `hostDirectives` for composition. `@HostBinding`/`@HostListener` are dead.
8. **English strings are i18n keys** (apps whose `FRONTEND.md` lists i18n): every user-facing
   string goes through `| i18n` and exists in every dictionary; `tsc` enforces via the
   `i18nKey` type.
9. **Verification is the type check + a manual pass; a test only where logic earns it.**
   The app's check command (strict + `strictTemplates`), its i18n check, a prod build and
   clicking through the app are the bar; `FRONTEND.md` names the commands. A test is for state machinery a manual pass can't drive deterministically
   — request sequencing, a store's transitions, merge order — written with `node:test` against
   the plain class and wired into `check`; never for a template, a style or what a component
   renders. No test framework; don't claim "tests pass" in a repo that has none.
10. **The docs ship with the change — this skill first.** This skill is the fleet-wide
    frontend source of truth: sibling repos reach it through committed symlinks. When
    frontend conventions or idioms change, update `SKILL.md` and the affected
    `references/*.md` in the same change; when an app's facts change, update its
    `FRONTEND.md`. A fact about one app never goes into the skill.

## If you learned Angular anywhere else — the surprise index

- **No `NgModule` anywhere** — standalone components only.
- **No `.html`/`.scss` component files.** 100% inline `template:` and `styles:` — one file
  per component.
- **No constructor parameter injection.** `inject()` in field initializers, even chained:
  `protected route = toSignal(inject(Router).events)`.
- **No `ngOnInit`.** Field initializers; a bare `constructor() { this.load() }` kicks off
  fetches; `afterNextRender` for browser-only side effects.
- **No `*ngIf`/`*ngFor`/`ngClass`/`ngStyle`.** `@if`/`@for` (with `track`), `@let`,
  `@switch`; `[class.x]` and unit-typed `[style.prop.unit]` bindings.
- **No `@Input`/`@Output`/`@ViewChild` decorators.** `input()`, `input.required()`,
  `output()`, `model()`, `viewChild()`, `contentChild()`.
- **No `provideAnimations()`.** Taiga 5 animates with CSS (`TuiAnimated`).
- **No explicit event-plugins provider.** `provideTaiga()` bundles it — that's what makes
  `(submit.prevent)`, `(click.self)`, `.stop`, `.capture` modifiers work.
- **No `TuiAlertService`.** Toasts are `TuiNotificationService`; blocking loaders are
  `TuiNotificationMiddleService`.
- **No `FormBuilder`.** `inject(NonNullableFormBuilder).group({...})` with array shorthand;
  `[(ngModel)]="signal"` for single ad-hoc fields.
- **No icons inside switches.** `tuiSwitchOptionsProvider({ showIcons: false })` in the
  app config; a toggle is a track and a thumb.
- **No autofocus on phones.** A focused field opens the keyboard over the page. Bind
  `[tuiAutoFocus]="!isMobile"` with `isMobile = inject(WA_IS_MOBILE)`, the device rather than
  the breakpoint.
- **No cleaner on a select.** `[tuiTextfieldCleaner]="false"` on every `tui-textfield` holding
  an `input[tuiSelect]`; the default is on, and it also lets Backspace clear the choice.
- **No `input[tuiSelect]` on phones.** `@if (mobile)` swaps in `select[tuiSelect]`, the native
  picker, with the data list desktop-only (forms.md, Field anatomy).
- **No long label inside a textfield.** Taiga keeps it to one line with an ellipsis; explain in
  a `tui-icon[tuiTooltip]` instead, or wrap the textfield in the label.
- **No route-level `providers`,** no resolvers, few guards (inline `canMatch` arrows).
  Providers go on components — lazy-route providers spin up confusing semi-root injectors.
- **No `@media` queries** for the app-standard mobile swap: `tui-root._mobile &` CSS,
  `TUI_BREAKPOINT`/`WA_IS_MOBILE` signals, template `@if` swaps — one DOM, never two.
- **No BEM, no barrels, no `index.ts` re-exports** in apps. Taiga-style `_state` classes and
  shared `g-*` utilities; deep relative or `src/`-absolute imports.
- **No semicolons.** Prettier: `singleQuote`, `semi: false`, `arrowParens: "avoid"`,
  `trailingComma: "all"`, `htmlWhitespaceSensitivity: "ignore"`, `tabWidth: 2`.
- **No ESLint, no test framework.** Logic tests are `node:test` (doctrine 9). Prettier runs
  via husky/lint-staged — never `git commit --no-verify`; fix the formatting.
- **Suffixless files and classes** in new code: `routes/devices/index.ts` exporting
  `export default class Devices`, plus `dialog.ts`, `table.ts`, `service.ts` —
  not `devices-page.component.ts` / `DevicesPageComponent`.
- **Services can _be_ Observables** (`class ConnectionService extends Observable<boolean>`);
  tokens can _be_ signals (`new InjectionToken('…', { factory: () => signal(false) })`).
- **`DOCUMENT` and `@Service()` import from `@angular/core`** now — `@Service()` is the
  emerging norm for new services over `@Injectable({providedIn: 'root'})`.
- **The mock backend is a DI swap**: `useClass: useMocks ? MockApiService : LiveApiService`.

## Review checklist (greppable)

Run it against your diff before you push. Any hit is a finding unless it matches a
documented exception in the reference files:

```
NgModule                    constructor(private           *ngIf / *ngFor
ngClass / ngStyle           @Input( / @Output( / @ViewChild(
@HostBinding / @HostListener
templateUrl / styleUrl
FormBuilder (not NonNullable)   new FormGroup(            : any
provideAnimations           TuiAlertService               tuiFieldError
ngOnInit                    setTimeout                    .subscribe( [outside allowed shapes]
::ng-deep                   !important                    letter-spacing / text-transform
#[0-9a-f]{3,6} [outside the theme sheet]                  @media [outside documented divergences]
window. / document. / localStorage [outside infrastructure]
providers: [ on a route     track $index [on entity lists]
input<T | null>(null)       display: grid on :host of a wrapper around one child
display: contents [on :host around one Taiga primitive]   outline: none
[(tuiDropdownOpen)] [for a plain menu]                     .trim() [in a submit handler]
box-shadow: 0 … rgb(        tui-icon { color              border-radius [on a hand-built pill/avatar/card]
[tuiCardLarge] + [tuiCardLarge] [in a component's styles]
tuiTextfieldSize="s" / tuiForm="s" [with a label[tuiLabel] inside the textfield]
white-space / text-overflow [on a [tuiLabel]]   input tuiSelect [without a WA_IS_MOBILE select swap]
```

Softer review questions: does a `computed` just reshape for the template (→ pipe)? Is a value
named but used once (→ inline)? Does a field alias a service's signal or a method wrap its call
(→ expose the service to the template)? Do form controls rename the API's fields (→ same names,
no mapping)? Is the same appearance/size attribute repeated (→ option provider)? Is there a
second DOM for mobile (→ one DOM + `_mobile` CSS)? Does a light theme block reuse dark status
text colours (→ Taiga light palette, see bootstrap.md)? Did copy ship in Title Case (→ sentence
case)? Is a Taiga API used that you didn't verify against the docs?
