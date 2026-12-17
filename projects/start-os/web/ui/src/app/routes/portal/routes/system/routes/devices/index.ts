import { KeyValuePipe } from '@angular/common'
import { Component, computed, inject } from '@angular/core'
import { toSignal } from '@angular/core/rxjs-interop'
import { RouterLink } from '@angular/router'
import { DialogService, i18nPipe, TaskService } from '@start9labs/shared'
import { T } from '@start9labs/start-core'
import { TuiButton } from '@taiga-ui/core'
import { PatchDB } from 'patch-db-client'
import { firstValueFrom } from 'rxjs'

import { DeviceCard } from 'src/app/routes/portal/components/device-card'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { FormDialogService } from 'src/app/services/form-dialog.service'
import { DataModel } from 'src/app/services/patch-db/data-model'
import { TitleDirective } from 'src/app/services/title.service'
import { getCurrentManifest } from 'src/app/utils/get-package-data'
import { DeviceManage } from './manage'

@Component({
  template: `
    <ng-container *title>
      <div>
        <a tuiIconButton routerLink=".." iconStart="@tui.arrow-left">
          {{ 'Back' | i18n }}
        </a>
        {{ 'Devices' | i18n }}
      </div>
    </ng-container>
    <section class="g-card">
      <header>{{ 'Devices' | i18n }}</header>
      <p>{{ 'Let services use hardware plugged into your server.' | i18n }}</p>
      @for (entry of devices() | keyvalue; track entry.key) {
        @let device = entry.value;
        <device-card [device]="device">
          @if (!device.grants.length) {
            <span>{{ 'Not used by any service' | i18n }}</span>
          } @else if (device.connected) {
            <span>{{ 'Used by' | i18n }}: {{ names(device) }}</span>
          } @else {
            <span>{{ 'Will reconnect to' | i18n }}: {{ names(device) }}</span>
          }
          @if (device.connected) {
            <button
              action
              tuiButton
              size="s"
              appearance="secondary"
              (click)="manage(entry.key)"
            >
              {{ 'Choose services' | i18n }}
            </button>
          } @else {
            <button
              action
              tuiButton
              size="s"
              appearance="flat-destructive"
              (click)="forget(entry.key, device)"
            >
              {{ 'Forget' | i18n }}
            </button>
          }
        </device-card>
      } @empty {
        <p>
          {{
            'Plug in a CD, DVD or Blu-ray drive and it will appear here.' | i18n
          }}
        </p>
      }
    </section>
  `,
  styles: `
    :host {
      display: flex;
      flex-direction: column;
      gap: 1rem;
    }

    section {
      max-inline-size: 40rem;
    }
  `,
  imports: [
    RouterLink,
    i18nPipe,
    KeyValuePipe,
    TuiButton,
    DeviceCard,
    TitleDirective,
  ],
})
export default class Devices {
  private readonly patch = inject<PatchDB<DataModel>>(PatchDB)
  private readonly formDialog = inject(FormDialogService)
  private readonly api = inject(ApiService)
  private readonly dialogs = inject(DialogService)
  private readonly tasks = inject(TaskService)

  protected readonly devices = toSignal(this.patch.watch$('devices'), {
    initialValue: {} as DataModel['devices'],
  })
  private readonly packages = toSignal(this.patch.watch$('packageData'))
  private readonly titles = computed(
    () =>
      new Map(
        Object.values(this.packages() || {})
          .map(getCurrentManifest)
          .map(({ id, title }) => [id, title]),
      ),
  )
  protected names(device: T.Device) {
    return device.grants.map(id => this.titles().get(id) ?? id).join(', ')
  }

  protected manage(id: string) {
    this.formDialog
      .open(DeviceManage, { label: 'Choose services', data: { id } })
      .subscribe()
  }

  // The server drops an unplugged device once no service holds it.
  protected async forget(id: string, device: T.Device) {
    const confirmed = await firstValueFrom(
      this.dialogs.openConfirm({
        label: 'Forget',
        data: {
          content:
            'Forget this drive? Services will lose access to it, and you will need to choose them again if you plug it back in.',
          yes: 'Forget',
          no: 'Cancel',
        },
      }),
      { defaultValue: false },
    )
    if (!confirmed) return
    await this.tasks.run(async () => {
      for (const packageId of device.grants) {
        await this.api.rpc.devices.setGrant({ id, packageId, granted: false })
      }
    }, 'Removing')
  }
}
