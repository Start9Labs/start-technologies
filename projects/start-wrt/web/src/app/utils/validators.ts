import type {
  AbstractControl,
  ValidationErrors,
  ValidatorFn,
} from '@angular/forms'

export class CustomValidators {
  static ipv4(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null =>
      !control.value || isValidIpv4(control.value) ? null : { ipv4: true }
  }

  static ipv4Network(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null =>
      !control.value || isValidIpv4Network(control.value)
        ? null
        : { ipv4Network: true }
  }

  static ipv6(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null =>
      !control.value || isValidIpv6(control.value) ? null : { ipv6: true }
  }

  /** Takes the router's address with its prefix length, as in `192.168.2.1/24`. */
  static ipv4HostIn(network: string): ValidatorFn {
    const [router = '', bits = ''] = network.split('/')
    const size = 2 ** (32 - Number(bits))
    const toInt = (ip: string) =>
      ip.split('.').reduce((acc, octet) => acc * 256 + Number(octet), 0)
    const subnet = Math.floor(toInt(router) / size)
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value || CustomValidators.ipv4()(control)) return null
      const ip = toInt(control.value)
      if (Math.floor(ip / size) !== subnet) return { outsideProfile: true }
      const host = ip % size
      return host === 0 || host === size - 1 || control.value === router
        ? { notHost: true }
        : null
    }
  }

  static ipv4OrIpv6(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null =>
      !control.value || isValidIpv4(control.value) || isValidIpv6(control.value)
        ? null
        : { ip: true }
  }

  static prefix(min: number, max: number): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null

      const value = control.value.replace(/^\//, '')
      const num = parseInt(value, 10)

      if (isNaN(num) || num < min || num > max) {
        return { prefix: { min, max } }
      }

      return null
    }
  }

  static mac(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null

      // MAC address format: XX:XX:XX:XX:XX:XX or XX-XX-XX-XX-XX-XX
      const macRegex = /^([0-9A-Fa-f]{2}[:-]){5}([0-9A-Fa-f]{2})$/

      return macRegex.test(control.value) ? null : { mac: true }
    }
  }

  static hostname(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null

      // RFC 1123: letters, digits, hyphens; no leading/trailing hyphen; max 63 chars
      const hostnameRegex = /^[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?$/

      return hostnameRegex.test(control.value) ? null : { hostname: true }
    }
  }

  static duplicateSubnet(used: number[]): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (control.value == null) return null
      return used.includes(control.value) ? { duplicateSubnet: true } : null
    }
  }

  static duplicateName(existing: string[]): ValidatorFn {
    const names = new Set(existing.map(n => n.trim().toLowerCase()))
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null
      return names.has(control.value.trim().toLowerCase())
        ? { duplicateName: true }
        : null
    }
  }

  /**
   * Linux interface names are limited to 15 chars (IFNAMSIZ = 16 including NUL).
   * The backend prefixes with "wg_" (3 chars), leaving 12 for the sanitized label.
   * Sanitization: lowercase, non-alphanumeric → underscore.
   */
  static interfaceNameLength(prefix: string, maxTotal: number): ValidatorFn {
    const maxSanitized = maxTotal - prefix.length
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null
      const sanitized = control.value.toLowerCase().replace(/[^a-z0-9]/g, '_')
      return sanitized.length > maxSanitized
        ? {
            interfaceNameLength: {
              max: maxTotal,
              prefix,
              current: prefix.length + sanitized.length,
            },
          }
        : null
    }
  }

  static ipList(): ValidatorFn {
    return (control: AbstractControl): ValidationErrors | null => {
      if (!control.value) return null

      const items = control.value
        .split(',')
        .map((s: string) => s.trim())
        .filter(Boolean)

      return items.every(isValidIpNetwork) ? null : { ipList: true }
    }
  }
}

const IPV4 =
  /^((25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.){3}(25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/

/** Dotted decimal with no leading zeros. */
export function isValidIpv4(ip: string): boolean {
  return IPV4.test(ip)
}

const HEX_GROUP = /^[0-9a-fA-F]{1,4}$/

/** Hex groups only, without a zone or brackets. */
export function isValidIpv6(ip: string): boolean {
  const halves = ip.split('::')
  const groups = halves.flatMap(half => (half ? half.split(':') : []))
  return (
    halves.length <= 2 &&
    groups.every(group => HEX_GROUP.test(group)) &&
    (halves.length === 2 ? groups.length <= 7 : groups.length === 8)
  )
}

/** An IP address, bare or with a decimal prefix length no wider than its family. */
export function isValidIpNetwork(value: string): boolean {
  const [ip = '', length, ...rest] = value.split('/')
  const width = isValidIpv4(ip) ? 32 : isValidIpv6(ip) ? 128 : -1
  return (
    width >= 0 &&
    !rest.length &&
    (length === undefined ||
      (/^\+?\d+$/.test(length) && Number(length) <= width))
  )
}

export function isValidIpv4Network(value: string): boolean {
  return isValidIpv4(value.split('/')[0] ?? '') && isValidIpNetwork(value)
}
