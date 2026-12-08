export const previewBranch = 'preview'

export function isPreviewBranch(branch) {
  return branch === previewBranch || branch.startsWith(`${previewBranch}/`)
}
