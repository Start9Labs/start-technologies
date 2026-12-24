import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { T } from '@start9labs/start-core'
import { BehaviorSubject, EMPTY, of, Subject } from 'rxjs'
import {
  confirmForceStop,
  forceStopAt,
  forceStopAt$,
  matchesForceStop,
} from '../src/app/services/force-stop.ts'

const deadline = '2026-10-10T12:00:30.123456Z'
const stopped: T.StatusInfo = {
  desired: { main: 'stopped' },
  started: '2026-10-10T11:00:00Z',
  forceStopAt: deadline,
  error: null,
  health: {},
}
const request: T.ForceStopParams = { id: 'electrs', forceStopAt: deadline }

test('eligibility trusts the server deadline throughout shutdown and cleanup', () => {
  const intents: T.DesiredStatus[] = [
    { main: 'stopped' },
    { main: 'running' },
    { main: 'restarting', restartAgain: false },
    { main: 'backing-up', onComplete: 'start' },
    { main: 'updating', onComplete: 'stop' },
  ]
  for (const desired of intents) {
    for (const started of [stopped.started, null]) {
      for (const forceStopSkipUninit of [undefined, true]) {
        const status = { ...stopped, desired, started, forceStopSkipUninit }
        assert.equal(forceStopAt(status, Date.parse(deadline) - 1), null)
        assert.equal(forceStopAt(status, Date.parse(deadline)), deadline)
        assert.equal(
          forceStopAt({ ...status, forceStopAt: null }, Date.parse(deadline)),
          null,
        )
      }
    }
  }
  assert.equal(
    forceStopAt({ ...stopped, forceStopAt: 'invalid' }, Date.parse(deadline)),
    null,
  )
})

test('active work without a server episode is ineligible regardless of desired state', () => {
  const intents: T.DesiredStatus[] = [
    { main: 'running' },
    { main: 'backing-up', onComplete: 'start' },
    { main: 'updating', onComplete: 'stop' },
  ]
  for (const desired of intents) {
    assert.equal(
      forceStopAt(
        { ...stopped, desired, forceStopAt: null },
        Date.parse(deadline),
      ),
      null,
    )
  }
})

test('host time crossing the deadline enables force stop without a status update', () => {
  const now = new BehaviorSubject({ now: Date.parse(deadline) - 1 })
  const values: Array<string | null> = []
  const subscription = forceStopAt$(of(stopped), now).subscribe(value =>
    values.push(value),
  )

  assert.deepEqual(values, [null])
  now.next({ now: Date.parse(deadline) })
  assert.deepEqual(values, [null, deadline])
  now.next({ now: Date.parse(deadline) + 60000 })
  assert.deepEqual(values, [null, deadline])
  subscription.unsubscribe()
})

test('observation and intent changes do not revoke a server-owned episode', () => {
  const status = new BehaviorSubject(stopped)
  const values: Array<string | null> = []
  const subscription = forceStopAt$(
    status,
    of({ now: Date.parse(deadline) + 1 }),
  ).subscribe(value => values.push(value))

  status.next({ ...stopped, desired: { main: 'running' } })
  status.next({ ...stopped, started: null })
  status.next({ ...stopped, forceStopAt: null })
  assert.deepEqual(values, [deadline, null])
  subscription.unsubscribe()
})

test('a new episode must wait for its own deadline', () => {
  const status = new BehaviorSubject(stopped)
  const now = new BehaviorSubject({ now: Date.parse(deadline) + 1 })
  const nextDeadline = '2026-10-10T12:05:30Z'
  const values: Array<string | null> = []
  const subscription = forceStopAt$(status, now).subscribe(value =>
    values.push(value),
  )

  status.next({ ...stopped, forceStopAt: nextDeadline })
  assert.deepEqual(values, [deadline, null])
  now.next({ now: Date.parse(nextDeadline) })
  assert.deepEqual(values, [deadline, null, nextDeadline])
  subscription.unsubscribe()
})

test('an error does not hide an eligible episode', () => {
  assert.equal(
    forceStopAt(
      {
        ...stopped,
        error: {
          details: 'runtime unresponsive',
          debug: 'timeout',
          info: null,
        },
      },
      Date.parse(deadline),
    ),
    deadline,
  )
})

test('matching requires the deadline and cleanup phase even at an identical timestamp', () => {
  const now = Date.parse(deadline)
  assert.equal(matchesForceStop(stopped, request, now), true)
  assert.equal(matchesForceStop(undefined, request, now), false)
  assert.equal(matchesForceStop(stopped, request, now - 1), false)
  assert.equal(
    matchesForceStop({ ...stopped, forceStopAt: null }, request, now),
    false,
  )
  assert.equal(
    matchesForceStop({ ...stopped, forceStopAt: `${deadline}0` }, request, now),
    false,
  )
  assert.equal(
    matchesForceStop(stopped, { ...request, skipUninit: true }, now),
    false,
  )
  const cleanup = { ...stopped, started: null, forceStopSkipUninit: true }
  assert.equal(matchesForceStop(cleanup, request, now), false)
  assert.equal(
    matchesForceStop(cleanup, { ...request, skipUninit: true }, now),
    true,
  )
})

test('confirmation captures the exact request and warning phase before opening', async () => {
  const params = { ...request, skipUninit: true }
  const confirmation = new Subject<boolean>()
  const requests: T.ForceStopParams[] = []
  const pending = confirmForceStop(
    params,
    captured => {
      assert.deepEqual(captured, { ...request, skipUninit: true })
      params.forceStopAt = '2026-10-10T12:05:30Z'
      params.skipUninit = false
      return confirmation
    },
    async captured => {
      assert.deepEqual(captured, { ...request, skipUninit: true })
      return true
    },
    async captured => {
      requests.push(captured)
    },
  )

  assert.deepEqual(requests, [])
  confirmation.next(true)
  await pending
  assert.deepEqual(requests, [{ ...request, skipUninit: true }])
})

test('a dialog cannot confirm a later shutdown or cleanup episode', async () => {
  for (const status of [
    { ...stopped, forceStopAt: null },
    { ...stopped, forceStopAt: '2026-10-10T12:05:30Z' },
    { ...stopped, forceStopSkipUninit: true },
  ]) {
    const confirmation = new Subject<boolean>()
    let latest = stopped
    const requests: T.ForceStopParams[] = []
    const pending = confirmForceStop(
      request,
      () => confirmation,
      async captured =>
        matchesForceStop(latest, captured, Date.parse(deadline) + 600000),
      async captured => {
        requests.push(captured)
      },
    )
    latest = status
    confirmation.next(true)
    await pending
    assert.deepEqual(requests, [])
  }
})

test('cancellation and dismissal send no request and perform no revalidation', async () => {
  const requests: T.ForceStopParams[] = []
  for (const confirmation of [of(false), EMPTY]) {
    await confirmForceStop(
      request,
      () => confirmation,
      async () => {
        assert.fail('cancelled confirmation was revalidated')
      },
      async captured => {
        requests.push(captured)
      },
    )
  }
  assert.deepEqual(requests, [])
})
