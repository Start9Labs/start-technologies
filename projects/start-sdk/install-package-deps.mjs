#!/usr/bin/env node
// Usage: node install-package-deps.mjs [--branch <name>] [--sdk-source <git url>]
// Installs the dependencies of the service package in the working directory.
// A lockfile SDK pin without an integrity hash that npm does not serve is built
// from this checkout, or from --sdk-source's master, and installed through
// unpublished-sdk.mjs. On a preview/ branch, each locked git dependency whose
// repository has the same branch installs from it. package.json and
// package-lock.json are left as committed, older than node_modules.
import { execFileSync, spawnSync } from 'node:child_process'
import {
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

class Failure extends Error {}

function currentBranch() {
  const { status, stdout } = spawnSync(
    'git',
    ['symbolic-ref', '--quiet', '--short', 'HEAD'],
    { encoding: 'utf8' },
  )
  return status === 0 ? stdout.trim() : ''
}

function run(command, args, options = {}) {
  const { status, error } = spawnSync(command, args, {
    stdio: 'inherit',
    ...options,
  })
  if (error) throw new Failure(`${command}: ${error.message}`)
  if (status !== 0) throw new Failure(`${command} ${args.join(' ')} failed`)
}

// An SSH or git:// URL becomes HTTPS, which CI can read without credentials.
function repositoryUrl(resolved) {
  const url = new URL(resolved.replace(/^git\+/, ''))
  url.hash = ''
  if (url.protocol === 'ssh:' || url.protocol === 'git:')
    return `https://${url.host}${url.pathname}`
  return url.href
}

function hasBranch(repository) {
  const { status, stderr } = spawnSync(
    'git',
    ['ls-remote', '--exit-code', '--heads', repository, `refs/heads/${branch}`],
    { encoding: 'utf8', stdio: ['ignore', 'ignore', 'pipe'] },
  )
  if (status === 0) return true
  if (status === 2) return false
  throw new Failure(`git ls-remote ${repository} failed: ${stderr.trim()}`)
}

// Returns the names it points at the branch.
function retargetGitDependencies(lock) {
  const pkg = JSON.parse(readFileSync('package.json', 'utf8'))
  const repositories = new Map()
  for (const [path, entry] of Object.entries(lock.packages ?? {})) {
    if (!path || !entry.resolved?.startsWith('git+')) continue
    const marker = 'node_modules/'
    const name = path.slice(path.lastIndexOf(marker) + marker.length)
    repositories.set(name, repositoryUrl(entry.resolved))
  }

  const retargeted = []
  for (const [name, repository] of repositories) {
    if (!hasBranch(repository)) continue
    const spec = `git+${repository}#${branch}`
    pkg.overrides ??= {}
    const direct = ['dependencies', 'devDependencies'].find(
      field => pkg[field]?.[name],
    )
    if (direct) {
      pkg[direct][name] = spec
      // npm rejects an override that differs from a direct dependency's spec.
      pkg.overrides[name] = `$${name}`
    } else {
      pkg.overrides[name] = spec
    }
    retargeted.push(name)
  }
  if (retargeted.length)
    writeFileSync('package.json', `${JSON.stringify(pkg, null, 2)}\n`)
  return retargeted
}

function isPublished(version) {
  const { status, stdout, stderr } = spawnSync(
    'npm',
    ['view', `${sdkName}@${version}`, 'version'],
    { encoding: 'utf8' },
  )
  if (status === 0) return true
  const output = `${stdout}${stderr}`
  if (output.includes('E404')) return false
  throw new Failure(output.trim())
}

// Returns the directory holding start-sdk.tgz and unpublished-sdk.mjs.
function buildSdk(version, scratch) {
  let sdk = dirname(fileURLToPath(import.meta.url))
  let builder = 'this start-technologies checkout'
  if (sdkSource) {
    const source = join(scratch, 'start-technologies')
    run('git', [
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
    run('git', [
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
  run('make', ['-C', sdk, 'start-sdk.tgz'])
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

const committed = ['package.json', 'package-lock.json']
  .filter(file => existsSync(file))
  .map(file => ({ file, bytes: readFileSync(file), stat: statSync(file) }))
const scratch = mkdtempSync(join(tmpdir(), 'install-package-deps-'))
try {
  const lock = JSON.parse(readFileSync('package-lock.json', 'utf8'))
  let install = ['ci']
  if (branch.startsWith('preview/')) {
    const retargeted = retargetGitDependencies(lock)
    if (retargeted.length) {
      console.log(`Installing from ${branch}: ${retargeted.join(' ')}`)
      install = ['install', '--no-audit', '--no-fund']
    }
  }

  const sdkEntry = lock.packages?.[`node_modules/${sdkName}`]
  const pin = sdkEntry && !sdkEntry.integrity ? sdkEntry.version : undefined
  if (pin && !isPublished(pin)) {
    const sdk = buildSdk(pin, scratch)
    run('node', [
      join(sdk, 'unpublished-sdk.mjs'),
      join(sdk, 'start-sdk.tgz'),
      'npm',
      ...install,
    ])
  } else {
    run('npm', install)
  }
} catch (error) {
  if (!(error instanceof Failure)) throw error
  const prefix = process.env.GITHUB_ACTIONS ? '::error::' : ''
  console.log(`${prefix}${error.message}`)
  process.exitCode = 1
} finally {
  rmSync(scratch, { recursive: true, force: true })
  for (const { file, bytes, stat } of committed) {
    writeFileSync(file, bytes)
    utimesSync(file, stat.atime, stat.mtime)
  }
  // s9pk.mk reinstalls with npm ci when node_modules is older than either file.
  if (existsSync('node_modules'))
    utimesSync('node_modules', new Date(), new Date())
}
