import { Component, computed, inject } from '@angular/core'
import { toSignal } from '@angular/core/rxjs-interop'
import { RouterLink } from '@angular/router'
import {
  TuiCell,
  TuiCellStretch,
  TuiDialogContext,
  TuiTitle,
} from '@taiga-ui/core'
import { TuiAvatar } from '@taiga-ui/kit'
import { injectContext, PolymorpheusComponent } from '@taiga-ui/polymorpheus'
import { PatchDB } from 'patch-db-client'

import { PkgIconDirective } from 'src/app/routes/portal/components/pkg-icon'
import { DataModel } from 'src/app/services/patch-db/data-model'
import { getCurrentManifest } from 'src/app/utils/get-package-data'

@Component({
  template: `
    @for (service of services(); track service.id) {
      <a
        tuiCell
        tuiCellStretch
        [routerLink]="['/services', service.id, 'email']"
        (click)="context.completeWith()"
      >
        <span tuiAvatar size="s" aria-hidden="true">
          <img [pkgIcon]="service.id" />
        </span>
        <span tuiTitle>{{ service.title }}</span>
      </a>
    }
  `,
  styles: `
    :host {
      display: block;
      --tui-padding-inline: 1rem;
    }
  `,
  imports: [
    RouterLink,
    TuiAvatar,
    TuiCell,
    TuiCellStretch,
    TuiTitle,
    PkgIconDirective,
  ],
})
export class SmtpUsedBy {
  protected readonly context = injectContext<TuiDialogContext<void, string[]>>()

  private readonly packages = toSignal(
    inject<PatchDB<DataModel>>(PatchDB).watch$('packageData'),
  )

  protected readonly services = computed(() =>
    this.context.data.map(id => {
      const pkg = this.packages()?.[id]
      return { id, title: pkg ? getCurrentManifest(pkg).title : id }
    }),
  )
}

export const SMTP_USED_BY = new PolymorpheusComponent(SmtpUsedBy)
