import { deepEqual } from '../util'

const bare = (entries: Record<string, unknown>) =>
  Object.assign(Object.create(null) as object, entries)

describe('deepEqual', () => {
  test('compares prototype-less objects by their contents', () => {
    expect(
      deepEqual(
        bare({ a: 1, b: bare({ c: 'x' }) }),
        bare({ a: 1, b: bare({ c: 'x' }) }),
      ),
    ).toBe(true)
    expect(deepEqual(bare({ a: 1 }), bare({ a: 2 }))).toBe(false)
  })
  test('treats a prototype-less object like a plain one', () => {
    expect(deepEqual(bare({ a: [1, 2] }), { a: [1, 2] })).toBe(true)
  })
  test('still compares other non-plain objects by reference', () => {
    const date = new Date(0)
    expect(deepEqual(date, new Date(0))).toBe(false)
    expect(deepEqual(date, date)).toBe(true)
  })
})
