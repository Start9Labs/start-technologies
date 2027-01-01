import {
  provideHttpClient,
  withFetch,
  withInterceptorsFromDi,
} from '@angular/common/http'
import {
  ApplicationConfig,
  inject,
  provideAppInitializer,
  provideBrowserGlobalErrorListeners,
  provideZonelessChangeDetection,
} from '@angular/core'
import { provideRouter, TitleStrategy, withRouterConfig } from '@angular/router'
import {
  AUTH_KEY_ENROLL_ON_LOAD,
  AUTH_KEY_STORAGE_KEY,
  i18nService,
  Languages,
  RELATIVE_URL,
} from '@start9labs/shared'
import {
  provideTaiga,
  tuiDialogOptionsProvider,
  tuiHintOptionsProvider,
} from '@taiga-ui/core'
import { PatchDB } from 'patch-db-client'
import {
  PATCH_CACHE,
  PatchDbSource,
} from 'src/app/services/patch-db/patch-db-source'
import { AppTitleStrategy } from 'src/app/services/title.service'

import {
  enrollOnLoad,
  workspaceConfig,
} from '../../../../../shared-libs/ts-modules/config'
import { routes } from './app.routes'
import { LANG_STORAGE_KEY, TUNNEL_I18N_PROVIDERS } from './i18n/i18n.providers'
import { ApiService } from './services/api/api.service'
import { LiveApiService } from './services/api/live-api.service'
import { MockApiService } from './services/api/mock-api.service'
import { AuthService } from './services/auth.service'

const {
  useMocks,
  ui: { api },
} = workspaceConfig

export const appConfig: ApplicationConfig = {
  providers: [
    provideBrowserGlobalErrorListeners(),
    provideZonelessChangeDetection(),
    provideRouter(routes, withRouterConfig({ onSameUrlNavigation: 'reload' })),
    provideTaiga({ mode: 'dark' }),
    TUNNEL_I18N_PROVIDERS,
    // Restore the saved language on boot (StartTunnel persists it in localStorage).
    provideAppInitializer(() => {
      inject(i18nService).setLangLocal(
        (localStorage.getItem(LANG_STORAGE_KEY) as Languages) || 'en_US',
      )
    }),
    // Await the (IndexedDB) key check so the route guards see the right auth
    // state on the very first navigation.
    provideAppInitializer(() => inject(AuthService).init()),
    tuiHintOptionsProvider({ appearance: 'primary-grayscale' }),
    tuiDialogOptionsProvider({ size: 's' }),
    {
      provide: PatchDB,
      deps: [PatchDbSource, PATCH_CACHE],
      useClass: PatchDB,
    },
    {
      provide: ApiService,
      useClass: useMocks ? MockApiService : LiveApiService,
    },
    {
      provide: AUTH_KEY_ENROLL_ON_LOAD,
      useValue: enrollOnLoad,
    },
    {
      provide: RELATIVE_URL,
      useValue: `/${api.url}/${api.version}`,
    },
    // Own slot so a start-os UI served from the same origin (dev servers, a
    // re-pointed forward) can't clobber this app's enrolled key.
    {
      provide: AUTH_KEY_STORAGE_KEY,
      useValue: '_startTunnel/authKey',
    },
    {
      provide: TitleStrategy,
      useClass: AppTitleStrategy,
    },
    provideHttpClient(withInterceptorsFromDi(), withFetch()),
  ],
}
