import type { WorkspaceConfig } from './src/app/utils/workspace-config'

export const workspaceConfig =
  require('./config-sample.json') as WorkspaceConfig
export const enrollOnLoad = workspaceConfig.useMocks
