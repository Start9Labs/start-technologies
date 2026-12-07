import { Backups } from '../backup/Backups'
import { setupManifest } from '../manifest/setupManifest'

const manifest = setupManifest({
  id: 'multi-volume',
  title: 'Multi Volume',
  license: 'MIT',
  packageRepo: '',
  upstreamRepo: '',
  marketingUrl: '',
  donationUrl: null,
  description: { short: '', long: '' },
  images: {},
  volumes: ['main', 'nextcloud', 'db'],
})

test('addSync accepts a data path on any declared volume', () => {
  const backups = Backups.ofVolumes<typeof manifest>('main')
    .addSync({
      dataPath: '/media/startos/volumes/nextcloud/data/',
      backupPath: '/media/startos/backup/nextcloud/',
    })
    .addSync({
      dataPath: '/media/startos/volumes/db/',
      backupPath: '/media/startos/backup/db/',
    })
  expect(backups).toBeInstanceOf(Backups)

  backups.addSync({
    // @ts-expect-error Data paths name a volume from the manifest.
    dataPath: '/media/startos/volumes/undeclared/',
    backupPath: '/media/startos/backup/undeclared/',
  })
})
