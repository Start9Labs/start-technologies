export const CIFS_PORT_FIELD = {
  label: 'Port',
  hint: 'Optional. Leave blank for the default SMB connection.',
  placeholder: '445',
  min: 1,
  max: 65_535,
  numberFormat: { precision: 0, thousandSeparator: '' },
} as const
