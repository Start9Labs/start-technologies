import { buildManifest, setupManifest } from '../manifest/setupManifest'
import { Dependencies, Dependency } from '../dependencies'
import { VersionGraph } from '../version/VersionGraph'
import { VersionInfo } from '../version/VersionInfo'
import { setupI18n } from '../i18n'

const i18n = setupI18n({}, {}, 'en_US')

const versions = VersionGraph.of({
  current: VersionInfo.of<'1.0.0:0'>({
    version: '1.0.0:0',
    releaseNotes: '',
    migrations: {},
  }),
  other: [],
})

function manifest(emulateMissing?: boolean) {
  return setupManifest({
    id: 'test',
    title: 'Test',
    license: 'MIT',
    packageRepo: 'https://example.com/package',
    upstreamRepo: 'https://example.com/upstream',
    marketingUrl: '',
    donationUrl: null,
    preDownloadAlert: {
      message: {
        en_US: 'Back up before updating',
        fr_FR: 'Sauvegardez avant la mise à jour',
      },
      when: { sourceVersion: '<1.0.0:0' },
    },
    description: { short: 'Test', long: 'Test' },
    images: {
      main: {
        source: { dockerTag: 'example/test:1.0.0' },
        arch: ['aarch64'],
        ...(emulateMissing === undefined ? {} : { emulateMissing }),
      },
    },
    volumes: [],
  })
}

test('defaults to the host mount effect compatibility floor', () => {
  expect(
    buildManifest({
      versionGraph: versions,
      manifest: manifest(),
      dependencies: Dependencies.of(),
      i18n,
    }).osVersion,
  ).toBe('0.4.4')
})

test('pre-download alert is included in the built manifest', () => {
  expect(
    buildManifest({
      versionGraph: versions,
      manifest: manifest(),
      dependencies: Dependencies.of(),
      i18n,
    }).preDownloadAlert,
  ).toEqual({
    message: {
      en_US: 'Back up before updating',
      fr_FR: 'Sauvegardez avant la mise à jour',
    },
    when: { sourceVersion: '<1.0.0:0' },
  })
})

test('the builder publishes its complete base dependency requirements', () => {
  const dependencies = Dependencies.of().addDependency(
    Dependency.required('bitcoind', {
      description: 'Blockchain data',
      metadata: { title: 'Bitcoin', icon: 'https://example.com/icon.png' },
      versionRange: '>=31.1:17',
      kind: 'running',
      healthChecks: ['bitcoin-rest'],
    }),
  )
  const built = buildManifest({
    versionGraph: versions,
    manifest: manifest(),
    dependencies: dependencies,
    i18n,
  })
  expect(built.dependencies.bitcoind).toEqual({
    description: 'Blockchain data',
    optional: false,
    versionRange: '>=31.1:17',
    kind: 'running',
    healthChecks: ['bitcoin-rest'],
    metadata: { title: 'Bitcoin', icon: 'https://example.com/icon.png' },
  })
})

test('images emulate missing architectures by default', () => {
  const built = buildManifest({
    versionGraph: versions,
    manifest: manifest(),
    dependencies: Dependencies.of(),
    i18n,
  })

  expect(built.images.main.emulateMissing).toBe(true)
  expect(built.hardwareRequirements.arch).toBeNull()
})

test('images can require a native architecture', () => {
  const built = buildManifest({
    versionGraph: versions,
    manifest: manifest(false),
    dependencies: Dependencies.of(),
    i18n,
  })

  expect(built.images.main.emulateMissing).toBe(false)
  expect(built.hardwareRequirements.arch).toEqual(['aarch64'])
})

test('shared-volume capability defaults to false and preserves explicit opt-in', () => {
  expect(
    buildManifest({
      versionGraph: versions,
      manifest: manifest(),
      dependencies: Dependencies.of(),
      i18n,
    }).sharedVolumes,
  ).toBe(false)
  const optedIn = setupManifest({ ...manifest(), sharedVolumes: true })
  const built = buildManifest({
    versionGraph: versions,
    manifest: optedIn,
    dependencies: Dependencies.of(),
    i18n,
  })
  expect(built.sharedVolumes).toBe(true)
  expect(built.osVersion).toBe('0.4.4')
})

test('an explicit compatibility override cannot understate the host mount effect', () => {
  for (const [sharedVolumes, osVersion] of [
    [false, '0.4.3'],
    [true, '0.4.3'],
    [true, '0.4.1.1'],
  ] as const) {
    expect(() =>
      buildManifest({
        versionGraph: versions,
        manifest: setupManifest({ ...manifest(), sharedVolumes, osVersion }),
        dependencies: Dependencies.of(),
        i18n,
      }),
    ).toThrow('This SDK requires StartOS 0.4.4 or later')
  }
  expect(
    buildManifest({
      versionGraph: versions,
      manifest: setupManifest({
        ...manifest(),
        sharedVolumes: true,
        osVersion: '0.4.4',
      }),
      dependencies: Dependencies.of(),
      i18n,
    }).osVersion,
  ).toBe('0.4.4')
})

test('the default locale is the given package i18n default language', () => {
  const own = setupI18n({}, {}, 'fr_FR')
  setupI18n({}, {}, 'de_DE')
  expect(
    buildManifest({
      versionGraph: versions,
      manifest: manifest(),
      dependencies: Dependencies.of(),
      i18n: own,
    }).defaultLocale,
  ).toBe('fr_FR')
})
