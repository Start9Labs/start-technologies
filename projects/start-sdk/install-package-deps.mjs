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

// An SSH or git:// URL becomes HTTPS, which CI can read without credentials.
// Undefined for a registry or file dependency.
function repositoryUrl(resolved) {
  if (!resolved || !/^(git\+|git:\/\/)/.test(resolved)) return
  const url = new URL(resolved.replace(/^git\+/, ''))
  url.hash = ''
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

function requestedPreviewTargets(pkg, lock) {
  const targetsByName = new Map()
  for (const manifest of Object.values({ ...lock.packages, '': pkg }))
    for (const field of dependencyFields)
      for (const [name, spec] of Object.entries(manifest[field] ?? {})) {
        if (!targetsByName.has(name)) targetsByName.set(name, new Set())
        targetsByName.get(name).add(requestedPreview(spec))
      }
  return targetsByName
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

// Points pkg at the preview commit of each dependency in the lock not yet in
// done, and returns the names it pointed.
function retargetPreview(pkg, lock, done) {
  const entriesByName = new Map()
  for (const [path, entry] of Object.entries(lock.packages ?? {})) {
    const name = /(?:^|\/)node_modules\/((?:@[^/]+\/)?[^/]+)$/.exec(path)?.[1]
    if (!name) continue
    if (!entriesByName.has(name)) entriesByName.set(name, [])
    entriesByName.get(name).push(entry)
  }

  const targetsByName = requestedPreviewTargets(pkg, lock)
  const commits = new Map()
  const retargeted = []
  for (const [name, entries] of entriesByName) {
    if (done.has(name)) continue
    const requests = targetsByName.get(name)
    if (!requests) continue
    const targets = [...requests].filter(target => target !== null)
    if (!targets.length) continue
    // An npm override applies to every request for a dependency name.
    if (targets.length !== 1)
      throw new Failure(
        `Cannot retarget ${name}: it is requested from several next branches`,
      )
    const [target] = targets
    const ref = `refs/heads/${target}`
    const sources = new Set(entries.map(entry => repositoryUrl(entry.resolved)))
    const lookup = source => `${source} ${ref}`
    const repository = [...sources].find(source => {
      if (!source) return false
      if (!commits.has(lookup(source)))
        commits.set(lookup(source), branchCommit(source, ref))
      return commits.get(lookup(source))
    })
    if (!repository) continue
    if (sources.size !== 1)
      throw new Failure(
        `Cannot retarget ${name}: its locked copies have different sources`,
      )
    if (requests.has(null))
      throw new Failure(
        `Cannot retarget ${name}: it is also requested outside next or next/<base>`,
      )

    const commit = commits.get(lookup(repository))
    retargetDependency(pkg, name, `git+${repository}#${commit}`)
    // npm can reuse a locked Git resolution despite a different requested ref.
    for (const entry of entries) delete entry.resolved
    done.add(name)
    retargeted.push(`${name} ${target} ${commit}`)
  }
  if (retargeted.length)
    console.log(`Installing from preview branches:\n${retargeted.join('\n')}`)
  return retargeted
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

function writeJson(file, value) {
  writeFileSync(file, `${JSON.stringify(value, null, 2)}\n`)
}

// Runs install with package.json and package-lock.json restored afterwards.
async function installDependencies(install) {
  const originals = [manifestPath, lockPath]
    .filter(file => existsSync(file))
    .map(file => ({ file, bytes: readFileSync(file), stat: statSync(file) }))
  try {
    await install().catch(error => {
      setInstalledTime(0)
      throw error
    })
  } finally {
    for (const { file, bytes, stat } of originals) {
      writeFileSync(file, bytes)
      utimesSync(file, stat.atime, stat.mtime)
    }
  }
  // Only a completed install satisfies s9pk.mk's node_modules target.
  setInstalledTime(new Date())
}

async function main() {
  const lock = JSON.parse(readFileSync(lockPath, 'utf8'))
  const sdkEntry = lock.packages?.[`node_modules/${sdkName}`]
  const pin = sdkEntry && !sdkEntry.integrity ? sdkEntry.version : undefined
  const pkg = JSON.parse(readFileSync(manifestPath, 'utf8'))
  const done = new Set()
  const retargeting = preview && retargetPreview(pkg, lock, done).length > 0
  let scratch
  try {
    let npm = ['npm']
    if (pin && !isPublished(pin)) {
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
    await installDependencies(async () => {
      if (!retargeting) return runNpm('ci')
      // A preview sibling can bring in a sibling the committed lock lacks.
      let current = lock
      for (let pass = 1; ; pass++) {
        writeJson(manifestPath, pkg)
        writeJson(lockPath, current)
        await runNpm('install', '--no-audit', '--no-fund')
        current = JSON.parse(readFileSync(lockPath, 'utf8'))
        if (!retargetPreview(pkg, current, done).length) return
        if (pass === maxRetargetPasses)
          throw new Failure(
            `Preview retargeting found new siblings after ${pass} installs`,
          )
      }
    })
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
