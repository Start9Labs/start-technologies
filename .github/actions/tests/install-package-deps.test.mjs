import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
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
const actionPath = fileURLToPath(
  new URL('../install-package-deps', import.meta.url),
)

function git(cwd, ...args) {
  execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@t', ...args], {
    cwd,
  })
}

function fixture(
  t,
  { pin, integrity, lookup, masterVersion, branch = 'master', siblings = [] },
) {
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
      `[ "$1" = view ] || { cp package.json "$CMD_LOG.manifest"; sleep 0.05; mkdir -p node_modules; exit 0; }\n` +
      `${lookup}\n`,
    { mode: 0o755 },
  )
  const packages = pin
    ? { 'node_modules/@start9labs/start-sdk': { version: pin, integrity } }
    : {}
  const dependencies = {}
  for (const sibling of siblings) {
    const repo = join(dir, 'repos', sibling.name)
    mkdirSync(repo, { recursive: true })
    git(repo, 'init', '-q', '-b', 'next')
    git(repo, 'commit', '-q', '--allow-empty', '-m', 'next')
    for (const head of sibling.branches ?? []) git(repo, 'branch', head)
    if (sibling.missing) rmSync(repo, { recursive: true })
    packages[sibling.path ?? `node_modules/${sibling.name}`] = {
      resolved: `git+file://${repo}#0123abcd`,
    }
    if (!sibling.path) dependencies[sibling.name] = `git+file://${repo}#next`
  }
  writeFileSync(join(pkg, 'package-lock.json'), JSON.stringify({ packages }))
  writeFileSync(
    join(pkg, 'package.json'),
    JSON.stringify({ name: 'pkg', dependencies }),
  )
  writeFileSync(
    join(source, 'projects/start-sdk/Makefile'),
    `start-sdk.tgz:\n\tmkdir -p package\n` +
      `\tprintf '{"version":"${masterVersion}"}' > package/package.json\n` +
      `\ttar -czf $@ package\n`,
  )
  writeFileSync(
    join(source, 'projects/start-sdk/unpublished-sdk.mjs'),
    `import { appendFileSync, copyFileSync } from 'node:fs'\n` +
      `appendFileSync(process.env.CMD_LOG, 'overlay ' + process.argv.slice(2).join(' ') + '\\n')\n` +
      `copyFileSync('package.json', process.env.CMD_LOG + '.manifest')\n`,
  )
  git(source, 'init', '-q', '-b', 'master')
  git(source, 'add', '.')
  git(source, 'commit', '-qm', 'sdk')

  const result = spawnSync('bash', ['-e', '-o', 'pipefail', '-c', step.run], {
    cwd: pkg,
    env: {
      ...process.env,
      PATH: `${bin}:${process.env.PATH}`,
      SDK_SOURCE: `file://${source}`,
      BRANCH: branch,
      ACTION_PATH: actionPath,
      CMD_LOG: log,
    },
    encoding: 'utf8',
  })
  let commands = []
  try {
    commands = readFileSync(log, 'utf8').trim().split('\n')
  } catch {}
  const installed = existsSync(`${log}.manifest`)
    ? JSON.parse(readFileSync(`${log}.manifest`, 'utf8'))
    : undefined
  const committed = readFileSync(join(pkg, 'package.json'), 'utf8')
  return {
    ...result,
    commands,
    manifest: installed,
    restored: committed === JSON.stringify({ name: 'pkg', dependencies }),
    installedLast:
      existsSync(join(pkg, 'node_modules')) &&
      ['package.json', 'package-lock.json'].every(
        file =>
          statSync(join(pkg, file)).mtimeMs <=
          statSync(join(pkg, 'node_modules')).mtimeMs,
      ),
    repos: join(dir, 'repos'),
  }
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
  assert.match(run.stdout, /ECONNRESET/)
  assert.deepEqual(run.commands, [
    'npm view @start9labs/start-sdk@5.0.0 version',
  ])
})

test('a preview branch installs sibling git dependencies from the same branch', t => {
  const run = fixture(t, {
    branch: 'preview/topic',
    lookup: 'exit 1',
    masterVersion: '5.0.0',
    siblings: [
      { name: 'direct-startos', branches: ['preview/topic'] },
      {
        name: 'transitive-startos',
        path: 'node_modules/direct-startos/node_modules/transitive-startos',
        branches: ['preview/topic'],
      },
      { name: 'stale-startos', branches: ['preview/other'] },
    ],
  })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.commands, ['npm install --no-audit --no-fund'])
  assert.deepEqual(run.manifest.dependencies, {
    'direct-startos': `git+file://${run.repos}/direct-startos#preview/topic`,
    'stale-startos': `git+file://${run.repos}/stale-startos#next`,
  })
  assert.ok(run.restored)
  assert.ok(run.installedLast)
  assert.deepEqual(run.manifest.overrides, {
    'direct-startos': '$direct-startos',
    'transitive-startos': `git+file://${run.repos}/transitive-startos#preview/topic`,
  })
})

test('a preview branch no sibling carries installs with plain npm ci', t => {
  const run = fixture(t, {
    branch: 'preview/topic',
    lookup: 'exit 1',
    masterVersion: '5.0.0',
    siblings: [{ name: 'sibling-startos' }],
  })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.commands, ['npm ci'])
  assert.equal(run.manifest.overrides, undefined)
})

test('a branch outside preview/ leaves sibling dependencies alone', t => {
  const run = fixture(t, {
    branch: 'feat/topic',
    lookup: 'exit 1',
    masterVersion: '5.0.0',
    siblings: [{ name: 'sibling-startos', branches: ['feat/topic'] }],
  })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.commands, ['npm ci'])
  assert.equal(run.manifest.overrides, undefined)
})

test('a retargeted preview build installs an unpublished SDK through the overlay', t => {
  const run = fixture(t, {
    branch: 'preview/topic',
    pin: '5.0.0',
    lookup: 'echo "npm error code E404" >&2; exit 1',
    masterVersion: '5.0.0',
    siblings: [{ name: 'sibling-startos', branches: ['preview/topic'] }],
  })
  assert.equal(run.status, 0, run.stderr)
  assert.match(
    run.commands[1],
    /^overlay \S+\/start-sdk\.tgz npm install --no-audit --no-fund$/,
  )
})

test('an unreachable sibling repository fails the install', t => {
  const run = fixture(t, {
    branch: 'preview/topic',
    lookup: 'exit 1',
    masterVersion: '5.0.0',
    siblings: [{ name: 'sibling-startos', missing: true }],
  })
  assert.notEqual(run.status, 0)
  assert.match(run.stdout, /git ls-remote \S+sibling-startos failed/)
  assert.deepEqual(run.commands, [])
})
