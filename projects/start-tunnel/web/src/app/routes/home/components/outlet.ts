import { Component, inject, linkedSignal } from '@angular/core'
import { toSignal } from '@angular/core/rxjs-interop'
import { FormsModule } from '@angular/forms'
import {
  NavigationEnd,
  Router,
  RouterLink,
  RouterOutlet,
} from '@angular/router'
import { TUI_BREAKPOINT, TuiIcon } from '@taiga-ui/core'
import { TuiBlock, TuiSwitch } from '@taiga-ui/kit'
import { TuiNavigation } from '@taiga-ui/layout'
import { filter } from 'rxjs'
import { Aside } from 'src/app/help/aside'
import { HELP_OPEN } from 'src/app/help/help'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { UpdateService } from 'src/app/services/update.service'

@Component({
  selector: 'app-outlet',
  template: `
    <header tuiNavigationHeader>
      <tui-icon icon="assets/icons/favicon.svg" />
      <h1>StartTunnel</h1>
      <label class="help-toggle" tuiBlock="s" appearance="secondary-grayscale">
        <input type="checkbox" tuiSwitch size="s" [(ngModel)]="help" />
        {{ 'Help' | i18n }}
      </label>
    </header>
    <section>
      <aside [tuiNavigationAside]="open()">
        @for (route of routes; track $index) {
          <a
            tuiAsideItem
            tuiHintAppearance="primary-grayscale"
            [iconStart]="route.icon"
            [routerLink]="route.link"
          >
            {{ route.name | i18n }}
          </a>
        }
        <a
          tuiAsideItem
          tuiHintAppearance="primary-grayscale"
          iconStart="@tui.settings"
          routerLink="settings"
          [iconEnd]="update.hasUpdate() ? '@tui.rocket' : ''"
        >
          {{ 'Settings' | i18n }}
        </a>
        <footer>
          <button
            tuiAsideItem
            tuiHintAppearance="primary-grayscale"
            type="button"
            [iconStart]="open() ? '@tui.chevron-left' : '@tui.chevron-right'"
            (click)="open.set(!open())"
          >
            {{ (open() ? 'Collapse' : 'Expand') | i18n }}
          </button>
        </footer>
      </aside>
      <main tuiNavigationMain>
        <router-outlet />
      </main>
      <aside appAside></aside>
    </section>
  `,
  styles: `
    :host {
      display: block;
      --tui-theme-color: var(--tui-background-elevation-1);
    }

    header {
      inline-size: 100%;
    }

    h1 {
      font: var(--tui-typography-body-l);
      font-weight: bold;
    }

    tui-icon {
      margin-inline: 0.25rem 0.5rem;
    }

    // Taiga's page scrollbar takes the clicks in the window's last 15px, over the header too.
    .help-toggle {
      margin-inline: auto 0.5rem;
      border-radius: 2rem;
    }

    section {
      display: flex;
      background: var(--tui-background-base-alt);
    }

    :host aside {
      block-size: calc(100dvh - 3rem);
      --tui-background-neutral-1-hover: var(--tui-background-elevation-2);
      --tui-background-neutral-1-pressed: var(--tui-background-elevation-3);
    }

    :host [tuiAsideItem]::after {
      color: var(--tui-status-positive);
    }

    :host-context(tui-root._mobile) main {
      min-inline-size: calc(100vw - 3rem);
      border: 0.375rem solid transparent;
    }
  `,
  imports: [
    RouterOutlet,
    TuiNavigation,
    RouterLink,
    TuiIcon,
    FormsModule,
    TuiBlock,
    TuiSwitch,
    Aside,
    i18nPipe,
  ],
})
export class Outlet {
  protected readonly router = inject(Router)
  protected readonly breakpoint = inject(TUI_BREAKPOINT)
  protected readonly update = inject(UpdateService)
  protected readonly help = inject(HELP_OPEN)
  protected readonly routes = [
    {
      name: 'Subnets',
      icon: '@tui.network',
      link: 'subnets',
    },
    {
      name: 'Devices',
      icon: '@tui.laptop',
      link: 'devices',
    },
    {
      name: 'Published Ports',
      icon: '@tui.globe',
      link: 'published-ports',
    },
    {
      name: 'DNS',
      icon: '@tui.list',
      link: 'dns',
    },
  ] as const

  protected readonly title = toSignal(
    this.router.events.pipe(filter(event => event instanceof NavigationEnd)),
  )

  protected readonly open = linkedSignal<string[], boolean>({
    source: () => [this.breakpoint(), String(this.title())],
    computation: (source, previous) =>
      previous?.value !== false && source[0] !== 'mobile',
  })
}
