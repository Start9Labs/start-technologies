import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { createServer } from 'node:http'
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

const fakeGh = `#!/usr/bin/env node
const { appendFileSync, readFileSync } = require('node:fs')
const fixture = JSON.parse(process.env.GH_FIXTURE)
const [, endpoint] = process.argv.slice(2).filter(arg => arg !== '--paginate')
const body = endpoint === 'graphql' ? JSON.parse(readFileSync(0, 'utf8')) : undefined
appendFileSync(process.env.GH_LOG, JSON.stringify({ endpoint, body }) + '\\n')
if (endpoint === 'installation/repositories') console.log(fixture.repositories.join('\\n'))
else if (endpoint.endsWith('/git/matching-refs/heads/preview')) {
  const repository = endpoint.split('/').slice(1, 3).join('/')
  if (fixture.refFailures.includes(repository)) {
    console.error('Git Repository is empty. (HTTP 409)')
    process.exit(1)
  }
  console.log((fixture.refs[repository] ?? []).join('\\n'))
} else if (endpoint === 'graphql') console.log('relocked')
else process.exit(1)
`

const fakeDocker = `#!/usr/bin/env node
const { execFileSync, spawnSync } = require('node:child_process')
const { appendFileSync, existsSync } = require('node:fs')
const { join } = require('node:path')
const args = process.argv.slice(2)
appendFileSync(process.env.DOCKER_LOG, JSON.stringify(args) + '\\n')
const mount = target => args.find(arg => arg.includes(',target=' + target)).split(',')[1].slice('source='.length)
const cwd = mount('/package')
if (existsSync(join(cwd, '.git'))) process.exit(1)
if (process.env.DELETE_GIT_REF)
  execFileSync('git', ['--git-dir', process.env.DELETE_GIT_REF, 'update-ref', '-d', 'refs/heads/preview'])
process.exitCode = spawnSync(process.execPath, [join(mount('/sdk'), 'relock-sdk.mjs')], {
  cwd,
  stdio: 'inherit',
  env: { RELOCK_CHANGE: process.env.RELOCK_CHANGE, RELOCK_FAIL: process.env.RELOCK_FAIL },
}).status
`

const fakeRelock = `import { readFileSync, writeFileSync } from 'node:fs'
const { repository } = JSON.parse(readFileSync('package.json', 'utf8'))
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
  const work = join(dir, 'work', name)
  const repo = join(dir, 'repos', `${name}.git`)
  mkdirSync(work, { recursive: true })
  git(work, 'init', '-q', '-b', 'master')
  if (lock)
    writeFileSync(
      join(work, 'package-lock.json'),
      JSON.stringify({ packages: { [sdkPath]: { version: '5.0.0' } } }),
    )
  writeFileSync(
    join(work, 'package.json'),
    JSON.stringify({ repository: name }),
  )
  git(work, 'add', '.')
  git(work, 'commit', '-qm', 'init')
  for (const branch of branches) git(work, 'branch', branch)
  git(dir, 'clone', '-q', '--bare', work, repo)
  return git(work, 'rev-parse', 'HEAD')
}

// Serves the Forgejo API from fixture, a page of each list at a time.
async function forgejoServer(t, fixture) {
  const requests = []
  const server = createServer((req, res) => {
    const url = new URL(req.url, 'http://localhost')
    requests.push({
      path: url.pathname,
      authorization: req.headers.authorization,
    })
    const page = Number(url.searchParams.get('page') ?? 1)
    const limit = Number(url.searchParams.get('limit') ?? 50)
    let body
    if (url.pathname === '/api/v1/user')
      body = { login: 'package-bot', email: 'bot@example.com' }
    else {
      const repos = /^\/api\/v1\/orgs\/([^/]+)\/repos$/.exec(url.pathname)
      const branches = /^\/api\/v1\/repos\/(.+)\/branches$/.exec(url.pathname)
      const list = repos
        ? fixture.repositories.map(repo =>
            typeof repo === 'string' ? { full_name: repo } : repo,
          )
        : branches
          ? (fixture.branches[branches[1]] ?? []).map(name => ({ name }))
          : undefined
      if (list) body = list.slice((page - 1) * limit, page * limit)
    }
    res.writeHead(body ? 200 : 404, { 'content-type': 'application/json' })
    res.end(JSON.stringify(body ?? {}))
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  t.after(() => server.close())
  return { url: `http://127.0.0.1:${server.address().port}`, requests }
}

async function run(
  t,
  {
    forge = 'github',
    repositories,
    refs,
    change = [],
    fail = [],
    refFailures = [],
    noLock = [],
    deletePreview,
  },
) {
  const dir = mkdtempSync(join(tmpdir(), 'relock-previews-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const bin = join(dir, 'bin')
  const tree = join(dir, 'start-technologies')
  for (const directory of [
    bin,
    join(tree, '.github/scripts'),
    join(tree, 'projects/start-sdk'),
  ])
    mkdirSync(directory, { recursive: true })
  writeFileSync(join(bin, 'gh'), fakeGh, { mode: 0o755 })
  writeFileSync(join(bin, 'docker'), fakeDocker, { mode: 0o755 })
  for (const file of [
    '.github/scripts/relock-previews.mjs',
    '.github/scripts/package-repositories.mjs',
    'projects/start-sdk/package-branches.mjs',
    'projects/start-sdk/sdk-pin.mjs',
  ])
    copyFileSync(join(root, file), join(tree, file))
  writeFileSync(join(tree, 'projects/start-sdk/relock-sdk.mjs'), fakeRelock)

  const heads = {}
  for (const [name, branches] of Object.entries(refs))
    heads[name] = createRepository(
      dir,
      name,
      branches.map(ref => ref.replace(/^refs\/heads\//, '')),
      !noLock.includes(name),
    )
  const ghLog = join(dir, 'gh-log')
  const dockerLog = join(dir, 'docker-log')
  const bareRepo = name => join(dir, 'repos', `${name}.git`)
  writeFileSync(ghLog, '')
  writeFileSync(dockerLog, '')
  const branches = Object.fromEntries(
    Object.entries(refs).map(([name, list]) => [
      name,
      list.map(ref => ref.replace(/^refs\/heads\//, '')),
    ]),
  )
  const forgejo =
    forge === 'forgejo'
      ? await forgejoServer(t, { repositories, branches })
      : undefined
  const server = forgejo?.url ?? 'https://github.com'
  const child = spawn(
    process.execPath,
    [
      join(tree, '.github/scripts/relock-previews.mjs'),
      '--forge',
      forge,
      ...(forgejo ? ['--server', forgejo.url] : []),
      '--owner',
      'Start9Labs',
      '--interval',
      '0',
    ],
    {
      env: {
        ...process.env,
        PATH: `${bin}:${process.env.PATH}`,
        GH_FIXTURE: JSON.stringify({ repositories, refs, refFailures }),
        GH_LOG: ghLog,
        DOCKER_LOG: dockerLog,
        DELETE_GIT_REF: deletePreview ? bareRepo(deletePreview) : '',
        FORGEJO_TOKEN: 'secret',
        RELOCK_CHANGE: change.join(' '),
        RELOCK_FAIL: fail.join(' '),
        GIT_CONFIG_COUNT: '1',
        GIT_CONFIG_KEY_0: `url.${pathToFileURL(join(dir, 'repos'))}/.insteadOf`,
        GIT_CONFIG_VALUE_0: `${server}/`,
      },
    },
  )
  let stdout = ''
  let stderr = ''
  child.stdout.on('data', chunk => (stdout += chunk))
  child.stderr.on('data', chunk => (stderr += chunk))
  const [status] = await once(child, 'close')
  const result = { status, stdout, stderr }
  const tip = (name, branch) => git(bareRepo(name), 'rev-parse', branch)
  const show = (name, rev, format) =>
    git(bareRepo(name), 'log', '-1', `--format=${format}`, rev)
  const branchesOf = name =>
    git(bareRepo(name), 'branch', '--format=%(refname:short)')
  const readLog = file =>
    readFileSync(file, 'utf8')
      .trim()
      .split('\n')
      .filter(Boolean)
      .map(line => JSON.parse(line))
  return {
    ...result,
    calls: readLog(ghLog),
    containers: readLog(dockerLog),
    heads,
    tip,
    show,
    branchesOf,
    forgejo,
  }
}

test('GitHub commits only lockfiles against the read heads', async t => {
  const result = await run(t, {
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
  const commits = result.calls
    .filter(call => call.endpoint === 'graphql')
    .map(call => call.body.variables.input)
  assert.deepEqual(
    commits.map(({ branch, expectedHeadOid }) => [
      branch.repositoryNameWithOwner,
      branch.branchName,
      expectedHeadOid,
    ]),
    [
      ['Start9Labs/a-startos', 'preview', result.heads['Start9Labs/a-startos']],
      [
        'Start9Labs/d-startos',
        'preview/28.x',
        result.heads['Start9Labs/d-startos'],
      ],
    ],
  )
  for (const { fileChanges, message } of commits) {
    assert.equal(message.headline, 'chore: relock @start9labs/start-sdk 5.0.0')
    assert.deepEqual(Object.keys(fileChanges), ['additions'])
    assert.deepEqual(
      fileChanges.additions.map(file => file.path),
      ['package-lock.json'],
    )
    const lock = JSON.parse(
      Buffer.from(fileChanges.additions[0].contents, 'base64'),
    )
    assert.equal(lock.packages['node_modules/relocked'].version, '1.0.0')
  }
  assert.match(result.stdout, /Start9Labs\/b-startos preview: current/)
  assert.equal(result.containers.length, 3)
  for (const args of result.containers) {
    assert.deepEqual(
      args.flatMap((arg, index) => (arg === '--env' ? [args[index + 1]] : [])),
      ['HOME=/tmp'],
    )
    const mounts = args.flatMap((arg, index) =>
      arg === '--mount' ? [args[index + 1].split(',').slice(2).join(',')] : [],
    )
    assert.deepEqual(mounts, ['target=/package', 'target=/sdk,readonly'])
  }
})

test('a failed branch is reported and the rest still run', async t => {
  const result = await run(t, {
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

test('failed preview discovery does not stop later repositories', async t => {
  const result = await run(t, {
    repositories: ['Start9Labs/empty-startos', 'Start9Labs/b-startos'],
    refs: { 'Start9Labs/b-startos': ['refs/heads/preview'] },
    refFailures: ['Start9Labs/empty-startos'],
    change: ['Start9Labs/b-startos'],
  })
  assert.equal(result.status, 1)
  assert.match(result.stdout, /::error::Start9Labs\/empty-startos/)
  assert.match(result.stdout, /Start9Labs\/b-startos preview: relocked/)
})

test('a preview branch without a lockfile is skipped', async t => {
  const result = await run(t, {
    repositories: ['Start9Labs/a-startos'],
    refs: { 'Start9Labs/a-startos': ['refs/heads/preview'] },
    change: ['Start9Labs/a-startos'],
    noLock: ['Start9Labs/a-startos'],
  })
  assert.equal(result.status, 0, result.stdout + result.stderr)
  assert.ok(!result.calls.some(call => call.endpoint === 'graphql'))
  assert.equal(result.containers.length, 0)
})

test('Forgejo preview locks are pushed as the bot user', async t => {
  const result = await run(t, {
    forge: 'forgejo',
    repositories: [
      'Start9Labs/a-startos',
      { full_name: 'Start9Labs/old-startos', archived: true },
      'Start9Labs/b-startos',
      'Start9Labs/tools',
    ],
    refs: {
      'Start9Labs/a-startos': ['refs/heads/preview', 'refs/heads/previewer'],
      'Start9Labs/b-startos': ['refs/heads/preview/28.x'],
      'Start9Labs/old-startos': ['refs/heads/preview'],
    },
    change: ['Start9Labs/a-startos'],
  })
  assert.equal(result.status, 0, result.stdout + result.stderr)
  assert.deepEqual(
    result.forgejo.requests.map(request => request.path),
    [
      '/api/v1/user',
      '/api/v1/orgs/Start9Labs/repos',
      '/api/v1/repos/Start9Labs/a-startos/branches',
      '/api/v1/repos/Start9Labs/b-startos/branches',
    ],
  )
  assert.ok(
    result.forgejo.requests.every(
      request => request.authorization === 'token secret',
    ),
  )
  const relocked = result.tip('Start9Labs/a-startos', 'preview')
  assert.match(
    result.stdout,
    new RegExp(`a-startos preview: relocked ${relocked}`),
  )
  assert.equal(
    result.show('Start9Labs/a-startos', relocked, '%P%n%an <%ae>%n%s'),
    `${result.heads['Start9Labs/a-startos']}\npackage-bot <bot@example.com>\nchore: relock @start9labs/start-sdk 5.0.0`,
  )
  assert.equal(
    result.tip('Start9Labs/a-startos', 'previewer'),
    result.heads['Start9Labs/a-startos'],
  )
  assert.equal(
    result.tip('Start9Labs/b-startos', 'preview/28.x'),
    result.heads['Start9Labs/b-startos'],
  )
  assert.match(result.stdout, /b-startos preview\/28\.x: current/)
})

test('Forgejo never recreates a branch deleted during resolution', async t => {
  const name = 'Start9Labs/a-startos'
  const result = await run(t, {
    forge: 'forgejo',
    repositories: [name],
    refs: { [name]: ['refs/heads/preview'] },
    change: [name],
    deletePreview: name,
  })
  assert.equal(result.status, 1)
  assert.match(result.stdout, /stale info/)
  assert.equal(result.branchesOf(name), 'master')
})

test('Forgejo lists every page of repositories and branches', async t => {
  const names = Array.from({ length: 51 }, (_, index) => `x${index}-startos`)
  const result = await run(t, {
    forge: 'forgejo',
    repositories: names.map(name => `Start9Labs/${name}`),
    refs: { 'Start9Labs/x50-startos': ['refs/heads/preview'] },
    change: ['Start9Labs/x50-startos'],
  })
  assert.equal(result.status, 0, result.stdout + result.stderr)
  assert.match(result.stdout, /x50-startos preview: relocked/)
})

test('package repositories are listed by name for a narrowed token', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'package-repositories-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  writeFileSync(join(dir, 'gh'), fakeGh, { mode: 0o755 })
  const log = join(dir, 'gh-log')
  const output = execFileSync(
    process.execPath,
    [
      join(root, '.github/scripts/package-repositories.mjs'),
      '--owner',
      'Start9Labs',
    ],
    {
      encoding: 'utf8',
      env: {
        ...process.env,
        PATH: `${dir}:${process.env.PATH}`,
        GH_LOG: log,
        GH_FIXTURE: JSON.stringify({
          repositories: [
            'Start9Labs/a-startos',
            'Start9Labs/start-technologies',
            'Start9-Community/c-startos',
            'Start9Labs/b-startos',
          ],
          refs: {},
          refFailures: [],
        }),
      },
    },
  )
  assert.equal(output, 'a-startos,b-startos\n')
})
