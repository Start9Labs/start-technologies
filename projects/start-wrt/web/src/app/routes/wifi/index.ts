import { Component, inject } from '@angular/core'
import {
  RouterLink,
  RouterLinkActive,
  RouterOutlet,
  Routes,
} from '@angular/router'
import { EmptyPipe } from '@start9labs/shared'
import { TuiLoader, TuiTitle } from '@taiga-ui/core'
import { TuiTabs } from '@taiga-ui/kit'
import { TuiHeader } from '@taiga-ui/layout'
import { Placeholder } from 'src/app/components/placeholder'
import { ToCamelPipe } from 'src/app/pipes/to-camel.pipe'
import { provideFormService } from 'src/app/services/form.service'
import { i18nPipe } from 'src/app/i18n/i18n.pipe'
import { WifiService } from './service'

@Component({
  template: `
    <header tuiHeader>
      <hgroup tuiTitle>
        <h2>{{ 'Wi-Fi' | i18n }}</h2>
      </hgroup>
    </header>
    @let wifi = service.data();
    @if (wifi && (wifi.radios | empty)) {
      <app-placeholder icon="@tui.wifi">
        {{ 'No Wi-Fi radio detected' | i18n }}
      </app-placeholder>
    } @else if (wifi || service.failed()) {
      <tui-tabs>
        @for (tab of tabs; track $index) {
          <a tuiTab routerLinkActive [routerLink]="tab | toCamel">
            {{ tab | i18n }}
          </a>
        }
      </tui-tabs>
      <router-outlet />
    } @else {
      <tui-loader />
    }
  `,
  imports: [
    RouterOutlet,
    RouterLink,
    RouterLinkActive,
    TuiHeader,
    TuiLoader,
    TuiTitle,
    TuiTabs,
    EmptyPipe,
    Placeholder,
    ToCamelPipe,
    i18nPipe,
  ],
})
class Wifi {
  protected readonly service = inject(WifiService)
  protected readonly tabs = ['Passwords', 'Blackout Schedule', 'Settings']
}

export default [
  {
    path: '',
    component: Wifi,
    providers: [provideFormService(WifiService)],
    children: [
      {
        path: 'passwords',
        loadComponent: () => import('./routes/passwords'),
      },
      {
        path: 'blackout-schedule',
        loadComponent: () => import('./routes/blackout-schedule'),
      },
      {
        path: 'settings',
        loadComponent: () => import('./routes/settings'),
      },
      {
        path: '**',
        redirectTo: 'passwords',
      },
    ],
  },
] satisfies Routes
