import type { T } from '@start9labs/start-core'
import { combineLatest, distinctUntilChanged, map, Observable } from 'rxjs'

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
