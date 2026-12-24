import {
  BeginEnableParams,
  EnableStatus,
  FdeEnrollmentProgress,
  PauseParams,
} from '../osBindings/rpc/start-os.schemas'

test('enrollment progress exposes firmware observations without a generation receipt', () => {
  const observation = {
    firmwareEnrolled: true,
    approvalCode: null,
    certificates: [],
  }

  expect(Object.keys(FdeEnrollmentProgress.shape).sort()).toEqual([
    'approvalCode',
    'certificates',
    'firmwareEnrolled',
  ])
  expect(FdeEnrollmentProgress.parse(observation)).toEqual(observation)
})

test('setup intent and failed firmware observations never imply active protection', () => {
  for (const setupState of ['enabling', 'pausing', 'paused']) {
    const status = EnableStatus.parse({
      supportedPlatform: true,
      enableRequested: true,
      setupState,
      memoryRestricted: true,
      protectionActive: false,
      progress: null,
    })
    expect(status.setupState).toBe(setupState)
    expect(status.protectionActive).toBe(false)
    expect(status.memoryRestricted).toBe(true)
    expect(status.progress).toBeNull()
  }
  expect(
    EnableStatus.safeParse({ supportedPlatform: true, enableRequested: true })
      .success,
  ).toBe(false)
})

test('pause and resume codecs require fresh credentials and explicit acknowledgment', () => {
  expect(PauseParams.safeParse({}).success).toBe(false)
  expect(PauseParams.parse({ password: '  current password  ' }).password).toBe(
    '  current password  ',
  )
  expect(BeginEnableParams.safeParse({ password: 'current' }).success).toBe(
    false,
  )
  expect(
    BeginEnableParams.parse({
      password: '  current  ',
      acknowledgedOffline: true,
    }),
  ).toEqual({ password: '  current  ', acknowledgedOffline: true })
})
