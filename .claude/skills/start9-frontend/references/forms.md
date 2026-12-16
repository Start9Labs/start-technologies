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

**A label goes inside the textfield only at size `m` or `l`.** A size-`s` textfield has no room
for one, so Taiga draws an inner `label[tuiLabel]` above the box, over whatever sits there. Size
`s` comes from `tuiTextfieldSize="s"`, from a `tuiForm="s"` (which passes its size to its
textfields), or from an `s` set by `tuiTextfieldOptionsProvider`. There, the label wraps the
textfield instead, and Taiga stacks the two:
`<label tuiLabel>Fiscal year<tui-textfield>…</tui-textfield></label>`.

Password reveal: `<tui-icon tuiPassword />` inside the textfield — **import `TuiIcon`
alongside `TuiPassword`**, or `TuiPassword` matches the bare element name, `TuiIcons`
never applies, and the page dies at runtime with `NG0201: No provider for TuiIcons`
that `strictTemplates` cannot see. Selects:
`<tui-textfield tuiChevron [stringify]="fn"><input tuiSelect /><tui-data-list *tuiDropdown>…`
(or `<tui-data-list-wrapper *tuiDropdown [items]="…" />`). A radio group is one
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
