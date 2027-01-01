import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'fs'
import { tmpdir } from 'os'
import { join } from 'path'
import { FileHelper } from '../util/fileHelper'
// `TOML` and `toml` in the SDK entry point both re-export this module.
import * as TOML from '../util/toml'
import * as z from '@start9labs/start-core/z'
import { deepEqual } from '@start9labs/start-core/util'

const effects = {} as any
const dir = mkdtempSync(join(tmpdir(), 'file-helper-toml-'))

afterAll(() => rmSync(dir, { recursive: true, force: true }))

test('the TOML export preserves large integers', () => {
  const source = 'big = 9007199254740993\nsmall = 6\n'
  const parsed = TOML.parse(source)

  expect(parsed).toEqual({ big: 9007199254740993n, small: 6 })
  expect(TOML.stringify(parsed)).toBe(source)
})

test('a table a shape leaves undeclared reads equal to itself', () => {
  const source = '[declared]\nport = 1\n[undeclared]\nmodel = "x"\n'
  const shape = z.looseObject({ declared: z.looseObject({ port: z.number() }) })
  expect(
    deepEqual(shape.parse(TOML.parse(source)), shape.parse(TOML.parse(source))),
  ).toBe(true)
})

const seeded = (name: string, contents: string) => {
  const path = join(dir, name)
  writeFileSync(path, contents)
  return path
}

describe('FileHelper.toml', () => {
  test.each([
    ['control characters', 'a\u0001b\u0002c\u001f'],
    ['DEL', 'a\u007fb'],
    ['quotes and backslashes', 'say "hi" \\ \' there'],
    ['quotes with control characters', 'S9"q\\b\u0001x\u0002'],
    ['newlines and tabs', 'line\none\ttab\r\n'],
  ])('round-trips a string with %s', async (_, value) => {
    const path = seeded(`string-${_.replace(/\W/g, '-')}.toml`, '')
    const file = FileHelper.toml(path, z.looseObject({ s: z.string() }))

    await file.write(effects, { s: value })

    expect(await file.read(c => c.s).once()).toBe(value)
  })

  test('keeps an integer beyond the safe range exact', async () => {
    const path = seeded('big.toml', 'big = 18446744073709551615\nsmall = 6\n')
    const file = FileHelper.toml(
      path,
      z.looseObject({ big: z.bigint(), small: z.number() }),
    )

    expect(await file.read().once()).toEqual({
      big: 18446744073709551615n,
      small: 6,
    })

    await file.merge(effects, { small: 7 })

    expect(readFileSync(path, 'utf-8')).toBe(
      'big = 18446744073709551615\nsmall = 7\n',
    )
  })

  test('passes an unmodeled large integer through a merge', async () => {
    const path = seeded('unmodeled.toml', 'kept = 9007199254740993\nA = "x"\n')
    const file = FileHelper.toml(path, z.looseObject({ A: z.string() }))

    await file.merge(effects, { A: 'y' })

    expect(readFileSync(path, 'utf-8')).toBe(
      'A = "y"\nkept = 9007199254740993\n',
    )
  })

  test('writes integers as integers and fractions as floats', async () => {
    const path = seeded('numbers.toml', '')
    const file = FileHelper.toml(
      path,
      z.looseObject({ i: z.number(), f: z.number() }),
    )

    await file.write(effects, { i: 6, f: 1.5 })

    expect(readFileSync(path, 'utf-8')).toBe('i = 6\nf = 1.5\n')
  })
})
