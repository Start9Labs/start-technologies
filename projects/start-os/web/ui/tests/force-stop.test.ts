import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { T } from '@start9labs/start-core'
import { BehaviorSubject, of } from 'rxjs'
import { forceStopAt, forceStopAt$ } from '../src/app/services/force-stop.ts'

const deadline = '2026-10-10T12:00:30.123456Z'
const stopped: T.StatusInfo = {
  desired: { main: 'stopped' },
  started: '2026-10-10T11:00:00Z',
  forceStopAt: deadline,
  error: null,
  health: {},
}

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
