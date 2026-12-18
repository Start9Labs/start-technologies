import type { WorkspaceConfig } from './shared/src/types/workspace-config'

export const workspaceConfig =
  require('./config-sample.json') as WorkspaceConfig
export const enrollOnLoad = workspaceConfig.useMocks
