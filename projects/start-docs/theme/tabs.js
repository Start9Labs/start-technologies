/**
 * Whether `container` directly owns a tab with the given name, ignoring tabs
 * of nested containers.
 *
 * @param {Element} container
 * @param {string} name
 * @returns {boolean}
 */
const containerOwnsTab = (container, name) => {
  for (const tab of container.querySelectorAll(
    ':scope > .mdbook-tabs > .mdbook-tab',
  )) {
    if (tab instanceof HTMLElement && tab.dataset.tabname === name) {
      return true
    }
  }
  return false
}

/**
 * Switch `container` to the tab named `name`. A container without that tab
 * keeps its current tab.
 *
 * @param {Element} container
 * @param {string} name
 * @returns {boolean} whether the switch was applied
 */
const changeTab = (container, name) => {
  if (!containerOwnsTab(container, name)) {
    return false
  }

  for (const child of container.children) {
    if (!(child instanceof HTMLElement)) {
      continue
    }

    if (child.classList.contains('mdbook-tabs')) {
      for (const tab of child.children) {
        if (tab instanceof HTMLElement) {
          tab.classList.toggle('active', tab.dataset.tabname === name)
        }
      }
    } else if (child.classList.contains('mdbook-tab-content')) {
      child.classList.toggle('hidden', child.dataset.tabname !== name)
    }
  }

  return true
}

/**
 * The `platform` tab label of the reader's operating system, or null.
 *
 * @returns {string | null}
 */
const detectPlatform = () => {
  const ua = navigator.userAgent
  const hint = navigator.userAgentData?.platform ?? ''
  if (/iPhone|iPad|iPod/.test(ua)) return 'iOS'
  if (/Macintosh/.test(ua) && navigator.maxTouchPoints > 1) return 'iOS'
  if (/Android/.test(ua) || hint === 'Android') return 'Android'
  if (/CrOS/.test(ua) || hint === 'Chrome OS') return 'ChromeOS'
  if (/Windows/.test(ua) || hint === 'Windows') return 'Windows'
  if (/Macintosh|Mac OS X/.test(ua) || hint === 'macOS') return 'Mac'
  if (/Linux|X11/.test(ua) || hint === 'Linux') return 'Linux'
  return null
}

/**
 * Switch `container` to the tab whose label names `platform`, alone or as one
 * part of a combined label such as `Android / Graphene`.
 *
 * @param {Element} container
 * @param {string} platform
 */
const changeToPlatform = (container, platform) => {
  for (const tab of container.querySelectorAll(
    ':scope > .mdbook-tabs > .mdbook-tab',
  )) {
    const name = tab instanceof HTMLElement ? tab.dataset.tabname : undefined
    if (name && name.split(' / ').includes(platform)) {
      changeTab(container, name)
      return
    }
  }
}

/**
 * Set the URL query param of the tab group `global` to the tab `name`.
 *
 * @param {string} global
 * @param {string} name
 */
const setTabUrlParam = (global, name) => {
  const params = new URLSearchParams(window.location.search)
  params.set(global, name)
  history.replaceState(
    null,
    '',
    window.location.pathname + '?' + params.toString() + window.location.hash,
  )
}

document.addEventListener('DOMContentLoaded', () => {
  for (const tab of document.querySelectorAll('.mdbook-tab')) {
    tab.addEventListener('click', () => {
      if (
        !(tab instanceof HTMLElement) ||
        !tab.parentElement ||
        !tab.parentElement.parentElement
      ) {
        return
      }

      const container = tab.parentElement.parentElement
      const name = tab.dataset.tabname
      const global = container.dataset.tabglobal

      changeTab(container, name)

      if (global) {
        localStorage.setItem(`mdbook-tabs-${global}`, name)

        for (const globalContainer of document.querySelectorAll(
          `.mdbook-tabs-container[data-tabglobal="${global}"]`,
        )) {
          changeTab(globalContainer, name)
        }

        setTabUrlParam(global, name)
      }
    })
  }

  const params = new URLSearchParams(window.location.search)
  const platform = detectPlatform()

  for (const container of document.querySelectorAll(
    '.mdbook-tabs-container[data-tabglobal]',
  )) {
    const global = container.dataset.tabglobal
    const key = `mdbook-tabs-${global}`
    const linked = params.get(global)
    if (linked && changeTab(container, linked)) {
      localStorage.setItem(key, linked)
      continue
    }
    const stored = localStorage.getItem(key)
    if (stored && changeTab(container, stored)) continue
    if (global === 'platform' && platform) changeToPlatform(container, platform)
  }
})
