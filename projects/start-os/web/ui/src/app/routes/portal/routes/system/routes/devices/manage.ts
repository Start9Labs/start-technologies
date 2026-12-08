import { Component, computed, effect, inject, signal } from '@angular/core'
import { toSignal } from '@angular/core/rxjs-interop'
import { FormsModule } from '@angular/forms'
import { i18nPipe, TaskService } from '@start9labs/shared'
import { TuiButton, TuiCell, TuiDialogContext, TuiTitle } from '@taiga-ui/core'
import { TuiAvatar, TuiConfirmService, TuiSwitch } from '@taiga-ui/kit'
import { TuiForm } from '@taiga-ui/layout'
import { injectContext } from '@taiga-ui/polymorpheus'
import { PatchDB } from 'patch-db-client'

import { PkgIconDirective } from 'src/app/routes/portal/components/pkg-icon'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { FormDialogService } from 'src/app/services/form-dialog.service'
import { DataModel } from 'src/app/services/patch-db/data-model'
import { getCurrentManifest } from 'src/app/utils/get-package-data'

@Component({
  template: `
    @if (device(); as device) {
      <div tuiForm="l">
        <h3 tuiTitle="m">{{ device.name }}</h3>
        <h3 tuiTitle="m">{{ 'Service access' | i18n }}</h3>
        @if (packages().length) {
          <div>
            @for (pkg of packages(); track pkg.id) {
              <label tuiCell>
                <span tuiAvatar aria-hidden="true">
                  <img alt="" [pkgIcon]="pkg.id" />
                </span>
                <span tuiTitle>{{ pkg.title }}</span>
                <input
                  tuiSwitch
                  type="checkbox"
                  [ngModel]="access(pkg.id)"
                  (ngModelChange)="choose(pkg.id, $event)"
                />
              </label>
            }
          </div>
        } @else {
          <p>{{ 'No installed services can use this device' | i18n }}</p>
        }
        <footer>
          <button
            tuiButton
            type="button"
            appearance="flat-grayscale"
            (click)="formDialog.close(context.$implicit)"
          >
            {{ 'Cancel' | i18n }}
          </button>
          <button
            tuiButton
            type="button"
            [disabled]="!changed().length"
            (click)="save()"
          >
            {{ 'Save' | i18n }}
          </button>
        </footer>
      </div>
    }
  `,
  styles: `
    h3 {
      margin-block: 0.5rem 0;
    }

    [tuiCell] {
      padding-inline: 0;

      [tuiTitle] {
        flex: 1;
      }
    }

    footer {
      display: flex;
      justify-content: flex-end;
      gap: 1rem;
    }
  `,
  imports: [
    FormsModule,
    i18nPipe,
    PkgIconDirective,
    TuiAvatar,
    TuiButton,
    TuiCell,
    TuiForm,
    TuiSwitch,
    TuiTitle,
  ],
})
export class DeviceManage {
  private readonly patch = inject<PatchDB<DataModel>>(PatchDB)
  private readonly api = inject(ApiService)
  private readonly tasks = inject(TaskService)
  protected readonly formDialog = inject(FormDialogService)
  private readonly confirm = inject(TuiConfirmService, { optional: true })

  protected readonly context =
    injectContext<TuiDialogContext<void, { id: string }>>()

  private readonly devices = toSignal(this.patch.watch$('devices'))
  private readonly allPackages = toSignal(this.patch.watch$('packageData'))
  private readonly choices = signal<Record<string, boolean>>({})

  protected readonly device = computed(
    () => this.devices()?.[this.context.data.id],
  )
  protected readonly packages = computed(() => {
    const kind = this.device()?.kind

    return Object.values(this.allPackages() || {})
      .map(getCurrentManifest)
      .filter(manifest => kind && manifest.devices?.includes(kind))
  })
  protected readonly changed = computed(() =>
    Object.keys(this.choices()).filter(
      id => this.choices()[id] !== this.isGranted(id),
    ),
  )

  constructor() {
    effect(() =>
      this.changed().length
        ? this.confirm?.markAsDirty()
        : this.confirm?.markAsPristine(),
    )
  }

  protected access(id: string): boolean {
    return this.choices()[id] ?? this.isGranted(id)
  }

  protected choose(id: string, granted: boolean) {
    this.choices.update(choices => ({ ...choices, [id]: granted }))
  }

  protected async save() {
    const id = this.context.data.id
    const saved = await this.tasks.run(async () => {
      for (const packageId of this.changed()) {
        await this.api.rpc.devices.setGrant({
          id,
          packageId,
          granted: this.choices()[packageId]!,
        })
      }
    }, 'Saving')
    if (!saved) return
    this.confirm?.markAsPristine()
    this.context.$implicit.complete()
  }

  private isGranted(id: string) {
    return !!this.device()?.grants.includes(id)
  }
}
