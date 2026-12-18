import { Component, computed, effect, inject, signal } from '@angular/core'
import { takeUntilDestroyed, toSignal } from '@angular/core/rxjs-interop'
import {
  FormsModule,
  NonNullableFormBuilder,
  ReactiveFormsModule,
} from '@angular/forms'
import { TuiAnimated } from '@taiga-ui/cdk'
import {
  TuiButton,
  TuiCheckbox,
  TuiDialogContext,
  TuiError,
  TuiLabel,
  TuiInput,
  TuiNotification,
  TuiTextfield,
  tuiTextfieldOptionsProvider,
  TuiTitle,
} from '@taiga-ui/core'
import {
  TuiChevron,
  TuiDataListWrapper,
  TuiFiles,
  TuiSelect,
  TuiTextarea,
} from '@taiga-ui/kit'
import { TuiForm } from '@taiga-ui/layout'
import { injectContext, PolymorpheusComponent } from '@taiga-ui/polymorpheus'
import {
  catchError,
  defer,
  EMPTY,
  map,
  merge,
  startWith,
  switchMap,
} from 'rxjs'

import { DnsList } from 'src/app/components/dns-list'
import { provideHelp } from 'src/app/help/help'
import { ModalHelp } from 'src/app/help/modal-help'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import {
  fill,
  provideTranslatedValidationErrors,
} from 'src/app/i18n/validation-errors'
import { OutboundVpnCreateRequest } from 'src/app/services/api/api.service'
import {
  fillDnsList,
  plainServers,
  toDnsList,
  tunnelDefault,
  tunnelList,
} from 'src/app/utils/dns'
import {
  AddClientDialogData,
  getAddOutboundVpnForm,
  OUTBOUND_VALIDATION_ERRORS,
} from './utils'
import { readWireGuardDraft } from './wireguard-config'

@Component({
  template: `
    <form
      tuiForm="m"
      [style.margin-top.rem]="1"
      [formGroup]="form"
      (submit.prevent)="save()"
    >
      <tui-textfield>
        <label tuiLabel>{{ 'Label' | i18n }}</label>
        <input
          tuiInput
          [placeholder]="'e.g. Mullvad Sweden' | i18n"
          formControlName="label"
        />
      </tui-textfield>
      <tui-error formControlName="label" />
      @if (!config().trim()) {
        <label tuiInputFiles class="g-action" [style.min-block-size.rem]="6">
          <input tuiInputFiles accept=".conf" [formControl]="file" />
          <ng-template>
            <div>
              {{ 'Drop WireGuard' | i18n }}
              <b>.conf</b>
              {{ 'file here' | i18n }}
              <div>{{ 'or click to browse' | i18n }}</div>
            </div>
          </ng-template>
        </label>
        <tui-error [formControl]="file" />
      }
      <tui-textfield>
        <label tuiLabel>{{ 'WireGuard config' | i18n }}</label>
        <textarea
          tuiTextarea
          formControlName="config"
          spellcheck="false"
          autocomplete="off"
          [placeholder]="placeholder"
          [minRows]="4"
          [maxRows]="16"
        ></textarea>
      </tui-textfield>
      <tui-error formControlName="config" />
      @if (restriction(); as warning) {
        <div
          tuiNotification
          tuiAnimated
          [appearance]="warning.widened ? 'info' : 'warning'"
        >
          <div tuiTitle>
            <b>{{ warning.title }}</b>
            @if (!warning.widened) {
              <div tuiSubtitle>
                {{
                  "Profiles routed through this VPN can't reach the rest of the internet."
                    | i18n
                }}
              </div>
            }
          </div>
          <label tuiLabel>
            <input
              type="checkbox"
              tuiCheckbox
              [ngModel]="warning.widened"
              [ngModelOptions]="{ standalone: true }"
              (ngModelChange)="toggleAllowAll()"
            />
            {{ 'Allow every address to be reached through this VPN' | i18n }}
          </label>
        </div>
      }
      <tui-textfield tuiChevron [stringify]="stringifyTarget">
        <label tuiLabel>{{ 'Connects via' | i18n }}</label>
        <input tuiSelect formControlName="target" />
        <tui-data-list-wrapper *tuiDropdown [items]="context.data.targets" />
      </tui-textfield>
      <fieldset>
        <legend>{{ 'DNS' | i18n }}</legend>
        <app-dns-list
          [form]="form.controls.dns"
          [whenEmpty]="tunnelDefault(ipv4())"
        />
      </fieldset>
      <footer>
        <button
          tuiButton
          type="button"
          appearance="flat"
          (click)="context.$implicit.complete()"
        >
          {{ 'Cancel' | i18n }}
        </button>
        <button tuiButton [disabled]="!dnsValid()">
          {{ 'Add VPN' | i18n }}
        </button>
      </footer>
    </form>
  `,
  hostDirectives: [ModalHelp],
  providers: [
    provideHelp('/outbound/dialog'),
    tuiTextfieldOptionsProvider({ cleaner: signal(false) }),
    provideTranslatedValidationErrors(OUTBOUND_VALIDATION_ERRORS),
  ],
  imports: [
    TuiForm,
    TuiTextfield,
    TuiError,
    ReactiveFormsModule,
    FormsModule,
    TuiFiles,
    TuiTextarea,
    TuiNotification,
    TuiTitle,
    TuiAnimated,
    TuiCheckbox,
    TuiLabel,
    TuiSelect,
    TuiDataListWrapper,
    TuiChevron,
    TuiButton,
    TuiInput,
    DnsList,
    i18nPipe,
  ],
})
class AddClient {
  private readonly i18n = inject(i18nPipe)
  private readonly builder = inject(NonNullableFormBuilder)
  protected readonly context =
    injectContext<
      TuiDialogContext<OutboundVpnCreateRequest, AddClientDialogData>
    >()
  protected readonly form = getAddOutboundVpnForm(
    this.builder,
    this.context.data.existingLabels,
  )
  protected readonly tunnelDefault = tunnelDefault
  protected readonly dnsValid = toSignal(
    this.form.controls.dns.statusChanges.pipe(map(s => s !== 'INVALID')),
    { initialValue: true },
  )

  protected readonly file = this.builder.control<File | null>(null)
  protected readonly placeholder =
    '[Interface]\nPrivateKey = …\nAddress = …\n\n[Peer]\nPublicKey = …\nAllowedIPs = 0.0.0.0/0, ::/0\nEndpoint = …'

  protected readonly config = toSignal(
    this.form.controls.config.valueChanges.pipe(
      startWith(this.form.controls.config.value),
    ),
    { requireSync: true },
  )

  private readonly draft = computed(() => readWireGuardDraft(this.config()))
  protected readonly ipv4 = computed(() => this.draft()?.preferIpv4 ?? true)
  /** The config before the box was ticked, and the config that ticking it wrote. */
  private readonly allowAll = signal<{
    original: string
    written: string
  } | null>(null)
  /** Unset once the config differs from what ticking the box wrote. */
  private readonly widenedFrom = computed(() => {
    const state = this.allowAll()
    return state?.written === this.config() ? state.original : null
  })
  protected readonly restriction = computed(() => {
    const original = this.widenedFrom()
    const widened = original !== null
    const draft = widened ? readWireGuardDraft(original) : this.draft()
    const restriction = draft?.routingRestriction()
    if (!restriction) return null
    const ranges = restriction.allowedIps.join(', ')
    const title = ranges
      ? fill(
          this.i18n.transform(
            widened
              ? 'The config allowed only {ranges}'
              : 'This VPN carries only {ranges}',
          ),
          { ranges },
        )
      : this.i18n.transform(
          widened
            ? 'The config allowed no destinations'
            : 'This VPN has no allowed destinations',
        )
    return { widened, title, routeAll: restriction.routeAll }
  })

  // Preserves DNS edits while the imported servers and fallback stay unchanged.
  private readonly dnsSeed = computed(
    (servers = this.draft()?.dnsServers ?? []) => ({
      servers,
      ipv4: !servers.length && this.ipv4(),
    }),
    {
      equal: (a, b) =>
        a.ipv4 === b.ipv4 &&
        a.servers.length === b.servers.length &&
        a.servers.every((server, index) => server === b.servers[index]),
    },
  )

  // Editing the draft cancels the read and clears the file selection.
  private readonly fileImport = merge(
    this.file.valueChanges,
    this.form.controls.config.valueChanges.pipe(map(() => null)),
  )
    .pipe(
      switchMap(file => {
        if (!file) {
          if (this.file.value) this.file.reset()
          return EMPTY
        }
        this.file.markAsTouched()
        if (!this.file.valid) return EMPTY
        return defer(() => file.text()).pipe(
          catchError(() => {
            this.file.setErrors({ unreadableFile: true })
            return EMPTY
          }),
        )
      }),
      takeUntilDestroyed(),
    )
    .subscribe(text => {
      this.form.controls.config.setValue(text)
      this.form.controls.config.markAsTouched()
    })

  protected readonly stringifyTarget = (v: string): string =>
    this.i18n.transform(v)

  constructor() {
    effect(() => {
      const { servers, ipv4 } = this.dnsSeed()
      fillDnsList(
        this.builder,
        this.form.controls.dns,
        tunnelList(plainServers(servers), ipv4),
        'custom',
      )
    })
  }

  protected toggleAllowAll() {
    const control = this.form.controls.config
    const original = this.widenedFrom()
    if (original !== null) {
      this.allowAll.set(null)
      control.setValue(original)
      return
    }
    const warning = this.restriction()
    if (!warning) return
    const written = warning.routeAll()
    this.allowAll.set({ original: control.value, written })
    control.setValue(written)
  }

  protected save(): void {
    if (this.form.invalid) {
      this.form.markAllAsTouched()
      return
    }
    const { dns, ...value } = this.form.getRawValue()
    this.context.completeWith({ ...value, dns: toDnsList(dns) })
  }
}

export const ADD_CLIENT = new PolymorpheusComponent(AddClient)
