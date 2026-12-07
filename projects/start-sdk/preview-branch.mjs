import { spawnSync } from 'node:child_process'

export const previewBranch = 'preview'
export const previewMarker = '.startos-preview'

export function currentBranch(cwd) {
  const { status, stdout } = spawnSync(
    'git',
    ['symbolic-ref', '--quiet', 'HEAD'],
    { cwd, encoding: 'utf8' },
  )
  return status === 0 ? stdout.trim().replace(/^refs\/heads\//, '') : ''
}

export function isPreviewBranch(branch) {
  return branch === previewBranch || branch.startsWith(`${previewBranch}/`)
}
