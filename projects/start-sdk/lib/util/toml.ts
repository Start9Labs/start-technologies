import { parse as parseToml, type TomlTable } from 'smol-toml'

export * from 'smol-toml'

/** Parses TOML integers outside the safe number range as `bigint`. */
export function parse(toml: string): TomlTable {
  return parseToml(toml, { integersAsBigInt: 'asNeeded' })
}
