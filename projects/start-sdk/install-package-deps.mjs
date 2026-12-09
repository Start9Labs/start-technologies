#!/usr/bin/env node
// Usage: node install-package-deps.mjs [--branch <name>] [--sdk-source <git url>]
// Installs the dependencies of the service package in the working directory,
// leaving package.json and package-lock.json as committed. Builds an unpublished
// SDK pin from this checkout, or from --sdk-source's master. On a `preview` or
// `preview/<base>` branch, installs each git dependency requested at `next` or
// `next/<base>` at the tip of its `preview` or `preview/<base>` branch.
import { spawnSync } from 'node:child_process'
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
import { join } from 'node:path'
import { parseArgs } from 'node:util'
import { isPreviewBranch, previewBranch } from './package-branches.mjs'
import {
  buildSdk,
  Failure,
  forgetSdk,
  isPublished,
  lockPath,
  manifestPath,
  overlayNpm,
  readJson,
  run,
  runMain,
  unhashedSdkPin,
  writeJson,
} from './sdk-pin.mjs'

const { values } = parseArgs({
  options: {
    branch: { type: 'string' },
    'sdk-source': { type: 'string' },
  },
})
const sdkSource = values['sdk-source']
const branch = values.branch ?? currentBranch()
const preview = isPreviewBranch(branch)
const dependencyFields = [
  'dependencies',
  'devDependencies',
  'optionalDependencies',
  'peerDependencies',
]
const maxRetargetPasses = 10

function currentBranch() {
  const { status, stdout } = spawnSync(
    'git',
    ['symbolic-ref', '--quiet', 'HEAD'],
    { encoding: 'utf8' },
  )
  return status === 0 ? stdout.trim().replace(/^refs\/heads\//, '') : ''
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

function forgetLocked(lock, paths) {
  for (const locked of Object.keys(lock.packages))
    if (paths.some(path => locked === path || locked.startsWith(`${path}/`)))
      delete lock.packages[locked]
}

function retargetPreview(original, pkg, lock, selected, commits) {
  const pathsByName = new Map()
  for (const path of Object.keys(lock.packages ?? {})) {
    const name = /(?:^|\/)node_modules\/((?:@[^/]+\/)?[^/]+)$/.exec(path)?.[1]
    if (!name) continue
    if (!pathsByName.has(name)) pathsByName.set(name, [])
    pathsByName.get(name).push(path)
  }

  const requestsByName = previewRequestsByName(original, lock)
  const retargeted = []
  for (const [name, lockedPaths] of pathsByName) {
    const requests = requestsByName.get(name)
    const paths = lockedPaths.filter(path => Object.hasOwn(lock.packages, path))
    if (!requests || !paths.length) continue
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
    const sources = new Set(
      paths.map(path => repositoryUrl(lock.packages[path].resolved)),
    )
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
    // npm keeps an unversioned locked copy and nests its replacement.
    forgetLocked(lock, paths)
    selected.set(name, { ...selection, requests })
    retargeted.push(`${name} ${target} ${commit}`)
  }
  if (!retargeted.length) return false
  console.log(`Resolving from preview branches:\n${retargeted.join('\n')}`)
  return true
}

function setInstalledTime(time) {
  if (existsSync('node_modules')) utimesSync('node_modules', time, time)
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
  const pin = unhashedSdkPin(lock)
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
      npm = overlayNpm(await buildSdk(pin, { sdkSource, scratch }))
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

await runMain(main)
