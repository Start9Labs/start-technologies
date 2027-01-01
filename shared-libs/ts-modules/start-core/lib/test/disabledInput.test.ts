import { Action } from '../actions/setupActions'
import { InputSpec } from '../actions/input/builder/inputSpec'
import { List } from '../actions/input/builder/list'
import { Value } from '../actions/input/builder/value'
import { Variants } from '../actions/input/builder/variants'
import { Effects } from '../Effects'

const effects = { eventId: 'event' } as unknown as Effects
const metadata = {
  name: 'Configure',
  description: '',
  warning: null,
  allowedStatuses: 'any' as const,
  group: null,
  visibility: 'enabled' as const,
}
const values = { a: 'Option A', b: 'Option B', c: 'Option C' }
const reason = 'Managed elsewhere'

async function submit(
  fields: Record<string, Value<any, any, any>> | InputSpec<any>,
  input: unknown,
  current: Record<string, unknown> | null = null,
  prefill: Record<string, unknown> | null = null,
) {
  const ran = jest.fn(async () => null)
  const action = Action.withInput(
    'configure',
    metadata,
    fields instanceof InputSpec ? fields : InputSpec.of(fields),
    async () => current,
    ran,
  )
  await action.getInput({ effects, prefill })
  try {
    await action.run({ effects, input })
  } catch (e) {
    expect(ran).not.toHaveBeenCalled()
    return (e as Error).message
  }
  expect(ran).toHaveBeenCalledTimes(1)
  return 'accepted'
}

const select = (
  disabled: false | string | string[],
  initial: string | null = null,
) =>
  Value.dynamicSelect(() => ({
    name: 'Mode',
    default: initial,
    values,
    disabled,
  }))
const multiselect = (
  disabled: false | string | string[],
  initial: string[] = [],
) =>
  Value.dynamicMultiselect(() => ({
    name: 'Modes',
    default: initial,
    values,
    disabled,
  }))
const union = (
  disabled: false | string | string[],
  initial: 'a' | 'b' | null = null,
) =>
  Value.dynamicUnion(() => ({
    name: 'Backend',
    default: initial,
    disabled,
    variants: Variants.of({
      a: {
        name: 'Option A',
        spec: InputSpec.of({
          mode: select(['a'], 'a'),
          port: Value.number({
            name: 'Port',
            required: true,
            default: 1,
            integer: true,
          }),
        }),
      },
      b: { name: 'Option B', spec: InputSpec.of({}) },
    }),
  }))

const unavailable = (path: string, option = 'Option A') =>
  `${path}: "${option}" is disabled and is not the current choice`
const locked = (path: string) => `${path} cannot be changed: ${reason}`

describe('disabled input', () => {
  test.each([
    ['an enabled option', ['a'], null, 'b', { x: 'a' }, 'accepted'],
    ['a disabled option', ['a'], null, 'a', { x: 'b' }, unavailable('Mode')],
    ['a disabled current option', ['a'], null, 'a', { x: 'a' }, 'accepted'],
    ['a disabled default when nothing is set', ['a'], 'a', 'a', {}, 'accepted'],
    [
      'a disabled default over a set value',
      ['a'],
      'a',
      'a',
      { x: 'b' },
      unavailable('Mode'),
    ],
    [
      'a disabled default over a null value',
      ['a'],
      'a',
      'a',
      { x: null },
      unavailable('Mode'),
    ],
    ['the value of a disabled field', reason, 'b', 'a', { x: 'a' }, 'accepted'],
    ['a disabled field changed', reason, 'b', 'b', { x: 'a' }, locked('Mode')],
    ['a disabled field at its default', reason, 'b', 'b', {}, 'accepted'],
    ['a disabled field with no value', reason, null, 'b', {}, locked('Mode')],
  ])('select: %s', async (_, disabled, initial, x, current, expected) => {
    expect(await submit({ x: select(disabled, initial) }, { x }, current)).toBe(
      expected,
    )
  })

  test.each([
    ['keeps a disabled option', ['a'], ['a', 'c'], ['a', 'b'], 'accepted'],
    ['drops a disabled option', ['a'], ['b'], ['a', 'b'], 'accepted'],
    ['adds a disabled option', ['a'], ['a', 'b'], ['b'], unavailable('Modes')],
    ['keeps disabled defaults', ['a'], ['a'], undefined, 'accepted'],
    [
      'keeps a disabled field in any order',
      reason,
      ['b', 'a'],
      ['a', 'b'],
      'accepted',
    ],
    ['adds to a disabled field', reason, ['a', 'b'], ['a'], locked('Modes')],
    [
      'repeats a choice in a disabled field',
      reason,
      ['a', 'a', 'b'],
      ['a', 'b'],
      locked('Modes'),
    ],
    ['clears a disabled field', reason, [], ['a'], locked('Modes')],
  ])('multiselect: %s', async (_, disabled, x, current, expected) => {
    expect(
      await submit({ x: multiselect(disabled, ['a']) }, { x }, { x: current }),
    ).toBe(expected)
  })

  const a = (mode: string, port = 1) => ({
    selection: 'a',
    value: { mode, port },
  })
  const b = { selection: 'b', value: {} }

  test.each([
    ['a disabled variant', ['a'], null, a('b'), b, unavailable('Backend')],
    ['a disabled default', ['a'], 'a', a('b'), undefined, 'accepted'],
    [
      'a disabled default over an unknown one',
      ['a'],
      'a',
      a('b'),
      { selection: 'gone' },
      'accepted',
    ],
    [
      'fields of the current disabled variant',
      ['a'],
      null,
      a('b', 2),
      a('a'),
      'accepted',
    ],
    ['fields of a disabled union', reason, null, a('b', 2), a('a'), 'accepted'],
    [
      'another variant of a disabled union',
      reason,
      null,
      b,
      a('a'),
      locked('Backend'),
    ],
    [
      'a nested current disabled option',
      false,
      null,
      a('a'),
      a('a'),
      'accepted',
    ],
    [
      'a nested disabled option',
      false,
      null,
      a('a'),
      a('b'),
      unavailable('Backend > Mode'),
    ],
    [
      'the nested default of a variant switched to',
      false,
      null,
      a('a'),
      b,
      'accepted',
    ],
  ] as const)(
    'union: %s',
    async (_, disabled, initial, x, current, expected) => {
      expect(
        await submit(
          { x: union(disabled as string | string[] | false, initial) },
          { x },
          { x: current },
        ),
      ).toBe(expected)
    },
  )

  test('names the path of a field nested in an object', async () => {
    const fields = {
      net: Value.object(
        { name: 'Network' },
        InputSpec.of({ x: select(['a']) }),
      ),
    }
    expect(await submit(fields, { net: { x: 'a' } }, { net: { x: 'a' } })).toBe(
      'accepted',
    )
    expect(await submit(fields, { net: { x: 'a' } })).toBe(
      unavailable('Network > Mode'),
    )
  })

  const items = {
    items: Value.list(
      List.obj(
        { name: 'Items' },
        {
          spec: InputSpec.of({
            id: Value.text({ name: 'ID', required: true, default: null }),
            x: select(['a']),
          }),
        },
      ),
    ),
  }
  const item = (id: string, x: string) => ({ id, x })

  test.each([
    ['keeps items', ['1a', '2b'], 'accepted'],
    ['edits the item holding a disabled option', ['9a', '2b'], 'accepted'],
    ['removes items before one', ['3a'], 'accepted'],
    ['adds an item before the others', ['9c', '1a', '2b', '3a'], 'accepted'],
    [
      'adds an item with a disabled option',
      ['9a', '1a', '2b', '3a'],
      unavailable('Items > Mode'),
    ],
  ])('list: %s', async (_, submitted, expected) => {
    const list = (all: string[]) => all.map(([id, x]) => item(id, x))
    expect(
      await submit(
        items,
        { items: list(submitted) },
        { items: list(['1a', '2b', '3a']) },
      ),
    ).toBe(expected)
  })

  test('a disabled list takes edits and removals but no additions', async () => {
    const fields = {
      x: Value.list(
        List.dynamicText(() => ({ name: 'Peers', disabled: reason, spec: {} })),
      ),
    }
    const current = { x: ['1', '2'] }
    expect(await submit(fields, { x: ['3'] }, current)).toBe('accepted')
    expect(await submit(fields, { x: ['1', '2', '3'] }, current)).toBe(
      locked('Peers'),
    )
  })

  const required = { required: true as const, default: null }
  test.each([
    ['text', Value.text({ name: 'Field', ...required }), 'old', 'new'],
    ['textarea', Value.textarea({ name: 'Field', ...required }), 'old', 'new'],
    [
      'number',
      Value.number({ name: 'Field', integer: true, ...required }),
      1,
      2,
    ],
    [
      'color',
      Value.color({ name: 'Field', ...required }),
      '#000000',
      '#ffffff',
    ],
    [
      'datetime',
      Value.datetime({ name: 'Field', ...required }),
      '2026-01-01',
      '2026-01-02',
    ],
    ['toggle', Value.toggle({ name: 'Field', default: true }), false, true],
    ['tri-state', Value.triState({ name: 'Field', default: true }), null, true],
  ])('a disabled %s field keeps its value', async (_, value, old, changed) => {
    const x = (value as Value<any>).withDisabled(reason)
    expect(await submit({ x }, { x: old }, { x: old })).toBe('accepted')
    expect(await submit({ x }, { x: changed }, { x: old })).toBe(
      locked('Field'),
    )
  })

  test('a disabled text field takes what the form makes of its value', async () => {
    const x = (initial: any) =>
      Value.text({
        name: 'Field',
        required: false,
        default: initial,
      }).withDisabled(reason)
    expect(await submit({ x: x(null) }, { x: 'old' }, { x: ' old ' })).toBe(
      'accepted',
    )
    expect(await submit({ x: x(null) }, { x: null }, { x: '' })).toBe(
      'accepted',
    )
    expect(await submit({ x: x(null) }, { x: ' old ' }, { x: ' old ' })).toBe(
      'accepted',
    )
    expect(await submit({ x: x(null) }, { x: ' old ' }, { x: 'old' })).toBe(
      locked('Field'),
    )
  })

  const random = {
    name: 'Field',
    required: true as const,
    default: { charset: 'a-z', len: 22 },
  }
  test.each([
    ['withDisabled', Value.text(random).withDisabled(reason)],
    ['dynamicText', Value.dynamicText(() => ({ ...random, disabled: reason }))],
  ])('%s holds the random default the form opened with', async (_, x) => {
    const action = Action.withInput(
      'configure',
      metadata,
      InputSpec.of({ x }),
      async () => null,
      async () => null,
    )
    const { spec } = await action.getInput({ effects, prefill: null })
    const generated = (spec as any).x.default
    expect(generated).toMatch(/^[a-z]{22}$/)
    await expect(
      action.run({ effects, input: { x: generated } }),
    ).resolves.toBeNull()
    await expect(
      action.run({ effects, input: { x: 'chosen' } }),
    ).rejects.toThrow(locked('Field'))
  })

  const lockedText = Value.text(random).withDisabled(reason)
  const open = (item: InputSpec<any>) =>
    Action.withInput(
      'configure',
      metadata,
      InputSpec.of({
        rows: Value.list(
          List.obj({ name: 'Rows', minLength: 2 }, { spec: item }),
        ),
      }),
      async () => null,
      async () => null,
    ).getInput({ effects, prefill: null })

  test.each([
    ['a field', InputSpec.of({ x: lockedText })],
    [
      'a field locked by disable',
      InputSpec.of({ x: Value.text(random) }).disable({ x: true }, reason),
    ],
    [
      'an object field',
      InputSpec.of({
        o: Value.object({ name: 'Object' }, InputSpec.of({ x: lockedText })),
      }),
    ],
    [
      'a union field',
      InputSpec.of({
        u: Value.union({
          name: 'Union',
          default: 'a',
          variants: Variants.of({
            a: { name: 'A', spec: InputSpec.of({ x: lockedText }) },
          }),
        }),
      }),
    ],
  ])(
    'repeated rows cannot share a locked random default: %s',
    async (_, item) => {
      await expect(open(item)).rejects.toThrow(
        'disabled text "Field" cannot have a random default in an item of list "Rows"',
      )
    },
  )

  test('repeated rows each generate an editable random default', async () => {
    const { spec } = await open(InputSpec.of({ x: Value.text(random) }))
    expect((spec as any).rows.spec.spec.x.default).toEqual(random.default)
  })

  test("a caller's prefill counts as current", async () => {
    expect(
      await submit({ x: select(['a']) }, { x: 'a' }, { x: 'b' }, { x: 'a' }),
    ).toBe('accepted')
  })

  test("a task's input is the current value of the fields it locks", async () => {
    const spec = InputSpec.of({
      x: select(false),
      y: Value.toggle({ name: 'Toggle', default: false }),
    })
    const prefill = { x: 'a' as const }
    const fields = spec.disableFromPartial(prefill, reason)
    const current = { x: 'b', y: false }
    expect(await submit(fields, { x: 'a', y: true }, current, prefill)).toBe(
      'accepted',
    )
    expect(await submit(fields, { x: 'b', y: true }, current, prefill)).toBe(
      locked('Mode'),
    )
    expect(current).toEqual({ x: 'b', y: false })
  })

  test('static validators accept a stored disabled option', () => {
    const spec = InputSpec.of({ x: select(['a']), y: select(reason) })
    const stored = { x: 'a', y: 'b' }
    expect(spec.validator.parse(stored)).toEqual(stored)
    expect(spec.partialValidator.parse(stored)).toEqual(stored)
  })
})
