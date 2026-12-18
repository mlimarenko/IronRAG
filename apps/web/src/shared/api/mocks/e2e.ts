import { delay, http, HttpResponse, type HttpHandler } from 'msw'
import type { Branding } from '@/app/branding'

import type {
  AdminLibraryPageResponse,
  AuditEventResponse,
  AuditSearchHintsInput,
  AdminLibraryFacetValue,
  AdminLibrarySearchHints,
  AsyncOperationDetailResponse,
  BatchCancelResponse,
  BatchDocumentOperationAcceptedResponse,
  CatalogLibraryResponse,
  IngestQueueItemResponse,
  AiAccountResponse,
  AiBindingResponse,
  AssistantSessionListItem,
  AssistantHydratedConversation,
  AssistantSystemPromptResponse,
  ContentDocumentDetailResponse,
  ContentDocumentListItem,
  ContentRevision,
  DeliveryAttemptResponse,
  DocumentReadiness,
  DocumentStatus,
  DocumentListPageResponse,
  DeploymentReadinessSnapshot,
  GetLibraryDashboardResponse,
  KnowledgeEntityDetailResponse,
  LibraryCostSummary,
  ListQuerySessionsResponse,
  GetIamSessionResponse,
  ModelCatalogEntryResponse,
  McpCapabilitySnapshot,
  PatchDocumentMetadataRequest,
  ProviderCatalogEntryResponse,
  ShellViewer,
  SubscriptionResponse,
  TokenResponse,
  UserAccessResponse,
  UserResponse,
  WebDiscoveredPage,
  WebIngestRun,
  WorkspaceCostSummary,
} from '../generated'
import { iamSession, opsLibraryDashboard, shellViewerFixture } from './fixtures'
import { documentGridFacets, documentGridPage } from './document-grid'

type SessionResolvePayload = {
  bootstrapStatus: { setupRequired: boolean }
  locale: 'en'
  me: {
    principal: { displayLabel: string; id: string }
    user: { displayName: string; login: string }
  } | null
  message: string | null
  mode: 'authenticated' | 'guest'
  session: { expiresAt: string; id: string } | null
  shellBootstrap: {
    activeWorkspaceId?: string
    activeLibraryId?: string
    libraries: Array<{
      id: string
      ingestionReady: boolean
      missingBindingPurposes: string[]
      name: string
      slug: string
      workspaceId: string
    }>
    // The shell reads its coarse role from `viewer`; without it every mocked
    // session resolves to `viewer`, and the administration routes render the
    // no-access screen instead of the page under test.
    viewer: ShellViewer
    workspaces: Array<{ id: string; name: string; slug: string }>
  } | null
}

/**
 * A single revision available for download in the E2E documents-inspector
 * flow. `body` is the exact byte content served back for that revision — it
 * must differ across revisions and from the current document's `body` so a
 * test can prove a download picked the right one instead of always falling
 * back to the current source.
 */
type DocumentsMockRevision = {
  id: string
  revisionNumber: number
  body: string
  mimeType?: string
  documentHint?: string | null
  languageCode?: string
  contentSourceKind?: string
  createdAt?: string
}

export type DocumentsMockConfig = {
  libraryId?: string
  items?: ContentDocumentListItem[]
  costSummaries?: {
    library: LibraryCostSummary
    workspace: WorkspaceCostSummary
  }
  document: {
    id: string
    fileName: string | null
    fileType?: string
    mimeType?: string
    body: string
    failureCode?: string
    readiness?: DocumentReadiness
    status?: DocumentStatus
    /** Fixture inventory, deliberately not a field in the document wire model. */
    vectorGap?: boolean
    graphGap?: boolean
  }
  revisions: DocumentsMockRevision[]
  /** A revision id that 404s with a problem+json body, for the "revision no longer available" case. */
  unavailableRevisionId?: string
  hintConflict?: {
    code: 'visibility_binding_conflict' | 'conflicting_mutation' | 'not_found'
    currentHint: string
  }
  textConflict?: { currentHint: string | null }
  reprocessFailure?: { status: number; body: Record<string, unknown> }
  batchCancel?: BatchCancelResponse
  batchOperation?: {
    accepted: BatchDocumentOperationAcceptedResponse
    operation: AsyncOperationDetailResponse
  }
  /**
   * The document upload answer. A delay makes the queue's pending row
   * observable before a problem+json failure with its actionable guidance.
   */
  upload?: {
    delayMs?: number
    failure?: { status: number; body: Record<string, unknown> }
  }
}

export type AiMockConfig = {
  /** Provider catalog rows; must satisfy `parseProviderCatalogResponse`. */
  providers?: ProviderCatalogEntryResponse[]
  /** Model catalog rows; must satisfy `parseModelCatalogResponse`. */
  models?: ModelCatalogEntryResponse[]
  /**
   * Model detail rows served by `GET /v1/ai/models/{id}`; defaults to
   * `models`. A distinct card lets a scenario prove the save reads the current
   * record instead of the list snapshot the dialog opened with.
   */
  modelDetails?: ModelCatalogEntryResponse[]
  accounts?: AiAccountResponse[]
  /** Returned per `scopeKind`: the bindings handlers filter by the query. */
  bindings?: AiBindingResponse[]
}

export type BrowserMockConfig = {
  graphNdjson?: string
  graphEntity?: KnowledgeEntityDetailResponse
  libraries?: CatalogLibraryResponse[]
  /** Full authorized catalog when the shell should expose only a smaller sample. */
  catalogLibraries?: CatalogLibraryResponse[]
  /** Delay later catalog pages so loading states stay observable. */
  catalogPageDelayMs?: number
  workspaces?: NonNullable<SessionResolvePayload['shellBootstrap']>['workspaces']
  /** Workspaces the create dialog may offer; defaults to the shell's own list. */
  catalogWorkspaces?: NonNullable<SessionResolvePayload['shellBootstrap']>['workspaces']
  catalogWorkspaceRefetchError?: boolean
  libraryCreation?: CatalogLibraryResponse
  branding?: Partial<Branding>
  tokens?: TokenResponse[]
  webhooks?: SubscriptionResponse[]
  webhookAttempts?: DeliveryAttemptResponse[]
  audit?: {
    items: AuditEventResponse[]
  }
  libraryQueue?: {
    libraries: AdminLibraryPageResponse
    catalog: CatalogLibraryResponse[]
    items: IngestQueueItemResponse[]
  }
  authenticated?: boolean
  viewer?: ShellViewer
  bootstrapRequired?: boolean
  dashboard?: GetLibraryDashboardResponse
  dashboardDenial?: { libraryId: string; status: 401 | 403; afterFirstRead?: boolean }
  dashboardPollDelayMs?: number
  documents?: DocumentsMockConfig
  webIngest?: { run: WebIngestRun; pages: WebDiscoveredPage[] }
  ai?: AiMockConfig
  queryConversations?: Record<string, AssistantHydratedConversation>
  querySessionCreation?: 'unavailable' | AssistantSessionListItem
  querySessions?: AssistantSessionListItem[]
  queryTurn?:
    | {
        kind: 'stream'
        acceptedExecutionId?: string
        frame?: string
        executionReadback?: Record<string, unknown>
        /** Keeps the turn POST unanswered until the test releases it. */
        holdUntilReleased?: boolean
      }
    | { kind: 'temporarily-unavailable' }
  session?: GetIamSessionResponse
  users?: UserResponse[]
  userAccess?: UserAccessResponse
  /** Initial account telemetry preference for the mocked browser session. */
  telemetryConsent?: 'granted' | 'denied' | null
}

declare global {
  interface Window {
    __IRONRAG_E2E_MOCKS__?: BrowserMockConfig
    __IRONRAG_MSW_READY__?: boolean
    __IRONRAG_RELEASE_QUERY_TURN__: (() => void) | undefined
  }
}

const WORKSPACE_ID = 'workspace-alpha'
const LIBRARY_ID = 'library-demo-1'

function resolveSessionPayload(
  authenticated: boolean,
  session: GetIamSessionResponse,
  bootstrapRequired: boolean,
  libraries: BrowserMockConfig['libraries'],
  workspaces: BrowserMockConfig['workspaces'],
  viewer: ShellViewer = shellViewerFixture,
  pinned?: CatalogLibraryResponse,
): SessionResolvePayload {
  if (!authenticated) {
    return {
      bootstrapStatus: { setupRequired: bootstrapRequired },
      locale: 'en',
      me: null,
      message: null,
      mode: 'guest',
      session: null,
      shellBootstrap: null,
    }
  }

  return {
    bootstrapStatus: { setupRequired: false },
    locale: 'en',
    me: {
      principal: {
        displayLabel: session.user.displayName,
        id: session.user.principalId,
      },
      user: {
        displayName: session.user.displayName,
        login: session.user.login,
      },
    },
    message: null,
    mode: 'authenticated',
    session: {
      expiresAt: session.expiresAt,
      id: session.sessionId,
    },
    shellBootstrap: {
      ...(pinned ? { activeWorkspaceId: pinned.workspaceId, activeLibraryId: pinned.id } : {}),
      libraries: libraries?.map((library) => ({
        id: library.id,
        name: library.displayName,
        slug: library.slug,
        workspaceId: library.workspaceId,
        ingestionReady: library.ingestionReadiness.ready,
        missingBindingPurposes: library.runtimeReadiness.missingBindingPurposes,
      })) ?? [
        {
          id: LIBRARY_ID,
          ingestionReady: true,
          missingBindingPurposes: [],
          name: 'Default Library',
          slug: 'default-library',
          workspaceId: WORKSPACE_ID,
        },
      ],
      viewer: { ...viewer, principalId: session.user.principalId },
      workspaces: workspaces ?? [
        {
          id: WORKSPACE_ID,
          name: 'Default Workspace',
          slug: 'default',
        },
      ],
    },
  }
}

function buildDocumentListItem(
  documents: DocumentsMockConfig,
  libraryId: string,
): ContentDocumentListItem {
  return {
    cost: '0.00',
    costCurrencyCode: 'USD',
    documentState: 'active',
    externalKey: documents.document.id,
    failureCode: documents.document.failureCode ?? null,
    fileName: documents.document.fileName,
    fileSize: documents.document.fileName === null ? null : documents.document.body.length,
    fileType: documents.document.fileName === null ? null : (documents.document.fileType ?? null),
    id: documents.document.id,
    libraryId,
    readableRevisionId: null,
    readiness: documents.document.readiness ?? 'graph_ready',
    retryable: false,
    status: documents.document.status ?? 'ready',
    uploadedAt: '2026-08-20T09:00:00.000Z',
    visibilityIntentId: null,
    workspaceId: WORKSPACE_ID,
  }
}

function buildDocumentDetail(
  documents: DocumentsMockConfig,
  libraryId: string,
): ContentDocumentDetailResponse {
  const activeRevision =
    buildRevisionRows(documents, libraryId).sort(
      (left, right) => right.revision_number - left.revision_number,
    )[0] ?? null
  return {
    activeRevision,
    document: {
      created_at: '2026-08-20T09:00:00.000Z',
      document_state: 'active',
      external_key: documents.document.id,
      id: documents.document.id,
      library_id: libraryId,
      workspace_id: WORKSPACE_ID,
    },
    fileName: documents.document.fileName,
    head: activeRevision && {
      active_revision_id: activeRevision.id,
      readable_revision_id: activeRevision.id,
      document_id: activeRevision.document_id,
      head_updated_at: activeRevision.created_at,
    },
    pipeline: {},
    sourceAccess: activeRevision && {
      kind: 'stored_document',
      href: `/v1/content/documents/${documents.document.id}/source?revisionId=${activeRevision.id}`,
    },
  }
}

function buildRevisionRows(documents: DocumentsMockConfig, libraryId: string): ContentRevision[] {
  return documents.revisions.map((revision) => ({
    byte_size: revision.body.length,
    checksum: `sha256:${revision.id}`,
    content_source_kind: revision.contentSourceKind ?? 'upload',
    created_at: revision.createdAt ?? '2026-08-20T09:00:00.000Z',
    document_hint: revision.documentHint ?? null,
    document_id: documents.document.id,
    id: revision.id,
    language_code: revision.languageCode ?? null,
    library_id: libraryId,
    mime_type: revision.mimeType ?? 'text/plain',
    revision_number: revision.revisionNumber,
    storage_key: `uploads/${revision.id}`,
    workspace_id: WORKSPACE_ID,
  }))
}

function documentIdScopeError(query: URLSearchParams) {
  const ids = query.get('ids')
  if (ids === null || ids.split(',').some((id) => id.trim())) return null
  return HttpResponse.json(
    { title: 'Bad Request', status: 400, detail: 'ids filter must name at least one document' },
    { status: 400 },
  )
}

function createDocumentsHandlers(documents: DocumentsMockConfig | undefined): HttpHandler[] {
  if (!documents) return []
  const libraryId = documents.libraryId ?? LIBRARY_ID
  const { batchCancel, batchOperation } = documents
  const reprocessFailure = documents.reprocessFailure
  const textConflict = documents.textConflict
  const currentRevision = () => {
    const { activeRevision } = buildDocumentDetail(documents, libraryId)
    return documents.revisions.find((item) => item.id === activeRevision?.id)
  }

  return [
    ...(reprocessFailure
      ? [
          http.post(`/v1/content/documents/${documents.document.id}/reprocess`, () =>
            HttpResponse.json(reprocessFailure.body, {
              status: reprocessFailure.status,
              headers: { 'Content-Type': 'application/problem+json' },
            }),
          ),
        ]
      : []),
    ...(batchCancel
      ? [http.post('/v1/content/documents/batch-cancel', () => HttpResponse.json(batchCancel))]
      : []),
    ...(batchOperation
      ? [
          http.post(
            batchOperation.operation.operationKind === 'batch_delete_documents'
              ? '/v1/content/documents/batch-delete'
              : '/v1/content/documents/batch-reprocess',
            () => HttpResponse.json(batchOperation.accepted, { status: 202 }),
          ),
          http.get(`/v1/ops/operations/${batchOperation.operation.id}`, () =>
            HttpResponse.json(batchOperation.operation),
          ),
        ]
      : []),
    http.get('/v1/content/libraries/:libraryId/documents', ({ request }) => {
      const item = buildDocumentListItem(documents, libraryId)
      const query = new URL(request.url).searchParams
      const scopeError = documentIdScopeError(query)
      if (scopeError) return scopeError
      if (documents.items) return HttpResponse.json(documentGridPage(documents.items, query))
      const indexing = query.get('indexing')
      const graphGap = documents.document.graphGap ?? item.readiness !== 'graph_ready'
      const matchesIndexing =
        !indexing ||
        (item.status === 'ready' &&
          ((indexing === 'vector_gap' && documents.document.vectorGap === true) ||
            (indexing === 'graph_gap' && graphGap) ||
            (indexing === 'graph_ready' && !graphGap)))
      const statuses = query.get('status')?.split(',')
      const ids = query.get('ids')?.split(',')
      const items =
        matchesIndexing &&
        (!statuses || statuses.includes(item.status)) &&
        (!ids || ids.includes(item.id))
          ? [item]
          : []
      return HttpResponse.json({
        items,
        snapshotAt: query.get('snapshotAt') ?? '2026-10-01T12:00:00.000Z',
        nextCursor: null,
        statusCounts: {
          canceled: 0,
          empty: 0,
          failed: 0,
          processing: 0,
          paused: 0,
          pendingMaterialization: 0,
          queued: 0,
          readable: item.readableRevisionId ? 1 : 0,
          ready: 0,
          total: 1,
          [item.status === 'pending_materialization' ? 'pendingMaterialization' : item.status]: 1,
        },
        totalCount: items.length,
        costRollupFreshness: 'current',
        scopePending: false,
      } satisfies DocumentListPageResponse)
    }),
    // The queue scenario: the upload answer is delayed, then either fails with
    // problem+json guidance or creates the document.
    http.post('/v1/content/libraries/:libraryId/documents', async () => {
      const upload = documents.upload
      if (upload?.delayMs) await delay(upload.delayMs)
      if (upload?.failure) {
        return HttpResponse.json(upload.failure.body, { status: upload.failure.status })
      }
      return HttpResponse.json(
        {
          document: buildDocumentDetail(documents, libraryId),
          mutation: { items: [], mutation: {}, visibilityIntentId: null },
        },
        { status: 201 },
      )
    }),
    http.get('/v1/content/libraries/:libraryId/documents/facets', ({ request }) => {
      const query = new URL(request.url).searchParams
      const scopeError = documentIdScopeError(query)
      if (scopeError) return scopeError
      return HttpResponse.json(
        documentGridFacets(documents.items ?? [buildDocumentListItem(documents, libraryId)], query),
      )
    }),
    http.get('/v1/content/documents/:documentId', ({ params }) => {
      if (String(params.documentId) !== documents.document.id) {
        const row = documents.items?.find((item) => item.id === params.documentId)
        if (!row) return HttpResponse.json({ message: 'document not found' }, { status: 404 })
        const document = { id: row.id, fileName: row.fileName, body: '' }
        return HttpResponse.json(buildDocumentDetail({ document, revisions: [] }, libraryId))
      }
      return HttpResponse.json(buildDocumentDetail(documents, libraryId))
    }),
    http.patch(`/v1/content/documents/${documents.document.id}`, async ({ request }) => {
      const { documentHint, base } = (await request.json()) as PatchDocumentMetadataRequest
      if (
        documentHint === undefined ||
        (base && (!base.revisionId || base.documentHint === undefined))
      ) {
        return new HttpResponse(null, { status: 422 })
      }
      const revision = currentRevision()
      if (!revision) return new HttpResponse(null, { status: 404 })
      if (documents.hintConflict) {
        const { code, currentHint } = documents.hintConflict
        revision.documentHint = currentHint
        return HttpResponse.json(
          { code, detail: 'CANARY-RAW-BACKEND-DETAIL' },
          { status: code === 'not_found' ? 404 : 409 },
        )
      }
      if (
        base &&
        (base.revisionId !== revision.id || base.documentHint !== (revision.documentHint ?? null))
      ) {
        return HttpResponse.json({ code: 'visibility_binding_conflict' }, { status: 409 })
      }
      revision.documentHint = documentHint?.trim() || null
      return HttpResponse.json(buildDocumentDetail(documents, libraryId))
    }),
    ...(textConflict
      ? [
          http.post(`/v1/content/documents/${documents.document.id}/revisions`, () => {
            const revision = currentRevision()
            if (revision) revision.documentHint = textConflict.currentHint
            return HttpResponse.json(
              { code: 'visibility_binding_conflict', detail: 'CANARY-RAW-BACKEND-DETAIL' },
              { status: 409 },
            )
          }),
        ]
      : []),
    http.get('/v1/content/documents/:documentId/revisions', ({ params }) => {
      if (String(params.documentId) !== documents.document.id) return HttpResponse.json([])
      return HttpResponse.json(buildRevisionRows(documents, libraryId))
    }),
    http.get('/v1/content/documents/:documentId/source', ({ params, request }) => {
      if (String(params.documentId) !== documents.document.id) {
        return new HttpResponse(null, { status: 404 })
      }
      const revisionId = new URL(request.url).searchParams.get('revisionId')
      if (revisionId && revisionId === documents.unavailableRevisionId) {
        // Mirrors the backend's RFC 9457 problem+json shape (see
        // `apps/api/src/interfaces/http/router_support/problem_response.rs`).
        // `detail` carries a canary string: the frontend must never surface
        // it directly, only the localized fallback toast.
        return HttpResponse.json(
          {
            type: 'about:blank',
            title: 'Not Found',
            status: 404,
            detail: 'CANARY-RAW-BACKEND-DETAIL-DO-NOT-DISPLAY',
            code: 'revision_not_found',
            request_id: 'req-e2e-canary',
          },
          { status: 404 },
        )
      }
      if (!revisionId) {
        return new HttpResponse(documents.document.body, {
          headers: { 'Content-Type': documents.document.mimeType ?? 'text/plain' },
        })
      }
      const revision = documents.revisions.find((item) => item.id === revisionId)
      if (!revision) return new HttpResponse(null, { status: 404 })
      return new HttpResponse(revision.body, {
        headers: { 'Content-Type': revision.mimeType ?? 'text/plain' },
      })
    }),
    // `CostCell` always renders (only CSS-hides the strip when nothing was
    // spent) and passes `costCoverage`/`currencyCode` straight into
    // `Intl.NumberFormat`; the generated `{}` fallback for these two
    // endpoints leaves `currencyCode` undefined and throws. `unknown`
    // coverage short-circuits `formatCost` before it touches `currencyCode`.
    http.get('/v1/billing/libraries/:libraryId/cost-summary', () =>
      HttpResponse.json(
        documents.costSummaries?.library ??
          ({
            costCoverage: 'unknown',
            costRollupFreshness: 'current',
            currencyCode: 'USD',
            documentCount: 1,
            providerCallCount: 0,
            totalCost: '0',
            unpricedProviderCallCount: 0,
          } satisfies LibraryCostSummary),
      ),
    ),
    http.get('/v1/billing/workspaces/:workspaceId/cost-summary', () =>
      HttpResponse.json(
        documents.costSummaries?.workspace ??
          ({
            costCoverage: 'unknown',
            costRollupFreshness: 'current',
            currencyCode: 'USD',
            documentCount: 1,
            libraryCount: 1,
            providerCallCount: 0,
            totalCost: '0',
            unpricedProviderCallCount: 0,
          } satisfies WorkspaceCostSummary),
      ),
    ),
  ]
}

/**
 * Handlers for the AI administration endpoints the bindings screen reads.
 *
 * The list endpoints share one path and differ only by the `scopeKind` query
 * parameter, so the bindings handler filters by it: returning the same rows for
 * every scope would make the library-scope screen look like it already held a
 * local binding and hide the "Override" action under test.
 */
function createAiHandlers(ai: AiMockConfig | undefined): HttpHandler[] {
  if (!ai) return []
  const providers = ai.providers ?? []
  const models = ai.models ?? []
  const modelDetails = ai.modelDetails ?? models
  const accounts = ai.accounts ?? []
  const bindings = ai.bindings ?? []

  function detail<T extends { id: string }>(rows: T[], id: unknown) {
    const row = rows.find((entry) => entry.id === id)
    return row ? HttpResponse.json(row) : new HttpResponse(null, { status: 404 })
  }

  return [
    http.get('/v1/ai/providers', () => HttpResponse.json(providers)),
    http.get('/v1/ai/providers/:id', ({ params }) => detail(providers, params.id)),
    http.get('/v1/ai/models', () => HttpResponse.json(models)),
    http.get('/v1/ai/models/:id', ({ params }) => detail(modelDetails, params.id)),
    http.patch('/v1/ai/models/:modelId', async ({ params, request }) => {
      const model = models.find((entry) => entry.id === params.modelId)
      if (!model) return HttpResponse.json({ title: 'Model not found' }, { status: 404 })
      Object.assign(model, await request.json())
      return HttpResponse.json(model)
    }),
    http.get('/v1/ai/accounts', () => HttpResponse.json(accounts)),
    http.get('/v1/ai/accounts/:id', ({ params }) => detail(accounts, params.id)),
    http.get('/v1/ai/bindings/:id', ({ params }) => detail(bindings, params.id)),
    http.get('/v1/ai/bindings', ({ request }) => {
      const scopeKind = new URL(request.url).searchParams.get('scopeKind')
      return HttpResponse.json(
        scopeKind ? bindings.filter((binding) => binding.scopeKind === scopeKind) : bindings,
      )
    }),
    http.patch('/v1/ai/bindings/:bindingId', async ({ params, request }) => {
      const binding = bindings.find((entry) => entry.id === params.bindingId)
      if (!binding) return new HttpResponse(null, { status: 404 })
      Object.assign(binding, await request.json())
      return HttpResponse.json(binding)
    }),
  ]
}

function createTokenHandlers(initial: TokenResponse[] | undefined): HttpHandler[] {
  if (!initial) return []
  const tokens = initial.slice()
  return [
    http.get('/v1/iam/tokens', ({ request }) => {
      const workspaceId = new URL(request.url).searchParams.get('workspaceId')
      return HttpResponse.json(
        tokens.filter((token) => !workspaceId || token.scope.workspace?.id === workspaceId),
      )
    }),
    http.get('/v1/iam/tokens/:tokenId', ({ params }) => {
      const token = tokens.find((item) => item.principalId === String(params.tokenId))
      return token
        ? HttpResponse.json(token)
        : HttpResponse.json({ title: 'Token not found', status: 404 }, { status: 404 })
    }),
    http.delete('/v1/iam/tokens/:tokenId', ({ params }) => {
      const index = tokens.findIndex((token) => token.principalId === params.tokenId)
      if (index < 0) return new HttpResponse(null, { status: 404 })
      tokens.splice(index, 1)
      return new HttpResponse(null, { status: 204 })
    }),
  ]
}

function createWebhookHandlers({
  webhooks: initial,
  webhookAttempts = [],
}: BrowserMockConfig): HttpHandler[] {
  if (!initial) return []
  const items = initial.slice()
  return [
    http.get('/v1/webhooks/workspaces/:workspaceId/subscriptions', ({ params }) =>
      HttpResponse.json({ items: items.filter((item) => item.workspaceId === params.workspaceId) }),
    ),
    http.get('/v1/webhooks/subscriptions/:subscriptionId', ({ params }) => {
      const hook = items.find((item) => item.id === params.subscriptionId)
      return hook ? HttpResponse.json(hook) : new HttpResponse(null, { status: 404 })
    }),
    http.get('/v1/webhooks/subscriptions/:subscriptionId/attempts', ({ params, request }) => {
      const query = new URL(request.url).searchParams
      const state = query.get('state')
      const offset = Number(query.get('cursor'))
      const end = offset + Number(query.get('limit'))
      const attempts = webhookAttempts.filter(
        (attempt) =>
          attempt.subscriptionId === params.subscriptionId &&
          (!state || attempt.deliveryState === state),
      )
      return HttpResponse.json({
        items: attempts.slice(offset, end),
        nextCursor: end < attempts.length ? String(end) : null,
      })
    }),
    http.delete('/v1/webhooks/subscriptions/:subscriptionId', ({ params }) => {
      const index = items.findIndex((item) => item.id === params.subscriptionId)
      if (index < 0) return new HttpResponse(null, { status: 404 })
      const item = items[index]!
      if (item.active) {
        items[index] = { ...item, active: false, deletionPending: true }
        return new HttpResponse(null, { status: 202 })
      }
      items.splice(index, 1)
      return new HttpResponse(null, { status: 204 })
    }),
  ]
}

/** Facet values a library column would compute, derived from the fixture rows. */
function libraryFacetValue(
  item: AdminLibraryPageResponse['items'][number],
  column: string,
): Omit<AdminLibraryFacetValue, 'count'> {
  if (column === 'cost') {
    const cost = item.costValue
    return cost
      ? {
          decimal: cost.amount,
          currencyCode: cost.currencyCode,
          coverage: cost.coverage,
          unpricedCallCount: cost.unpricedCallCount,
        }
      : {}
  }
  if (column === 'readiness') return { flag: item.ingestionReadiness.ready }
  if (column === 'library') return { text: item.displayName }
  if (column === 'workspace') return { text: item.workspace.displayName }
  if (column === 'lifecycle') return { text: item.lifecycleState }
  if (column === 'queue') return { number: item.queuedJobCount }
  if (column === 'documents') return { number: item.documentCount }
  if (column === 'calls' && item.costSummary) return { number: item.costSummary.providerCallCount }
  return {}
}

function libraryFacetValues(items: AdminLibraryPageResponse['items'], column: string) {
  const buckets = new Map<string, AdminLibraryFacetValue>()
  for (const item of items) {
    const value = libraryFacetValue(item, column)
    const key = JSON.stringify(value)
    const bucket = buckets.get(key)
    if (bucket) bucket.count += 1
    else buckets.set(key, { ...value, count: 1 })
  }
  return [...buckets.values()]
}

function libraryFacetMatches(value: AdminLibraryFacetValue, query: URLSearchParams): boolean {
  const raw = query.get('facetSearch')?.toLowerCase() ?? ''
  const hints = JSON.parse(query.get('facetSearchHints') ?? '{}') as AdminLibrarySearchHints
  if (!raw && Object.keys(hints).length === 0) return true
  const slots = [
    value.text,
    value.number,
    value.decimal,
    value.flag,
    value.currencyCode,
    value.coverage,
    value.unpricedCallCount,
  ]
  if (raw && slots.some((slot) => slot != null && String(slot).toLowerCase().includes(raw)))
    return true
  if (
    hints.unavailable &&
    value.text == null &&
    value.number == null &&
    value.decimal == null &&
    value.flag == null
  )
    return true
  if (value.number != null && hints.numbers?.includes(value.number)) return true
  if (value.flag != null && hints.readiness?.includes(value.flag)) return true
  if (value.text != null && hints.lifecycle?.includes(value.text)) return true
  return (
    value.decimal != null &&
    Boolean(
      hints.costs?.some(
        (term) =>
          (term.amount == null || term.amount === value.decimal) &&
          (term.currencyCode == null || term.currencyCode === value.currencyCode) &&
          (term.coverage == null || term.coverage === value.coverage) &&
          (term.unpricedCallCount == null || term.unpricedCallCount === value.unpricedCallCount),
      ),
    )
  )
}

function createCatalogHandlers(
  catalog: CatalogLibraryResponse[] | undefined,
  workspaces: BrowserMockConfig['workspaces'],
  creation: BrowserMockConfig['libraryCreation'],
  workspaceRefetchError: boolean,
  pageDelayMs: number,
): HttpHandler[] {
  if (!catalog) return []
  let hasReadWorkspaces = false
  return [
    ...(workspaces || creation || workspaceRefetchError
      ? [
          http.get('/v1/catalog/workspaces', () => {
            if (workspaceRefetchError && hasReadWorkspaces) {
              return HttpResponse.json({ code: 'service_unavailable' }, { status: 503 })
            }
            hasReadWorkspaces = true
            return HttpResponse.json(
              (workspaces ?? []).map(({ id, name, slug }) => ({
                id,
                displayName: name,
                slug,
                lifecycleState: 'active',
              })),
            )
          }),
        ]
      : []),
    ...(creation
      ? [
          http.post(
            '/v1/catalog/workspaces/:workspaceId/libraries',
            async ({ params, request }) => {
              const body = (await request.json()) as { displayName?: string }
              if (
                params.workspaceId !== creation.workspaceId ||
                body.displayName !== creation.displayName
              ) {
                return HttpResponse.json({ code: 'invalid_library' }, { status: 422 })
              }
              if (catalog.some(({ id }) => id === creation.id)) {
                return HttpResponse.json({ code: 'already_exists' }, { status: 409 })
              }
              catalog.push(creation)
              return HttpResponse.json(creation)
            },
          ),
        ]
      : []),
    http.get('/v1/catalog/workspaces/:workspaceId/libraries', async ({ params, request }) => {
      const query = new URL(request.url).searchParams
      const needle = (query.get('search') ?? '').toLowerCase()
      const items = catalog.filter(
        (library) =>
          library.workspaceId === params.workspaceId &&
          library.displayName.toLowerCase().includes(needle),
      )
      const offset = Number(query.get('offset') ?? 0)
      const requested = Number(query.get('limit') ?? 50)
      const limit = Math.min(Math.max(requested, 1), 100)
      if (offset > 0 && pageDelayMs > 0) await delay(pageDelayMs)
      return HttpResponse.json({
        items: items.slice(offset, offset + limit),
        totalCount: items.length,
        offset,
        limit,
      })
    }),
    http.get('/v1/catalog/libraries/:libraryId', ({ params }) => {
      const library = catalog.find((item) => item.id === String(params.libraryId))
      return library
        ? HttpResponse.json(library)
        : HttpResponse.json({ message: 'Library not found' }, { status: 404 })
    }),
  ]
}

function createLibraryQueueHandlers(fixture: BrowserMockConfig['libraryQueue']): HttpHandler[] {
  if (!fixture) return []
  return [
    http.get('/v1/admin/libraries', () => HttpResponse.json(fixture.libraries)),
    http.get('/v1/catalog/libraries/:libraryId/retrieval-config', ({ params }) => {
      const library = fixture.catalog.find(({ id }) => id === params.libraryId)
      return library
        ? HttpResponse.json(library.retrievalConfig)
        : new HttpResponse(null, { status: 404 })
    }),
    http.get('/v1/ingest/libraries/:libraryId/jobs', () => HttpResponse.json({ items: [] })),
    http.get('/v1/admin/libraries/facets', ({ request }) => {
      const query = new URL(request.url).searchParams
      const column = query.get('facetColumn') ?? 'library'
      return HttpResponse.json({
        column,
        values: libraryFacetValues(fixture.libraries.items, column).filter((value) =>
          libraryFacetMatches(value, query),
        ),
        nextCursor: null,
      })
    }),
    http.get('/v1/ingest/activity', () => {
      const active = fixture.items.filter((item) =>
        ['queued', 'leased', 'paused', 'running'].includes(item.queueState),
      )
      const runningItems = active.filter(
        (item) => item.queueState === 'leased' || item.queueState === 'running',
      )
      const stageCounts = new Map<string, number>()
      const libraries = new Map<
        string,
        { libraryId: string; libraryName: string; running: number; queued: number; paused: number }
      >()
      for (const item of active) {
        const library = libraries.get(item.libraryId) ?? {
          libraryId: item.libraryId,
          libraryName: item.libraryName,
          running: 0,
          queued: 0,
          paused: 0,
        }
        if (item.queueState === 'leased' || item.queueState === 'running') {
          library.running += 1
          const stage = item.currentStage ?? 'starting'
          stageCounts.set(stage, (stageCounts.get(stage) ?? 0) + 1)
        } else if (item.queueState === 'queued') {
          library.queued += 1
        } else {
          library.paused += 1
        }
        libraries.set(item.libraryId, library)
      }
      const summary = [...libraries.values()].sort(
        (left, right) => right.running - left.running || right.queued - left.queued,
      )
      const stages = [...stageCounts.entries()]
        .map(([stage, count]) => ({ stage, count }))
        .sort((left, right) => right.count - left.count || left.stage.localeCompare(right.stage))
      return HttpResponse.json({
        averageSecondsLast15Minutes: 134,
        completedLast15Minutes: 128,
        failedLast15Minutes: 0,
        generatedAt: '2026-12-07T01:20:00Z',
        libraries: summary.map((library) => ({
          ...library,
          stages: stages.filter((stage) =>
            runningItems.some(
              (item) => item.libraryId === library.libraryId && item.currentStage === stage.stage,
            ),
          ),
        })),
        oldestQueuedSeconds: active.some((item) => item.queueState === 'queued') ? 723 : null,
        paused: active.filter((item) => item.queueState === 'paused').length,
        queued: active.filter((item) => item.queueState === 'queued').length,
        running: runningItems.length,
        stages,
      })
    }),
    http.get('/v1/ingest/queue', ({ request }) => {
      const query = new URL(request.url).searchParams
      const items = fixture.items.filter(
        (item) =>
          (!query.get('libraryId') || item.libraryId === query.get('libraryId')) &&
          (!query.get('workspaceId') || item.workspaceId === query.get('workspaceId')),
      )
      return HttpResponse.json({
        items,
        summary: {
          queued: items.filter((item) => item.queueState === 'queued').length,
          paused: items.filter((item) => item.queueState === 'paused').length,
          running: items.filter(
            (item) => item.queueState === 'leased' || item.queueState === 'running',
          ).length,
          total: items.length,
        },
      })
    }),
  ]
}

function auditActorLabel(item: AuditEventResponse): string {
  const actor = item.actorPrincipal
  if (!actor) return item.actorPrincipalId ?? ''
  return actor.displayLabel.trim() || actor.displayName?.trim() || actor.login?.trim() || actor.id
}

function auditFacetValue(
  item: AuditEventResponse,
  column: string,
): { value: string | null; label: string } {
  switch (column) {
    case 'actor':
      return { value: item.actorPrincipalId ?? null, label: auditActorLabel(item) || 'system' }
    case 'action':
      return { value: item.actionKind, label: item.actionKind }
    case 'surface':
      return { value: item.surfaceKind, label: item.surfaceKind }
    case 'result':
      return { value: item.resultKind, label: item.resultKind }
    case 'created_at':
      return { value: item.createdAt, label: item.createdAt }
    default:
      return { value: null, label: '' }
  }
}

function auditHintMatches(item: AuditEventResponse, raw: string | null, column?: string): boolean {
  if (!raw) return false
  const hints = JSON.parse(raw) as AuditSearchHintsInput
  return (
    ((!column || column === 'action') && !!hints.actionKinds?.includes(item.actionKind)) ||
    ((!column || column === 'surface') && !!hints.surfaceKinds?.includes(item.surfaceKind)) ||
    ((!column || column === 'result') && !!hints.resultKinds?.includes(item.resultKind)) ||
    ((!column || column === 'actor') && !!hints.actorNull && item.actorPrincipalId === null) ||
    ((!column || column === 'created_at') &&
      !!hints.createdAtRange &&
      Date.parse(item.createdAt) >= Date.parse(hints.createdAtRange.min) &&
      Date.parse(item.createdAt) < Date.parse(hints.createdAtRange.max))
  )
}

/** Text search and hint match over one audit event. */
function auditSearchMatches(item: AuditEventResponse, query: URLSearchParams): boolean {
  const search = (query.get('search') ?? '').toLowerCase()
  if (!search && !query.has('searchHints')) return true
  const haystack = [
    item.actionKind,
    auditActorLabel(item),
    item.surfaceKind,
    item.resultKind,
    item.redactedMessage ?? '',
    item.createdAt,
  ]
    .join(' ')
    .toLowerCase()
  if (search && haystack.includes(search)) return true
  return auditHintMatches(item, query.get('searchHints'))
}

/** The actor filter; `excludeColumn` drops it for the actor facet itself. */
function auditActorMatches(
  item: AuditEventResponse,
  query: URLSearchParams,
  excludeColumn?: string,
): boolean {
  if (excludeColumn === 'actor') return true
  const raw = query.get('actor')
  const includeNull = query.get('actorNull') === 'true'
  if (!raw && !includeNull) return true
  const ids = (raw ?? '')
    .split(',')
    .map((value) => value.trim())
    .filter(Boolean)
  return item.actorPrincipalId ? ids.includes(item.actorPrincipalId) : includeNull
}

/** The action/surface/result/created_at filters. */
function auditColumnMatches(
  item: AuditEventResponse,
  query: URLSearchParams,
  excludeColumn?: string,
): boolean {
  const columns = [
    ['actionKind', 'action', item.actionKind],
    ['surfaceKind', 'surface', item.surfaceKind],
    ['resultKind', 'result', item.resultKind],
    ['createdAt', 'created_at', item.createdAt],
  ] as const
  for (const [param, column, value] of columns) {
    if (excludeColumn === column) continue
    const raw = query.get(param)
    if (!raw) continue
    const values = raw
      .split(',')
      .map((entry) => entry.trim())
      .filter(Boolean)
    if (!values.includes(value)) return false
  }
  return true
}

/** Whole-dataset filter; `excludeColumn` drops the facet column's own selection. */
function auditMatches(
  item: AuditEventResponse,
  query: URLSearchParams,
  excludeColumn?: string,
): boolean {
  return (
    auditSearchMatches(item, query) &&
    auditActorMatches(item, query, excludeColumn) &&
    auditColumnMatches(item, query, excludeColumn)
  )
}

function auditSortValue(item: AuditEventResponse, column: string): string | null {
  switch (column) {
    case 'actor':
      return item.actorPrincipalId ? auditActorLabel(item) : null
    case 'action':
      return item.actionKind
    case 'surface':
      return item.surfaceKind
    case 'result':
      return item.resultKind
    default:
      return item.createdAt
  }
}

/** NULL-last, stable id tie-break in both directions. */
function sortAuditItems(
  items: AuditEventResponse[],
  sortBy: string | null,
  sortOrder: string | null,
): AuditEventResponse[] {
  const column = sortBy ?? 'created_at'
  const direction = sortOrder === 'asc' ? 1 : -1
  return [...items].sort((left, right) => {
    const a = auditSortValue(left, column)
    const b = auditSortValue(right, column)
    if (a === null && b !== null) return 1
    if (a !== null && b === null) return -1
    if (a !== null && b !== null && a !== b) return a < b ? -direction : direction
    if (left.id === right.id) return 0
    return left.id < right.id ? -direction : direction
  })
}

function createAuditHandlers(fixture: BrowserMockConfig['audit']): HttpHandler[] {
  if (!fixture) return []
  return [
    http.get('/v1/audit/events/facets', ({ request }) => {
      const query = new URL(request.url).searchParams
      const column = query.get('facetColumn') ?? 'actor'
      const search = (query.get('facetSearch') ?? '').toLowerCase()
      const counts = new Map<string, { value: string | null; label: string; count: number }>()
      for (const item of fixture.items) {
        if (!auditMatches(item, query, column)) continue
        const { value, label } = auditFacetValue(item, column)
        const haystack = `${label} ${value ?? ''}`.toLowerCase()
        if (
          (search || query.has('facetSearchHints')) &&
          !(search && haystack.includes(search)) &&
          !auditHintMatches(item, query.get('facetSearchHints'), column)
        )
          continue
        const selected = query.get('selectedValue')?.split(',')
        if (selected?.length && !selected.includes(value ?? '')) continue
        const existing = counts.get(value ?? '\u0000null')
        if (existing) existing.count += 1
        else counts.set(value ?? '\u0000null', { value, label, count: 1 })
      }
      const all = [...counts.values()].sort(
        (left, right) =>
          right.count - left.count || (left.value ?? '').localeCompare(right.value ?? ''),
      )
      const limit = Number(query.get('facetLimit') ?? '50')
      const offset = Number(query.get('facetOffset') ?? '0')
      return HttpResponse.json({
        values: all.slice(offset, offset + limit),
        hasMore: offset + limit < all.length,
      })
    }),
    http.get('/v1/audit/events', ({ request }) => {
      const query = new URL(request.url).searchParams
      const filtered = fixture.items.filter((item) => auditMatches(item, query))
      const sorted = sortAuditItems(filtered, query.get('sortBy'), query.get('sortOrder'))
      const limit = Number(query.get('limit') ?? '50')
      const start = Number(query.get('cursor') ?? '0')
      const items = sorted.slice(start, start + limit)
      const next = start + limit < sorted.length ? String(start + limit) : null
      return HttpResponse.json({ items, total: sorted.length, nextCursor: next })
    }),
  ]
}

export function createBrowserMockHandlers(config: BrowserMockConfig = {}): HttpHandler[] {
  const queryTurn = config.queryTurn
  const web = config.webIngest
  const session = config.session ?? iamSession()
  const initialCatalog = config.catalogLibraries ?? config.libraries ?? config.libraryQueue?.catalog
  const catalog = initialCatalog || config.libraryCreation ? [...(initialCatalog ?? [])] : undefined
  const dashboard = config.dashboard ?? opsLibraryDashboard()
  const dashboardRead = new Set<string>()
  const queryConversations = { ...config.queryConversations }
  const users = config.users?.slice()
  let querySessions = [...(config.querySessions ?? [])]
  let bootstrapRequired = config.bootstrapRequired ?? false
  let authenticated = config.authenticated ?? false
  let telemetryConsent = config.telemetryConsent ?? null
  const bootstrapStatus = () => ({
    setupRequired: bootstrapRequired,
    aiSetup: bootstrapRequired
      ? {
          bindingBundles: [
            {
              providerCatalogId: 'provider-hosted-router',
              providerKind: 'hosted-router',
              displayName: 'Hosted Router',
              credentialSource: 'missing',
              defaultBaseUrl: 'https://router.example/api/v1',
              credentialPolicy: {
                apiKeyRequired: true,
                baseUrlRequired: false,
                baseUrlMode: 'fixed',
                validationMode: 'model_list',
              },
              baseUrlPolicy: {
                allowOverride: false,
                requireHttps: true,
                allowPrivateNetwork: false,
                trimSuffixes: [],
              },
              modelDiscovery: {
                mode: 'credential',
                paths: [
                  { capabilityKind: 'chat', path: '/models' },
                  { capabilityKind: 'embedding', path: '/embeddings/models' },
                ],
              },
              capabilities: {},
              runtime: {
                kind: 'openai_compatible',
                authScheme: 'bearer',
                chatPath: '/chat/completions',
                embeddingsPath: '/embeddings',
                modelsPath: '/models',
                structuredOutput: 'json_object',
                tokenLimitParameter: 'max_tokens',
              },
              uiHints: {},
              bindings: [
                {
                  bindingPurpose: 'extract_graph',
                  modelCatalogId: 'model-hosted-router-chat',
                  modelName: 'hosted/chat-small',
                  systemPrompt: null,
                  temperature: null,
                  topP: null,
                  maxOutputTokensOverride: null,
                },
                {
                  bindingPurpose: 'embed_chunk',
                  modelCatalogId: 'model-hosted-router-embedding',
                  modelName: 'hosted/text-embedding-small',
                  systemPrompt: null,
                  temperature: null,
                  topP: null,
                  maxOutputTokensOverride: null,
                },
                {
                  bindingPurpose: 'query_compile',
                  modelCatalogId: 'model-hosted-router-chat',
                  modelName: 'hosted/chat-small',
                  systemPrompt: null,
                  temperature: null,
                  topP: null,
                  maxOutputTokensOverride: null,
                },
                {
                  bindingPurpose: 'query_answer',
                  modelCatalogId: 'model-hosted-router-answer',
                  modelName: 'hosted/chat-answer',
                  systemPrompt: null,
                  temperature: null,
                  topP: null,
                  maxOutputTokensOverride: null,
                },
                {
                  bindingPurpose: 'extract_text',
                  modelCatalogId: 'model-hosted-router-answer',
                  modelName: 'hosted/chat-answer',
                  systemPrompt: null,
                  temperature: null,
                  topP: null,
                  maxOutputTokensOverride: null,
                },
                {
                  bindingPurpose: 'agent',
                  modelCatalogId: 'model-hosted-router-answer',
                  modelName: 'hosted/chat-answer',
                  systemPrompt: null,
                  temperature: null,
                  topP: null,
                  maxOutputTokensOverride: null,
                },
              ],
            },
            {
              providerCatalogId: 'provider-local-runtime',
              providerKind: 'local-runtime',
              displayName: 'Local Runtime',
              credentialSource: 'missing',
              defaultBaseUrl: 'http://127.0.0.1:18080/v1',
              credentialPolicy: {
                apiKeyRequired: false,
                baseUrlRequired: true,
                baseUrlMode: 'required',
                validationMode: 'model_list',
              },
              baseUrlPolicy: {
                allowOverride: true,
                requireHttps: false,
                allowPrivateNetwork: true,
                trimSuffixes: ['/v1'],
              },
              modelDiscovery: {
                mode: 'credential',
                paths: [
                  { capabilityKind: 'chat', path: '/models' },
                  { capabilityKind: 'embedding', path: '/models' },
                ],
              },
              capabilities: {},
              runtime: {
                kind: 'openai_compatible',
                authScheme: 'none',
                chatPath: '/chat/completions',
                embeddingsPath: '/embeddings',
                modelsPath: '/models',
                structuredOutput: 'json_object',
                tokenLimitParameter: 'max_tokens',
              },
              uiHints: {},
              bindings: [
                {
                  bindingPurpose: 'extract_graph',
                  modelCatalogId: 'model-local-runtime-chat',
                  modelName: 'local-chat-small',
                  systemPrompt: null,
                  temperature: null,
                  topP: null,
                  maxOutputTokensOverride: null,
                },
                {
                  bindingPurpose: 'embed_chunk',
                  modelCatalogId: 'model-local-runtime-embedding',
                  modelName: 'local-embedding-small',
                  systemPrompt: null,
                  temperature: null,
                  topP: null,
                  maxOutputTokensOverride: null,
                },
                {
                  bindingPurpose: 'query_compile',
                  modelCatalogId: 'model-local-runtime-chat',
                  modelName: 'local-chat-small',
                  systemPrompt: null,
                  temperature: null,
                  topP: null,
                  maxOutputTokensOverride: null,
                },
                {
                  bindingPurpose: 'query_answer',
                  modelCatalogId: 'model-local-runtime-chat',
                  modelName: 'local-chat-small',
                  systemPrompt: null,
                  temperature: null,
                  topP: null,
                  maxOutputTokensOverride: null,
                },
                {
                  bindingPurpose: 'extract_text',
                  modelCatalogId: 'model-local-runtime-vision',
                  modelName: 'local-vision-small',
                  systemPrompt: null,
                  temperature: null,
                  topP: null,
                  maxOutputTokensOverride: null,
                },
                {
                  bindingPurpose: 'agent',
                  modelCatalogId: 'model-local-runtime-chat',
                  modelName: 'local-chat-small',
                  systemPrompt: null,
                  temperature: null,
                  topP: null,
                  maxOutputTokensOverride: null,
                },
              ],
            },
          ],
        }
      : null,
  })

  return [
    http.get('/v1/knowledge/libraries/:libraryId/summary', ({ params }) =>
      HttpResponse.json({
        libraryId: params.libraryId,
        graphStatus: dashboard.graph.status,
        documentCountsByStatus: { ready: dashboard.documentMetrics.ready },
        graphReadyDocumentCount: dashboard.documentMetrics.graphReady,
        graphSparseDocumentCount: dashboard.documentMetrics.graphSparse,
        typedFactDocumentCount: dashboard.graph.typedFactDocumentCount,
        nodeCount: dashboard.graph.nodeCount,
        edgeCount: dashboard.graph.edgeCount,
        updatedAt: dashboard.graph.updatedAt,
      }),
    ),
    ...(config.graphNdjson
      ? [
          http.get('/v1/knowledge/libraries/:libraryId/entities/:entityId', ({ params }) => {
            const detail = config.graphEntity
            if (
              detail &&
              detail.entity.entityId === params.entityId &&
              detail.entity.libraryId === params.libraryId
            ) {
              return HttpResponse.json(detail)
            }
            return new HttpResponse(null, { status: 404 })
          }),
          http.post('/v1/knowledge/libraries/:libraryId/graph/preparations', ({ params }) =>
            HttpResponse.json({
              id: 'mock-preparation',
              libraryId: params.libraryId,
              formatVersion: 1,
              projectionVersion: 1,
              topologyGeneration: 1,
              sourceTruthVersion: 1,
              status: 'ready',
              attempts: 1,
              retryAfterMs: 100,
              expiresAt: null,
              errorCode: null,
            }),
          ),
          http.get(
            '/v1/knowledge/libraries/:libraryId/graph/preparations/:preparationId/result',
            ({ params }) => {
              const frames = config
                .graphNdjson!.trim()
                .split('\n')
                .map((line) => JSON.parse(line))
              const meta = frames.find((frame) => frame.s === 'meta')
              Object.assign(meta, {
                v: 1,
                library_id: params.libraryId,
                preparation_id: 'mock-preparation',
                projection_version: 1,
                topology_generation: 1,
                source_truth_version: 1,
                generated_at: '2026-01-01T00:00:00Z',
              })
              const end = frames.find((frame) => frame.s === 'end')
              Object.assign(end, {
                preparation_id: 'mock-preparation',
                node_count: meta.node_count,
                edge_count: meta.edge_count,
                document_count: meta.document_count,
              })
              return new HttpResponse(
                frames.map((frame) => JSON.stringify(frame)).join('\n') + '\n',
                {
                  headers: { 'Content-Type': 'application/x-ndjson' },
                },
              )
            },
          ),
        ]
      : []),
    http.get('/v1/iam/context', ({ request }) => {
      const hints = new URL(request.url).searchParams
      const pinned = catalog?.find(
        (library) =>
          library.id === config.libraryCreation?.id &&
          library.id === hints.get('activeLibraryId') &&
          library.workspaceId === hints.get('activeWorkspaceId') &&
          config.catalogWorkspaces?.some(({ id }) => id === library.workspaceId),
      )
      return HttpResponse.json(
        resolveSessionPayload(
          authenticated,
          session,
          bootstrapRequired,
          pinned ? [pinned] : config.libraries,
          pinned ? config.catalogWorkspaces : config.workspaces,
          config.viewer,
          pinned,
        ),
      )
    }),
    http.get('/v1/iam/bootstrap', () => HttpResponse.json(bootstrapStatus())),
    http.get('/v1/iam/preferences', () => HttpResponse.json({ telemetryConsent })),
    http.put('/v1/iam/preferences', async ({ request }) => {
      const body = (await request.json()) as {
        expectedPrincipalId?: string
        telemetryConsent?: 'granted' | 'denied'
      }
      if (!authenticated) return HttpResponse.json({}, { status: 401 })
      if (body.expectedPrincipalId !== session.user.principalId)
        return HttpResponse.json({}, { status: 409 })
      telemetryConsent = body.telemetryConsent ?? telemetryConsent
      return HttpResponse.json({ telemetryConsent })
    }),
    http.post('/v1/iam/preferences/seed', async ({ request }) => {
      const body = (await request.json()) as {
        expectedPrincipalId?: string
        telemetryConsent?: 'granted' | 'denied'
      }
      if (!authenticated) return HttpResponse.json({}, { status: 401 })
      if (body.expectedPrincipalId !== session.user.principalId)
        return HttpResponse.json({}, { status: 409 })
      telemetryConsent ??= body.telemetryConsent ?? null
      return HttpResponse.json({ telemetryConsent })
    }),
    http.get('/v1/ready', () =>
      HttpResponse.json({
        checkedAt: '2026-05-05T15:30:00.000Z',
        status: 'ready',
        role: 'api',
        dependencies: {
          postgres: { mode: 'postgres', status: 'ok' },
          redis: { mode: 'redis', status: 'ok' },
          knowledgePlane: { mode: 'postgres', status: 'ok' },
        },
        startupAuthority: { mode: 'standalone', state: 'succeeded' },
        storage: { provider: 'local', topology: 'single_node', status: 'ok' },
        topology: { status: 'supported' },
      } satisfies DeploymentReadinessSnapshot),
    ),
    http.get('/v1/mcp/capabilities', () =>
      HttpResponse.json({
        tokenKind: 'system',
        toolContractHash: 'fixture-contract',
        toolContractVersion: 1,
        tools: [],
        visibleLibraryCount: 1,
        visibleWorkspaceCount: 1,
      } satisfies McpCapabilitySnapshot),
    ),
    http.get('/v1/query/system-prompt', () =>
      HttpResponse.json({
        template: 'Use the configured library to ground answers.',
      } satisfies AssistantSystemPromptResponse),
    ),
    http.post('/v1/iam/bootstrap', () => {
      bootstrapRequired = false
      authenticated = true
      return HttpResponse.json(session, { status: 201 })
    }),
    http.post('/v1/iam/sessions', () => {
      authenticated = true
      return HttpResponse.json(session, { status: 201 })
    }),
    http.get('/v1/iam/session', () =>
      authenticated ? HttpResponse.json(session) : new HttpResponse(null, { status: 401 }),
    ),
    http.delete('/v1/iam/session', () => {
      if (!authenticated) return new HttpResponse(null, { status: 401 })
      authenticated = false
      return new HttpResponse(null, { status: 204 })
    }),
    ...(users
      ? [
          http.get('/v1/iam/users', () => HttpResponse.json(users)),
          http.delete('/v1/iam/users/:userId', ({ params }) => {
            const index = users.findIndex((entry) => entry.principalId === params.userId)
            if (index < 0) return new HttpResponse(null, { status: 404 })
            users.splice(index, 1)
            return new HttpResponse(null, { status: 204 })
          }),
        ]
      : []),
    ...(config.userAccess
      ? [
          http.get(`/v1/iam/users/${config.userAccess.principalId}/access`, () =>
            HttpResponse.json(config.userAccess, { headers: { ETag: '"access-1"' } }),
          ),
        ]
      : []),
    http.get('/v1/ops/libraries/:libraryId/dashboard', async ({ params }) => {
      const libraryId = String(params.libraryId)
      const seen = dashboardRead.has(libraryId)
      dashboardRead.add(libraryId)
      if (seen && config.dashboardPollDelayMs) await delay(config.dashboardPollDelayMs)
      const denial = config.dashboardDenial
      if (denial?.libraryId !== libraryId || (denial.afterFirstRead && !seen))
        return HttpResponse.json(dashboard)

      const title = denial.status === 401 ? 'Unauthorized' : 'Forbidden'
      return HttpResponse.json(
        { type: 'about:blank', title, status: denial.status, code: title.toLowerCase() },
        { status: denial.status, headers: { 'Content-Type': 'application/problem+json' } },
      )
    }),
    http.get('/v1/query/libraries/:libraryId/sessions', () =>
      HttpResponse.json({
        items: querySessions,
        nextCursor: null,
        total: querySessions.length,
      } satisfies ListQuerySessionsResponse),
    ),
    http.post('/v1/query/libraries/:libraryId/sessions', ({ params }) => {
      if (config.querySessionCreation === 'unavailable') {
        return HttpResponse.json(
          { type: 'about:blank', title: 'Service unavailable', status: 503 },
          { status: 503, headers: { 'Content-Type': 'application/problem+json' } },
        )
      }
      const now = new Date().toISOString()
      const libraryId = String(params.libraryId)
      const created = config.querySessionCreation ?? {
        conversationState: 'active',
        createdAt: now,
        id: crypto.randomUUID(),
        libraryId,
        title: '',
        turnCount: 0,
        updatedAt: now,
        workspaceId:
          catalog?.find((library) => library.id === libraryId)?.workspaceId ?? WORKSPACE_ID,
      }
      querySessions.unshift(created)
      queryConversations[created.id] = { session: created, messages: [] }
      return HttpResponse.json(created, { status: 201 })
    }),
    http.patch('/v1/query/sessions/:sessionId', async ({ params, request }) => {
      const sessionId = String(params.sessionId)
      const current = querySessions.find((session) => session.id === sessionId)
      if (!current) {
        return HttpResponse.json({ message: 'query session not found' }, { status: 404 })
      }

      const payload: unknown = await request.json()
      const rawTitle =
        typeof payload === 'object' && payload !== null && 'title' in payload
          ? (payload as { title?: unknown }).title
          : undefined
      const title = typeof rawTitle === 'string' ? rawTitle.trim().replaceAll(/\s+/gu, ' ') : ''
      if (!title || Array.from(title).length > 72) {
        return HttpResponse.json({ message: 'invalid query session title' }, { status: 400 })
      }

      const updatedAt = new Date().toISOString()
      querySessions = querySessions.map((session) =>
        session.id === sessionId ? { ...session, title, updatedAt } : session,
      )
      const hydrated = queryConversations[sessionId]
      if (hydrated) {
        queryConversations[sessionId] = {
          ...hydrated,
          session: { ...hydrated.session, title, updatedAt },
        }
      }

      return HttpResponse.json({ ...current, title, updatedAt })
    }),
    http.delete('/v1/query/sessions/:sessionId', ({ params }) => {
      const sessionId = String(params.sessionId)
      const exists = querySessions.some((session) => session.id === sessionId)
      if (!exists) {
        return HttpResponse.json({ message: 'query session not found' }, { status: 404 })
      }
      querySessions = querySessions.filter((session) => session.id !== sessionId)
      delete queryConversations[sessionId]
      return new HttpResponse(null, { status: 204 })
    }),
    http.get('/v1/query/sessions/:sessionId', ({ params }) => {
      const conversation = queryConversations[String(params.sessionId)]
      return conversation
        ? HttpResponse.json(conversation)
        : HttpResponse.json({ message: 'query session not found' }, { status: 404 })
    }),
    ...(queryTurn
      ? [
          http.post('/v1/query/sessions/:sessionId/turns', async () => {
            if (queryTurn.kind === 'temporarily-unavailable') {
              return HttpResponse.text('Service unavailable', { status: 503 })
            }
            if (queryTurn.holdUntilReleased === true) {
              await new Promise<void>((resolve) => {
                window.__IRONRAG_RELEASE_QUERY_TURN__ = resolve
              })
              window.__IRONRAG_RELEASE_QUERY_TURN__ = undefined
            }
            const executionId = queryTurn.acceptedExecutionId
            return HttpResponse.text(queryTurn.frame ?? '', {
              headers: {
                'Content-Type': 'text/event-stream',
                ...(executionId ? { 'x-ironrag-query-execution-id': executionId } : {}),
              },
            })
          }),
          http.get('/v1/query/executions/:executionId', ({ params }) => {
            if (
              queryTurn.kind === 'stream' &&
              queryTurn.acceptedExecutionId === params.executionId &&
              queryTurn.executionReadback
            ) {
              return HttpResponse.json(queryTurn.executionReadback)
            }
            return HttpResponse.json(
              { title: 'Service unavailable', status: 503 },
              { status: 503, headers: { 'Content-Type': 'application/problem+json' } },
            )
          }),
        ]
      : []),
    http.get('/v1/version/latest', () =>
      HttpResponse.json({
        checkedAt: '2026-05-05T15:30:00.000Z',
        currentVersion: '0.4.1',
        latestVersion: null,
        releaseUrl: null,
        repositoryUrl: 'https://github.com/mlimarenko/IronRAG',
        status: 'up_to_date',
      }),
    ),
    ...(config.branding !== undefined
      ? [http.get('/branding.json', () => HttpResponse.json(config.branding))]
      : []),
    ...createDocumentsHandlers(config.documents),
    ...(web
      ? [
          http.get('/v1/content/web-runs', () => HttpResponse.json([web.run])),
          http.get(`/v1/content/web-runs/${web.run.runId}/pages`, () =>
            HttpResponse.json(web.pages),
          ),
        ]
      : []),
    ...createAuditHandlers(config.audit),
    ...createCatalogHandlers(
      catalog,
      config.catalogWorkspaces ?? config.workspaces,
      config.libraryCreation,
      config.catalogWorkspaceRefetchError ?? false,
      config.catalogPageDelayMs ?? 0,
    ),
    ...createLibraryQueueHandlers(config.libraryQueue),
    ...createTokenHandlers(config.tokens),
    ...createWebhookHandlers(config),
    ...createAiHandlers(config.ai),
  ]
}
