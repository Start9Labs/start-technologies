import { inject, Injectable } from '@angular/core'
import {
  DialogService,
  escapeHtml,
  i18nKey,
  i18nPipe,
  i18nService,
  TaskService,
} from '@start9labs/shared'
import { T } from '@start9labs/start-core'
import { PatchDB } from 'patch-db-client'
import {
  combineLatest,
  defaultIfEmpty,
  defer,
  filter,
  firstValueFrom,
  map,
  Observable,
  of,
} from 'rxjs'
import { ApiService } from 'src/app/services/api/embassy-api.service'
import { DataModel } from 'src/app/services/patch-db/data-model'
import { getAllPackages } from 'src/app/utils/get-package-data'
import { hasCurrentDeps } from 'src/app/utils/has-deps'
import { ConnectionService } from './connection.service'
import { confirmForceStop, forceStopAt$, matchesForceStop } from './force-stop'
import { TimeService } from './time.service'

@Injectable({
  providedIn: 'root',
})
export class ControlsService {
  private readonly dialog = inject(DialogService)
  private readonly tasks = inject(TaskService)
  private readonly api = inject(ApiService)
  private readonly patch = inject<PatchDB<DataModel>>(PatchDB)
  private readonly i18n = inject(i18nPipe)
  private readonly i18nService = inject(i18nService)
  private readonly time = inject(TimeService)
  private readonly connection = inject(ConnectionService)

  forceStopAt$(status$: Observable<T.StatusInfo>) {
    return forceStopAt$(status$, this.time.now$)
  }

  forceStop(params: T.ForceStopParams) {
    return confirmForceStop(
      params,
      request =>
        this.dialog.openConfirm({
          label: 'Warning',
          size: 's',
          data: {
            content: request.skipUninit
              ? 'The outgoing version is stuck cleaning up for this update. Force stopping skips its cleanup and continues installing the new version. Data may be lost or incompatible with the new version. Continue?'
              : 'Force stopping may cause data loss or leave the service in a bad state. Are you sure you want to force stop?',
            yes: 'Force stop',
            no: 'Cancel',
          },
        }),
      request =>
        firstValueFrom(
          combineLatest([
            this.patch.watch$('packageData', request.id),
            this.time.now$,
            this.connection,
          ]).pipe(
            map(
              ([pkg, { now }, live]) =>
                live && matchesForceStop(pkg?.statusInfo, request, now),
            ),
          ),
        ),
      request =>
        this.tasks.run(
          () => this.api.rpc.package.forceStop(request),
          'Force stopping',
        ),
    )
  }

  async start({ title, id }: T.Manifest, unmet: boolean) {
    const deps =
      `${escapeHtml(title)} ${this.i18n.transform('has unmet dependencies. It will not work as expected.')}` as i18nKey

    if (!unmet || (await this.alert(deps))) {
      this.tasks.run(
        async () => await this.api.rpc.package.start({ id }),
        'Starting',
      )
    }
  }

  async stop({ id, title }: T.Manifest) {
    let content = ''

    if (hasCurrentDeps(id, await getAllPackages(this.patch))) {
      content = `${this.i18n.transform('Services that depend on')} ${escapeHtml(title)} ${this.i18n.transform('will no longer work properly and may crash.')}`
    }

    defer(() =>
      content
        ? this.dialog
            .openConfirm({
              label: 'Warning',
              size: 's',
              data: {
                content: content as i18nKey,
                yes: 'Stop',
                no: 'Cancel',
              },
            })
            .pipe(filter(Boolean))
        : of(null),
    ).subscribe(() =>
      this.tasks.run(
        async () => await this.api.rpc.package.stop({ id }),
        'Stopping',
      ),
    )
  }

  async restart(id: string) {
    this.tasks.run(
      async () => await this.api.rpc.package.restart({ id }),
      'Restarting',
    )
  }

  private alert(content: T.LocaleString): Promise<boolean> {
    return firstValueFrom(
      this.dialog
        .openConfirm({
          label: 'Warning',
          size: 's',
          data: {
            content: this.i18nService.localize(content),
            yes: 'Continue',
            no: 'Cancel',
          },
        })
        .pipe(defaultIfEmpty(false)),
    )
  }
}
