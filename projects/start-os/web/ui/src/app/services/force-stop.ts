import type { T } from '@start9labs/start-core'
import {
  combineLatest,
  defaultIfEmpty,
  distinctUntilChanged,
  firstValueFrom,
  map,
  Observable,
} from 'rxjs'

export function forceStopAt(status: T.StatusInfo, now: number): string | null {
  // The server owns shutdown eligibility, including cleanup and runtime retirement.
  return status.forceStopAt && new Date(status.forceStopAt).valueOf() <= now
    ? status.forceStopAt
    : null
}

export function forceStopAt$(
  status$: Observable<T.StatusInfo>,
  now$: Observable<{ now: number }>,
): Observable<string | null> {
  return combineLatest([status$, now$]).pipe(
    map(([status, { now }]) => forceStopAt(status, now)),
    distinctUntilChanged(),
  )
}

export function matchesForceStop(
  status: T.StatusInfo | undefined,
  request: T.ForceStopParams,
  now: number,
): boolean {
  return (
    !!status &&
    forceStopAt(status, now) === request.forceStopAt &&
    !!status.forceStopSkipUninit === !!request.skipUninit
  )
}

export async function confirmForceStop(
  params: T.ForceStopParams,
  confirm: (request: T.ForceStopParams) => Observable<boolean>,
  eligible: (request: T.ForceStopParams) => Promise<boolean>,
  stop: (request: T.ForceStopParams) => Promise<unknown>,
): Promise<void> {
  const request = { ...params }
  if (
    (await firstValueFrom(confirm(request).pipe(defaultIfEmpty(false)))) &&
    (await eligible(request))
  ) {
    await stop(request)
  }
}
