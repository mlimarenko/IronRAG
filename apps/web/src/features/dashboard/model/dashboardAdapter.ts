import type { DashboardSurface } from '@/shared/api'

type DashboardAttentionSeverity = 'info' | 'warning' | 'error'

export type DashboardReadinessPresentation = {
  labelKey:
    | 'dashboard.readyForSearch'
    | 'dashboard.preparingForSearch'
    | 'dashboard.emptyForSearch'
    | 'dashboard.reviewNeeded'
  tone: 'ready' | 'neutral' | 'sparse' | 'processing' | 'failed'
}

export type DashboardViewModel = {
  metrics: DashboardSurface['documentMetrics']
  graph: {
    status: DashboardSurface['graph']['status']
    nodes: number
    edges: number
    typedFactDocumentCount: number
  }
  attention: Array<{
    code: string
    routePath: string
    severity: DashboardAttentionSeverity
  }>
  recentDocuments: Array<{
    id: string
    fileName: string | null
    fileSize: number | null
    uploadedAt: string
    readiness: DashboardSurface['recentDocuments'][number]['readiness']
    progressPercent: number | null
    canRetry: boolean
  }>
  lastWebRun: {
    state: DashboardSurface['recentWebRuns'][number]['runState']
    processed: number
    queued: number
    lastActivityAt: string | null
  } | null
}

export function dashboardReadinessPresentation(
  readiness: DashboardSurface['recentDocuments'][number]['readiness'],
): DashboardReadinessPresentation {
  switch (readiness) {
    case 'graph_ready':
    case 'readable':
    case 'graph_sparse':
      return { labelKey: 'dashboard.readyForSearch', tone: 'ready' }
    case 'processing':
      return { labelKey: 'dashboard.preparingForSearch', tone: 'processing' }
    case 'empty':
      return { labelKey: 'dashboard.emptyForSearch', tone: 'neutral' }
    case 'failed':
      return { labelKey: 'dashboard.reviewNeeded', tone: 'failed' }
  }
}

// Coverage has its own scale. Only the graph can signal work in progress or stale data.
export function dashboardFactMapPresentation(
  ready: number,
  status: DashboardSurface['graph']['status'],
) {
  if (ready === 0) return null
  if (status === 'building' || status === 'rebuilding') {
    return { labelKey: 'dashboard.factMapBuilding', tone: 'processing' } as const
  }
  if (status === 'stale') {
    return { labelKey: 'dashboard.factMapBehind', tone: 'neutral' } as const
  }
  return null
}

export function dashboardWebRunTone(
  state: DashboardSurface['recentWebRuns'][number]['runState'],
): 'processing' | 'ready' | 'warning' | 'failed' | 'canceled' {
  switch (state) {
    case 'accepted':
    case 'discovering':
    case 'processing':
      return 'processing'
    case 'completed':
      return 'ready'
    case 'completed_partial':
      return 'warning'
    case 'failed':
      return 'failed'
    case 'canceled':
      return 'canceled'
  }
}

export function dashboardAdapter(surface: DashboardSurface): DashboardViewModel {
  const lastWebRun = surface.recentWebRuns[0]

  return {
    metrics: surface.documentMetrics,
    graph: {
      status: surface.graph.status,
      nodes: surface.graph.nodeCount,
      edges: surface.graph.edgeCount,
      typedFactDocumentCount: surface.graph.typedFactDocumentCount,
    },
    attention: surface.attention.map((item) => ({
      code: item.code,
      routePath: item.routePath,
      severity: item.level,
    })),
    recentDocuments: surface.recentDocuments.map((document) => ({
      id: document.id,
      fileName: document.fileName ?? null,
      fileSize: document.fileSize ?? null,
      uploadedAt: document.uploadedAt,
      readiness: document.readiness,
      progressPercent: document.progressPercent ?? null,
      canRetry: document.canRetry,
    })),
    lastWebRun: lastWebRun
      ? {
          state: lastWebRun.runState,
          processed: lastWebRun.counts.processed,
          queued: lastWebRun.counts.queued,
          lastActivityAt: lastWebRun.lastActivityAt ?? null,
        }
      : null,
  }
}
