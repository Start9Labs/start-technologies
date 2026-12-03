import { Component, computed, inject, input, linkedSignal } from '@angular/core'
import { toSignal } from '@angular/core/rxjs-interop'
import { FormsModule, NgModel } from '@angular/forms'
import { RouterLink } from '@angular/router'
import { DocsLinkDirective, i18nPipe, TaskService } from '@start9labs/shared'
import {
  TuiButton,
  TuiDataList,
  TuiInput,
  TuiNotification,
} from '@taiga-ui/core'
import { TuiChevron, TuiSelect } from '@taiga-ui/kit'
import { PatchDB } from 'patch-db-client'

import { SMTP_LINK } from 'src/app/routes/portal/routes/system/system.const'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { DataModel } from 'src/app/services/patch-db/data-model'
import { SmtpServerForm } from '../../../system/routes/smtp/form'

@Component({
  template: `
    <section class="g-card">
      <header>
        {{ 'Email' | i18n }}
        <a
          tuiIconButton
          size="xs"
          docsLink
          path="/start-os/smtp.html"
          appearance="icon"
          iconStart="@tui.book-open-text"
        >
          {{ 'Documentation' | i18n }}
        </a>
      </header>
      <p tuiNotification appearance="info" size="m">
        {{
          'The SMTP server chosen here replaces any email settings made inside the service. Choosing None turns its email off.'
            | i18n
        }}
      </p>
      <tui-textfield
        tuiChevron
        [tuiTextfieldCleaner]="false"
        [stringify]="stringify"
      >
        <label tuiLabel>{{ 'SMTP server' | i18n }}</label>
        <input
          #selection="ngModel"
          tuiSelect
          [placeholder]="'None' | i18n"
          [ngModel]="assigned()?.id ?? null"
          (ngModelChange)="choose($event, selection)"
        />
        <tui-data-list *tuiDropdown="let close">
          <button tuiOption (click)="close(); assign(null, null)">
            {{ 'None' | i18n }}
          </button>
          @for (server of servers(); track server.id) {
            <button tuiOption [value]="server.id">{{ server.name }}</button>
          }
        </tui-data-list>
      </tui-textfield>
      @if (assigned(); as current) {
        <form (submit.prevent)="assign(current.id, from())">
          <tui-textfield>
            <label tuiLabel>{{ 'From address for this service' | i18n }}</label>
            <input
              tuiInput
              name="from"
              [placeholder]="current.serverFrom"
              [(ngModel)]="from"
            />
          </tui-textfield>
          <footer>
            <button
              tuiButton
              size="m"
              [disabled]="from().trim() === (current.from ?? '')"
            >
              {{ 'Save' | i18n }}
            </button>
          </footer>
        </form>
      }
      <footer>
        <button tuiButton size="s" appearance="secondary" (click)="add()">
          {{ 'Add a server' | i18n }}
        </button>
        <a tuiButton size="s" appearance="flat" [routerLink]="smtpLink">
          {{ 'Manage SMTP servers' | i18n }}
        </a>
      </footer>
    </section>
  `,
  styles: `
    section {
      max-inline-size: 32rem;
      display: flex;
      flex-direction: column;
      gap: 1rem;
    }

    p {
      margin: 0;
    }

    form {
      display: flex;
      flex-direction: column;
      gap: 1rem;
    }

    footer {
      display: flex;
      gap: 0.5rem;
      justify-content: flex-end;
    }
  `,
  host: { class: 'g-subpage' },
  imports: [
    FormsModule,
    RouterLink,
    DocsLinkDirective,
    i18nPipe,
    TuiButton,
    TuiChevron,
    TuiDataList,
    TuiInput,
    TuiNotification,
    TuiSelect,
  ],
})
export default class ServiceEmail {
  private readonly api = inject(ApiService)
  private readonly tasks = inject(TaskService)
  private readonly i18n = inject(i18nPipe)
  private readonly form = inject(SmtpServerForm)

  public readonly pkgId = input.required<string>()

  private readonly catalog = toSignal(
    inject<PatchDB<DataModel>>(PatchDB).watch$('smtpServers'),
    { initialValue: {} as DataModel['smtpServers'] },
  )
  protected readonly servers = computed(() =>
    Object.entries(this.catalog()).map(([id, server]) => ({ id, ...server })),
  )
  protected readonly assigned = computed(() => {
    const server = this.servers().find(s => s.assignments[this.pkgId()])
    return (
      server && {
        id: server.id,
        serverFrom: server.from,
        from: server.assignments[this.pkgId()]!.from,
      }
    )
  })
  private readonly savedSender = computed(
    (assignment = this.assigned()) => ({
      packageId: this.pkgId(),
      id: assignment?.id,
      from: assignment?.from ?? '',
    }),
    {
      equal: (a, b) =>
        a.packageId === b.packageId && a.id === b.id && a.from === b.from,
    },
  )
  protected readonly from = linkedSignal(() => this.savedSender().from)

  protected readonly smtpLink = SMTP_LINK

  protected readonly stringify = (id: string | null) =>
    id ? (this.catalog()[id]?.name ?? id) : this.i18n.transform('None')

  protected async choose(id: string | null, selection: NgModel) {
    if (!(await this.assign(id, this.assigned()?.from ?? null))) {
      selection.control.setValue(this.assigned()?.id ?? null, {
        emitViewToModelChange: false,
      })
    }
  }

  protected assign(id: string | null, from: string | null) {
    return this.tasks.run(
      () =>
        id
          ? this.api.rpc.smtp.assign({ id, packageId: this.pkgId(), from })
          : this.api.rpc.smtp.unassign({ packageId: this.pkgId() }),
      'Saving',
    )
  }

  protected async add() {
    const id = await this.form.add()
    if (id) await this.assign(id, null)
  }
}
