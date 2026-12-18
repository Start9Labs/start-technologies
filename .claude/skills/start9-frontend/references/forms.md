# Forms

- **`inject(NonNullableFormBuilder).group({...})` with array shorthand** as a field initializer;
  types are inferred, never annotated. Inline literal narrowing where needed
  (`protocol: ['tcp' as Protocol]`). `FormBuilder`/untyped `FormControl`: banned (the one
  exception: a spec-driven dynamic form engine, whose shape is data, uses `UntypedFormBuilder`).

```ts
protected readonly form = inject(NonNullableFormBuilder).group({
  code: [inject(ActivatedRoute).snapshot.queryParamMap.get('code') || '', Validators.required],
  email: ['', [Validators.required, Validators.pattern(email)]],
})
```

- **Name controls after the API's fields** (`email_notifications`, not `emailNotifications`), so
  the form round-trips the payload with no mapping either way: `this.form.reset(settings)`,
  `api.updateSettings(this.form.getRawValue())`.
- **Normalize input in one place.** A trimming directive on the input (on blur and Enter) is
  the whole mechanism; submit handlers read `getRawValue()` and never `setValue(value.trim())`
  a second time.
- **Field anatomy** (the v5 textfield composition API — legacy `tui-input-*` components are
  extinct):

```html
<form tuiForm="m" [formGroup]="form" (submit.prevent)="save()">
  <tui-textfield>
    <label tuiLabel>Email</label>
    <input tuiInput formControlName="email" />
  </tui-textfield>
  <tui-error formControlName="email" />
  <footer>
    <button tuiButton appearance="flat" type="button" (click)="context.$implicit.complete()">Cancel</button>
    <button tuiButton [loading]="saving()">Save</button>
  </footer>
</form>
```

**A label goes inside the textfield only when it is short, and only at size `m` or `l`.** An
inner label stays on one line: Taiga ellipsizes it at boosted specificity
(`[tuiLabel][tuiLabel][tuiLabel]` in `@taiga-ui/styles/components/textfield.less`), and
`tuiFade` on it only trades the ellipsis for a fade. Never override that with CSS. Any
explanation goes in a `<tui-icon [tuiTooltip]="…" />` inside the same textfield (Taiga's Input
page, Basic). A size-`s` textfield has no room for a label at all, so Taiga draws an inner
`label[tuiLabel]` above the box, over whatever sits there. Size `s` comes from
`tuiTextfieldSize="s"`, from a `tuiForm="s"` (which passes its size to its textfields), or from
an `s` set by `tuiTextfieldOptionsProvider`. At size `s`, and for a label that must be long, the
label wraps the textfield instead; Taiga stacks the two and lets the label wrap:
`<label tuiLabel>Fiscal year<tui-textfield>…</tui-textfield></label>`.

Password reveal: `<tui-icon tuiPassword />` inside the textfield — **import `TuiIcon`
alongside `TuiPassword`**, or `TuiPassword` matches the bare element name, `TuiIcons`
never applies, and the page dies at runtime with `NG0201: No provider for TuiIcons`
that `strictTemplates` cannot see.

**Selects use the native picker on phones** (Taiga's Select page, Native picker). The closed
field can still truncate; opening it shows the device's option list. `TuiSelect` bundles
`TuiNativeSelect` (`select[tuiSelect]`, taking `[items]`, `[labels]` for optgroups and
`[placeholder]`). Use a shared `[stringify]` on the textfield for object values. Keep the desktop
dropdown in its own `@if`: a control-flow block with two root nodes misses the textfield's
`input` slot (Angular's NG8011).

Inside the owning `[formGroup]`, bind both branches to the same control. Import
`ReactiveFormsModule`, `TuiChevron`, `TuiDataListWrapper` and `TuiSelect`, and set
`protected readonly mobile = inject(WA_IS_MOBILE)`.

```angular
<tui-textfield tuiChevron [tuiTextfieldCleaner]="false">
  <label tuiLabel>Subnet</label>
  @if (mobile) {
    <select tuiSelect formControlName="subnet" [items]="subnets"></select>
  } @else {
    <input tuiSelect formControlName="subnet" />
  }
  @if (!mobile) {
    <tui-data-list-wrapper *tuiDropdown [items]="subnets" />
  }
</tui-textfield>
```

A radio group is one
`<tui-radio-list formControlName="x" [items]="…" [itemContent]="tpl" />` (kit) — never a
`tuiGroup` of hand-written `label tuiBlock` + `input tuiRadio` rows.

- **`tuiForm` lays out its own children**: each `<fieldset>` with its `<legend>` is a row, a
  `<div tuiHeader>` heads a group, a `<footer>` holds the actions — a lone "Back to sign in" link
  included. No flex header, `<hr>` divider, or legend font/padding CSS on top of it.
- **A repeated line is a `<fieldset>` row in the `tuiForm`**, never a hand-styled flex row: Taiga
  lays the row out as a wrapping grid. Put `formArrayName` on an `ng-container` and
  `[formGroupName]` on each `<fieldset>`. The `<legend>` names the line and holds its remove
  button (`type="button" tuiIconButton appearance="icon" size="xs"`, with an accessible name).
  Put each field that displays an error and its `<tui-error>` in a `<div tuiForm>` cell. Match
  the cell's size to the enclosing form, for example `tuiForm="m"` on both. Taiga's negative
  error margin applies to descendants; the cell's matching gap keeps the error below the field.

- **Error messages are declarative and central**: bare `<tui-error formControlName="x" />` +
  `tuiValidationErrorsProvider({...})` — at root for a monolingual app, in **component
  `providers`** per dialog/page, or via a wrapper provider that routes messages through i18n
  (messages as reactive `computed` signals).
  Never per-field message markup; never the legacy `[error]="[] | tuiFieldError | async"` chain.
- **Cross-field validation is declarative**: `[tuiValidator]="form.value.password || '' |
tuiMapper: match"` with a `match(pw): ValidatorFn` factory — or plain validator functions on
  the group. Imperative `setValidators` juggling in lifecycle hooks is tracked debt.
- **Submit**: prefer an **enabled** submit that runs
  `tuiMarkControlAsTouchedAndValidate(this.form)` and bails if invalid — from review: _"a good
  UX pattern is to not disable it… so that I can see all the fields I forgot to type in."_
  `[disabled]="form.invalid"` is acceptable on tiny one/two-field forms. Async flow is the
  signal + try/catch/finally with a toast on failure, or the app's action wrapper (state.md).
  Zoneless-safe
  validity: `formStatus = toSignal(this.form.statusChanges, { initialValue: this.form.status })`;
  a full-page form's Cancel is `type="reset"` disabled on `form.pristine`.
- **Single ad-hoc fields skip reactive forms**: `[(ngModel)]="signal"`
  (+ `[ngModelOptions]="{standalone: true}"` inside a formGroup context), `linkedSignal`
  clearing the error on edit.
- **Masking**: Maskito (`@maskito/*`) where real masking is needed, such as IP addresses.
