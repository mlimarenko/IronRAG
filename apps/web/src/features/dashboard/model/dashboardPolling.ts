/**
 * Dashboard refresh policy. Idle dashboards do not need a refresh every few
 * seconds; a failed poll backs off so a degraded API is not hammered by every
 * open tab. A successful poll resets the failure count.
 */
export const DASHBOARD_POLL_INTERVAL_MS = 15_000
const DASHBOARD_RETRY_POLL_INTERVAL_MS = 30_000
const DASHBOARD_MAX_POLL_INTERVAL_MS = 60_000
export const DASHBOARD_STALE_WARNING_DELAY_MS = 30_000

export function dashboardPollInterval(fetchFailureCount: number): number {
  if (fetchFailureCount <= 0) return DASHBOARD_POLL_INTERVAL_MS
  const doubled = DASHBOARD_RETRY_POLL_INTERVAL_MS * 2 ** Math.min(fetchFailureCount - 1, 1)
  return Math.min(doubled, DASHBOARD_MAX_POLL_INTERVAL_MS)
}
