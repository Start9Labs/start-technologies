import { Effects } from '@start9labs/start-core/types'
import { asError } from '../../util'
import { HealthCheckResult } from './HealthCheckResult'
import 'isomorphic-fetch'

/**
 * Check whether a URL is reachable by performing an HTTP fetch.
 *
 * By default, succeeds on any HTTP response (regardless of status code). Fails
 * if the request errors out, exceeds the timeout, or `accept` rejects the response.
 *
 * @param effects - The effects context
 * @param url - The URL to fetch
 * @param options.timeout - Maximum time (ms) to wait for a response (defaults to 1000)
 * @param options.accept - Decides whether a response counts as healthy, e.g. `r => r.ok` for 2xx only (defaults to any response)
 * @param options.signal - Aborts the request, e.g. the signal a health check's `fn` receives
 * @param options.successMessage - Message shown in the UI on success
 * @param options.errorMessage - Message shown in the UI on failure
 */
export const checkWebUrl = async (
  effects: Effects,
  url: string,
  {
    timeout = 1000,
    accept = () => true,
    signal,
    successMessage = `Reached ${url}`,
    errorMessage = `Error while fetching URL: ${url}`,
  }: {
    timeout?: number
    accept?: (response: Response) => boolean
    signal?: AbortSignal
    successMessage?: string
    errorMessage?: string
  } = {},
): Promise<HealthCheckResult> => {
  const deadline = AbortSignal.timeout(timeout)
  try {
    const response = await fetch(url, {
      signal: signal ? AbortSignal.any([signal, deadline]) : deadline,
    })
    void response.body?.cancel().catch(() => {})
    if (accept(response)) return { result: 'success', message: successMessage }
    console.warn(`Unaccepted response from ${url}: HTTP ${response.status}`)
  } catch (e) {
    console.warn(`Error while fetching URL: ${url}`)
    console.error(asError(e))
  }
  return { result: 'failure', message: errorMessage }
}
