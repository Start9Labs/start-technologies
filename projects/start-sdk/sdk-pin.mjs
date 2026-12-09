// The service package's @start9labs/start-sdk pin, its lockfile entries, and
// the build of an unpublished version.
import { execFileSync, spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

export const sdkDirectory = dirname(fileURLToPath(import.meta.url))
export const sdkName = '@start9labs/start-sdk'
export const sdkLockPath = `node_modules/${sdkName}`
export const manifestPath = 'package.json'
export const lockPath = 'package-lock.json'
const signals = ['SIGINT', 'SIGTERM', 'SIGHUP']
let runningChild
let interrupted

export class Failure extends Error {}

function interrupt(signal) {
  interrupted ??= signal
  runningChild?.kill(signal)
}

export async function run(command, args) {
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

// Reports a Failure as the exit status; children receive forwarded signals.
export async function runMain(main) {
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
}

export function readJson(file) {
  return JSON.parse(readFileSync(file, 'utf8'))
}

export function writeJson(file, value) {
  writeFileSync(file, `${JSON.stringify(value, null, 2)}\n`)
}

export function unhashedSdkPin(lock) {
  const entry = lock.packages?.[sdkLockPath]
  return entry?.integrity ? undefined : entry?.version
}

export function requireSdkPin(lock, version) {
  const entry = lock.packages?.[sdkLockPath]
  if (entry?.version !== version)
    throw new Failure(`${lockPath} did not resolve ${sdkName} ${version}`)
  return entry
}

export function isPublished(version) {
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

// Returns the directory containing the requested SDK tarball and overlay.
export async function buildSdk(version, { sdkSource, scratch }) {
  let sdk = sdkDirectory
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
      { encoding: 'utf8' },
    ),
  ).version
  if (built !== version)
    throw new Failure(
      `${lockPath} pins unpublished ${sdkName} ${version}, but ${builder} builds ${built}.`,
    )
  return sdk
}

export function overlayNpm(sdk) {
  return [
    process.execPath,
    join(sdk, 'unpublished-sdk.mjs'),
    join(sdk, 'start-sdk.tgz'),
    'npm',
  ]
}

export function forgetLockedSubtrees(packages, roots) {
  for (const path of Object.keys(packages))
    if (roots.some(root => path === root || path.startsWith(`${root}/`)))
      delete packages[path]
}

export function forgetSdk(packages) {
  forgetLockedSubtrees(packages, [sdkLockPath])
}
