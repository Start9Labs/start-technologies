#!/usr/bin/env node
// Usage: node install-package-deps.mjs [--branch <name>] [--sdk-source <git url>]
// Installs the dependencies of the service package in the working directory,
// leaving package.json and package-lock.json as committed. Builds an unpublished
// SDK pin from this checkout, or from --sdk-source's master. On a `preview` or
// `preview/<base>` branch, installs each git dependency requested at `next` or
// `next/<base>` at the tip of its `preview` or `preview/<base>` branch.
import { execFileSync, spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import {
  appendFileSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  utimesSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { parseArgs } from 'node:util'

const { values } = parseArgs({
  options: {
    branch: { type: 'string' },
    'sdk-source': { type: 'string' },
  },
})
const sdkSource = values['sdk-source']
const branch = values.branch ?? currentBranch()
const sdkName = '@start9labs/start-sdk'
const sdkLockPath = `node_modules/${sdkName}`
const previewBranch = 'preview'
const preview =
  branch === previewBranch || branch.startsWith(`${previewBranch}/`)
const dependencyFields = [
  'dependencies',
  'devDependencies',
  'optionalDependencies',
  'peerDependencies',
]
const manifestPath = 'package.json'
const lockPath = 'package-lock.json'
const signals = ['SIGINT', 'SIGTERM', 'SIGHUP']
const maxRetargetPasses = 10
let runningChild
let interrupted

class Failure extends Error {}

function currentBranch() {
  const { status, stdout } = spawnSync(
    'git',
    ['symbolic-ref', '--quiet', 'HEAD'],
    { encoding: 'utf8' },
  )
  return status === 0 ? stdout.trim().replace(/^refs\/heads\//, '') : ''
}

function interrupt(signal) {
  interrupted ??= signal
  runningChild?.kill(signal)
}

async function run(command, args) {
  if (interrupted) throw new Failure(`Interrupted by ${interrupted}`)

  const child = spawn(command, args, { stdio: 'inherit' })
  runningChild = child
  try {
    const [status, signal] = await once(child, 'close').catch(error => {
      throw new Failure(`${command}: ${error.message}`)
    })
    if (interrupted || status !== 0)
      throw new Failure(
        `${command} failed (${interrupted ?? signal ?? status})`,
      )
  } finally {
    runningChild = undefined
  }
}

// SSH and git:// sources need an HTTPS endpoint.
function repositoryUrl(spec) {
  if (!spec) return
  let source
  if (spec.startsWith('github:'))
    source = `https://github.com/${spec.slice('github:'.length)}`
  else if (/^(git\+|git:\/\/)/.test(spec)) source = spec.replace(/^git\+/, '')
  else return

  const url = new URL(source)
  url.hash = ''
  if (url.hostname === 'github.com')
    url.pathname = url.pathname.toLowerCase().replace(/(?:\.git)?\/?$/, '.git')
  if (url.protocol === 'ssh:' || url.protocol === 'git:')
    return `https://${url.host}${url.pathname}`
  return url.href
}

// Undefined when the repository has no such branch.
function branchCommit(repository, ref) {
  const { error, status, stdout, stderr } = spawnSync(
    'git',
    ['ls-remote', '--exit-code', '--heads', '--', repository, ref],
    { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] },
  )
  if (error) throw new Failure(`git: ${error.message}`)
  if (status === 2) return
  if (status !== 0)
    throw new Failure(`git ls-remote ${repository} failed: ${stderr.trim()}`)
  const match = stdout.split('\n').find(line => line.endsWith(`\t${ref}`))
  return match?.split('\t', 1)[0]
}

function requestedPreview(spec) {
  const next = /^(?:github:|git\+|git:)[^#]+#next(\/.+)?$/.exec(spec)
  return next ? `${previewBranch}${next[1] ?? ''}` : null
}

function previewRequestsByName(pkg, lock) {
  const requestsByName = new Map()
  for (const manifest of Object.values({ ...lock.packages, '': pkg }))
    for (const field of dependencyFields)
      for (const [name, spec] of Object.entries(manifest[field] ?? {})) {
        if (!requestsByName.has(name)) requestsByName.set(name, new Map())
        requestsByName.get(name).set(spec, requestedPreview(spec))
      }
  return requestsByName
}

function retargetDependency(pkg, name, spec) {
  const direct = dependencyFields.filter(field =>
    Object.hasOwn(pkg[field] ?? {}, name),
  )
  for (const field of direct) pkg[field][name] = spec

  // npm requires direct dependencies and their overrides to agree.
  const override = direct.length ? `$${name}` : spec
  pkg.overrides ??= {}
  const existing = pkg.overrides[name]
  pkg.overrides[name] =
    typeof existing === 'object' ? { ...existing, '.': override } : override
}

function findPreview(sources, target, commits) {
  const ref = `refs/heads/${target}`
  for (const repository of sources) {
    if (!repository) continue
    const key = `${repository} ${ref}`
    if (!commits.has(key)) commits.set(key, branchCommit(repository, ref))
    const commit = commits.get(key)
    if (commit) return { target, repository, commit }
  }
}

function retargetPreview(original, pkg, lock, selected, commits) {
  const entriesByName = new Map()
  for (const [path, entry] of Object.entries(lock.packages ?? {})) {
    const name = /(?:^|\/)node_modules\/((?:@[^/]+\/)?[^/]+)$/.exec(path)?.[1]
    if (!name) continue
    if (!entriesByName.has(name)) entriesByName.set(name, [])
    entriesByName.get(name).push(entry)
  }

  const requestsByName = previewRequestsByName(original, lock)
  const retargeted = []
  for (const [name, entries] of entriesByName) {
    const requests = requestsByName.get(name)
    if (!requests) continue
    const targets = new Set(requests.values())
    const keepLocked = targets.delete(null)
    const active = selected.get(name)
    if (!targets.size && !active) continue
    // An npm override applies to every request for a dependency name.
    if (targets.size > 1)
      throw new Failure(
        `Cannot retarget ${name}: it is requested from several next branches`,
      )
    const [target] = targets
    const sources = new Set(entries.map(entry => repositoryUrl(entry.resolved)))
    const selection = active ?? findPreview(sources, target, commits)
    if (!selection) continue
    if (keepLocked)
      throw new Failure(
        `Cannot retarget ${name}: it is also requested outside next or next/<base>`,
      )
    const { repository, commit } = selection
    if (active) {
      if (target !== active.target)
        throw new Failure(
          `Cannot retarget ${name}: it is now requested on a different next branch`,
        )
      // An active override can hide a new request's source in the lockfile.
      if (
        [...requests.keys()].some(
          spec =>
            !active.requests.has(spec) && repositoryUrl(spec) !== repository,
        )
      )
        throw new Failure(
          `Cannot retarget ${name}: its requests disagree with the selected repository`,
        )
    }
    if (sources.size !== 1)
      throw new Failure(
        `Cannot retarget ${name}: its locked copies have different sources`,
      )
    if (active) continue

    retargetDependency(pkg, name, `git+${repository}#${commit}`)
    // npm can reuse a locked Git resolution despite a different requested ref.
    for (const entry of entries) delete entry.resolved
    selected.set(name, { ...selection, requests })
    retargeted.push(`${name} ${target} ${commit}`)
  }
  if (!retargeted.length) return false
  console.log(`Resolving from preview branches:\n${retargeted.join('\n')}`)
  return true
}

function isPublished(version) {
  const { error, status, stdout, stderr } = spawnSync(
    'npm',
    ['view', `${sdkName}@${version}`, 'version'],
    { encoding: 'utf8' },
  )
  if (error) throw new Failure(`npm: ${error.message}`)
  if (status === 0) return true
  const output = `${stdout}${stderr}`
  if (output.includes('E404')) return false
  throw new Failure(output.trim())
}

async function buildSdk(version, scratch) {
  let sdk = dirname(fileURLToPath(import.meta.url))
  let builder = 'this start-technologies checkout'
  if (sdkSource) {
    const source = join(scratch, 'start-technologies')
    await run('git', [
      'clone',
      '--quiet',
      '--branch',
      'master',
      '--depth',
      '1',
      '--filter=blob:none',
      '--sparse',
      sdkSource,
      source,
    ])
    await run('git', [
      '-C',
      source,
      'sparse-checkout',
      'set',
      'build',
      'projects/start-sdk',
      'shared-libs/ts-modules/start-core',
      'shared-libs/ts-modules/scripts',
    ])
    sdk = join(source, 'projects/start-sdk')
    builder = 'start-technologies master'
  }
  console.log(
    `${sdkName} ${version} is not published; building it from ${builder}.`,
  )
  await run('make', ['-C', sdk, 'start-sdk.tgz'])
  const built = JSON.parse(
    execFileSync(
      'tar',
      ['-xzOf', join(sdk, 'start-sdk.tgz'), 'package/package.json'],
      {
        encoding: 'utf8',
      },
    ),
  ).version
  if (built !== version)
    throw new Failure(
      `package-lock.json pins unpublished ${sdkName} ${version}, but ${builder} builds ${built}.`,
    )
  return sdk
}

function setInstalledTime(time) {
  if (existsSync('node_modules')) utimesSync('node_modules', time, time)
}

function readJson(file) {
  return JSON.parse(readFileSync(file, 'utf8'))
}

function writeJson(file, value) {
  writeFileSync(file, `${JSON.stringify(value, null, 2)}\n`)
}

async function withRestoredPackageFiles(install) {
  const originals = [manifestPath, lockPath].map(file => ({
    file,
    bytes: readFileSync(file),
    stat: statSync(file),
  }))
  try {
    await install()
  } finally {
    for (const { file, bytes, stat } of originals) {
      writeFileSync(file, bytes)
      utimesSync(file, stat.atime, stat.mtime)
    }
  }
}

function preparePreviewInstall(lock) {
  const original = readJson(manifestPath)
  const pkg = structuredClone(original)
  const selected = new Map()
  const commits = new Map()
  const retarget = current =>
    retargetPreview(original, pkg, current, selected, commits)
  if (retarget(lock)) return { pkg, retarget }
}

function forgetSdk(packages) {
  for (const path of Object.keys(packages))
    if (path === sdkLockPath || path.startsWith(`${sdkLockPath}/`))
      delete packages[path]
}

async function resolveLockfile(runNpm, lock) {
  writeJson(lockPath, lock)
  await runNpm(
    'install',
    '--package-lock-only',
    '--ignore-scripts',
    '--no-audit',
    '--no-fund',
  )
}

async function resolvePreviewLockfile(runNpm, lock, { pkg, retarget }) {
  for (let pass = 0; pass < maxRetargetPasses; pass++) {
    writeJson(manifestPath, pkg)
    await resolveLockfile(runNpm, lock)
    lock = readJson(lockPath)
    if (!retarget(lock)) return
  }
  throw new Failure(
    `Preview retargeting found new siblings after ${maxRetargetPasses} lockfile resolutions`,
  )
}

async function main() {
  const lock = readJson(lockPath)
  const sdkEntry = lock.packages?.[sdkLockPath]
  const pin = sdkEntry && !sdkEntry.integrity ? sdkEntry.version : undefined
  const previewPlan = preview ? preparePreviewInstall(lock) : undefined
  let scratch
  try {
    const unpublished = pin && !isPublished(pin)
    let npm = ['npm']
    if (unpublished) {
      // Unpublished SDK dependencies can change at the same version.
      forgetSdk(lock.packages)
      if (sdkSource)
        scratch = mkdtempSync(join(tmpdir(), 'install-package-deps-'))
      const sdk = await buildSdk(pin, scratch)
      npm = [
        process.execPath,
        join(sdk, 'unpublished-sdk.mjs'),
        join(sdk, 'start-sdk.tgz'),
        'npm',
      ]
    }
    const runNpm = (...args) => run(npm[0], [...npm.slice(1), ...args])
    const install =
      previewPlan || unpublished
        ? withRestoredPackageFiles(async () => {
            if (previewPlan)
              await resolvePreviewLockfile(runNpm, lock, previewPlan)
            else await resolveLockfile(runNpm, lock)
            await runNpm('ci', '--no-audit', '--no-fund')
          })
        : runNpm('ci')
    await install.catch(error => {
      setInstalledTime(0)
      throw error
    })
    // Only a completed install satisfies s9pk.mk's node_modules target.
    setInstalledTime(new Date())
    if (process.env.GITHUB_OUTPUT)
      appendFileSync(
        process.env.GITHUB_OUTPUT,
        `start-cli-channel=${preview ? 'alpha' : 'release'}\n`,
      )
  } finally {
    if (scratch) rmSync(scratch, { recursive: true, force: true })
  }
}

for (const signal of signals) process.on(signal, interrupt)
try {
  await main()
} catch (error) {
  if (!(error instanceof Failure)) throw error
  const prefix = process.env.GITHUB_ACTIONS ? '::error::' : ''
  console.log(`${prefix}${error.message}`)
  process.exitCode = 1
} finally {
  for (const signal of signals) process.off(signal, interrupt)
}
