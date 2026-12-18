#!/usr/bin/env node
// Usage: package-repositories.mjs --owner <org>
// Prints the names, without the owner and comma-separated, of the owner's
// unarchived *-startos repositories that GH_TOKEN's App installation reaches.
import { execFileSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { parseArgs } from 'node:util'

export function isPackageRepository(owner, name) {
  return name.startsWith(`${owner}/`) && name.endsWith('-startos')
}

// Full names of the installation's package repositories.
export function githubPackageRepositories(owner) {
  return execFileSync(
    'gh',
    [
      'api',
      '--paginate',
      'installation/repositories',
      '--jq',
      '.repositories[] | select(.archived | not) | .full_name',
    ],
    { encoding: 'utf8' },
  )
    .split('\n')
    .filter(name => isPackageRepository(owner, name))
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const { owner } = parseArgs({ options: { owner: { type: 'string' } } }).values
  if (!owner) throw new Error('--owner is required')
  console.log(
    githubPackageRepositories(owner)
      .map(name => name.slice(owner.length + 1))
      .join(','),
  )
}
