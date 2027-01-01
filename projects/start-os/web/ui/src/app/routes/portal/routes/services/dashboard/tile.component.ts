import { Component, computed, input } from '@angular/core'
import { TuiCell, TuiTitle } from '@taiga-ui/core'
import { TuiAvatar, TuiSkeleton } from '@taiga-ui/kit'
import { TuiCardLarge, tuiCardOptionsProvider } from '@taiga-ui/layout'
import { PkgIconDirective } from 'src/app/routes/portal/components/pkg-icon'
import { ServiceUptimeComponent } from 'src/app/routes/portal/routes/services/components/uptime.component'
import { PkgDependencyErrors } from 'src/app/services/dep-error.service'
import { PackageDataEntry } from 'src/app/services/patch-db/data-model'
import { getManifest } from 'src/app/utils/get-package-data'
import {
  getStatusColor,
  renderPkgStatus,
} from 'src/app/services/pkg-status-rendering.service'
import { StatusComponent } from './status.component'

@Component({
  selector: 'a[appServiceTile]',
  template: `
    <span tuiCell>
      <span tuiAvatar [round]="false" [tuiSkeleton]="icon.loading()">
        <img #icon="pkgIcon" [pkgIcon]="pkg()" />
      </span>
      <span tuiTitle>
        <b>{{ manifest().title }}</b>
        <span tuiSubtitle>{{ manifest().version }}</span>
      </span>
    </span>
    <span class="status">
      <app-status [pkg]="pkg()" [hasDepErrors]="hasError()" />
      @if (pkg().statusInfo.started; as started) {
        <service-uptime [started]="started" />
      }
    </span>
  `,
  styles: `
    :host {
      // "floating" paints elevation-1, which is the g-page ground itself.
      --tui-background-elevation-1: color-mix(
        in hsl,
        var(--start9-base-1) 85%,
        transparent
      );

      color: var(--tui-text-primary);
      outline: 1px solid color-mix(in srgb, var(--accent) 18%, transparent);
      outline-offset: -1px;
      transition-property: transform, outline-color, box-shadow;
      transition-duration: var(--tui-duration);

      &:hover {
        transform: translateY(-0.125rem);
        outline-color: color-mix(in srgb, var(--accent) 40%, transparent);
      }
    }

    .status {
      display: flex;
      align-items: center;
      gap: 0.5rem;
      color: var(--tui-text-secondary);
    }
  `,
  host: { class: 'service-tile', '[style.--accent]': 'accent()' },
  hostDirectives: [TuiCardLarge],
  providers: [
    tuiCardOptionsProvider({ space: 'compact', appearance: 'floating' }),
  ],
  imports: [
    ServiceUptimeComponent,
    StatusComponent,
    TuiAvatar,
    TuiSkeleton,
    PkgIconDirective,
    TuiCell,
    TuiTitle,
  ],
})
export class ServiceTileComponent {
  readonly pkg = input.required<PackageDataEntry>({ alias: 'appServiceTile' })
  readonly depErrors = input<PkgDependencyErrors>({})

  protected readonly manifest = computed(() => getManifest(this.pkg()))
  protected readonly accent = computed(() =>
    getStatusColor(renderPkgStatus(this.pkg()).primary),
  )
  protected readonly hasError = computed(() =>
    Object.values(this.depErrors()).some(Boolean),
  )
}
