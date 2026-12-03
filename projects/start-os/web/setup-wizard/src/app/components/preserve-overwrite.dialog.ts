import { Component } from '@angular/core'
import { FormsModule } from '@angular/forms'
import { i18nKey, i18nPipe } from '@start9labs/shared'
import {
  TuiButton,
  TuiCell,
  TuiCheckbox,
  TuiDialogContext,
  TuiNotification,
  TuiTitle,
} from '@taiga-ui/core'
import { TuiRadioList } from '@taiga-ui/kit'
import { TuiHeader } from '@taiga-ui/layout'
import { injectContext, PolymorpheusComponent } from '@taiga-ui/polymorpheus'

export interface StartOsPool {
  stablePath: string
  label: string
}

export interface PreserveOverwriteData {
  isExt4: boolean
  // Why the data cannot be preserved, or null when it can
  blockedReason: i18nKey | null
  pools: readonly StartOsPool[]
}

/** The stable path of the pool to preserve, or false to overwrite. */
export type PreserveOverwriteResult = string | false

@Component({
  imports: [
    FormsModule,
    TuiButton,
    TuiCell,
    TuiCheckbox,
    TuiHeader,
    TuiNotification,
    TuiRadioList,
    TuiTitle,
    i18nPipe,
  ],
  template: `
    <header tuiHeader>
      <hgroup tuiTitle>
        <h2 [id]="context.id">{{ 'StartOS Data Detected' | i18n }}</h2>
        <p>{{ 'This drive contains existing StartOS data.' | i18n }}</p>
      </hgroup>
    </header>
    @if (context.data.blockedReason; as reason) {
      <div tuiNotification appearance="negative" size="m">
        <span tuiTitle>
          <strong>{{ 'Cannot Preserve Data' | i18n }}</strong>
          <span tuiSubtitle>{{ reason | i18n }}</span>
        </span>
      </div>
    }
    @if (!context.data.blockedReason && context.data.pools.length > 1) {
      <p>
        {{
          'This drive contains more than one set of StartOS data. Select the one to preserve. The others will be overwritten.'
            | i18n
        }}
      </p>
      <tui-radio-list
        [items]="context.data.pools"
        [itemContent]="poolContent"
        [(ngModel)]="pool"
      />
      <ng-template #poolContent let-pool>{{ pool.label }}</ng-template>
    }
    <ul>
      <li>
        <strong class="g-positive">{{ 'Preserve' | i18n }}</strong>
        {{ 'to keep your data.' | i18n }}
      </li>
      <li>
        <strong class="g-negative">{{ 'Overwrite' | i18n }}</strong>
        {{ 'to discard' | i18n }}
      </li>
    </ul>
    @if (context.data.isExt4) {
      <p tuiNotification appearance="warning" size="m">
        {{
          'This drive uses ext4 and will be automatically converted to btrfs. A backup is strongly recommended before proceeding.'
            | i18n
        }}
      </p>
      <label tuiCell>
        <input tuiCheckbox type="checkbox" [(ngModel)]="backupAck" />
        <span tuiTitle>{{ 'I have a backup of my data' | i18n }}</span>
      </label>
    }
    <footer>
      <button
        tuiButton
        appearance="flat-destructive"
        (click)="context.completeWith(false)"
      >
        {{ 'Overwrite' | i18n }}
      </button>
      <button
        tuiButton
        appearance=""
        [style.background]="'var(--tui-status-positive)'"
        [disabled]="
          !!context.data.blockedReason ||
          !pool ||
          (context.data.isExt4 && !backupAck)
        "
        (click)="pool && context.completeWith(pool.stablePath)"
      >
        {{ 'Preserve' | i18n }}
      </button>
    </footer>
  `,
})
export class PreserveOverwriteDialog {
  protected readonly context =
    injectContext<
      TuiDialogContext<PreserveOverwriteResult, PreserveOverwriteData>
    >()
  protected backupAck = false
  protected pool: StartOsPool | null =
    this.context.data.pools.length === 1 ? this.context.data.pools[0]! : null
}

export const PRESERVE_OVERWRITE = new PolymorpheusComponent(
  PreserveOverwriteDialog,
)
