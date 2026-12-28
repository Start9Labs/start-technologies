import assert from 'node:assert/strict'
import test from 'node:test'
import '@angular/compiler'
import { loadTypeScript } from './typescript-loader.mjs'

loadTypeScript(
  new Map([
    [
      '@start9labs/shared',
      'export const convertBytes=0, DialogService=0, ErrorService=0, getErrorMessage=0,i18nPipe=0,TaskService=0',
    ],
    [
      'src/app/routes/portal/components/pkg-icon',
      'export class PkgIconDirective {}',
    ],
    ['src/app/services/api/embassy-api.service', 'export class ApiService {}'],
    ['src/app/utils/get-package-data', 'export const getManifest=()=>null'],
    ['./backup.service', 'export class BackupService {}'],
    ['./delete-schedule', 'export class DeleteScheduleService {}'],
    ['./retention-confirm', 'export const BACKUP_RETENTION_CONFIRM={}'],
    ['./retention-rules', 'export class BackupRetentionRules {}'],
    ['./schedule-browser', 'export class BackupScheduleBrowser {}'],
    ['./schedule-controls', 'export class BackupScheduleControls {}'],
    ['./schedule-editor', 'export class BackupScheduleEditor {}'],
  ]),
)
const { ScheduledBackups } =
  await import('src/app/routes/portal/routes/system/routes/backups/scheduled')

function scheduleEditor(job) {
  const editor = Object.assign(Object.create(ScheduledBackups.prototype), {
    api: { rpc: { backup: { job: { validate: async () => true, ...job } } } },
    tasks: { run: fn => fn() },
    backupService: {
      withOriginalPassword: fn => fn(null),
      showQueuedNotification() {},
    },
    selectedJobId: { set() {} },
    selectedJob: () => null,
    packages: () => [{ id: 'first' }, { id: 'second' }],
    canSave: () => true,
    defaultPolicy: () => ({ tiers: [] }),
    reload: async () => {},
    finishSave() {
      this.saved = true
    },
  })
  const form = {
    form: {
      markAllAsTouched() {},
      controls: { name: { invalid: false } },
      getRawValue: () => ({ name: 'Daily' }),
    },
    targetId: 'cifs-0',
    frequency: 'daily',
    hour: 3,
    minute: 0,
    timezone: 'UTC',
    packageIds: ['first', 'second'],
    preservedSelectedPackageIds: [],
    preservedExcludedPackageIds: [],
    includeFuture: false,
    retentionOverrides: {},
  }
  return { editor, form }
}

test('a rejected schedule edit retries the complete retention batch', async () => {
  const updates = []
  const { editor, form } = scheduleEditor({
    update: async params => {
      updates.push(params)
      if (updates.length === 1) throw Error('stale preview')
    },
  })
  form.id = 'job'
  editor.confirmJobRetentionChanges = async () => [
    { history: { packageId: 'first' }, preview: { removed: [{ id: 'old' }] } },
    { history: { packageId: 'second' }, preview: { removed: [] } },
  ]
  await assert.rejects(editor.save(form), /stale preview/)
  assert.ok(!editor.saved)
  await editor.save(form)
  assert.equal(editor.saved, true)
  assert.equal(updates.length, 2)
  for (const params of updates) {
    assert.deepEqual(params.confirmedRemovals, { first: ['old'], second: [] })
  }
})

test('the create request resolves only an included recommendation before an immediate run', async () => {
  for (const included of [true, false]) {
    let created
    const { editor, form } = scheduleEditor({
      create: async params => {
        created = params
        return { id: 'job' }
      },
    })
    editor.pendingReview = { packageId: 'first' }
    if (!included) form.packageIds = ['second']
    form.firstBackupNow = true
    await editor.save(form)
    assert.equal(created.reviewPackageId, included ? 'first' : null)
    assert.equal(created.runNow, true)
    assert.equal(editor.saved, true)
  }
})
