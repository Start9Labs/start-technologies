import { T } from '@start9labs/start-core'

const SPECIALS = /[()<>[\]:;@\\,."]/

/** The address recipients see, quoting the name where it needs it. */
export function senderAddress({ name, account, domain }: T.SmtpSender) {
  const address = `${account}@${domain}`
  if (!name) return address
  const quoted = SPECIALS.test(name)
    ? `"${name.replace(/[\\"]/g, c => `\\${c}`)}"`
    : name
  return `${quoted} <${address}>`
}
