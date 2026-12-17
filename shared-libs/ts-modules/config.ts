import type { WorkspaceConfig } from './shared/src/types/workspace-config'

export const workspaceConfig = require('../../config.json') as WorkspaceConfig
export const enrollOnLoad = false
