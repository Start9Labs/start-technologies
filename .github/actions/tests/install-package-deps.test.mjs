import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  utimesSync,
  writeFileSync,
} from 'node:fs'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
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
const installer = join(
  actionPath,
  '../../../projects/start-sdk/install-package-deps.mjs',
)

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
      '-c',
      'tag.gpgSign=false',
      ...args,
    ],
    { cwd, encoding: 'utf8' },
  ).trim()
}

function commitSource(repo, source) {
  writeFileSync(join(repo, 'source.txt'), source)
  git(repo, 'add', '.')
  git(repo, 'commit', '-qm', source)
}

function createSibling(repo, name, dependencies, base = 'next') {
  mkdirSync(repo, { recursive: true })
  git(repo, 'init', '-q', '-b', base)
  writeFileSync(
    join(repo, 'package.json'),
    JSON.stringify({ name, dependencies }),
  )
  commitSource(repo, 'next')
  return `git+${pathToFileURL(repo)}`
}

function install(cwd, branch, env) {
  return spawnSync('bash', ['-e', '-o', 'pipefail', '-c', step.run], {
    cwd,
    env: {
      ...process.env,
      ...env,
      BRANCH: branch,
      GITHUB_ACTION_PATH: actionPath,
    },
    encoding: 'utf8',
  })
}

function fixture(
  t,
  {
    pin,
    integrity,
    lookup,
    masterVersion,
    branch = 'master',
    siblings = [],
    installedBefore = false,
    finishInstall = 'exit 0',
  },
) {
  const dir = mkdtempSync(join(tmpdir(), 'install-package-deps-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const bin = join(dir, 'bin')
  const pkg = join(dir, 'pkg')
  const source = join(dir, 'start-technologies')
  const log = join(dir, 'commands')
  const output = join(dir, 'outputs')
  for (const directory of [bin, pkg, join(source, 'projects/start-sdk')])
    mkdirSync(directory, { recursive: true })
  if (installedBefore) {
    mkdirSync(join(pkg, 'node_modules'))
    utimesSync(join(pkg, 'node_modules'), 1, 1)
  }

  writeFileSync(
    join(bin, 'npm'),
    `#!/bin/bash\nprintf 'npm %s\\n' "$*" >> "$CMD_LOG"\n` +
      `[ "$1" = view ] || { cp package.json "$CMD_LOG.manifest"; [ "$2" != --package-lock-only ] || exit 0; mkdir -p node_modules; touch node_modules/artifact; ${finishInstall}; }\n` +
      `${lookup}\n`,
    { mode: 0o755 },
  )
  const packages = {}
  const dependencies = {}
  if (pin) {
    const sdkPath = 'node_modules/@start9labs/start-sdk'
    dependencies['@start9labs/start-sdk'] = pin
    packages[sdkPath] = { version: pin, integrity }
    packages[`${sdkPath}/node_modules/@start9labs/start-core`] = {
      version: '0.0.0',
      inBundle: true,
    }
  }
  for (const sibling of siblings) {
    const repo = join(dir, 'repos', sibling.repo ?? sibling.name)
    const ref = sibling.ref ?? 'next'
    const siblingDependencies = sibling.dependencies?.(dependencies)
    const url = createSibling(repo, sibling.name, siblingDependencies, ref)
    for (const head of sibling.branches ?? []) git(repo, 'branch', head)
    packages[sibling.path ?? `node_modules/${sibling.name}`] = {
      resolved: `${url}#${git(repo, 'rev-parse', 'HEAD')}`,
      dependencies: siblingDependencies,
    }
    if (sibling.missing) rmSync(repo, { recursive: true })
    if (!sibling.path) dependencies[sibling.name] = `${url}#${ref}`
  }
  const original = {
    'package.json': JSON.stringify({ name: 'pkg', dependencies }),
    'package-lock.json': JSON.stringify({
      packages: Object.fromEntries(
        Object.keys(packages)
          .sort()
          .map(path => [path, packages[path]]),
      ),
    }),
  }
  for (const [file, data] of Object.entries(original))
    writeFileSync(join(pkg, file), data)
  writeFileSync(
    join(source, 'projects/start-sdk/Makefile'),
    `start-sdk.tgz:\n\tmkdir -p package\n` +
      `\tprintf '{"version":"${masterVersion}"}' > package/package.json\n` +
      `\ttar -czf $@ package\n`,
  )
  writeFileSync(
    join(source, 'projects/start-sdk/unpublished-sdk.mjs'),
    `import { appendFileSync, copyFileSync, mkdirSync } from 'node:fs'\n` +
      `appendFileSync(process.env.CMD_LOG, 'overlay ' + process.argv.slice(2).join(' ') + '\\n')\n` +
      `copyFileSync('package.json', process.env.CMD_LOG + '.manifest')\n` +
      `if (process.argv.includes('--package-lock-only')) copyFileSync('package-lock.json', process.env.CMD_LOG + '.resolving')\n` +
      `if (!process.argv.includes('--package-lock-only')) mkdirSync('node_modules', { recursive: true })\n`,
  )
  git(source, 'init', '-q', '-b', 'master')
  git(source, 'add', '.')
  git(source, 'commit', '-qm', 'sdk')

  const result = install(pkg, branch, {
    PATH: `${bin}:${process.env.PATH}`,
    SDK_SOURCE: `file://${source}`,
    CMD_LOG: log,
    GITHUB_OUTPUT: output,
  })
  let commands = []
  try {
    commands = readFileSync(log, 'utf8').trim().split('\n')
  } catch {}
  const manifest = existsSync(`${log}.manifest`)
    ? JSON.parse(readFileSync(`${log}.manifest`, 'utf8'))
    : undefined
  const resolvingLock = existsSync(`${log}.resolving`)
    ? JSON.parse(readFileSync(`${log}.resolving`, 'utf8'))
    : undefined
  return {
    ...result,
    commands,
    manifest,
    resolvingLock,
    outputs: existsSync(output) ? readFileSync(output, 'utf8') : '',
    restored: Object.entries(original).every(
      ([file, data]) => readFileSync(join(pkg, file), 'utf8') === data,
    ),
    installedLast:
      existsSync(join(pkg, 'node_modules')) &&
      ['package.json', 'package-lock.json'].every(
        file =>
          statSync(join(pkg, file)).mtimeMs <=
          statSync(join(pkg, 'node_modules')).mtimeMs,
      ),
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

test('an unhashed SDK pin that npm serves is re-resolved against npm', t => {
  const run = fixture(t, {
    pin: '4.1.0',
    lookup: 'echo 4.1.0',
    masterVersion: '5.0.0',
  })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.commands, [
    'npm view @start9labs/start-sdk@4.1.0 version',
    'npm install --package-lock-only --ignore-scripts --no-audit --no-fund',
    'npm ci --no-audit --no-fund',
  ])
  assert.ok(run.restored)
  assert.ok(run.installedLast)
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
  assert.equal(run.commands.length, 3)
  assert.equal(run.commands[0], 'npm view @start9labs/start-sdk@5.0.0 version')
  assert.match(
    run.commands[1],
    /^overlay \S+\/start-technologies\/projects\/start-sdk\/start-sdk\.tgz npm install --package-lock-only --ignore-scripts --no-audit --no-fund$/,
  )
  assert.match(
    run.commands[2],
    /^overlay \S+\/start-sdk\.tgz npm ci --no-audit --no-fund$/,
  )
  assert.deepEqual(run.resolvingLock.packages, {})
  assert.ok(run.restored)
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
    installedBefore: true,
  })
  assert.notEqual(run.status, 0)
  assert.ok(!run.installedLast)
  assert.match(run.stdout, /ECONNRESET/)
  assert.deepEqual(run.commands, [
    'npm view @start9labs/start-sdk@5.0.0 version',
  ])
})

test('npm installs the preview commits and keeps siblings without the branch locked', t => {
  const dir = mkdtempSync(join(tmpdir(), 'preview-package-deps-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const direct = join(dir, 'direct-startos')
  const transitive = join(dir, 'transitive-startos')
  const unchanged = join(dir, 'unchanged-startos')
  const transitiveUrl = createSibling(transitive, 'transitive-startos')
  const unchangedUrl = createSibling(unchanged, 'unchanged-startos')
  const directUrl = createSibling(direct, 'direct-startos', {
    'transitive-startos': `${transitiveUrl}#next`,
    'unchanged-startos': `${unchangedUrl}#next`,
  })
  const pkg = join(dir, 'pkg')
  mkdirSync(pkg)
  writeFileSync(
    join(pkg, 'package.json'),
    JSON.stringify({
      name: 'pkg',
      dependencies: { 'direct-startos': `${directUrl}#next` },
    }),
  )
  const env = {
    ...process.env,
    GITHUB_OUTPUT: '',
    npm_config_cache: join(dir, 'npm-cache'),
    npm_config_ignore_scripts: 'true',
  }
  execFileSync(
    'npm',
    ['install', '--package-lock-only', '--no-audit', '--no-fund'],
    { cwd: pkg, env },
  )
  for (const repo of [direct, transitive]) {
    git(repo, 'tag', 'preview')
    git(repo, 'switch', '-qc', 'preview')
    commitSource(repo, 'preview')
    git(repo, 'switch', '-q', 'next')
  }
  commitSource(unchanged, 'later next')

  git(pkg, 'init', '-q', '-b', 'preview')
  git(pkg, 'add', 'package.json', 'package-lock.json')
  git(pkg, 'commit', '-qm', 'package')
  git(pkg, 'tag', 'preview')
  const run = spawnSync(process.execPath, [installer], {
    cwd: pkg,
    env,
    encoding: 'utf8',
  })
  assert.equal(run.status, 0, run.stderr)
  assert.equal(git(pkg, 'status', '--porcelain', '--untracked-files=no'), '')
  const consumer = createRequire(join(pkg, 'package.json'))
  const sibling = createRequire(consumer.resolve('direct-startos/package.json'))
  assert.equal(
    readFileSync(consumer.resolve('direct-startos/source.txt'), 'utf8'),
    'preview',
  )
  assert.equal(
    readFileSync(sibling.resolve('transitive-startos/source.txt'), 'utf8'),
    'preview',
  )
  assert.equal(
    readFileSync(sibling.resolve('unchanged-startos/source.txt'), 'utf8'),
    'next',
  )
})

test('a retargeted transitive sibling replaces its locked copy rather than nesting', t => {
  const dir = mkdtempSync(join(tmpdir(), 'preview-package-deps-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const leaf = join(dir, 'leaf-startos')
  const retargeted = join(dir, 'retargeted-startos')
  const consumer = join(dir, 'consumer-startos')
  const leafUrl = createSibling(leaf, 'leaf-startos')
  const retargetedUrl = createSibling(retargeted, 'retargeted-startos', {
    'leaf-startos': `${leafUrl}#next`,
  })
  const consumerUrl = createSibling(consumer, 'consumer-startos', {
    'retargeted-startos': `${retargetedUrl}#next`,
  })
  const pkg = join(dir, 'pkg')
  mkdirSync(pkg)
  writeFileSync(
    join(pkg, 'package.json'),
    JSON.stringify({
      name: 'pkg',
      dependencies: { 'consumer-startos': `${consumerUrl}#next` },
    }),
  )
  const env = {
    ...process.env,
    GITHUB_OUTPUT: '',
    npm_config_cache: join(dir, 'npm-cache'),
    npm_config_ignore_scripts: 'true',
  }
  execFileSync(
    'npm',
    ['install', '--package-lock-only', '--no-audit', '--no-fund'],
    { cwd: pkg, env },
  )
  git(retargeted, 'switch', '-qc', 'preview')
  commitSource(retargeted, 'preview')
  git(retargeted, 'switch', '-q', 'next')

  git(pkg, 'init', '-q', '-b', 'preview')
  git(pkg, 'add', 'package.json', 'package-lock.json')
  git(pkg, 'commit', '-qm', 'package')
  const run = spawnSync(process.execPath, [installer], {
    cwd: pkg,
    env,
    encoding: 'utf8',
  })
  assert.equal(run.status, 0, run.stderr)
  assert.equal(git(pkg, 'status', '--porcelain', '--untracked-files=no'), '')
  assert.equal(
    readFileSync(
      join(pkg, 'node_modules/retargeted-startos/source.txt'),
      'utf8',
    ),
    'preview',
  )
  assert.ok(
    !existsSync(
      join(
        pkg,
        'node_modules/consumer-startos/node_modules/retargeted-startos',
      ),
    ),
  )
})

test('a retargeted parent cannot hide a nested copy from another source', t => {
  const run = fixture(t, {
    branch: 'preview',
    lookup: 'exit 1',
    masterVersion: '5.0.0',
    siblings: [
      { name: 'sibling-startos', branches: ['preview'] },
      {
        name: 'sibling-startos',
        repo: 'fork-startos',
        path: 'node_modules/parent-startos/node_modules/sibling-startos',
      },
      {
        name: 'parent-startos',
        branches: ['preview'],
        dependencies: ({ 'sibling-startos': source }) => ({
          'sibling-startos': new URL('fork-startos#next', source).href,
        }),
      },
    ],
  })
  assert.notEqual(run.status, 0)
  assert.match(
    run.stdout,
    /sibling-startos: its locked copies have different sources/,
  )
  assert.deepEqual(run.commands, [])
})

test('a preview branch no sibling carries installs with plain npm ci', t => {
  const run = fixture(t, {
    branch: 'preview',
    lookup: 'exit 1',
    masterVersion: '5.0.0',
    siblings: [{ name: 'sibling-startos' }],
  })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.commands, ['npm ci'])
  assert.equal(run.manifest.overrides, undefined)
})

test('a differently capitalized branch uses release dependencies and start-cli', t => {
  const run = fixture(t, {
    branch: 'Preview',
    lookup: 'exit 1',
    masterVersion: '5.0.0',
    siblings: [{ name: 'sibling-startos', branches: ['preview'] }],
  })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.commands, ['npm ci'])
  assert.equal(run.manifest.overrides, undefined)
  assert.equal(run.outputs, 'start-cli-channel=release\n')
})

test('a retargeted preview build installs an unpublished SDK through the overlay', t => {
  const run = fixture(t, {
    branch: 'preview',
    pin: '5.0.0',
    lookup: 'echo "npm error code E404" >&2; exit 1',
    masterVersion: '5.0.0',
    siblings: [{ name: 'sibling-startos', branches: ['preview'] }],
  })
  assert.equal(run.status, 0, run.stderr)
  assert.match(
    run.commands[1],
    /^overlay \S+\/start-sdk\.tgz npm install --package-lock-only --ignore-scripts --no-audit --no-fund$/,
  )
  assert.match(
    run.commands[2],
    /^overlay \S+\/start-sdk\.tgz npm ci --no-audit --no-fund$/,
  )
  assert.match(run.manifest.dependencies['sibling-startos'], /#[0-9a-f]{40}$/)
  assert.deepEqual(run.resolvingLock.packages, {})
  assert.ok(run.restored)
  assert.ok(run.installedLast)
  assert.equal(run.outputs, 'start-cli-channel=alpha\n')
})

for (const [name, finishInstall] of [
  ['failed', 'exit 1'],
  ['interrupted', 'kill -TERM "$PPID"; exit 1'],
]) {
  test(`a ${name} install restores its files without marking its modules current`, t => {
    const run = fixture(t, {
      branch: 'preview',
      lookup: 'exit 1',
      masterVersion: '5.0.0',
      siblings: [{ name: 'sibling-startos', branches: ['preview'] }],
      finishInstall,
    })
    assert.notEqual(run.status, 0)
    assert.match(run.manifest.dependencies['sibling-startos'], /#[0-9a-f]{40}$/)
    assert.ok(run.restored)
    assert.ok(!run.installedLast)
    assert.equal(run.outputs, '')
  })
}

test('an unreachable sibling repository fails the install', t => {
  const run = fixture(t, {
    branch: 'preview',
    lookup: 'exit 1',
    masterVersion: '5.0.0',
    siblings: [{ name: 'sibling-startos', missing: true }],
  })
  assert.notEqual(run.status, 0)
  assert.match(run.stdout, /git ls-remote \S+sibling-startos failed/)
  assert.deepEqual(run.commands, [])
})

test('a release-line preview branch takes siblings from next/<base> to preview/<base>', t => {
  const run = fixture(t, {
    branch: 'preview/28.x',
    lookup: 'exit 1',
    masterVersion: '5.0.0',
    siblings: [
      { name: 'line-startos', ref: 'next/28.x', branches: ['preview/28.x'] },
      { name: 'single-startos', branches: ['preview'] },
    ],
  })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.commands, [
    'npm install --package-lock-only --ignore-scripts --no-audit --no-fund',
    'npm ci --no-audit --no-fund',
  ])
  assert.match(run.stdout, /line-startos preview\/28\.x [0-9a-f]{40}/)
  assert.match(run.stdout, /single-startos preview [0-9a-f]{40}/)
  assert.equal(run.outputs, 'start-cli-channel=alpha\n')
})

test('a sibling requested at a ref other than next stays locked', t => {
  const run = fixture(t, {
    branch: 'preview',
    lookup: 'exit 1',
    masterVersion: '5.0.0',
    siblings: [{ name: 'pinned-startos', ref: 'v1', branches: ['preview'] }],
  })
  assert.equal(run.status, 0, run.stderr)
  assert.deepEqual(run.commands, ['npm ci'])
  assert.equal(run.manifest.overrides, undefined)
})

for (const [name, ref, branches, failure] of [
  [
    'a sibling requested from two next branches fails the install',
    'next/28.x',
    ['preview'],
    /Cannot retarget sibling-startos: it is requested from several next branches/,
  ],
  [
    'a preview override cannot replace a pinned request from the same repo',
    'stable',
    ['stable', 'preview'],
    /Cannot retarget sibling-startos: it is also requested outside next/,
  ],
  [
    'mixed requests stay locked when no preview branch exists',
    'stable',
    ['stable'],
    null,
  ],
]) {
  test(name, t => {
    const run = fixture(t, {
      branch: 'preview',
      lookup: 'exit 1',
      masterVersion: '5.0.0',
      siblings: [
        { name: 'sibling-startos', branches },
        {
          name: 'consumer-startos',
          dependencies: deps => ({
            'sibling-startos': deps['sibling-startos'].replace(
              /#next$/,
              `#${ref}`,
            ),
          }),
        },
      ],
    })
    if (failure) {
      assert.notEqual(run.status, 0)
      assert.match(run.stdout, failure)
      assert.deepEqual(run.commands, [])
    } else {
      assert.equal(run.status, 0, run.stderr)
      assert.deepEqual(run.commands, ['npm ci'])
      assert.equal(run.manifest.overrides, undefined)
    }
    assert.ok(run.restored)
  })
}

function previewAddition(t, { rootRef, introducedRepo, introducedRef }) {
  const dir = mkdtempSync(join(tmpdir(), 'preview-package-deps-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const direct = join(dir, 'direct-startos')
  const added = join(dir, 'added-startos')
  const addedUrl = createSibling(added, 'added-startos')
  const directUrl = createSibling(direct, 'direct-startos')
  const introducedUrl = introducedRepo
    ? createSibling(join(dir, introducedRepo), 'added-startos')
    : addedUrl
  git(added, 'tag', 'stable')
  const pkg = join(dir, 'pkg')
  mkdirSync(pkg)
  const dependencies = { 'direct-startos': `${directUrl}#next` }
  if (rootRef) dependencies['added-startos'] = `${addedUrl}#${rootRef}`
  writeFileSync(
    join(pkg, 'package.json'),
    JSON.stringify({
      name: 'pkg',
      dependencies,
      scripts: { postinstall: 'node check-install.cjs' },
    }),
  )
  writeFileSync(
    join(pkg, 'check-install.cjs'),
    `const assert = require('node:assert/strict')\n` +
      `const { readFileSync } = require('node:fs')\n` +
      `const { createRequire } = require('node:module')\n` +
      `const requireSibling = createRequire(require.resolve('direct-startos/package.json'))\n` +
      `assert.equal(readFileSync(requireSibling.resolve('added-startos/source.txt'), 'utf8'), 'preview')\n` +
      `console.log('Checked preview in postinstall')\n`,
  )
  const env = {
    ...process.env,
    GITHUB_OUTPUT: '',
    npm_config_cache: join(dir, 'npm-cache'),
    npm_config_ignore_scripts: 'false',
  }
  execFileSync(
    'npm',
    [
      'install',
      '--package-lock-only',
      '--ignore-scripts',
      '--no-audit',
      '--no-fund',
    ],
    { cwd: pkg, env },
  )
  git(direct, 'switch', '-qc', 'preview')
  writeFileSync(
    join(direct, 'package.json'),
    JSON.stringify({
      name: 'direct-startos',
      dependencies: { 'added-startos': `${introducedUrl}#${introducedRef}` },
    }),
  )
  commitSource(direct, 'preview')
  git(added, 'switch', '-qc', 'preview')
  commitSource(added, 'preview')

  git(pkg, 'init', '-q', '-b', 'preview')
  git(pkg, 'add', 'package.json', 'package-lock.json', 'check-install.cjs')
  git(pkg, 'commit', '-qm', 'package')
  const run = spawnSync(process.execPath, [installer], {
    cwd: pkg,
    env,
    encoding: 'utf8',
  })
  assert.equal(git(pkg, 'status', '--porcelain', '--untracked-files=no'), '')
  return run
}

test('postinstall sees the preview of a sibling added by another preview', t => {
  const run = previewAddition(t, { introducedRef: 'next' })
  assert.equal(run.status, 0, `${run.stdout}\n${run.stderr}`)
  assert.match(run.stdout, /Checked preview in postinstall/)
})

for (const [kind, request, failure] of [
  [
    'pinned',
    { introducedRef: 'stable' },
    /Cannot retarget added-startos: it is also requested outside next/,
  ],
  [
    'different repository',
    { introducedRef: 'next', introducedRepo: 'fork' },
    /Cannot retarget added-startos: its requests disagree with the selected repository/,
  ],
]) {
  test(`an active preview override rejects a new ${kind} request`, t => {
    const run = previewAddition(t, { rootRef: 'next', ...request })
    assert.notEqual(run.status, 0)
    assert.match(run.stdout, failure)
    assert.doesNotMatch(run.stdout, /Checked preview in postinstall/)
  })
}
