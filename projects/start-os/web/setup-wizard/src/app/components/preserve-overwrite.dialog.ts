import { Component, computed, linkedSignal, signal } from '@angular/core'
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
  needsConversion: boolean
}

interface PreserveOverwriteData {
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
  styles: `
    tui-radio-list {
      overflow-wrap: anywhere;
    }
  `,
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
        [(ngModel)]="selectedPool"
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
    @if (needsConversion()) {
      <p tuiNotification appearance="warning" size="m">
        {{
          'The selected data uses ext4 and will be converted to btrfs. A backup is strongly recommended before proceeding.'
            | i18n
        }}
      </p>
      <label tuiCell>
        <input tuiCheckbox type="checkbox" [(ngModel)]="backupAck" />
        <span tuiTitle>{{ 'I have a backup of my data' | i18n }}</span>
      </label>
    }
    @let pool = selectedPool();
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
          (needsConversion() && !backupAck())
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
  protected readonly selectedPool = signal<StartOsPool | null>(
    this.context.data.pools.length === 1 ? this.context.data.pools[0]! : null,
  )
  protected readonly needsConversion = computed(
    () => this.selectedPool()?.needsConversion ?? false,
  )
  protected readonly backupAck = linkedSignal({
    source: this.selectedPool,
    computation: (): boolean => false,
  })
}

export const PRESERVE_OVERWRITE = new PolymorpheusComponent(
  PreserveOverwriteDialog,
)
