#!/usr/bin/env node
// Usage: relock-previews.mjs --forge github --owner <org> [--interval <seconds>]
//        relock-previews.mjs --forge forgejo --server <url> --owner <org> [--interval <seconds>]
// Runs projects/start-sdk/relock-sdk.mjs on the `preview` and `preview/<base>`
// branches of the owner's *-startos repositories and commits each changed
// package-lock.json. On GitHub, GH_TOKEN is an App installation token and the
// commit goes through scripts/commit-staged.mjs; on Forgejo, FORGEJO_TOKEN is a
// bot user's token and the commit is pushed. Both refuse a branch that moved
// since its clone. Successive commits are the interval apart.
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
    forge: { type: 'string' },
    server: { type: 'string' },
    owner: { type: 'string' },
    interval: { type: 'string', default: '60' },
  },
})
const root = fileURLToPath(new URL('../..', import.meta.url))
const relock = join(root, 'projects/start-sdk/relock-sdk.mjs')
const commitStaged = join(root, 'scripts/commit-staged.mjs')
const pageSize = 50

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

function isPackageRepository(owner, name) {
  return name.startsWith(`${owner}/`) && name.endsWith('-startos')
}

function isPreviewBranch(branch) {
  return branch === 'preview' || branch.startsWith('preview/')
}

// Adds git configuration to the environment of the git commands it runs.
function withGitConfig(env, entries) {
  const count = Number(env.GIT_CONFIG_COUNT ?? 0)
  const added = Object.fromEntries(
    entries.flatMap(([key, value], index) => [
      [`GIT_CONFIG_KEY_${count + index}`, key],
      [`GIT_CONFIG_VALUE_${count + index}`, value],
    ]),
  )
  return { ...env, ...added, GIT_CONFIG_COUNT: String(count + entries.length) }
}

function github(owner) {
  const gitEnv = withGitConfig(process.env, [
    ['credential.helper', ''],
    ['credential.helper', '!gh auth git-credential'],
  ])
  return {
    gitEnv,
    cloneUrl: repository => `https://github.com/${repository}.git`,
    async repositories() {
      return lines(
        command('gh', [
          'api',
          '--paginate',
          'installation/repositories',
          '--jq',
          '.repositories[] | select(.archived | not) | .full_name',
        ]),
      ).filter(name => isPackageRepository(owner, name))
    },
    async previewBranches(repository) {
      return lines(
        command('gh', [
          'api',
          `repos/${repository}/git/matching-refs/heads/preview`,
          '--jq',
          '.[].ref',
        ]),
      )
        .map(ref => ref.replace(/^refs\/heads\//, ''))
        .filter(isPreviewBranch)
    },
    async commit({ dir, repository, branch, head, message }) {
      return command(process.execPath, [commitStaged, message, branch, head], {
        cwd: dir,
        env: { ...process.env, GITHUB_REPOSITORY: repository },
      })
    },
  }
}

async function forgejo(owner, server) {
  if (!server) throw new Error('--server is required for Forgejo')
  const base = server.replace(/\/?$/, '')
  const token = process.env.FORGEJO_TOKEN
  if (!token) throw new Error('FORGEJO_TOKEN is required for Forgejo')
  async function get(path) {
    const response = await fetch(`${base}/api/v1${path}`, {
      headers: { Authorization: `token ${token}`, Accept: 'application/json' },
    })
    if (!response.ok)
      throw new Error(
        `GET ${path}: HTTP ${response.status} ${await response.text()}`,
      )
    return response.json()
  }
  async function pages(path) {
    const items = []
    for (let page = 1; ; page++) {
      const batch = await get(`${path}?limit=${pageSize}&page=${page}`)
      items.push(...batch)
      if (batch.length < pageSize) return items
    }
  }
  const user = await get('/user')
  const credentials = Buffer.from(`${user.login}:${token}`).toString('base64')
  return {
    gitEnv: withGitConfig(process.env, [
      [`http.${base}/.extraheader`, `Authorization: Basic ${credentials}`],
    ]),
    cloneUrl: repository => `${base}/${repository}.git`,
    async repositories() {
      return (await pages(`/orgs/${owner}/repos`))
        .filter(repo => !repo.archived)
        .map(repo => repo.full_name)
        .filter(name => isPackageRepository(owner, name))
    },
    async previewBranches(repository) {
      return (await pages(`/repos/${repository}/branches`))
        .map(branch => branch.name)
        .filter(isPreviewBranch)
    },
    async commit({ dir, branch, message, gitEnv }) {
      const env = {
        ...gitEnv,
        GIT_AUTHOR_NAME: user.login,
        GIT_AUTHOR_EMAIL: user.email,
        GIT_COMMITTER_NAME: user.login,
        GIT_COMMITTER_EMAIL: user.email,
      }
      command('git', ['-C', dir, 'commit', '--quiet', '--file', message], {
        env,
      })
      command(
        'git',
        ['-C', dir, 'push', '--quiet', 'origin', `HEAD:refs/heads/${branch}`],
        { env },
      )
      return command('git', ['-C', dir, 'rev-parse', 'HEAD'])
    },
  }
}

// The commit sha, or undefined when the lockfile needs no change.
async function relockBranch(forge, repository, branch, scratch) {
  const dir = join(scratch, 'package')
  const { gitEnv } = forge
  rmSync(dir, { recursive: true, force: true })
  command(
    'git',
    [
      'clone',
      '--quiet',
      '--depth',
      '1',
      '--branch',
      branch,
      forge.cloneUrl(repository),
      dir,
    ],
    { env: gitEnv },
  )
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
  return forge.commit({ dir, repository, branch, head, message, gitEnv })
}

async function main() {
  const { owner } = values
  if (!owner) throw new Error('--owner is required')
  const forges = {
    github: () => github(owner),
    forgejo: () => forgejo(owner, values.server),
  }
  if (!Object.hasOwn(forges, values.forge))
    throw new Error('--forge must be github or forgejo')
  const forge = await forges[values.forge]()
  const interval = Number(values.interval) * 1000
  const scratch = mkdtempSync(join(tmpdir(), 'relock-previews-'))
  const failed = []
  let committed = false
  try {
    for (const repository of await forge.repositories())
      for (const branch of await forge.previewBranches(repository)) {
        const target = `${repository} ${branch}`
        try {
          if (committed) await setTimeout(interval)
          const commit = await relockBranch(forge, repository, branch, scratch)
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
