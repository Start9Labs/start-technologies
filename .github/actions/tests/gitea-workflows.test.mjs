import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'
import { readFileSync, existsSync } from 'node:fs'
import { test } from 'node:test'

const require = createRequire(import.meta.url)
const yaml = require('js-yaml')
const {
  inlinePackageWorkflow,
} = require('../../../scripts/inline-package-workflow.cjs')
const {
  generate,
  mapRetargetsToGitea,
} = require('../../../scripts/generate-forgejo-workflows.cjs')
const root = fileURLToPath(new URL('../../../', import.meta.url))
const outputs = await generate(root)
const directory = 'projects/start-sdk/docs/gitea-workflows'
const document = name => yaml.load(outputs.get(`${directory}/${name}.yml`))

test('Gitea workflows are opt-in copies rather than active package-template files', () => {
  assert.equal(
    existsSync(`${root}/projects/start-sdk/docs/package-template/.gitea`),
    false,
  )
  for (const filename of [
    'build',
    'pr-retarget',
    'release',
    'tagAndRelease',
    'syncNext',
  ]) {
    assert.ok(outputs.has(`${directory}/${filename}.yml`))
    const source = yaml.load(
      readFileSync(
        `${root}/projects/start-sdk/docs/package-template/.github/workflows/${filename}.yml`,
        'utf8',
      ),
    )
    assert.deepEqual(document(filename).on, source.on)
    if (source.concurrency && filename !== 'pr-retarget')
      assert.deepEqual(document(filename).concurrency, source.concurrency)
    const forgejo = yaml.load(
      outputs.get(
        `projects/start-sdk/docs/package-template/.forgejo/workflows/${filename}.yml`,
      ),
    )
    assert.deepEqual(forgejo.concurrency, source.concurrency)
    assert.deepEqual(
      Object.values(forgejo.jobs).map(job => job.if),
      Object.values(source.jobs).map(job => job.if),
    )
  }
})

test('Gitea jobs are self-contained and retain their dependency graph', () => {
  for (const filename of [
    'build',
    'pr-retarget',
    'release',
    'tagAndRelease',
    'syncNext',
  ]) {
    const workflow = document(filename)
    for (const [id, job] of Object.entries(workflow.jobs)) {
      assert.equal(job.uses, undefined)
      assert.equal(job['runs-on'], 'ubuntu-latest')
      for (const dependency of [job.needs || []].flat())
        assert.ok(workflow.jobs[dependency], dependency)
      for (const match of JSON.stringify(job).matchAll(/needs\.([\w-]+)\./g))
        assert.ok(workflow.jobs[match[1]], match[1])
      for (const step of job.steps)
        for (const [, name] of JSON.stringify(step).matchAll(/\benv\.(\w+)/g))
          assert.ok(name in { ...job.env, ...step.env }, `${id} env.${name}`)
    }
    assert.doesNotMatch(JSON.stringify(workflow), /\binputs\./)
  }
  assert.deepEqual(Object.keys(document('release').jobs), [
    'release_DiscoverMatrix',
    'release_BuildMatrix',
    'release_Publish',
  ])
  assert.deepEqual(document('release').jobs.release_BuildMatrix.needs, [
    'release_DiscoverMatrix',
  ])
  assert.equal(document('syncNext').concurrency['cancel-in-progress'], false)
})

test('PR checks withhold signing secrets and Gitea retargets read changes.ref', () => {
  for (const job of Object.values(document('build').jobs)) {
    assert.equal(job.permissions.contents, 'read')
    assert.doesNotMatch(JSON.stringify(job), /secrets\./)
  }
  const retarget = document('pr-retarget')
  assert.equal(
    retarget.concurrency.group,
    "package-build-${{ github.event.changes.ref && github.event.pull_request.number || format('metadata-{0}', github.event.pull_request.number) }}",
  )
  for (const job of Object.values(retarget.jobs)) {
    assert.match(job.if, /^\$\{\{ \(github\.event\.changes\.ref\)/)
    assert.doesNotMatch(JSON.stringify(job), /secrets\./)
  }
  for (const [file, text] of outputs)
    if (file.startsWith(directory)) assert.doesNotMatch(text, /changes\.base/)
})

test('inlined jobs carry their workflow env, falling back to package variables', () => {
  const shared = name =>
    yaml.load(outputs.get(`.forgejo/workflows/${name}.yml`))
  for (const [filename, sources] of [
    ['release', { release_: 'release' }],
    ['tagAndRelease', { tag_Release_: 'release', tag_: 'tagAndRelease' }],
  ]) {
    for (const [id, job] of Object.entries(document(filename).jobs)) {
      const prefix = Object.keys(sources).find(prefix => id.startsWith(prefix))
      const names = Object.keys(shared(sources[prefix]).env)
      assert.deepEqual(Object.keys(job.env), names, id)
      for (const name of names)
        assert.match(job.env[name], new RegExp(`\\|\\| vars\\.${name} \\}\\}$`))
    }
  }
})

test('nested release jobs use the tag output and all remain gated by the registry check', () => {
  const workflow = document('tagAndRelease')
  for (const id of [
    'tag_Release_DiscoverMatrix',
    'tag_Release_BuildMatrix',
    'tag_Release_Publish',
  ]) {
    const job = workflow.jobs[id]
    assert.ok(job.needs.includes('tag_Tag'))
    assert.match(job.if, /needs\.tag_Tag\.outputs\.skip == 'false'/)
    const checkout = job.steps.find(
      step => step.uses === 'https://github.com/actions/checkout@v6',
    )
    assert.match(checkout.with.ref, /needs\.tag_Tag\.outputs\.tag/)
  }
  assert.deepEqual(workflow.jobs.tag_Release_BuildMatrix.needs, [
    'tag_Tag',
    'tag_Release_DiscoverMatrix',
  ])
  const publish = workflow.jobs.tag_Release_Publish
  assert.deepEqual(publish.needs, ['tag_Tag', 'tag_Release_BuildMatrix'])
  for (const reference of ['secrets.DEV_KEY', 'secrets.PACKAGES_TOKEN'])
    assert.ok(JSON.stringify(publish).includes(reference), reference)
})

test('Gitea reuses Forgejo-compatible artifact and release primitives', () => {
  const { release_BuildMatrix: build, release_Publish: publish } =
    document('release').jobs
  assert.ok(
    build.steps.some(
      step =>
        step.uses === 'https://data.forgejo.org/forgejo/upload-artifact@v4',
    ),
  )
  assert.ok(
    publish.steps.some(
      step =>
        step.uses === 'https://data.forgejo.org/forgejo/download-artifact@v4',
    ),
  )
  const release = publish.steps.find(step =>
    step.uses?.endsWith('/.github/actions/forgejo-release@master'),
  )
  assert.equal(release.with.token, '${{ github.token }}')
})

test('inlining binds supplied values, omitted secrets, defaults, guards, and scoped outputs', () => {
  const result = inlinePackageWorkflow(
    {
      on: { push: null },
      jobs: {
        package: {
          uses: 'shared',
          if: "github.ref_name == 'master'",
          with: { VALUE: '${{ vars.VALUE }}' },
          secrets: { KEY: '${{ secrets.SIGNING_KEY }}' },
          permissions: { contents: 'read' },
        },
      },
    },
    reference => {
      assert.equal(reference, 'shared')
      return {
        on: {
          workflow_call: {
            inputs: {
              VALUE: { type: 'string' },
              ENABLED: { type: 'boolean', default: false },
              LABEL: { type: 'string', default: "a'b" },
              PROXY: { type: 'string', default: '${{ vars.PROXY }}' },
            },
          },
        },
        jobs: {
          discover: {
            'runs-on': 'ubuntu-latest',
            outputs: { value: '${{ steps.read.outputs.value }}' },
            steps: [],
          },
          build: {
            'runs-on': 'ubuntu-latest',
            needs: 'discover',
            if: '${{ inputs.ENABLED }}',
            steps: [
              {
                run: '${{ inputs.VALUE }}|${{ inputs.LABEL }}|${{ inputs.PROXY }}|${{ secrets.KEY }}|${{ secrets.OMITTED }}|${{ needs.discover.outputs.value }}',
              },
            ],
          },
        },
      }
    },
  )
  assert.deepEqual(result.jobs.package_build.needs, ['package_discover'])
  assert.equal(
    result.jobs.package_build.if,
    "${{ (github.ref_name == 'master') && ((false)) }}",
  )
  assert.equal(
    result.jobs.package_build.steps[0].run,
    "${{ (vars.VALUE) }}|${{ ('a''b') }}|${{ (vars.PROXY) }}|${{ (secrets.SIGNING_KEY) }}|${{ ('') }}|${{ needs.package_discover.outputs.value }}",
  )
  assert.equal(result.jobs.package_discover.permissions.contents, 'read')
})

test("inlining gives each job its own workflow's env, under the job's env", () => {
  const workflows = {
    outer: {
      on: { workflow_call: { inputs: { REGISTRY: { type: 'string' } } } },
      env: { REGISTRY: '${{ inputs.REGISTRY || vars.REGISTRY }}' },
      jobs: {
        check: { 'runs-on': 'ubuntu-latest', env: { MODE: 'check' } },
        publish: {
          uses: 'inner',
          with: { REGISTRY: '${{ inputs.REGISTRY }}' },
        },
      },
    },
    inner: {
      on: { workflow_call: { inputs: { REGISTRY: { type: 'string' } } } },
      env: { TARGET: '${{ inputs.REGISTRY || vars.TARGET }}' },
      jobs: { upload: { 'runs-on': 'ubuntu-latest', steps: [] } },
    },
  }
  const result = inlinePackageWorkflow(
    {
      on: { push: null },
      jobs: { package: { uses: 'outer', with: { REGISTRY: 'example' } } },
    },
    reference => workflows[reference],
  )
  assert.deepEqual(Object.keys(result.jobs), [
    'package_check',
    'package_publish_upload',
  ])
  assert.deepEqual(result.jobs.package_check.env, {
    REGISTRY: "${{ ('example') || vars.REGISTRY }}",
    MODE: 'check',
  })
  assert.deepEqual(result.jobs.package_publish_upload.env, {
    TARGET: "${{ (('example')) || vars.TARGET }}",
  })
  assert.equal(result.env, undefined)
})

test('inlining rejects a called workflow key it cannot carry', () => {
  assert.throws(
    () =>
      inlinePackageWorkflow(
        { on: { push: null }, jobs: { package: { uses: 'shared' } } },
        () => ({ on: { workflow_call: {} }, defaults: {}, jobs: {} }),
      ),
    /Cannot inline shared: defaults/,
  )
  assert.throws(
    () =>
      inlinePackageWorkflow(
        {
          on: { push: null },
          jobs: { package: { uses: 'shared', secrets: 'inherit' } },
        },
        () => ({ on: { workflow_call: {} }, jobs: {} }),
      ),
    /Cannot inline shared: secrets: inherit/,
  )
})

test('inlining binds only top-level inputs, secrets and needs references', () => {
  const result = inlinePackageWorkflow(
    {
      on: { workflow_dispatch: null },
      jobs: { package: { uses: 'shared', with: { MODE: 'full' } } },
    },
    () => ({
      on: { workflow_call: { inputs: { MODE: { type: 'string' } } } },
      jobs: {
        check: {
          'runs-on': 'ubuntu-latest',
          steps: [
            {
              run: '${{ inputs.MODE }}|${{ github.event.inputs.MODE }}|${{ steps.check-inputs.outputs.MODE }}|${{ steps.read-secrets.outputs.key }}',
            },
          ],
        },
      },
    }),
  )
  assert.equal(
    result.jobs.package_check.steps[0].run,
    "${{ ('full') }}|${{ github.event.inputs.MODE }}|${{ steps.check-inputs.outputs.MODE }}|${{ steps.read-secrets.outputs.key }}",
  )
})

test('Gitea retarget mapping reads changes.ref and refuses changes.base fields', () => {
  assert.deepEqual(
    mapRetargetsToGitea({
      name: 'Retarget Build',
      jobs: { check: { if: 'github.event.changes.base' } },
    }),
    {
      name: 'Retarget Build',
      jobs: { check: { if: 'github.event.changes.ref' } },
    },
  )
  assert.throws(
    () =>
      mapRetargetsToGitea({
        name: 'Retarget Build',
        jobs: {
          check: { if: "github.event.changes.base.ref.from == 'master'" },
        },
      }),
    /Retarget Build: Gitea 28 sends no changes\.base fields/,
  )
})
