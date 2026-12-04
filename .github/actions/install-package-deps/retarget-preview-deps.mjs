#!/usr/bin/env node
// Usage: node retarget-preview-deps.mjs <branch>
// Points each locked git dependency whose repository has <branch> at it in
// package.json, and prints the names it points, one per line.
import { spawnSync } from 'node:child_process'
import { readFileSync, writeFileSync } from 'node:fs'

const branch = process.argv[2]
if (!branch) {
  console.error('usage: retarget-preview-deps.mjs <branch>')
  process.exit(2)
}

const lock = JSON.parse(readFileSync('package-lock.json', 'utf8'))
const pkg = JSON.parse(readFileSync('package.json', 'utf8'))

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
  throw new Error(`git ls-remote ${repository} failed: ${stderr.trim()}`)
}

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

if (retargeted.length) {
  writeFileSync('package.json', `${JSON.stringify(pkg, null, 2)}\n`)
  console.log(retargeted.join('\n'))
}
