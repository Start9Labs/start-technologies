import { InjectionToken } from '@angular/core'

export type WorkspaceConfig = {
  useMocks: boolean
  api: {
    url: string
    version: string
  }
  gitHash: string
  mocks?: {
    maskAsHttps: boolean
  }
}

export const IS_MOCK = new InjectionToken<boolean>('IS_MOCK')
export const MASK_AS_HTTPS = new InjectionToken<boolean>('MASK_AS_HTTPS')
export const GIT_HASH = new InjectionToken<string>('GIT_HASH')
