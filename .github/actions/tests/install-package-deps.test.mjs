import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'

const require = createRequire(import.meta.url)
const yaml = require('js-yaml')
const action = yaml.load(
  readFileSync(
    new URL('../install-package-deps/action.yml', import.meta.url),
    'utf8',
  ),
)
const step = action.runs.steps[0]

function fixture(t, { pin, integrity, lookup, masterVersion }) {
  const dir = mkdtempSync(join(tmpdir(), 'install-package-deps-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const bin = join(dir, 'bin')
  const pkg = join(dir, 'pkg')
  const source = join(dir, 'start-technologies')
  const log = join(dir, 'commands')
  for (const directory of [bin, pkg, join(source, 'projects/start-sdk')])
    mkdirSync(directory, { recursive: true })

  writeFileSync(
    join(bin, 'npm'),
    `#!/bin/bash\nprintf 'npm %s\\n' "$*" >> "$CMD_LOG"\n` +
      `[ "$1" = view ] || exit 0\n${lookup}\n`,
    { mode: 0o755 },
  )
  writeFileSync(
    join(pkg, 'package-lock.json'),
    JSON.stringify({
      packages: pin
        ? { 'node_modules/@start9labs/start-sdk': { version: pin, integrity } }
        : {},
    }),
  )
  writeFileSync(
    join(source, 'projects/start-sdk/Makefile'),
    `start-sdk.tgz:\n\tmkdir -p package\n` +
      `\tprintf '{"version":"${masterVersion}"}' > package/package.json\n` +
      `\ttar -czf $@ package\n`,
  )
  writeFileSync(
    join(source, 'projects/start-sdk/unpublished-sdk.mjs'),
    `import { appendFileSync } from 'node:fs'\n` +
      `appendFileSync(process.env.CMD_LOG, 'overlay ' + process.argv.slice(2).join(' ') + '\\n')\n`,
  )
  for (const args of [
    ['init', '-q', '-b', 'master'],
    ['add', '.'],
    ['-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qm', 'sdk'],
  ])
    execFileSync('git', args, { cwd: source })

  const result = spawnSync('bash', ['-e', '-o', 'pipefail', '-c', step.run], {
    cwd: pkg,
    env: {
      ...process.env,
      PATH: `${bin}:${process.env.PATH}`,
      SDK_SOURCE: `file://${source}`,
      CMD_LOG: log,
    },
    encoding: 'utf8',
  })
  let commands = []
  try {
    commands = readFileSync(log, 'utf8').trim().split('\n')
  } catch {}
  return { ...result, commands }
}

test('an integrity-pinned SDK installs without querying registry metadata', t => {
  const run = fixture(t, {
    pin: '4.1.0',
    integrity: 'sha512-published',
    lookup: 'echo "npm error code ENOTCACHED" >&2; exit 1',
    masterVersion: '5.0.0',
  })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.commands, ['npm ci'])
})

test('an unhashed SDK pin that is now published installs with plain npm ci', t => {
  const run = fixture(t, {
    pin: '4.1.0',
    lookup: 'echo 4.1.0',
    masterVersion: '5.0.0',
  })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.commands, [
    'npm view @start9labs/start-sdk@4.1.0 version',
    'npm ci',
  ])
})

test('a lockfile without the SDK installs with plain npm ci', t => {
  const run = fixture(t, { lookup: 'exit 1', masterVersion: '5.0.0' })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.commands, ['npm ci'])
})

test('an unpublished SDK pin installs master’s build through the overlay', t => {
  const run = fixture(t, {
    pin: '5.0.0',
    lookup: 'echo "npm error code E404" >&2; exit 1',
    masterVersion: '5.0.0',
  })
  assert.equal(run.status, 0, run.stderr)
  assert.equal(run.commands.length, 2)
  assert.equal(run.commands[0], 'npm view @start9labs/start-sdk@5.0.0 version')
  assert.match(
    run.commands[1],
    /^overlay \S+\/start-technologies\/projects\/start-sdk\/start-sdk\.tgz npm ci$/,
  )
})

test('an unpublished pin that master does not build fails before installing', t => {
  const run = fixture(t, {
    pin: '5.0.0',
    lookup: 'echo "npm error code E404" >&2; exit 1',
    masterVersion: '5.1.0',
  })
  assert.notEqual(run.status, 0)
  assert.match(
    run.stdout,
    /pins unpublished @start9labs\/start-sdk 5\.0\.0, but start-technologies master builds 5\.1\.0/,
  )
  assert.deepEqual(run.commands, [
    'npm view @start9labs/start-sdk@5.0.0 version',
  ])
})

test('a failed registry lookup fails without building', t => {
  const run = fixture(t, {
    pin: '5.0.0',
    lookup: 'echo "npm error code ECONNRESET" >&2; exit 1',
    masterVersion: '5.0.0',
  })
  assert.notEqual(run.status, 0)
  assert.match(run.stderr, /ECONNRESET/)
  assert.deepEqual(run.commands, [
    'npm view @start9labs/start-sdk@5.0.0 version',
  ])
})
