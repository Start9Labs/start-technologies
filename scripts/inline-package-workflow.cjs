function expressionBody(value) {
  return value.match(/^\$\{\{([\s\S]*?)\}\}$/)?.[1].trim()
}

function expression(value) {
  if (value === undefined || value === null) return "''"
  if (typeof value !== 'string') return JSON.stringify(value)
  return expressionBody(value) ?? `'${value.replaceAll("'", "''")}'`
}

function bindExpression(source, inputs, secrets, jobIds) {
  return source.replace(
    /'(?:[^']|'')*'|(?<![\w.-])(inputs|secrets|needs)\.([\w-]+)/g,
    (reference, context, name) => {
      if (context === 'inputs') return `(${expression(inputs[name])})`
      if (context === 'secrets') return `(${expression(secrets[name])})`
      if (context === 'needs') return `needs.${jobIds[name]}`
      return reference
    },
  )
}

function bindValues(value, inputs, secrets, jobIds) {
  if (typeof value === 'string') {
    return value.replace(
      /\$\{\{([\s\S]*?)\}\}/g,
      (_, source) => `\${{${bindExpression(source, inputs, secrets, jobIds)}}}`,
    )
  }
  if (Array.isArray(value)) {
    return value.map(item => bindValues(item, inputs, secrets, jobIds))
  }
  if (value && typeof value === 'object') {
    return Object.fromEntries(
      Object.entries(value).map(([key, item]) => [
        key,
        bindValues(item, inputs, secrets, jobIds),
      ]),
    )
  }
  return value
}

const inlinedWorkflowKeys = new Set([
  'name',
  'on',
  'env',
  'concurrency',
  'jobs',
])

function bindCall(call, workflow, prefix) {
  const unsupported = [
    ...Object.keys(workflow).filter(key => !inlinedWorkflowKeys.has(key)),
    ...(call.secrets === 'inherit' ? ['secrets: inherit'] : []),
  ]
  if (unsupported.length) {
    throw new Error(`Cannot inline ${call.uses}: ${unsupported.join(', ')}`)
  }
  const inputs = Object.fromEntries(
    Object.entries(workflow.on.workflow_call?.inputs || {}).map(
      ([name, specification]) => [
        name,
        call.with?.[name] ?? specification.default ?? '',
      ],
    ),
  )
  const secrets = call.secrets || {}
  const jobIds = Object.fromEntries(
    Object.keys(workflow.jobs).map(id => [id, `${prefix}_${id}`]),
  )
  return {
    jobIds,
    value: value => bindValues(value, inputs, secrets, jobIds),
    expression: source => bindExpression(source, inputs, secrets, jobIds),
  }
}

function jobNeeds(call, source, jobIds) {
  const needs = [
    ...[call.needs || []].flat(),
    ...[source.needs || []].flat().map(id => jobIds[id]),
  ]
  return needs.length ? [...new Set(needs)] : undefined
}

function jobCondition(call, source, bind) {
  const conditions = [
    call.if,
    source.if === undefined
      ? undefined
      : bind.expression(expressionBody(source.if) ?? source.if),
  ].filter(value => value !== undefined)
  if (!conditions.length) return undefined
  return `\${{ ${conditions.map(value => `(${expressionBody(value) ?? value})`).join(' && ')} }}`
}

function inlinePackageWorkflow(caller, readWorkflow) {
  const result = { ...caller, jobs: {} }

  function expand(call, prefix) {
    const workflow = readWorkflow(call.uses)
    const bind = bindCall(call, workflow, prefix)
    const env = bind.value(workflow.env || {})
    for (const [id, source] of Object.entries(workflow.jobs)) {
      const job = bind.value(source)
      const needs = jobNeeds(call, source, bind.jobIds)
      if (needs) job.needs = needs
      const condition = jobCondition(call, source, bind)
      if (condition) job.if = condition
      job.permissions ??= call.permissions
      if (job.permissions === undefined) delete job.permissions
      if (job.uses) {
        expand(job, bind.jobIds[id])
        continue
      }
      // A called workflow's env reaches its own jobs, not its nested calls.
      if (Object.keys(env).length) job.env = { ...env, ...job.env }
      result.jobs[bind.jobIds[id]] = job
    }
    return workflow
  }

  for (const [id, call] of Object.entries(caller.jobs)) {
    const workflow = expand(call, id)
    result.concurrency ??= workflow.concurrency
  }
  if (result.concurrency === undefined) delete result.concurrency
  return result
}

module.exports = { inlinePackageWorkflow }
