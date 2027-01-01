import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { test } from 'node:test'

const root = fileURLToPath(new URL('../../../..', import.meta.url))

function make(...args) {
  return spawnSync('make', ['--no-print-directory', ...args], {
    cwd: root,
    encoding: 'utf8',
    timeout: 30_000,
    env: { ...process.env, PLATFORM: 'x86_64' },
  })
}

test('software targets build one shared harness and run both native owners', () => {
  const result = make('-n', 'start-os-fde-software-test')
  assert.equal(result.status, 0, result.stderr)
  assert.equal(result.stdout.match(/bash .*build-test-binary\.sh /g)?.length, 1)
  assert.match(
    result.stdout,
    /build-test-binary\.sh "target\/start-core-tests"/,
  )
  assert.match(result.stdout, /fde-tpm-test\.sh "target\/start-core-tests"/)
  assert.match(
    result.stdout,
    /fde-profiles-test\.sh "target\/start-core-tests"/,
  )
  assert.doesNotMatch(result.stdout, /fde-capture-test\.sh|--privileged/)
})

test('harness output selection reaches every software caller', () => {
  const result = make(
    '-n',
    'start-os-fde-tpm-test',
    'start-os-fde-profiles-test',
    'CORE_TEST_BINARY=target/explicit-fde-tests',
  )
  assert.equal(result.status, 0, result.stderr)
  assert.equal(result.stdout.match(/"target\/explicit-fde-tests"/g)?.length, 3)
})

test('capture refuses build-host invocation without building or running a fixture', () => {
  const result = make(
    'start-os-fde-capture-test',
    'STARTOS_TEST_MANAGED_GUEST=',
  )
  assert.notEqual(result.status, 0)
  assert.match(result.stderr, /Requires an exclusive managed StartOS guest/)
  assert.doesNotMatch(result.stdout, /build-test-binary|fde-capture-test\.sh/)
})

test('capture requires every transferred input before invoking its native owner', () => {
  for (const missing of [
    'FDE_TEST_BINARY',
    'FDE_STARTBOX',
    'FDE_SOURCE_IMAGE',
  ]) {
    const inputs = {
      FDE_TEST_BINARY: '/fixture/tests',
      FDE_STARTBOX: '/fixture/startbox',
      FDE_SOURCE_IMAGE: '/fixture/image',
      [missing]: '',
    }
    const result = make(
      'start-os-fde-capture-test',
      'STARTOS_TEST_MANAGED_GUEST=1',
      ...Object.entries(inputs).map(([name, value]) => `${name}=${value}`),
    )
    assert.notEqual(result.status, 0)
    assert.match(
      result.stderr,
      /Set FDE_TEST_BINARY, FDE_STARTBOX and FDE_SOURCE_IMAGE/,
    )
    assert.doesNotMatch(result.stdout, /build-test-binary|fde-capture-test\.sh/)
  }
})

test('capture forwards existing guest inputs and selectors without a build prerequisite', () => {
  const result = make(
    '-n',
    'start-os-fde-capture-test',
    'STARTOS_TEST_MANAGED_GUEST=1',
    'FDE_TEST_BINARY=/fixture/tests with spaces',
    'FDE_STARTBOX=/fixture/startbox',
    'FDE_SOURCE_IMAGE=/fixture/image',
    'FDE_IMAGE_SCRIPTS=/fixture/current scripts',
    'FDE_CAPTURE_TESTS=fde::capture::tests::native_capture_freezes_sources_keeps_db_reads_live_and_projects_after_thaw',
  )
  assert.equal(result.status, 0, result.stderr)
  assert.match(
    result.stdout,
    /fde-capture-test\.sh "\/fixture\/tests with spaces" "\/fixture\/startbox" "\/fixture\/image" fde::capture::tests::native_capture_freezes_sources_keeps_db_reads_live_and_projects_after_thaw/,
  )
  assert.match(result.stdout, /FDE_IMAGE_SCRIPTS="\/fixture\/current scripts"/)
  assert.doesNotMatch(result.stdout, /build-test-binary|cargo|docker/)
})
