import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { test } from 'node:test'

const root = fileURLToPath(new URL('../../../', import.meta.url))
const sdkPath = 'node_modules/@start9labs/start-sdk'
const bundledPath = `${sdkPath}/node_modules/@start9labs/start-core`
const install = 'npm install --ignore-scripts --no-audit --no-fund'

// npm view answers $PUBLISHED. Each install adds one dependency entry until
// $STABLE_AFTER installs, then rewrites the lock unchanged; $INSTALL=dry leaves
// it untouched and $INSTALL=unhashed records no integrity.
const fakeNpm = `#!/usr/bin/env node
const { appendFileSync, existsSync, readFileSync, writeFileSync } = require('node:fs')
const log = process.env.CMD_LOG
appendFileSync(log, 'npm ' + process.argv.slice(2).join(' ') + '\\n')
if (process.argv[2] === 'view') {
  if (process.env.PUBLISHED === '1') { console.log('5.0.0'); process.exit(0) }
  console.error('npm error code E404'); process.exit(1)
}
if (!existsSync(log + '.seen')) writeFileSync(log + '.seen', readFileSync('package-lock.json'))
if (process.env.INSTALL === 'dry') process.exit(0)
const count = Number(existsSync(log + '.count') ? readFileSync(log + '.count', 'utf8') : 0) + 1
writeFileSync(log + '.count', String(count))
const lock = JSON.parse(readFileSync('package-lock.json', 'utf8'))
const sdk = { version: '5.0.0', resolved: 'https://registry.npmjs.org/sdk.tgz' }
if (process.env.INSTALL !== 'unhashed') sdk.integrity = 'sha512-published'
lock.packages['${sdkPath}'] = sdk
if (count < Number(process.env.STABLE_AFTER)) lock.packages['node_modules/dep-' + count] = { version: '1.0.0' }
writeFileSync('package-lock.json', JSON.stringify(lock, null, 2) + '\\n')
`

function fixture(
  t,
  { integrity, published = true, stableAfter = 2, installMode = '' },
) {
  const dir = mkdtempSync(join(tmpdir(), 'relock-sdk-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const bin = join(dir, 'bin')
  const sdk = join(dir, 'projects/start-sdk')
  const pkg = join(dir, 'pkg')
  const log = join(dir, 'commands')
  for (const directory of [bin, sdk, pkg])
    mkdirSync(directory, { recursive: true })
  writeFileSync(join(bin, 'npm'), fakeNpm, { mode: 0o755 })
  for (const file of ['relock-sdk.mjs', 'sdk-pin.mjs'])
    copyFileSync(join(root, 'projects/start-sdk', file), join(sdk, file))
  const lock = JSON.stringify(
    {
      packages: {
        '': { dependencies: { '@start9labs/start-sdk': '5.0.0' } },
        [sdkPath]: { version: '5.0.0', integrity },
        [bundledPath]: { version: '0.0.0', inBundle: true },
        'node_modules/kept': { version: '1.0.0' },
      },
    },
    null,
    2,
  )
  writeFileSync(join(pkg, 'package-lock.json'), lock)
  const result = spawnSync(process.execPath, [join(sdk, 'relock-sdk.mjs')], {
    cwd: pkg,
    env: {
      ...process.env,
      PATH: `${bin}:${process.env.PATH}`,
      CMD_LOG: log,
      PUBLISHED: published ? '1' : '0',
      INSTALL: installMode,
      STABLE_AFTER: String(stableAfter),
    },
    encoding: 'utf8',
  })
  const read = file => (existsSync(file) ? readFileSync(file, 'utf8') : '')
  return {
    ...result,
    commands: read(log).trim().split('\n').filter(Boolean),
    seen: read(`${log}.seen`) && JSON.parse(read(`${log}.seen`)),
    lock: JSON.parse(readFileSync(join(pkg, 'package-lock.json'), 'utf8')),
    unchanged: readFileSync(join(pkg, 'package-lock.json'), 'utf8') === lock,
  }
}

test('a lock whose SDK entry has an integrity hash is left alone', t => {
  const result = fixture(t, { integrity: 'sha512-old' })
  assert.equal(result.status, 0, result.stdout + result.stderr)
  assert.deepEqual(result.commands, [])
  assert.ok(result.unchanged)
})

test('an unpublished pin is left alone', t => {
  const result = fixture(t, { published: false })
  assert.equal(result.status, 0, result.stdout + result.stderr)
  assert.deepEqual(result.commands, [
    'npm view @start9labs/start-sdk@5.0.0 version',
  ])
  assert.ok(result.unchanged)
})

test('a published pin is reinstalled from npm until the lock is stable', t => {
  const result = fixture(t, { stableAfter: 3 })
  assert.equal(result.status, 0, result.stdout + result.stderr)
  assert.deepEqual(result.commands, [
    'npm view @start9labs/start-sdk@5.0.0 version',
    install,
    install,
    install,
  ])
  assert.equal(result.seen.packages[sdkPath], undefined)
  assert.equal(result.seen.packages[bundledPath], undefined)
  assert.ok(result.seen.packages['node_modules/kept'])
  assert.equal(result.lock.packages[sdkPath].integrity, 'sha512-published')
  assert.ok(result.lock.packages['node_modules/dep-2'])
})

test('a successful dry install does not settle a lock missing the SDK', t => {
  const result = fixture(t, { installMode: 'dry' })
  assert.equal(result.status, 1)
  assert.match(result.stdout, /did not resolve @start9labs\/start-sdk 5\.0\.0/)
  assert.ok(result.unchanged)
})

test('a settled lock without integrity fails and is restored', t => {
  const result = fixture(t, { installMode: 'unhashed' })
  assert.equal(result.status, 1)
  assert.match(result.stdout, /lacks integrity/)
  assert.ok(result.unchanged)
})

test('a lock that never settles fails and is restored', t => {
  const result = fixture(t, { stableAfter: 10 })
  assert.equal(result.status, 1)
  assert.match(result.stdout, /still changed after 3 installs/)
  assert.ok(result.unchanged)
})
