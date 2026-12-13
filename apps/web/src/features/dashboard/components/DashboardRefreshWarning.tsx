import { useEffect, useState } from 'react'

import { DASHBOARD_STALE_WARNING_DELAY_MS } from '../model/dashboardPolling'

/**
 * A single failed poll is a background event, not a reason to flash an error
 * banner over readable data. Keep the previous values visible and only tell the
 * operator when refresh has been failing for a sustained period. Unmounting on
 * recovery clears the timer and the notice.
 */
export function DashboardRefreshWarning({ label }: Readonly<{ label: string }>) {
  const [visible, setVisible] = useState(false)
  useEffect(() => {
    const timer = window.setTimeout(() => setVisible(true), DASHBOARD_STALE_WARNING_DELAY_MS)
    return () => window.clearTimeout(timer)
  }, [])
  return visible ? <output className="dashboard-refresh-warning">{label}</output> : null
}
