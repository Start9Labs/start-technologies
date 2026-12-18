import { inject, Injectable } from '@angular/core'
import {
  DialogService,
  escapeHtml,
  getErrorMessage,
  i18nKey,
} from '@start9labs/shared'
import { T } from '@start9labs/start-core'
import { ActionRes } from './api/api.types'
import { TuiNotificationMiddleService } from '@taiga-ui/kit'
import { PolymorpheusComponent } from '@taiga-ui/polymorpheus'
import { filter } from 'rxjs'
import { ACTION_CONFIRM_MODAL } from 'src/app/routes/portal/routes/services/modals/action-confirm.component'
import {
  ActionInputModal,
  PackageActionData,
} from 'src/app/routes/portal/routes/services/modals/action-input.component'
import { ActionSuccessPage } from 'src/app/routes/portal/routes/services/modals/action-success/action-success.page'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { FormDialogService } from 'src/app/services/form-dialog.service'

@Injectable({
  providedIn: 'root',
})
export class ActionService {
  private readonly api = inject(ApiService)
  private readonly dialog = inject(DialogService)
  private readonly loader = inject(TuiNotificationMiddleService)
  private readonly formDialog = inject(FormDialogService)

  present(data: PackageActionData) {
    const { pkgInfo, actionInfo } = data

    if (actionInfo.metadata.hasInput) {
      this.openInput(data)
    } else if (actionInfo.metadata.warning) {
      this.confirm(data)
    } else {
      this.execute(pkgInfo.id, null, actionInfo.id)
    }
  }

  /** Always opens a dialog showing the action's description before it runs. */
  presentTask(data: PackageActionData) {
    if (data.actionInfo.metadata.hasInput) {
      this.openInput(data)
    } else {
      this.confirm(data)
    }
  }

  private openInput(data: PackageActionData) {
    this.formDialog.open<PackageActionData>(ActionInputModal, {
      label: data.actionInfo.metadata.name as i18nKey,
      data,
    })
  }

  private confirm(data: PackageActionData) {
    this.dialog
      .openComponent<boolean>(ACTION_CONFIRM_MODAL, {
        label: data.actionInfo.metadata.name as i18nKey,
        size: 's',
        data,
      })
      .pipe(filter(Boolean))
      .subscribe(() => this.execute(data.pkgInfo.id, null, data.actionInfo.id))
  }

  async execute(
    packageId: string,
    eventId: string | null,
    actionId: string,
    input?: object,
  ) {
    const loader = this.loader.open('Loading').subscribe()

    try {
      const res = (await this.api.rpc.package.action.run({
        packageId,
        actionId,
        input: input ?? null,
        eventId,
      })) as ActionRes

      if (!res) return

      if (res.result || res.message) {
        this.dialog
          .openComponent(new PolymorpheusComponent(ActionSuccessPage), {
            label: res.title as i18nKey,
            data: res,
            size: res.result && hasMultiline(res.result) ? 'l' : 'm',
          })
          .subscribe()
      }
    } catch (e: any) {
      this.dialog
        .openAlert(escapeHtml(getErrorMessage(e)) as i18nKey, {
          label: 'Error',
        })
        .subscribe()
    } finally {
      loader.unsubscribe()
    }
  }
}

function hasMultiline(value: T.ActionResultValue): boolean {
  return value.type === 'group'
    ? value.value.some(hasMultiline)
    : value.type === 'multiline'
}
