import { inject, Injectable, signal } from '@angular/core'
import { FormService } from 'src/app/services/form.service'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import {
  AccessPoint,
  AccessPointAdopt,
  AccessPointCandidate,
  ApiService,
  ProfileId,
} from 'src/app/services/api/api.service'

@Injectable()
export class AccessPointsService extends FormService<AccessPoint[]> {
  private readonly api = inject(ApiService)
  private readonly i18n = inject(i18nPipe)

  readonly candidates = signal<AccessPointCandidate[]>([])
  readonly profiles = signal<ProfileId[]>([])
  private portsSaved: Promise<unknown> = Promise.resolve()

  async load(): Promise<AccessPoint[]> {
    const [list, candidates, profiles] = await Promise.all([
      this.api.accessPointList(),
      this.api.accessPointCandidates().catch(() => []),
      this.api.profilesList(),
    ])

    this.candidates.set(candidates)
    this.profiles.set(profiles)

    return list
  }

  /** Behind and not already queued or updating. */
  updatable(item: AccessPoint): boolean {
    return (
      item.behind &&
      item.update?.state !== 'queued' &&
      item.update?.state !== 'updating'
    )
  }

  /** Names of access points out of contact: saved configurations a new
   *  router can take over. */
  saved(): string[] {
    return (this.data() || []).filter(s => !s.live).map(s => s.name)
  }

  async store(): Promise<void> {}

  adopt(params: AccessPointAdopt): Promise<boolean> {
    return this.actions.run(
      async () => {
        await this.api.accessPointAdopt(params)
        await this.refreshAndWait()
      },
      {
        loading: this.i18n.transform('Adopting...'),
        success: this.i18n.transform('Access point adopted'),
      },
    )
  }

  /** Saves run in order; each sends every assignment as the previous save left them. */
  setPort(name: string, port: string, vlan: number | null): Promise<boolean> {
    const saved = this.portsSaved.then(() =>
      this.actions.run(
        async () => {
          const ports = {
            ...this.data()?.find(s => s.name === name)?.ports,
            [port]: vlan,
          }
          await this.api.accessPointSetPorts({
            name,
            ports: Object.entries(ports).map(([p, v]) => `${p}=${v ?? 'off'}`),
          })
          await this.refreshAndWait()
        },
        { success: this.i18n.transform('Port assignments saved') },
      ),
    )
    this.portsSaved = saved
    return saved
  }

  /** Updates `names`, or every access point behind the main router, one at a time. */
  update(names: string[]): Promise<boolean> {
    return this.actions.run(
      async () => {
        await this.api.accessPointUpdate({ names })
        await this.refreshAndWait()
      },
      { success: this.i18n.transform('Access point update started') },
    )
  }

  remove(name: string): Promise<boolean> {
    return this.actions.run(
      async () => {
        await this.api.accessPointUnpair({ name })
        await this.refreshAndWait()
      },
      { success: this.i18n.transform('Access point removed') },
    )
  }
}
