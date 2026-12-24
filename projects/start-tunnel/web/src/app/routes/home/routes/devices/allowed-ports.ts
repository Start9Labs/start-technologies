import { Component, inject } from '@angular/core'
import {
  NonNullableFormBuilder,
  ReactiveFormsModule,
  Validators,
} from '@angular/forms'
import { WA_IS_MOBILE } from '@ng-web-apis/platform'
import { TaskService } from '@start9labs/shared'
import { T } from '@start9labs/start-core'
import { TuiContext, tuiMarkControlAsTouchedAndValidate } from '@taiga-ui/cdk'
import {
  TuiButton,
  TuiDialogContext,
  TuiError,
  TuiNumberFormat,
  TuiTitle,
} from '@taiga-ui/core'
import {
  TuiChevron,
  TuiDataListWrapper,
  TuiInputNumber,
  TuiRadioList,
  TuiSelect,
} from '@taiga-ui/kit'
import { TuiForm, TuiHeader } from '@taiga-ui/layout'
import { injectContext, PolymorpheusComponent } from '@taiga-ui/polymorpheus'
import { provideHelp } from 'src/app/help/help'
import { ModalHelp } from 'src/app/help/modal-help'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { i18nKey } from 'src/app/i18n/i18n.providers'
import { provideTranslatedValidationErrors } from 'src/app/i18n/validation-errors'
import { ApiService } from 'src/app/services/api/api.service'

import { MappedDevice } from './utils'

export interface AllowedPortsData {
  readonly device: MappedDevice
  readonly peers: readonly MappedDevice[]
}

const PROTOCOL: Record<T.Tunnel.TransportProtocol, i18nKey> = {
  tcp: 'TCP',
  udp: 'UDP',
}

@Component({
  template: `
    <header tuiHeader>
      <hgroup tuiTitle [id]="context.id">
        <h2>{{ 'Allowed ports' | i18n }}</h2>
        <p tuiSubtitle>{{ context.data.device.name }}</p>
      </hgroup>
    </header>
    <p>
      {{
        'This device can connect to other devices on its subnet only through the ports listed here and the ports they publish. Its internet access stays the same.'
          | i18n
      }}
    </p>
    <form tuiForm="m" [formGroup]="form" (submit.prevent)="save()">
      <ng-container formArrayName="allow">
        @for (row of form.controls.allow.controls; track row; let i = $index) {
          <fieldset [formGroupName]="i">
            <legend>
              {{ 'Allowed port' | i18n }}
              <button
                tuiIconButton
                type="button"
                appearance="icon"
                size="xs"
                iconStart="@tui.trash"
                (click)="form.controls.allow.removeAt(i)"
              >
                {{ 'Remove' | i18n }}
              </button>
            </legend>
            <div tuiForm="m">
              <tui-textfield
                tuiChevron
                [stringify]="stringify"
                [tuiTextfieldCleaner]="false"
              >
                <label tuiLabel>{{ 'Device' | i18n }}</label>
                @if (mobile) {
                  <select
                    tuiSelect
                    formControlName="device"
                    [items]="context.data.peers"
                  ></select>
                } @else {
                  <input tuiSelect formControlName="device" />
                }
                @if (!mobile) {
                  <tui-data-list-wrapper
                    *tuiDropdown
                    [items]="context.data.peers"
                  />
                }
              </tui-textfield>
              <tui-error formControlName="device" />
            </div>
            <div tuiForm="m">
              <tui-textfield>
                <label tuiLabel>{{ 'Port' | i18n }}</label>
                <input
                  tuiInputNumber
                  formControlName="port"
                  [min]="1"
                  [max]="65535"
                  [tuiNumberFormat]="{ thousandSeparator: '' }"
                />
              </tui-textfield>
              <tui-error formControlName="port" />
            </div>
            <tui-radio-list
              size="s"
              formControlName="protocol"
              [items]="protocols"
              [itemContent]="protocolLabel"
            />
          </fieldset>
        }
      </ng-container>
      <button
        tuiButton
        type="button"
        appearance="secondary"
        size="s"
        iconStart="@tui.plus"
        (click)="add()"
      >
        {{ 'Add port' | i18n }}
      </button>
      <footer>
        @if (context.data.device.allowedPorts) {
          <button
            tuiButton
            type="button"
            appearance="flat"
            (click)="submit(null)"
          >
            {{ 'Remove limit' | i18n }}
          </button>
        }
        <button tuiButton [disabled]="!form.controls.allow.length">
          {{ 'Save' | i18n }}
        </button>
      </footer>
    </form>
  `,
  styles: `
    tui-radio-list {
      flex-direction: row;
    }
  `,
  imports: [
    ReactiveFormsModule,
    TuiButton,
    TuiChevron,
    TuiDataListWrapper,
    TuiError,
    TuiForm,
    TuiHeader,
    TuiInputNumber,
    TuiNumberFormat,
    TuiRadioList,
    TuiSelect,
    TuiTitle,
    i18nPipe,
  ],
  hostDirectives: [ModalHelp],
  providers: [
    provideTranslatedValidationErrors({
      required: 'This field is required',
      min: 'Enter a port from 1 to 65535',
      max: 'Enter a port from 1 to 65535',
    }),
    provideHelp('/devices/allowed-ports'),
  ],
})
export class DevicesAllowedPorts {
  private readonly api = inject(ApiService)
  private readonly tasks = inject(TaskService)
  private readonly i18n = inject(i18nPipe)
  private readonly fb = inject(NonNullableFormBuilder)

  protected readonly mobile = inject(WA_IS_MOBILE)
  protected readonly context =
    injectContext<TuiDialogContext<void, AllowedPortsData>>()

  protected readonly protocols = ['tcp', 'udp'] as const
  protected readonly protocolLabel = ({
    $implicit,
  }: TuiContext<T.Tunnel.TransportProtocol>) =>
    this.i18n.transform(PROTOCOL[$implicit])

  protected readonly stringify = ({ ip, name }: MappedDevice) =>
    ip ? `${name} (${ip})` : ''

  protected readonly form = this.fb.group({
    allow: this.fb.array(
      (this.context.data.device.allowedPorts ?? []).map(
        ({ target, protocol }) => {
          const [ip, port] = target.split(':')
          return this.row(
            this.context.data.peers.find(peer => peer.ip === ip) ?? null,
            Number(port),
            protocol,
          )
        },
      ),
    ),
  })

  protected add() {
    this.form.controls.allow.push(this.row())
  }

  protected save() {
    if (this.form.invalid) {
      tuiMarkControlAsTouchedAndValidate(this.form)

      return
    }

    this.submit(
      this.form.getRawValue().allow.map(({ device, port, protocol }) => ({
        target: `${device!.ip}:${port}`,
        protocol,
      })),
    )
  }

  protected submit(
    allow: { target: string; protocol: T.Tunnel.TransportProtocol }[] | null,
  ) {
    const { subnet, ip } = this.context.data.device

    this.tasks.run(async () => {
      await this.api.rpc.device.setAllowedPorts({
        subnet: subnet.range,
        ip,
        allow: allow ?? [],
        clear: !allow,
      })
      this.context.$implicit.complete()
    })
  }

  private row(
    device: MappedDevice | null = null,
    port: number | null = null,
    protocol: T.Tunnel.TransportProtocol = 'tcp',
  ) {
    return this.fb.group({
      device: [device, Validators.required],
      port: [
        port,
        [Validators.required, Validators.min(1), Validators.max(65535)],
      ],
      protocol: [protocol],
    })
  }
}

export const DEVICES_ALLOWED_PORTS = new PolymorpheusComponent(
  DevicesAllowedPorts,
)
