import assert from 'node:assert/strict'
import test from 'node:test'
import '@angular/compiler'
import { createEnvironmentInjector, runInInjectionContext } from '@angular/core'
import { UntypedFormBuilder } from '@angular/forms'
import { loadTypeScript } from './typescript-loader.mjs'

loadTypeScript(
  new Map([
    [
      '@start9labs/shared',
      `export { escapeHtml } from ${JSON.stringify(new URL('../../../../../shared-libs/ts-modules/shared/src/util/escape-html.ts', import.meta.url).href)}`,
    ],
  ]),
)
const { FormService } = await import('src/app/services/form.service')
const { findDisabledInput } =
  await import('../../../../../shared-libs/ts-modules/start-core/lib/actions/disabledInput.ts')

const service = runInInjectionContext(
  createEnvironmentInjector([
    { provide: UntypedFormBuilder, useFactory: () => new UntypedFormBuilder() },
  ]),
  () => new FormService(),
)

function reset(field, current) {
  const spec = { x: { name: 'Field', ...field } }
  const opening = service.createForm(spec, { x: current }).getRawValue()
  const { x } = service
    .createForm(spec, service.getResetValue(spec, opening))
    .getRawValue()
  assert.equal(findDisabledInput(spec, { x }, opening), undefined)
  return x
}

const values = { a: 'A', b: 'B', c: 'C' }
const select = (disabled, initial = 'a') => ({
  type: 'select',
  name: 'Select',
  values,
  default: initial,
  disabled,
})
const text = (disabled, initial = 'default') => ({
  type: 'text',
  name: 'Text',
  patterns: [],
  default: initial,
  disabled,
})

test('selects reset unless that changes a disabled field or picks a disabled option', () => {
  assert.equal(reset(select(false), 'b'), 'a')
  assert.equal(reset(select(['b']), 'b'), 'a')
  assert.equal(reset(select(['a']), 'b'), 'b')
  assert.equal(reset(select(['a']), null), null)
  assert.equal(reset(select('Locked'), 'b'), 'b')
})

test('multiselects reset their enabled options and keep their disabled ones', () => {
  const field = disabled => ({
    type: 'multiselect',
    values,
    default: ['a', 'b'],
    disabled,
  })
  assert.deepEqual(reset(field(false), ['c']), ['a', 'b'])
  assert.deepEqual(reset(field(['a']), ['c']), ['b'])
  assert.deepEqual(reset(field(['c']), ['c']), ['a', 'b', 'c'])
  assert.deepEqual(reset(field('Locked'), ['c']), ['c'])
})

test('unions reset their variant and keep the locked fields inside it', () => {
  const field = (disabled, initial) => ({
    type: 'union',
    default: initial,
    disabled,
    variants: {
      a: { name: 'A', spec: { free: text(false), fixed: text('Locked') } },
      b: { name: 'B', spec: {} },
    },
  })
  const a = { selection: 'a', value: { free: 'x', fixed: 'x' } }
  const keptA = { selection: 'a', value: { free: 'default', fixed: 'x' } }
  const b = { selection: 'b', value: {} }
  assert.deepEqual(reset(field(false, 'a'), a), keptA)
  assert.deepEqual(reset(field(false, 'b'), a), b)
  assert.deepEqual(reset(field(['b'], 'b'), a), keptA)
  assert.deepEqual(reset(field('Locked', 'b'), a), keptA)
  assert.deepEqual(reset(field(false, 'a'), b), {
    selection: 'a',
    value: { free: 'default', fixed: 'default' },
  })
})

test('objects, lists and other fields reset only where they are not disabled', () => {
  assert.deepEqual(
    reset(
      { type: 'object', spec: { free: text(false), fixed: text('Locked') } },
      { free: 'x', fixed: 'x' },
    ),
    { free: 'default', fixed: 'x' },
  )
  const list = disabled => ({
    type: 'list',
    default: ['default'],
    minLength: null,
    maxLength: null,
    spec: { type: 'text', patterns: [] },
    disabled,
  })
  assert.deepEqual(reset(list(false), ['x']), ['default'])
  assert.deepEqual(reset(list('Locked'), ['x']), ['x'])
  const toggle = disabled => ({ type: 'toggle', default: true, disabled })
  assert.equal(reset(toggle(false), false), true)
  assert.equal(reset(toggle('Locked'), false), false)
  const generated = { charset: 'a-z', len: 22 }
  assert.match(reset(text('Locked', generated)), /^[a-z]{22}$/)
  assert.equal(reset({ type: 'hidden' }, 'x'), 'x')
})
