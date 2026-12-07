#!/usr/bin/env node
import { spawnSync } from 'node:child_process'
import {
  cpSync,
  lstatSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { setTimeout } from 'node:timers/promises'
import { parseArgs } from 'node:util'
import {
  isPreviewBranch,
  previewBranch,
} from '../../projects/start-sdk/package-branches.mjs'
import {
  lockPath,
  requireSdkPin,
  sdkDirectory,
  sdkName,
  unhashedSdkPin,
} from '../../projects/start-sdk/sdk-pin.mjs'

const { values } = parseArgs({
  options: {
    forge: { type: 'string' },
    server: { type: 'string' },
    owner: { type: 'string' },
    interval: { type: 'string', default: '60' },
  },
})
const pageSize = 50

function command(file, args, options = {}) {
  const result = spawnSync(file, args, { encoding: 'utf8', ...options })
  if (result.error) throw result.error
  if (result.status !== 0) {
    const output = result.stderr.trim() || result.stdout.trim()
    throw new Error(`${file} ${args[0]} failed: ${output}`)
  }
  return result.stdout.trim()
}

function lines(output) {
  return output ? output.split('\n') : []
}

function isPackageRepository(owner, name) {
  return name.startsWith(`${owner}/`) && name.endsWith('-startos')
}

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
    ['credential.https://github.com.helper', '!gh auth git-credential'],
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
          `repos/${repository}/git/matching-refs/heads/${previewBranch}`,
          '--jq',
          '.[].ref',
        ]),
      )
        .map(ref => ref.replace(/^refs\/heads\//, ''))
        .filter(isPreviewBranch)
    },
    async commit({ repository, branch, head, message, updated }) {
      const input = {
        branch: { repositoryNameWithOwner: repository, branchName: branch },
        expectedHeadOid: head,
        message: { headline: message },
        fileChanges: {
          additions: [{ path: lockPath, contents: updated.toString('base64') }],
        },
      }
      const query = `mutation ($input: CreateCommitOnBranchInput!) {
        createCommitOnBranch(input: $input) { commit { oid } }
      }`
      return command(
        'gh',
        [
          'api',
          'graphql',
          '--input',
          '-',
          '--jq',
          '.data.createCommitOnBranch.commit.oid',
        ],
        { input: JSON.stringify({ query, variables: { input } }) },
      )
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
  const gitEnv = withGitConfig(process.env, [
    [`http.${base}/.extraheader`, `Authorization: Basic ${credentials}`],
  ])
  return {
    gitEnv,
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
    async commit({ dir, branch, head, message, updated }) {
      writeFileSync(join(dir, lockPath), updated)
      command('git', ['-C', dir, 'add', '--', lockPath])
      const env = {
        ...gitEnv,
        GIT_AUTHOR_NAME: user.login,
        GIT_AUTHOR_EMAIL: user.email,
        GIT_COMMITTER_NAME: user.login,
        GIT_COMMITTER_EMAIL: user.email,
      }
      command('git', ['-C', dir, 'commit', '--quiet', '--message', message], {
        env,
      })
      const ref = `refs/heads/${branch}`
      command(
        'git',
        [
          '-C',
          dir,
          'push',
          '--quiet',
          `--force-with-lease=${ref}:${head}`,
          'origin',
          `HEAD:${ref}`,
        ],
        { env },
      )
      return command('git', ['-C', dir, 'rev-parse', 'HEAD'])
    },
  }
}

function readLock(dir) {
  const file = join(dir, lockPath)
  const stat = lstatSync(file, { throwIfNoEntry: false })
  if (!stat) return
  if (!stat.isFile()) throw new Error(`${lockPath} must be a regular file`)
  return readFileSync(file)
}

function resolveLock(dir) {
  // Package resolution cannot access bot credentials or the publishing checkout.
  command('docker', [
    'run',
    '--rm',
    '--user',
    `${process.getuid()}:${process.getgid()}`,
    '--cap-drop=ALL',
    '--security-opt=no-new-privileges',
    '--env',
    'HOME=/tmp',
    '--mount',
    `type=bind,source=${dir},target=/package`,
    '--mount',
    `type=bind,source=${sdkDirectory},target=/sdk,readonly`,
    '--workdir',
    '/package',
    `node:${process.versions.node}-bookworm`,
    'node',
    '/sdk/relock-sdk.mjs',
    '--prebuilt-sdk',
    '/sdk',
  ])
}

function relockBranch(forge, repository, branch, scratch) {
  const dir = join(scratch, 'checkout')
  const isolated = join(scratch, 'package')
  rmSync(dir, { recursive: true, force: true })
  rmSync(isolated, { recursive: true, force: true })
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
    { env: { ...forge.gitEnv, GIT_LFS_SKIP_SMUDGE: '1' } },
  )
  const original = readLock(dir)
  if (!original) return
  const pin = unhashedSdkPin(JSON.parse(original))
  if (!pin) return

  const head = command('git', ['-C', dir, 'rev-parse', 'HEAD'])
  cpSync(dir, isolated, {
    recursive: true,
    verbatimSymlinks: true,
    filter: path => path !== join(dir, '.git'),
  })
  resolveLock(isolated)
  const updated = readLock(isolated)
  if (!updated) throw new Error(`Missing ${lockPath} after relock`)
  if (updated.equals(original)) return
  requireSdkPin(JSON.parse(updated), pin)
  const message = `chore: relock ${sdkName} ${pin}`
  return { dir, repository, branch, head, message, updated }
}

function reportFailure(target, error) {
  const message = `${target}: ${error.message}`
    .replaceAll('%', '%25')
    .replaceAll('\r', '%0D')
    .replaceAll('\n', '%0A')
  console.log(`::error::${message}`)
  process.exitCode = 1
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
  let nextCommitAt = 0
  try {
    for (const repository of await forge.repositories()) {
      let branches
      try {
        branches = await forge.previewBranches(repository)
      } catch (error) {
        reportFailure(repository, error)
        continue
      }
      for (const branch of branches) {
        const target = `${repository} ${branch}`
        try {
          const change = relockBranch(forge, repository, branch, scratch)
          if (!change) {
            console.log(`${target}: current`)
            continue
          }
          const delay = nextCommitAt - Date.now()
          if (delay > 0) await setTimeout(delay)
          const commit = await forge.commit(change)
          nextCommitAt = Date.now() + interval
          console.log(`${target}: relocked ${commit}`)
        } catch (error) {
          reportFailure(target, error)
        }
      }
    }
  } finally {
    rmSync(scratch, { recursive: true, force: true })
  }
}

await main()
