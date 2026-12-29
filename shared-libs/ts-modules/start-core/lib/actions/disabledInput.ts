import {
  InputSpec,
  ValueSpec,
  ValueSpecList,
  ValueSpecSelect,
} from './input/inputSpecTypes'
import { getDefaultString } from '../util/getDefaultString'

/**
 * Generates locked random defaults in place, so the form and the submit check hold the same value.
 *
 * @throws when a list item holds one, since every row shares the item's spec
 */
export function resolveLockedDefaults(spec: InputSpec, list?: string): void {
  for (const field of Object.values(spec)) {
    if (field.type === 'object') resolveLockedDefaults(field.spec, list)
    else if (field.type === 'union')
      for (const variant of Object.values(field.variants))
        resolveLockedDefaults(variant.spec, list)
    else if (field.type === 'list' && field.spec.type === 'object')
      resolveLockedDefaults(field.spec.spec, field.name)
    else if (field.type === 'text' && field.disabled && field.default) {
      if (list !== undefined && typeof field.default === 'object')
        throw new Error(
          `disabled text "${field.name}" cannot have a random default in an item of list "${list}": every row would get the same value`,
        )
      field.default = getDefaultString(field.default)
    }
  }
}

/**
 * Describes the first disabled field or option that `input` changes, if any.
 * A field missing from `current` holds its default, as in the StartOS form.
 *
 * @param input - Input the spec's validator accepts
 */
export function findDisabledInput(
  spec: InputSpec,
  input: any,
  current: any,
  path: string[] = [],
): string | undefined {
  for (const [key, field] of Object.entries(spec)) {
    const problem = checkField(field, input?.[key], current?.[key], path)
    if (problem) return problem
  }
}

function checkField(
  spec: ValueSpec,
  input: any,
  current: any,
  parents: string[],
): string | undefined {
  if (spec.type === 'hidden') return
  const path = [...parents, spec.name]
  switch (spec.type) {
    case 'file':
    case 'acknowledgement':
      return
    case 'object':
      return findDisabledInput(spec.spec, input, current, path)
    case 'list':
      return checkList(spec, input, current, path)
    case 'select':
      return checkOptions(
        spec.disabled,
        spec.values,
        [input],
        [current === undefined ? spec.default : current],
        path,
      )
    case 'multiselect':
      return checkOptions(
        spec.disabled,
        spec.values,
        input,
        (current === undefined ? spec.default : current) ?? [],
        path,
      )
    case 'union': {
      const held = spec.variants[current?.selection]
        ? current.selection
        : spec.default
      return (
        checkOptions(
          spec.disabled,
          Object.fromEntries(
            Object.entries(spec.variants).map(([k, { name }]) => [k, name]),
          ),
          [input.selection],
          [held],
          path,
        ) ??
        findDisabledInput(
          spec.variants[input.selection].spec,
          input.value,
          input.selection === held ? current?.value : undefined,
          path,
        )
      )
    }
    default: {
      const held = current === undefined ? spec.default : current
      const submitted = input ?? null
      if (spec.disabled && submitted !== held && submitted !== formValue(held))
        return locked(path, spec.disabled)
    }
  }
}

function checkOptions(
  disabled: ValueSpecSelect['disabled'],
  names: Record<string, string>,
  input: string[],
  held: string[],
  path: string[],
): string | undefined {
  if (typeof disabled === 'string') {
    if (JSON.stringify([...input].sort()) !== JSON.stringify([...held].sort()))
      return locked(path, disabled)
  } else if (disabled) {
    const key = input.find(key => disabled.includes(key) && !held.includes(key))
    if (key !== undefined)
      return `${path.join(' > ')}: "${names[key]}" is disabled and is not the current choice`
  }
}

/** Matches items as the form edits them: added anywhere, removed, never reordered. */
function checkList(
  { spec, disabled, default: initial, minLength }: ValueSpecList,
  input: any[],
  current: any,
  path: string[],
): string | undefined {
  const held: readonly any[] = Array.isArray(current) ? current : initial
  if (disabled && input.length > Math.max(held.length, minLength ?? 0))
    return locked(path, disabled)
  if (spec.type !== 'object') return
  let next = held.length
  for (const item of [...input].reverse()) {
    let problem = findDisabledInput(spec.spec, item, undefined, path)
    while (problem && next > 0) {
      if (!findDisabledInput(spec.spec, item, held[--next], path))
        problem = undefined
    }
    if (problem) return problem
  }
}

const locked = (path: string[], reason: string) =>
  `${path.join(' > ')} cannot be changed: ${reason}`

/** The form trims text and submits blank text as `null`. */
const formValue = (value: unknown) =>
  typeof value === 'string' ? value.trim() || null : (value ?? null)
