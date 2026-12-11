import type { BoardPorts } from 'src/app/services/api/api.service'

/** Switch ports a board names after their printed labels. */
const PRINTED_NAME = /^(lan|wan)\d*$/i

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
  if (!ports.includes(name) || ports.some(p => PRINTED_NAME.test(p))) {
    return null
  }
  return ports.length > 1 ? `${role}${ports.indexOf(name) + 1}` : role
}
