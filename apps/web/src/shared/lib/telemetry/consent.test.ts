import { beforeEach, describe, expect, it, vi } from 'vitest'

import {
  isTelemetryAllowed,
  readTelemetryConsent,
  resetTelemetryConsentForTests,
  setTelemetryEnabled,
  subscribeTelemetryConsent,
} from './consent'

describe('telemetry deployment flag', () => {
  beforeEach(() => {
    resetTelemetryConsentForTests()
  })

  it('stays unset until the deployment flag is provided', () => {
    expect(readTelemetryConsent()).toBe('unset')
    expect(isTelemetryAllowed()).toBe(false)
  })

  it('grants telemetry when enabled and notifies subscribers', () => {
    const listener = vi.fn()
    const unsubscribe = subscribeTelemetryConsent(listener)

    setTelemetryEnabled(true)
    expect(readTelemetryConsent()).toBe('granted')
    expect(isTelemetryAllowed()).toBe(true)
    expect(listener).toHaveBeenCalledWith('granted')

    setTelemetryEnabled(false)
    expect(readTelemetryConsent()).toBe('denied')
    expect(isTelemetryAllowed()).toBe(false)
    expect(listener).toHaveBeenCalledWith('denied')

    unsubscribe()
  })
})
