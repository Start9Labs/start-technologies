import type { BoardPorts } from 'src/app/services/api/api.service'

const PRINTED_NAME = /^(lan|wan)\d*$/i
const NUMBERED_ETH = /^eth\d+$/

/** Jack labels stay fixed when the configured WAN moves. */
export function portLabel(name: string, board: BoardPorts): string {
  if (PRINTED_NAME.test(name)) return name.toUpperCase()
  return (
    roleLabel(name, 'WAN', board.wan) ??
    roleLabel(name, 'LAN', board.lan) ??
    name
  )
}

export function portRank(name: string, { wan, lan }: BoardPorts): number {
  if (wan.includes(name)) return 0
  return lan.includes(name) ? 1 : 2
}

function roleLabel(
  name: string,
  role: string,
  ports: readonly string[],
): string | null {
  const index = ports.indexOf(name)
  if (index < 0 || !ports.every(p => NUMBERED_ETH.test(p))) {
    return null
  }
  return ports.length > 1 ? `${role}${index + 1}` : role
}
