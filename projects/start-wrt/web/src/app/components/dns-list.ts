import {
  CdkDrag,
  CdkDragDrop,
  CdkDragHandle,
  CdkDropList,
} from '@angular/cdk/drag-drop'
import {
  Component,
  computed,
  effect,
  inject,
  Injectable,
  input,
} from '@angular/core'
import { toObservable, toSignal } from '@angular/core/rxjs-interop'
import { NonNullableFormBuilder, ReactiveFormsModule } from '@angular/forms'
import {
  TuiAnimated,
  TuiContext,
  TuiStringHandler,
  TuiValueChanges,
} from '@taiga-ui/cdk'
import {
  TuiButton,
  TuiDataList,
  TuiDropdown,
  TuiError,
  TuiFilterByInputPipe,
  TuiInput,
  TuiLabel,
  TuiNumberFormat,
  TuiTextfield,
} from '@taiga-ui/core'
import {
  TuiChevron,
  TuiComboBox,
  TuiDataListWrapper,
  TuiInputChip,
  TuiInputNumber,
  TuiMultiSelect,
  TuiRadioList,
  TuiSelect,
  TuiSwitch,
} from '@taiga-ui/kit'
import { TuiElasticContainer } from '@taiga-ui/layout'
import { catchError, from, map, of, startWith, switchMap } from 'rxjs'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { i18nKey } from 'src/app/i18n/i18n.providers'
import { provideTranslatedValidationErrors } from 'src/app/i18n/validation-errors'
import {
  ApiService,
  DnscryptPreset,
  DnsDnssec,
  DnsListServer,
  DnsRelayMode,
  DnsTransport,
} from 'src/app/services/api/api.service'
import {
  DNS_DNSSEC_MODES,
  DNS_METHODS,
  DNS_RELAY_MODES,
  DNS_TRANSPORTS,
  DNS_VALIDATION_ERRORS,
  dnscryptHost,
  DnsListForm,
  hostOf,
  ServerForm,
  serverForm,
} from 'src/app/utils/dns'
import {
  DNS_PROVIDERS,
  DnsProvider,
  findPreset,
} from 'src/app/utils/dns-presets'

const NO_DNSCRYPT = { fetchedAt: null, resolvers: [], relays: [] }

@Injectable({ providedIn: 'root' })
export class DnsPresets {
  private readonly api = inject(ApiService)

  /** Whether the WAN has IPv6 on, so provider presets include their IPv6 servers. */
  readonly ipv6 = toSignal(
    from(this.api.wanIpv6Get()).pipe(
      map(({ mode }) => mode !== 'disabled'),
      catchError(() => of(true)),
    ),
    { initialValue: true },
  )

  /** DNSCrypt servers and relays from the router's verified lists. */
  readonly dnscrypt = toSignal(
    from(this.api.wanDnscryptPresets()).pipe(catchError(() => of(NO_DNSCRYPT))),
    { initialValue: NO_DNSCRYPT },
  )
}

@Component({
  selector: 'app-dns-list',
  template: `
    <div class="list" [formGroup]="form()">
      @if (modes()) {
        <tui-radio-list
          size="s"
          formControlName="mode"
          [items]="modeKeys()"
          [itemContent]="label"
          [style.flex-direction]="'row'"
          [style.flex-wrap]="'wrap'"
        />
      }
      <tui-elastic-container>
        @if (mode() === 'custom') {
          <div class="custom" tuiAnimated>
            <fieldset>
              <legend>{{ 'Method' | i18n }}</legend>
              <tui-radio-list
                size="s"
                formControlName="method"
                [items]="methods"
                [itemContent]="label"
                [style.flex-direction]="'row'"
                [style.flex-wrap]="'wrap'"
              />
            </fieldset>
            <fieldset>
              <legend>{{ 'DNS servers' | i18n }}</legend>
              <div
                formArrayName="servers"
                cdkDropList
                class="servers"
                (cdkDropListDropped)="move($event)"
              >
                @for (row of form().controls.servers.controls; track row) {
                  @let transport = row.controls.transport.value;
                  @let provider = providerOf(row);
                  <div
                    cdkDrag
                    class="server"
                    [formGroupName]="$index"
                    [class._off]="!row.controls.enabled.value"
                  >
                    <button
                      tuiIconButton
                      type="button"
                      size="xs"
                      appearance="icon"
                      iconStart="@tui.grip-vertical"
                      class="grip"
                      cdkDragHandle
                    >
                      {{ 'Drag to reorder' | i18n }}
                    </button>
                    <span class="provider">
                      {{ provider?.label ?? ('Custom' | i18n) }}
                    </span>
                    @if (transport === 'dnscrypt') {
                      <tui-textfield
                        tuiChevron
                        class="address"
                        [stringify]="resolverName"
                      >
                        <label tuiLabel>{{ 'DNSCrypt server' | i18n }}</label>
                        <input
                          tuiComboBox
                          formControlName="stamp"
                          [strict]="!!provider"
                          (tuiValueChanges)="onStamp(row, $event)"
                        />
                        <tui-data-list-wrapper
                          *tuiDropdown
                          [items]="
                            resolverStamps().get(provider?.label ?? '') ?? []
                              | tuiFilterByInput
                          "
                          [itemContent]="resolverItem"
                        />
                      </tui-textfield>
                    } @else {
                      <tui-textfield class="address">
                        <label tuiLabel>{{ 'Address' | i18n }}</label>
                        <input tuiInput formControlName="address" />
                      </tui-textfield>
                    }
                    <tui-textfield
                      tuiChevron
                      class="transport"
                      [stringify]="transportLabel"
                      [tuiTextfieldCleaner]="false"
                    >
                      <label tuiLabel>{{ 'Protocol' | i18n }}</label>
                      <input
                        tuiSelect
                        formControlName="transport"
                        (tuiValueChanges)="retarget(row, $event)"
                      />
                      <tui-data-list-wrapper
                        *tuiDropdown
                        [items]="transportsOf(provider)"
                        [itemContent]="transportItem"
                      />
                    </tui-textfield>
                    <input
                      type="checkbox"
                      tuiSwitch
                      class="switch"
                      formControlName="enabled"
                      [attr.aria-label]="'Enabled' | i18n"
                    />
                    <button
                      tuiIconButton
                      type="button"
                      size="xs"
                      appearance="icon"
                      iconStart="@tui.trash"
                      class="remove"
                      (click)="remove($index)"
                    >
                      {{ 'Remove' | i18n }}
                    </button>
                    <div class="details">
                      @if (transport === 'dnscrypt') {
                        <tui-textfield
                          tuiChevron
                          class="relay-mode"
                          [stringify]="relayModeLabel"
                          [tuiTextfieldCleaner]="false"
                        >
                          <label tuiLabel>{{ 'Relays' | i18n }}</label>
                          <input
                            tuiSelect
                            formControlName="relayMode"
                            (tuiValueChanges)="
                              row.controls.relays.updateValueAndValidity()
                            "
                          />
                          <tui-data-list-wrapper
                            *tuiDropdown
                            [items]="relayModes"
                            [itemContent]="relayModeItem"
                          />
                        </tui-textfield>
                        @if (row.controls.relayMode.value === 'chosen') {
                          <tui-textfield
                            multi
                            tuiChevron
                            class="relays"
                            [stringify]="relayName"
                          >
                            <input
                              tuiInputChip
                              formControlName="relays"
                              [placeholder]="
                                row.controls.relays.value.length
                                  ? ''
                                  : ('Choose relays' | i18n)
                              "
                            />
                            <tui-input-chip *tuiItem />
                            <tui-data-list-wrapper
                              *tuiDropdown
                              tuiMultiSelectGroup
                              [items]="relayStamps() | tuiFilterByInput"
                            />
                          </tui-textfield>
                        }
                      }
                      @if (transport === 'tls' || transport === 'https') {
                        <tui-textfield class="name">
                          <label tuiLabel>
                            {{ 'Certificate name' | i18n }}
                          </label>
                          <input
                            tuiInput
                            formControlName="name"
                            [placeholder]="row.controls.address.value"
                          />
                        </tui-textfield>
                      }
                      @if (transport === 'https') {
                        <tui-textfield class="path">
                          <label tuiLabel>{{ 'Path' | i18n }}</label>
                          <input
                            tuiInput
                            formControlName="path"
                            placeholder="/dns-query"
                          />
                        </tui-textfield>
                      }
                      <tui-textfield
                        class="timeout"
                        [tuiNumberFormat]="{
                          precision: 0,
                          thousandSeparator: '',
                        }"
                      >
                        <label tuiLabel>{{ 'Timeout (ms)' | i18n }}</label>
                        <input tuiInputNumber formControlName="timeoutMs" />
                      </tui-textfield>
                      <tui-error formControlName="address" />
                      <tui-error formControlName="stamp" />
                      <tui-error formControlName="relays" />
                      <tui-error formControlName="path" />
                      <tui-error formControlName="timeoutMs" />
                    </div>
                  </div>
                } @empty {
                  <p class="g-secondary">
                    {{
                      'Add servers from a provider, or enter your own.' | i18n
                    }}
                  </p>
                }
              </div>
              <tui-error formArrayName="servers" />
              <button
                tuiButton
                type="button"
                size="s"
                appearance="secondary"
                iconStart="@tui.plus"
                tuiDropdownAuto
                tuiDropdown
              >
                {{ 'Add DNS server' | i18n }}
                <tui-data-list
                  *tuiDropdown="let close"
                  size="s"
                  (click)="close()"
                >
                  @for (provider of providers; track provider.label) {
                    <button tuiOption (click)="addProvider(provider)">
                      {{ provider.label }}
                    </button>
                  }
                  <button tuiOption (click)="addDnscrypt()">
                    {{ 'DNSCrypt server' | i18n }}
                  </button>
                  <button tuiOption (click)="addCustom()">
                    {{ 'Custom server' | i18n }}
                  </button>
                </tui-data-list>
              </button>
            </fieldset>
            <fieldset>
              <legend>{{ 'DNSSEC' | i18n }}</legend>
              <tui-radio-list
                size="s"
                formControlName="dnssec"
                [items]="dnssecModes"
                [itemContent]="dnssecLabel"
                [style.flex-direction]="'row'"
                [style.flex-wrap]="'wrap'"
              />
            </fieldset>
          </div>
        }
      </tui-elastic-container>
    </div>
  `,
  styles: `
    .list {
      container-type: inline-size;
    }

    .list,
    .custom {
      display: flex;
      flex-direction: column;
      gap: 1rem;
    }

    fieldset {
      grid-template-columns: none;
      justify-items: start;
    }

    .servers {
      display: flex;
      flex-direction: column;
      gap: 0.75rem;
      inline-size: 100%;
    }

    .server {
      display: grid;
      grid-template:
        'grip provider address transport switch remove'
        '. . details details details details'
        / auto 5.5rem minmax(8rem, 1fr) 7.5rem auto auto;
      align-items: center;
      gap: 0.5rem;
      padding: 0.5rem;
      border-radius: var(--tui-radius-m);
      background: var(--tui-background-neutral-1);

      &._off tui-textfield {
        opacity: var(--tui-disabled-opacity);
      }
    }

    @container (inline-size < 36rem) {
      .server {
        grid-template:
          'grip provider switch remove'
          'address address address address'
          'transport transport transport transport'
          'details details details details'
          / auto 1fr auto auto;
      }
    }

    .grip {
      grid-area: grip;
    }

    .provider {
      grid-area: provider;
      font: var(--tui-typography-body-s);
    }

    .address {
      grid-area: address;
    }

    .transport {
      grid-area: transport;
    }

    .switch {
      grid-area: switch;
    }

    .remove {
      grid-area: remove;
    }

    .details {
      grid-area: details;
      display: flex;
      flex-wrap: wrap;
      gap: 0.5rem;

      > tui-error {
        flex-basis: 100%;

        &:not(._error) {
          display: none;
        }
      }
    }

    .name {
      flex: 1 1 10rem;
    }

    .path {
      flex: 0 1 9rem;
    }

    .relay-mode {
      flex: 0 1 9rem;
    }

    .relays {
      flex: 1 1 14rem;
    }

    .timeout {
      flex: 0 1 8rem;
    }

    .cdk-drag-preview {
      opacity: 0.8;
    }
  `,
  imports: [
    CdkDrag,
    CdkDragHandle,
    CdkDropList,
    ReactiveFormsModule,
    TuiAnimated,
    TuiButton,
    TuiChevron,
    TuiComboBox,
    TuiDataList,
    TuiDataListWrapper,
    TuiDropdown,
    TuiElasticContainer,
    TuiError,
    TuiFilterByInputPipe,
    TuiInput,
    TuiInputChip,
    TuiInputNumber,
    TuiMultiSelect,
    TuiLabel,
    TuiNumberFormat,
    TuiRadioList,
    TuiSelect,
    TuiSwitch,
    TuiTextfield,
    TuiValueChanges,
    i18nPipe,
  ],
  providers: [provideTranslatedValidationErrors(DNS_VALIDATION_ERRORS)],
})
export class DnsList<M extends string> {
  private readonly builder = inject(NonNullableFormBuilder)
  private readonly i18n = inject(i18nPipe)
  private readonly presets = inject(DnsPresets)

  readonly form = input.required<DnsListForm<M>>()
  /** The label of each mode. `custom` uses the list. Unset, the list is always used. */
  readonly modes = input<Record<M | 'custom', i18nKey>>()
  /** Fills a list emptied by removing its last server. */
  readonly whenEmpty = input<DnsListServer>()

  protected readonly modeKeys = computed(() => Object.keys(this.modes() ?? {}))
  protected readonly methods = Object.keys(DNS_METHODS)
  protected readonly dnssecModes = Object.keys(DNS_DNSSEC_MODES) as DnsDnssec[]
  protected readonly providers = DNS_PROVIDERS
  protected readonly relayModes = Object.keys(DNS_RELAY_MODES) as DnsRelayMode[]

  protected readonly mode = toSignal(
    toObservable(this.form).pipe(
      switchMap(form =>
        form.controls.mode.valueChanges.pipe(
          startWith(form.controls.mode.value),
        ),
      ),
    ),
  )

  protected readonly label: TuiStringHandler<TuiContext<string>> = ({
    $implicit,
  }) =>
    this.i18n.transform(
      { ...this.modes(), ...DNS_METHODS }[
        $implicit as keyof typeof DNS_METHODS
      ],
    )

  protected readonly dnssecLabel: TuiStringHandler<TuiContext<DnsDnssec>> = ({
    $implicit,
  }) => this.i18n.transform(DNS_DNSSEC_MODES[$implicit])

  protected readonly transportLabel = (t: DnsTransport) =>
    this.i18n.transform(DNS_TRANSPORTS[t])

  protected readonly transportItem: TuiStringHandler<TuiContext<DnsTransport>> =
    ({ $implicit }) => this.transportLabel($implicit)

  protected readonly relayModeLabel = (mode: DnsRelayMode) =>
    this.i18n.transform(DNS_RELAY_MODES[mode])

  protected readonly relayModeItem: TuiStringHandler<TuiContext<DnsRelayMode>> =
    ({ $implicit }) => this.relayModeLabel($implicit)

  /** DNSCrypt server stamps by provider label, and all of them under ''. */
  protected readonly resolverStamps = computed(() => {
    const resolvers = this.presets.dnscrypt().resolvers
    const stamps = new Map(
      DNS_PROVIDERS.map(p => [
        p.label,
        resolvers.filter(r => this.ofProvider(r, p)).map(r => r.stamp),
      ]),
    )
    return stamps.set(
      '',
      resolvers.map(r => r.stamp),
    )
  })

  protected readonly relayStamps = computed(() =>
    this.presets.dnscrypt().relays.map(r => r.stamp),
  )

  protected readonly resolverName = (stamp: string) =>
    this.presets.dnscrypt().resolvers.find(r => r.stamp === stamp)?.name ??
    stamp

  protected readonly relayName = (stamp: string) =>
    this.presets.dnscrypt().relays.find(r => r.stamp === stamp)?.name ?? stamp

  protected readonly resolverItem: TuiStringHandler<TuiContext<string>> = ({
    $implicit,
  }) => {
    const preset = this.presets
      .dnscrypt()
      .resolvers.find(r => r.stamp === $implicit)
    return preset ? `${preset.name} (${preset.address})` : $implicit
  }

  constructor() {
    effect(() => {
      this.mode()
      this.form().controls.servers.updateValueAndValidity()
    })
  }

  private ofProvider(resolver: DnscryptPreset, provider: DnsProvider) {
    return (
      !!provider.dnscrypt &&
      !!resolver.providerName?.endsWith(`.${provider.dnscrypt}`)
    )
  }

  protected providerOf(row: ServerForm): DnsProvider | undefined {
    if (row.controls.transport.value !== 'dnscrypt') {
      return findPreset(row.controls.address.value)?.provider
    }
    const resolver = this.presets
      .dnscrypt()
      .resolvers.find(r => r.stamp === row.controls.stamp.value)
    return resolver && DNS_PROVIDERS.find(p => this.ofProvider(resolver, p))
  }

  protected transportsOf(provider?: DnsProvider): DnsTransport[] {
    if (!provider) return Object.keys(DNS_TRANSPORTS) as DnsTransport[]
    const transports = Object.keys(provider.endpoints) as DnsTransport[]
    return this.resolverStamps().get(provider.label)?.length
      ? [...transports, 'dnscrypt']
      : transports
  }

  protected onStamp(row: ServerForm, stamp: string) {
    const host = dnscryptHost(stamp ?? '')
    if (host) row.controls.address.setValue(host)
  }

  /** Moves a preset row to its provider's server for the new protocol. */
  protected retarget(row: ServerForm, transport: DnsTransport) {
    if (transport === 'dnscrypt') {
      const address = row.controls.address.value
      const provider = findPreset(address)?.provider
      const resolvers = this.presets
        .dnscrypt()
        .resolvers.filter(r => provider && this.ofProvider(r, provider))
      const resolver =
        resolvers.find(r => hostOf(r.address) === address) ??
        resolvers.find(r => r.address.startsWith('[') === address.includes(':'))
      row.patchValue({ stamp: resolver?.stamp ?? '', name: '', path: '' })
      return
    }
    row.patchValue({ stamp: '', relayMode: 'off', relays: [] })
    const preset = findPreset(row.controls.address.value)
    const endpoints = preset?.provider.endpoints[transport]?.[preset.family]
    if (!preset || !endpoints?.length) return
    const endpoint = endpoints[Math.min(preset.index, endpoints.length - 1)]!
    row.patchValue({
      address: endpoint.address,
      name: endpoint.name ?? '',
      path: endpoint.path ?? '',
    })
  }

  protected addProvider(provider: DnsProvider) {
    const transport = provider.endpoints.https ? 'https' : 'tls'
    const endpoints = provider.endpoints[transport]
    const listed = this.form().controls.servers.controls.map(
      row => row.controls.address.value,
    )
    for (const { address, name, path } of [
      ...(endpoints?.ipv4 ?? []),
      ...((this.presets.ipv6() && endpoints?.ipv6) || []),
    ]) {
      if (!listed.includes(address)) {
        this.add({
          transport,
          address,
          name: name ?? null,
          path: path ?? null,
          timeoutMs: 3000,
        })
      }
    }
  }

  protected addDnscrypt() {
    this.add({
      transport: 'dnscrypt',
      address: '',
      name: null,
      timeoutMs: 3000,
    })
  }

  protected addCustom() {
    this.add({ transport: 'plain', address: '', name: null, timeoutMs: 2000 })
  }

  private add(server: {
    transport: DnsTransport
    address: string
    name: string | null
    path?: string | null
    timeoutMs: number
  }) {
    this.form().controls.servers.push(
      serverForm(this.builder, {
        ...server,
        path: server.path ?? null,
        stamp: server.transport === 'dnscrypt' ? '' : null,
        relayMode: 'off',
        relays: [],
        enabled: true,
      }),
    )
    this.form().markAsDirty()
  }

  protected remove(index: number) {
    const servers = this.form().controls.servers
    const fill = this.whenEmpty()
    servers.removeAt(index)
    if (fill && !servers.length) {
      servers.push(serverForm(this.builder, fill))
    }
    this.form().markAsDirty()
  }

  protected move({ previousIndex, currentIndex }: CdkDragDrop<unknown>) {
    const servers = this.form().controls.servers
    const row = servers.at(previousIndex)
    servers.removeAt(previousIndex)
    servers.insert(currentIndex, row)
    this.form().markAsDirty()
  }
}
