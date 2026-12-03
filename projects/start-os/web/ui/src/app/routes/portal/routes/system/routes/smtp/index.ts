import { KeyValuePipe } from '@angular/common'
import { Component, inject } from '@angular/core'
import { toSignal } from '@angular/core/rxjs-interop'
import { RouterLink } from '@angular/router'
import {
  DialogService,
  DocsLinkDirective,
  escapeHtml,
  i18nKey,
  i18nPipe,
  TaskService,
} from '@start9labs/shared'
import { ISB, T, utils } from '@start9labs/start-core'
import { TuiButton, TuiDataList, TuiDropdown, TuiLink } from '@taiga-ui/core'
import { PatchDB } from 'patch-db-client'
import { filter, firstValueFrom } from 'rxjs'

import { TableComponent } from 'src/app/routes/portal/components/table.component'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { DataModel } from 'src/app/services/patch-db/data-model'
import { TitleDirective } from 'src/app/services/title.service'
import { FormComponent } from 'src/app/routes/portal/components/form.component'
import { FormDialogService } from 'src/app/services/form-dialog.service'
import { configBuilderToSpec } from 'src/app/utils/configBuilderToSpec'
import { SmtpServerForm } from './form'
import { senderAddress } from './sender'
import { SMTP_USED_BY } from './used-by'

@Component({
  template: `
    <ng-container *title>
      <div>
        <a tuiIconButton routerLink=".." iconStart="@tui.arrow-left">
          {{ 'Back' | i18n }}
        </a>
        {{ 'SMTP Servers' | i18n }}
        <a
          tuiIconButton
          size="xs"
          docsLink
          path="/start-os/smtp.html"
          appearance="icon"
          iconStart="@tui.book-open-text"
        ></a>
      </div>
    </ng-container>
    <section class="g-card">
      <header>
        {{ 'SMTP Servers' | i18n }}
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
        <button
          tuiButton
          size="xs"
          iconStart="@tui.plus"
          class="actions"
          (click)="form.add()"
        >
          {{ 'Add' | i18n }}
        </button>
      </header>
      <table [appTable]="['Label', 'Provider', 'Host', 'Used by', null]">
        @for (entry of servers() | keyvalue: null; track entry.key) {
          @let server = entry.value;
          <tr>
            <td>{{ server.name }}</td>
            <td>
              {{ form.providerName(server) }}
            </td>
            <td>
              {{ server.host }}
            </td>
            <td [attr.data-label]="'Used by' | i18n">
              @let used = (server.assignments | keyvalue).length;
              @if (used) {
                <button tuiLink type="button" (click)="usedBy(server)">
                  {{ count(used) }}
                </button>
              } @else {
                &mdash;
              }
            </td>
            <td>
              <button
                tuiIconButton
                tuiDropdown
                tuiDropdownAlign="end"
                tuiDropdownAuto
                size="s"
                appearance="flat-grayscale"
                iconStart="@tui.ellipsis-vertical"
              >
                {{ 'More' | i18n }}
                <tui-data-list *tuiDropdown="let close" (click)="close()">
                  <button tuiOption (click)="form.edit(entry.key, server)">
                    {{ 'Edit' | i18n }}
                  </button>
                  <button tuiOption (click)="test(entry.key, server)">
                    {{ 'Send test email' | i18n }}
                  </button>
                  <button
                    tuiOption
                    class="g-negative"
                    (click)="remove(entry.key, server)"
                  >
                    {{ 'Remove' | i18n }}
                  </button>
                </tui-data-list>
              </button>
            </td>
          </tr>
        } @empty {
          <tr>
            <td colspan="5">
              {{
                'No SMTP servers. Add one, then choose it on each service that sends email.'
                  | i18n
              }}
            </td>
          </tr>
        }
      </table>
    </section>
  `,
  styles: `
    .actions {
      margin-inline-start: auto;
    }

    button[tuiLink] {
      color: var(--tui-text-primary);
      font-weight: bold;
      text-decoration: underline dotted;
      text-underline-offset: 0.25em;
    }

    td:last-child:not([colspan]) {
      text-align: end;
    }

    :host-context(tui-root._mobile) {
      .g-card > header > [docsLink] {
        display: none;
      }

      tr {
        grid-template-columns: 1fr auto;
        row-gap: 0.25rem;
      }

      td {
        grid-column: 1;
      }

      td[data-label]::before {
        content: attr(data-label) ': ';
      }

      td:last-child:not([colspan]) {
        grid-column: 2;
        grid-row: 1 / span 4;
        align-self: center;
      }
    }
  `,
  imports: [
    RouterLink,
    DocsLinkDirective,
    i18nPipe,
    KeyValuePipe,
    TuiButton,
    TuiDataList,
    TuiDropdown,
    TuiLink,
    TableComponent,
    TitleDirective,
  ],
})
export default class Smtp {
  private readonly api = inject(ApiService)
  private readonly tasks = inject(TaskService)
  private readonly dialogs = inject(DialogService)
  private readonly formDialog = inject(FormDialogService)
  private readonly i18n = inject(i18nPipe)

  protected readonly form = inject(SmtpServerForm)
  protected readonly servers = toSignal(
    inject<PatchDB<DataModel>>(PatchDB).watch$('smtpServers'),
    {
      initialValue: {},
    },
  )

  protected usedBy({ name, assignments }: T.SmtpServer) {
    this.dialogs
      .openComponent(SMTP_USED_BY, {
        label: `${this.i18n.transform('Using')} ${name}` as i18nKey,
        size: 's',
        data: Object.keys(assignments),
      })
      .subscribe()
  }

  protected count(n: number) {
    return `${n} ${this.i18n.transform(n === 1 ? 'service' : 'services')}`
  }

  protected async test(id: string, { assignments }: T.SmtpServer) {
    const sender = Object.values(assignments)[0]?.from
    const spec = ISB.InputSpec.of({
      from: ISB.Value.text({
        name: this.i18n.transform('From'),
        description: this.i18n.transform(
          'An address this server is allowed to send as.',
        ),
        required: true,
        default: sender ? senderAddress(sender) : null,
        placeholder: 'Name <you@example.com>',
        patterns: [utils.Patterns.emailWithName],
      }),
      to: ISB.Value.text({
        name: this.i18n.transform('To'),
        required: true,
        default: null,
        placeholder: 'email@example.com',
        patterns: [utils.Patterns.email],
      }),
    })
    let to = ''
    await firstValueFrom(
      this.formDialog.open(FormComponent, {
        label: 'Send test email',
        data: {
          spec: await configBuilderToSpec(spec),
          buttons: [
            {
              text: this.i18n.transform('Send'),
              handler: (input: typeof spec._TYPE) =>
                this.tasks.run(async () => {
                  await this.api.rpc.smtp.test({ id, ...input })
                  to = input.to
                }, 'Sending email'),
            },
          ],
        },
      }),
      { defaultValue: undefined },
    )
    if (to) {
      this.dialogs
        .openAlert(
          `${this.i18n.transform('A test email has been sent to')} ${escapeHtml(to)}. <i>${this.i18n.transform('Check your spam folder and mark as not spam.')}</i>` as i18nKey,
          { label: 'Success', size: 's' },
        )
        .subscribe()
    }
  }

  protected async remove(id: string, { assignments }: T.SmtpServer) {
    const used = Object.keys(assignments).length
    const confirmed = await firstValueFrom(
      this.dialogs
        .openConfirm({
          label: 'Remove',
          data: {
            content: (used
              ? `${this.count(used)} ${this.i18n.transform('will stop sending email.')}`
              : this.i18n.transform('Remove this SMTP server?')) as i18nKey,
            yes: 'Remove',
            no: 'Cancel',
          },
        })
        .pipe(filter(Boolean)),
      { defaultValue: false },
    )
    if (!confirmed) return
    await this.tasks.run(
      () => this.api.rpc.smtp.remove({ id, force: used > 0 }),
      'Removing',
    )
  }
}
