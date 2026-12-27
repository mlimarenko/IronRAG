/**
 * Deployment-controlled browser telemetry gate.
 *
 * Self-hosted deployments collect browser telemetry by default when an OTLP
 * endpoint is configured. Operators can disable it with
 * `IRONRAG_TELEMETRY_ENABLED=false`; no user-facing consent banner or account
 * preference is used.
 */
export type TelemetryConsent = 'granted' | 'denied' | 'unset'

const TELEMETRY_CONSENT_CHANGED_EVENT = 'ironrag:telemetry-consent-changed'

let deploymentEnabled: boolean | null = null

function currentConsent(): TelemetryConsent {
  if (deploymentEnabled === null) return 'unset'
  return deploymentEnabled ? 'granted' : 'denied'
}

function notify(): void {
  window.dispatchEvent(
    new CustomEvent<TelemetryConsent>(TELEMETRY_CONSENT_CHANGED_EVENT, {
      detail: currentConsent(),
    }),
  )
}

export function setTelemetryEnabled(enabled: boolean): void {
  if (deploymentEnabled === enabled) return
  deploymentEnabled = enabled
  notify()
}

export function readTelemetryConsent(): TelemetryConsent {
  return currentConsent()
}

export function isTelemetryAllowed(): boolean {
  return deploymentEnabled === true
}

export function subscribeTelemetryConsent(
  listener: (consent: TelemetryConsent) => void,
): () => void {
  const handler = (event: Event) => {
    listener((event as CustomEvent<TelemetryConsent>).detail)
  }
  window.addEventListener(TELEMETRY_CONSENT_CHANGED_EVENT, handler)
  return () => {
    window.removeEventListener(TELEMETRY_CONSENT_CHANGED_EVENT, handler)
  }
}

export function resetTelemetryConsentForTests(): void {
  deploymentEnabled = null
}
