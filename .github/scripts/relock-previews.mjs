#!/usr/bin/env node
// Usage: relock-previews.mjs --owner <org> [--interval <seconds>]
// Runs projects/start-sdk/relock-sdk.mjs on the `preview` and `preview/<base>`
// branches of every *-startos repository of the owner that GH_TOKEN reaches,
// and commits each changed package-lock.json through scripts/commit-staged.mjs.
// Successive commits are the interval apart.
import { spawnSync } from 'node:child_process'
import {
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { setTimeout } from 'node:timers/promises'
import { parseArgs } from 'node:util'

const { values } = parseArgs({
  options: {
    owner: { type: 'string' },
    interval: { type: 'string', default: '60' },
  },
})
const root = fileURLToPath(new URL('../..', import.meta.url))
const relock = join(root, 'projects/start-sdk/relock-sdk.mjs')
const commitStaged = join(root, 'scripts/commit-staged.mjs')

function command(file, args, options = {}) {
  const result = spawnSync(file, args, {
    encoding: 'utf8',
    maxBuffer: Infinity,
    ...options,
  })
  if (result.error) throw result.error
  if (result.status !== 0)
    throw new Error(`${file} ${args[0]} failed: ${result.stderr.trim()}`)
  return result.stdout.trim()
}

function lines(output) {
  return output ? output.split('\n') : []
}

function isPreviewRef(ref) {
  return ref === 'refs/heads/preview' || ref.startsWith('refs/heads/preview/')
}

function packageRepositories(owner) {
  return lines(
    command('gh', [
      'api',
      '--paginate',
      'installation/repositories',
      '--jq',
      '.repositories[] | select(.archived | not) | .full_name',
    ]),
  ).filter(name => name.startsWith(`${owner}/`) && name.endsWith('-startos'))
}

function previewBranches(repository) {
  return lines(
    command('gh', [
      'api',
      `repos/${repository}/git/matching-refs/heads/preview`,
      '--jq',
      '.[].ref',
    ]),
  )
    .filter(isPreviewRef)
    .map(ref => ref.slice('refs/heads/'.length))
}

// The commit sha, or undefined when the lockfile needs no change.
function relockBranch(repository, branch, scratch) {
  const dir = join(scratch, 'package')
  rmSync(dir, { recursive: true, force: true })
  command('git', [
    '-c',
    'credential.helper=',
    '-c',
    'credential.helper=!gh auth git-credential',
    'clone',
    '--quiet',
    '--depth',
    '1',
    '--branch',
    branch,
    `https://github.com/${repository}.git`,
    dir,
  ])
  if (!existsSync(join(dir, 'package-lock.json'))) return
  const head = command('git', ['-C', dir, 'rev-parse', 'HEAD'])
  const relocked = spawnSync(process.execPath, [relock], {
    cwd: dir,
    stdio: 'inherit',
  })
  if (relocked.status !== 0) throw new Error('relock-sdk.mjs failed')
  command('git', ['-C', dir, 'add', 'package-lock.json'])
  if (!command('git', ['-C', dir, 'diff', '--cached', '--name-only'])) return

  const message = join(scratch, 'message')
  const { version } = JSON.parse(
    readFileSync(join(dir, 'package-lock.json'), 'utf8'),
  ).packages['node_modules/@start9labs/start-sdk']
  writeFileSync(message, `chore: relock @start9labs/start-sdk ${version}\n`)
  return command(process.execPath, [commitStaged, message, branch, head], {
    cwd: dir,
    env: { ...process.env, GITHUB_REPOSITORY: repository },
  })
}

async function main() {
  const { owner } = values
  if (!owner) throw new Error('--owner is required')
  const interval = Number(values.interval) * 1000
  const scratch = mkdtempSync(join(tmpdir(), 'relock-previews-'))
  const failed = []
  let committed = false
  try {
    for (const repository of packageRepositories(owner))
      for (const branch of previewBranches(repository)) {
        const target = `${repository} ${branch}`
        try {
          if (committed) await setTimeout(interval)
          const commit = relockBranch(repository, branch, scratch)
          committed = Boolean(commit)
          console.log(`${target}: ${commit ? `relocked ${commit}` : 'current'}`)
        } catch (error) {
          committed = false
          failed.push(target)
          console.log(`::error::${target}: ${error.message}`)
        }
      }
  } finally {
    rmSync(scratch, { recursive: true, force: true })
  }
  if (failed.length) process.exitCode = 1
}

await main()
