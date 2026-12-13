import { renderToStaticMarkup } from 'react-dom/server'
import type { ReactNode } from 'react'
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest'

const { rootRender, i18nLoaded, appLoaded, installInterceptor } = vi.hoisted(() => ({
  rootRender: vi.fn<(node: ReactNode) => void>(),
  i18nLoaded: vi.fn<(displayName: string) => void>(),
  appLoaded: vi.fn(),
  installInterceptor: vi.fn(),
}))

vi.mock('react-dom/client', () => ({ createRoot: () => ({ render: rootRender }) }))
vi.mock('@/shared/api/sessionLifecycle', () => ({
  installBrowserApiInterceptors: installInterceptor,
}))
vi.mock('./App.tsx', () => {
  appLoaded()
  return { default: () => <div>Application loaded</div> }
})
vi.mock('@/shared/i18n', async () => {
  const { getBranding } = await import('./branding')
  i18nLoaded(getBranding().displayName)
  return { default: { t: (key: string) => key } }
})

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((settle) => {
    resolve = settle
  })
  return { promise, resolve }
}

// The entrypoint owns top-level startup, so consume its import before the next
// test even when this one fails. Cleanup still waits for that import (and lets
// its rejection surface) after releasing a held branding response.
function startEntrypoint(release: () => void = () => {}) {
  const startup = import('./main')
  onTestFinished(async () => {
    release()
    try {
      await startup
    } finally {
      vi.unstubAllGlobals()
      vi.unstubAllEnvs()
      vi.restoreAllMocks()
    }
  })
  return startup
}

beforeEach(() => {
  vi.resetModules()
  vi.clearAllMocks()
  vi.stubEnv('VITE_ENABLE_MOCKS', 'false')
  vi.stubGlobal('requestIdleCallback', vi.fn())
  document.body.innerHTML = '<div id="root"></div>'
})

describe('entrypoint branding startup order', () => {
  it('initializes deployment branding before evaluating i18n and App or rendering', async () => {
    const response = deferred<Response>()
    const called = deferred<void>()
    const fetchMock = vi.fn(() => {
      called.resolve()
      return response.promise
    })
    vi.stubGlobal('fetch', fetchMock)
    const startup = startEntrypoint(() => response.resolve(Response.json({})))
    await Promise.race([called.promise, startup])
    expect(fetchMock).toHaveBeenCalledOnce()
    expect(rootRender).not.toHaveBeenCalled()
    expect(i18nLoaded).not.toHaveBeenCalled()
    expect(appLoaded).not.toHaveBeenCalled()
    expect(installInterceptor).toHaveBeenCalledOnce()

    response.resolve(Response.json({ displayName: 'Deployment Knowledge' }))
    await startup
    expect(i18nLoaded).toHaveBeenCalledWith('Deployment Knowledge')
    expect(rootRender).toHaveBeenCalledOnce()
    expect(renderToStaticMarkup(rootRender.mock.calls[0]?.[0])).toContain('Application loaded')
    expect(document.title).toBe('Deployment Knowledge')
  })

  it('blocks App on invalid config, shows localized error UI, and does not log raw input', async () => {
    vi.stubGlobal(
      'fetch',
      vi
        .fn()
        .mockResolvedValue(
          Response.json({ displayName: 'Rejected', logoUrl: 'javascript:alert(1)' }),
        ),
    )
    const error = vi.spyOn(console, 'error').mockImplementation(() => {})
    const startup = startEntrypoint()
    await startup
    expect(appLoaded).not.toHaveBeenCalled()
    expect(rootRender).toHaveBeenCalledOnce()
    const markup = renderToStaticMarkup(rootRender.mock.calls[0]?.[0])
    expect(markup).toContain('common.rootErrorTitle')
    expect(markup).toContain('common.rootErrorDescription')
    expect(error).toHaveBeenCalledExactlyOnceWith(
      'Frontend branding configuration failed. Check /branding.json and reload.',
    )
  })
})
