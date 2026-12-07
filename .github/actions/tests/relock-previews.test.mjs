import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import {
  copyFileSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { test } from 'node:test'

const root = fileURLToPath(new URL('../../../', import.meta.url))
const sdkPath = 'node_modules/@start9labs/start-sdk'

// Answers the installation's repositories and preview refs from $GH_FIXTURE and
// the commit API with canned objects, logging each API call.
const fakeGh = `#!/usr/bin/env node
const { appendFileSync, readFileSync } = require('node:fs')
const fixture = JSON.parse(process.env.GH_FIXTURE)
const args = process.argv.slice(2)
const endpoint = args.find(arg => arg.startsWith('repos/') || arg.startsWith('installation/'))
const method = args.includes('--method') ? args[args.indexOf('--method') + 1] : 'GET'
const body = args.includes('--input') ? JSON.parse(readFileSync(0, 'utf8')) : undefined
appendFileSync(process.env.GH_LOG, JSON.stringify({ method, endpoint, body }) + '\\n')
if (endpoint === 'installation/repositories') console.log(fixture.repositories.join('\\n'))
else if (endpoint.endsWith('/git/matching-refs/heads/preview'))
  console.log((fixture.refs[endpoint.split('/').slice(1, 3).join('/')] ?? []).join('\\n'))
else if (endpoint.includes('/git/blobs')) console.log(JSON.stringify({ sha: 'blob' }))
else if (endpoint.includes('/git/trees')) console.log(JSON.stringify({ sha: 'tree' }))
else if (method === 'GET' && endpoint.includes('/git/commits/')) console.log(JSON.stringify({ tree: { sha: 'base' } }))
else if (endpoint.endsWith('/git/commits'))
  console.log(JSON.stringify({ sha: 'relocked', verification: { verified: true } }))
else console.log('{}')
`

// Fails for repositories named in $RELOCK_FAIL; adds a lock entry for those in
// $RELOCK_CHANGE.
const fakeRelock = `import { execFileSync } from 'node:child_process'
import { readFileSync, writeFileSync } from 'node:fs'
const origin = execFileSync('git', ['config', 'remote.origin.url'], { encoding: 'utf8' })
const repository = origin.trim().split('/').slice(-2).join('/').replace(/\\.git$/, '')
if (process.env.RELOCK_FAIL.split(' ').includes(repository)) process.exit(1)
if (process.env.RELOCK_CHANGE.split(' ').includes(repository)) {
  const lock = JSON.parse(readFileSync('package-lock.json', 'utf8'))
  lock.packages['node_modules/relocked'] = { version: '1.0.0' }
  writeFileSync('package-lock.json', JSON.stringify(lock))
}
`

function git(cwd, ...args) {
  return execFileSync(
    'git',
    [
      '-c',
      'user.name=t',
      '-c',
      'user.email=t@t',
      '-c',
      'commit.gpgSign=false',
      ...args,
    ],
    { cwd, encoding: 'utf8' },
  ).trim()
}

function createRepository(dir, name, branches, lock = true) {
  const repo = join(dir, 'repos', `${name}.git`)
  mkdirSync(repo, { recursive: true })
  git(repo, 'init', '-q', '-b', 'master')
  if (lock)
    writeFileSync(
      join(repo, 'package-lock.json'),
      JSON.stringify({ packages: { [sdkPath]: { version: '5.0.0' } } }),
    )
  writeFileSync(join(repo, 'package.json'), '{}')
  git(repo, 'add', '.')
  git(repo, 'commit', '-qm', 'init')
  for (const branch of branches) git(repo, 'branch', branch)
  return git(repo, 'rev-parse', 'HEAD')
}

function run(t, { repositories, refs, change = [], fail = [], noLock = [] }) {
  const dir = mkdtempSync(join(tmpdir(), 'relock-previews-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const bin = join(dir, 'bin')
  const tree = join(dir, 'start-technologies')
  for (const directory of [
    bin,
    join(tree, '.github/scripts'),
    join(tree, 'projects/start-sdk'),
    join(tree, 'scripts'),
  ])
    mkdirSync(directory, { recursive: true })
  writeFileSync(join(bin, 'gh'), fakeGh, { mode: 0o755 })
  copyFileSync(
    join(root, '.github/scripts/relock-previews.mjs'),
    join(tree, '.github/scripts/relock-previews.mjs'),
  )
  copyFileSync(
    join(root, 'scripts/commit-staged.mjs'),
    join(tree, 'scripts/commit-staged.mjs'),
  )
  writeFileSync(join(tree, 'projects/start-sdk/relock-sdk.mjs'), fakeRelock)

  const heads = {}
  for (const [name, branches] of Object.entries(refs))
    heads[name] = createRepository(
      dir,
      name,
      branches.map(ref => ref.replace(/^refs\/heads\//, '')),
      !noLock.includes(name),
    )
  const log = join(dir, 'gh-log')
  writeFileSync(log, '')
  const result = spawnSync(
    process.execPath,
    [
      join(tree, '.github/scripts/relock-previews.mjs'),
      '--owner',
      'Start9Labs',
      '--interval',
      '0',
    ],
    {
      env: {
        ...process.env,
        PATH: `${bin}:${process.env.PATH}`,
        GH_FIXTURE: JSON.stringify({ repositories, refs }),
        GH_LOG: log,
        RELOCK_CHANGE: change.join(' '),
        RELOCK_FAIL: fail.join(' '),
        GIT_CONFIG_COUNT: '1',
        GIT_CONFIG_KEY_0: `url.${pathToFileURL(join(dir, 'repos'))}/.insteadOf`,
        GIT_CONFIG_VALUE_0: 'https://github.com/',
      },
      encoding: 'utf8',
    },
  )
  const calls = readFileSync(log, 'utf8')
    .trim()
    .split('\n')
    .filter(Boolean)
    .map(line => JSON.parse(line))
  return { ...result, calls, heads }
}

test('changed preview locks are committed through the commit API', t => {
  const result = run(t, {
    repositories: [
      'Start9Labs/a-startos',
      'Start9Labs/b-startos',
      'Start9Labs/d-startos',
      'Start9Labs/tools',
      'Start9-Community/c-startos',
    ],
    refs: {
      'Start9Labs/a-startos': ['refs/heads/preview', 'refs/heads/previewer'],
      'Start9Labs/b-startos': ['refs/heads/preview'],
      'Start9Labs/d-startos': ['refs/heads/preview/28.x'],
    },
    change: ['Start9Labs/a-startos', 'Start9Labs/d-startos'],
  })
  assert.equal(result.status, 0, result.stdout + result.stderr)
  assert.deepEqual(
    result.calls
      .filter(call => call.endpoint.includes('matching-refs'))
      .map(call => call.endpoint),
    [
      'repos/Start9Labs/a-startos/git/matching-refs/heads/preview',
      'repos/Start9Labs/b-startos/git/matching-refs/heads/preview',
      'repos/Start9Labs/d-startos/git/matching-refs/heads/preview',
    ],
  )
  const commits = result.calls.filter(
    call => call.method === 'POST' && call.endpoint.endsWith('/git/commits'),
  )
  assert.deepEqual(
    commits.map(call => [call.endpoint, call.body.message, call.body.parents]),
    [
      [
        'repos/Start9Labs/a-startos/git/commits',
        'chore: relock @start9labs/start-sdk 5.0.0\n',
        [result.heads['Start9Labs/a-startos']],
      ],
      [
        'repos/Start9Labs/d-startos/git/commits',
        'chore: relock @start9labs/start-sdk 5.0.0\n',
        [result.heads['Start9Labs/d-startos']],
      ],
    ],
  )
  assert.deepEqual(
    result.calls
      .filter(call => call.method === 'PATCH')
      .map(call => [call.endpoint, call.body]),
    [
      [
        'repos/Start9Labs/a-startos/git/refs/heads/preview',
        { sha: 'relocked', force: false },
      ],
      [
        'repos/Start9Labs/d-startos/git/refs/heads/preview/28.x',
        { sha: 'relocked', force: false },
      ],
    ],
  )
  assert.match(result.stdout, /Start9Labs\/b-startos preview: current/)
})

test('a failed branch is reported and the rest still run', t => {
  const result = run(t, {
    repositories: ['Start9Labs/a-startos', 'Start9Labs/b-startos'],
    refs: {
      'Start9Labs/a-startos': ['refs/heads/preview'],
      'Start9Labs/b-startos': ['refs/heads/preview'],
    },
    change: ['Start9Labs/b-startos'],
    fail: ['Start9Labs/a-startos'],
  })
  assert.equal(result.status, 1)
  assert.match(result.stdout, /::error::Start9Labs\/a-startos preview/)
  assert.match(result.stdout, /Start9Labs\/b-startos preview: relocked/)
})

test('a preview branch without a lockfile is skipped', t => {
  const result = run(t, {
    repositories: ['Start9Labs/a-startos'],
    refs: { 'Start9Labs/a-startos': ['refs/heads/preview'] },
    change: ['Start9Labs/a-startos'],
    noLock: ['Start9Labs/a-startos'],
  })
  assert.equal(result.status, 0, result.stdout + result.stderr)
  assert.ok(!result.calls.some(call => call.method === 'PATCH'))
})
