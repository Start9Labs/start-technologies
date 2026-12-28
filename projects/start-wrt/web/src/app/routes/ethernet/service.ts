import { inject, Injectable, signal } from '@angular/core'
import { FormService } from 'src/app/services/form.service'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { fill } from 'src/app/i18n/validation-errors'
import {
  ApiService,
  DeviceLeavingProfile,
  EthernetConfig,
  EthernetSetConfig,
  ProfileId,
  UsbPortStatus,
} from 'src/app/services/api/api.service'
import { SystemService } from 'src/app/services/system.service'

export interface EthernetPortView {
  name: string
  usb: UsbPortStatus | null
  /** Describes a USB adapter that has no port until its profile is picked. */
  held: string | null
  /** A held adapter may be plugged into this port. */
  mayHoldAdapter: boolean
  profile: ProfileId | null
  profileName: string
  trunk: boolean
  wan: boolean
}

@Injectable()
export class EthernetService extends FormService<EthernetPortView[]> {
  private readonly api = inject(ApiService)
  private readonly i18n = inject(i18nPipe)
  private readonly system = inject(SystemService)

  /** Cached wan_ipv6 from last get, preserved across saves */
  private wanIpv6 = false

  /** Available profiles for the dropdown */
  readonly profiles = signal<ProfileId[]>([])

  readonly heldAdapters = signal<EthernetPortView[]>([])

  async load(): Promise<EthernetPortView[]> {
    const [ethernet, profiles] = await Promise.all([
      this.api.ethernetGet(),
      this.api.profilesList(),
    ])

    this.wanIpv6 = ethernet.wan_ipv6
    this.profiles.set(profiles)
    this.heldAdapters.set(this.toHeldViews(ethernet))

    const usbAdapterHeld = this.heldAdapters().length > 0
    this.system.info.update(info =>
      info && info.usbAdapterHeld !== usbAdapterHeld
        ? { ...info, usbAdapterHeld }
        : info,
    )

    return this.toPortViews(ethernet)
  }

  override async save(data: EthernetPortView[]): Promise<boolean> {
    return this.actions.run(() => this.store(data).then(() => this.refresh()), {
      loading: this.i18n.transform('Restarting network...'),
      success: this.i18n.transform('Ethernet settings saved'),
      restart: true,
    })
  }

  async store(items: EthernetPortView[]): Promise<void> {
    await this.api.ethernetSet(this.buildConfig(items, false))
  }

  async removeUsbPort(port: string): Promise<void> {
    const removed = await this.actions.run(
      () => this.api.ethernetRemoveUsbPort({ port }),
      {
        loading: this.i18n.transform('Restarting network...'),
        success: this.i18n.transform('USB port removed'),
        fail: this.i18n.transform('Failed to remove USB port'),
        restart: true,
      },
    )
    if (removed) this.refresh()
  }

  async assignUsbAdapter(
    adapter: string,
    profile: ProfileId,
  ): Promise<boolean> {
    const connected = await this.actions.run(
      () => this.api.ethernetAssignUsbAdapter({ adapter, profile }),
      {
        loading: this.i18n.transform('Connecting USB adapter...'),
        success: this.i18n.transform('USB adapter connected'),
      },
    )
    this.refresh()
    return connected
  }

  /** The devices that keep settings for the profile a port leaves; null when refused. */
  previewPorts(
    items: EthernetPortView[],
  ): Promise<DeviceLeavingProfile[] | null> {
    return this.actions.preview(async () => {
      const result = await this.api.ethernetSet(this.buildConfig(items, true))
      return result.leaving_profile
    })
  }

  private buildConfig(
    items: EthernetPortView[],
    preview: boolean,
  ): EthernetSetConfig {
    const wanPort = items.find(p => p.wan)?.name ?? null
    return {
      wan_ipv6: this.wanIpv6,
      wan_port: wanPort,
      ports: Object.fromEntries(
        items.map(p => [
          p.name,
          { profile: p.wan || p.trunk ? null : p.profile, trunk: p.trunk },
        ]),
      ),
      preview,
    }
  }

  private toHeldViews(ethernet: EthernetConfig): EthernetPortView[] {
    return Object.entries(ethernet.held_usb_adapters).map(
      ([name, { product, possible_ports }]) => ({
        name,
        usb: null,
        held: [
          product,
          fill(this.i18n.transform('May be plugged into {ports}'), {
            ports: possible_ports.join(', '),
          }),
        ]
          .filter(Boolean)
          .join(' · '),
        mayHoldAdapter: false,
        profile: null,
        profileName: this.i18n.transform('Choose a profile'),
        trunk: false,
        wan: false,
      }),
    )
  }

  private toPortViews(ethernet: EthernetConfig): EthernetPortView[] {
    const possiblePorts = Object.values(ethernet.held_usb_adapters).flatMap(
      adapter => adapter.possible_ports,
    )

    return Object.entries(ethernet.ports)
      .map(([name, port]) => {
        const usb = ethernet.usb_ports[name] ?? null
        return {
          name,
          usb,
          held: null,
          mayHoldAdapter: possiblePorts.includes(name),
          profile: port.profile,
          profileName: port.trunk
            ? this.i18n.transform('Managed switch')
            : (port.profile?.fullname ?? 'Admin'),
          trunk: port.trunk,
          wan: name === ethernet.wan_port,
        }
      })
      .sort((a, b) =>
        a.name.localeCompare(b.name, undefined, { numeric: true }),
      )
  }
}
