import { KeyValuePipe } from '@angular/common'
import { Component, computed, inject, input, signal } from '@angular/core'
import { toObservable, toSignal } from '@angular/core/rxjs-interop'
import { FormsModule } from '@angular/forms'
import { i18nPipe, TaskService } from '@start9labs/shared'
import { TuiSwitch } from '@taiga-ui/kit'
import { PatchDB } from 'patch-db-client'
import { switchMap } from 'rxjs'

import { DeviceCard } from 'src/app/routes/portal/components/device-card'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { DataModel } from 'src/app/services/patch-db/data-model'
import { getCurrentManifest } from 'src/app/utils/get-package-data'

@Component({
  template: `
    <section class="g-card">
      <header>{{ 'Devices' | i18n }}</header>
      @for (entry of matching() | keyvalue; track entry.key) {
        <device-card [device]="entry.value">
          <input
            action
            tuiSwitch
            type="checkbox"
            [attr.aria-label]="entry.value.name"
            [disabled]="pending()"
            [ngModel]="
              choice()[entry.key] ?? entry.value.grants.includes(pkgId())
            "
            (ngModelChange)="setGrant(entry.key, $event)"
          />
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
    section {
      max-inline-size: 40rem;
    }
  `,
  host: { class: 'g-subpage' },
  imports: [FormsModule, i18nPipe, KeyValuePipe, TuiSwitch, DeviceCard],
})
export default class ServiceDevices {
  private readonly patch = inject<PatchDB<DataModel>>(PatchDB)
  private readonly api = inject(ApiService)
  private readonly tasks = inject(TaskService)

  public readonly pkgId = input.required<string>()

  protected readonly pending = signal(false)
  // The switch position being saved, dropped afterwards so a failed save snaps back.
  protected readonly choice = signal<Record<string, boolean>>({})
  protected readonly devices = toSignal(this.patch.watch$('devices'), {
    initialValue: {} as DataModel['devices'],
  })
  protected readonly pkg = toSignal(
    toObservable(this.pkgId).pipe(
      switchMap(id => this.patch.watch$('packageData', id)),
    ),
  )
  protected readonly matching = computed(() => {
    const pkg = this.pkg()
    const kinds = (pkg && getCurrentManifest(pkg).devices) || []

    return Object.fromEntries(
      Object.entries(this.devices() ?? {}).filter(([_, device]) =>
        kinds.includes(device.kind),
      ),
    )
  })

  protected async setGrant(id: string, granted: boolean) {
    this.pending.set(true)
    this.choice.set({ [id]: granted })
    await this.tasks.run(
      () =>
        this.api.rpc.devices.setGrant({
          id,
          packageId: this.pkgId(),
          granted,
        }),
      'Saving',
    )
    this.choice.set({})
    this.pending.set(false)
  }
}
