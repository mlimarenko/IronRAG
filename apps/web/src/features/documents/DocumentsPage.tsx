import { AlertTriangle, FilePlus2 } from 'lucide-react'
import { useCallback, useRef } from 'react'
import { useTranslation } from 'react-i18next'

import { LibraryBindingsLink, LibraryRequired } from '@/app/LibraryState'
import { useCan } from '@/shared/auth/useCan'
import type { TableColumnPreferences } from '@/shared/data-grid'
import { useApp } from '@/shared/contexts/app-context'
import { uploadStateLabel } from '@/shared/lib/enumLabels'
import { Badge, PageHeader, ScreenState, Tabs } from '@/shared/ui'
import type { DocumentItem, Library, Locale, Workspace } from '@/shared/types'

import { DocumentInspector, type DocumentSelectionGuard } from './DocumentInspector'
import { DocumentList } from './DocumentList'
import { UploadDialog } from './UploadDialog'
import { WebIngestPanel } from './WebIngestPanel'
import { DocumentBatchProgress } from './components/documents-page/DocumentBatchProgress'
import { DocumentsPageActions } from './components/documents-page/DocumentsPageActions'
import {
  hasRecordedSpend,
  isLibraryEmpty,
  useDocumentsColumnPreferences,
  useDocumentsPageUrlState,
  useDocumentsTableState,
} from './components/documents-page/documentsPageState'
import { useDocumentsListController } from './components/documents-page/useDocumentsListController'
import { useDocumentsQueries } from './components/documents-page/useDocumentsQueries'
import { useUploadQueueController } from './components/documents-page/useUploadQueueController'
import { useWebIngestController } from './components/documents-page/useWebIngestController'

export default function DocumentsPage() {
  const { t } = useTranslation()
  const { activeLibrary, activeWorkspace, locale, user } = useApp()
  const [tableState, setTableState] = useDocumentsTableState()
  const [columnPreferences, setColumnPreferences] = useDocumentsColumnPreferences(user?.id ?? '')
  const url = useDocumentsPageUrlState({
    libraryId: activeLibrary?.id ?? null,
    tableState,
    setTableState,
  })
  if (!activeLibrary) return <LibraryRequired title={t('documents.title')} />
  return (
    <DocumentsLibraryPage
      key={`${user?.id}:${activeLibrary.id}`}
      activeLibrary={activeLibrary}
      activeWorkspace={activeWorkspace}
      columnPreferences={columnPreferences}
      locale={locale}
      onColumnPreferencesChange={setColumnPreferences}
      url={url}
    />
  )
}

function DocumentsReadinessAlert({
  canConfigure,
  libraryId,
}: Readonly<{
  canConfigure: boolean
  libraryId: string
}>) {
  const { t } = useTranslation()
  return (
    <div className="documents-readiness" role="alert">
      <AlertTriangle size={18} />
      <div>
        <strong>{t('documents.ingestionNotReady')}</strong>
        <p>
          {t(canConfigure ? 'documents.ingestionNotReadyDetail' : 'documents.askAdminForUpload')}
        </p>
      </div>
      {canConfigure && <LibraryBindingsLink libraryId={libraryId} />}
    </div>
  )
}

function DocumentsUploadQueue({
  pendingUploads,
}: Readonly<{
  pendingUploads: ReturnType<typeof useUploadQueueController>['pendingUploads']
}>) {
  const { t } = useTranslation()
  return (
    <div className="upload-file-list" role="status" aria-live="polite" aria-atomic="false">
      {pendingUploads.map((upload) => (
        <div key={`${upload.id}:${upload.state}`}>
          <span>
            <strong>{upload.name}</strong>
            {upload.errorAction && <small>{upload.errorAction}</small>}
          </span>
          <Badge tone={upload.state === 'error' ? 'failed' : 'processing'}>
            {uploadStateLabel(upload.state, t)}
          </Badge>
        </div>
      ))}
    </div>
  )
}

function DocumentsTabContent({
  canDelete,
  canEdit,
  canIngest,
  columnPreferences,
  documents,
  fallbackFocus,
  hasExpenses,
  ingestionReady,
  isEmptyLibrary,
  list,
  locale,
  onColumnPreferencesChange,
  onDocuments,
  onOpenDocument,
  uploadReady,
  url,
  web,
}: Readonly<{
  canDelete: boolean
  canEdit: boolean
  canIngest: boolean
  columnPreferences: TableColumnPreferences
  documents: ReturnType<typeof useDocumentsQueries>
  fallbackFocus: () => HTMLButtonElement | null
  hasExpenses: boolean
  ingestionReady: boolean
  isEmptyLibrary: boolean
  list: ReturnType<typeof useDocumentsListController>
  locale: Locale
  onColumnPreferencesChange: (next: TableColumnPreferences) => void
  onDocuments: boolean
  onOpenDocument: (document: DocumentItem) => void
  uploadReady: boolean
  url: ReturnType<typeof useDocumentsPageUrlState>
  web: ReturnType<typeof useWebIngestController>
}>) {
  const { t } = useTranslation()
  if (onDocuments) {
    return (
      <ScreenState
        scenario={isEmptyLibrary ? 'empty' : 'ready'}
        emptyText={t('documents.noDocs')}
        emptyHint={uploadReady ? t('documents.emptyUploadHint') : undefined}
      >
        <div className={`table-page__body${hasExpenses ? '' : ' [&>.cost-strip]:hidden'}`}>
          <DocumentList
            canWrite={canEdit || canDelete}
            columnPreferences={columnPreferences}
            documents={documents}
            fallbackFocus={fallbackFocus}
            list={list}
            locale={locale}
            onColumnPreferencesChange={onColumnPreferencesChange}
            onOpenDocument={onOpenDocument}
            url={url}
          />
        </div>
      </ScreenState>
    )
  }
  return (
    <WebIngestPanel
      controller={web}
      canWrite={canIngest && ingestionReady}
      refreshing={documents.webRunsRefreshing}
      failed={documents.webRunsFailed}
    />
  )
}

function DocumentsLibraryPage({
  activeLibrary,
  activeWorkspace,
  columnPreferences,
  locale,
  onColumnPreferencesChange,
  url,
}: Readonly<{
  activeLibrary: Library
  activeWorkspace: Workspace | null
  columnPreferences: TableColumnPreferences
  locale: Locale
  onColumnPreferencesChange: (next: TableColumnPreferences) => void
  url: ReturnType<typeof useDocumentsPageUrlState>
}>) {
  const { t } = useTranslation()
  const { can } = useCan()
  const canConfigure = can('ai.configure')
  const pageRef = useRef<HTMLDivElement>(null)
  const refreshButton = useRef<HTMLButtonElement>(null)
  const selectionGuardRef = useRef<DocumentSelectionGuard | null>(null)
  const fallbackFocus = useCallback(() => refreshButton.current, [])
  const registerSelectionGuard = useCallback((guard: DocumentSelectionGuard | null) => {
    selectionGuardRef.current = guard
  }, [])
  const focusDocumentRow = useCallback((documentId: string) => {
    const page = pageRef.current
    if (!page) return false
    for (const row of page.querySelectorAll<HTMLElement>('[data-row-key]')) {
      if (row.dataset.rowKey !== documentId) continue
      const target = row.querySelector<HTMLElement>('[data-slot="row-opener"]') ?? row
      if (target.hasAttribute('disabled')) return false
      target.focus()
      return true
    }
    return false
  }, [])
  const tab = url.tab
  const documents = useDocumentsQueries({
    activeLibrary,
    activeWorkspace,
    webTabActive: tab === 'web',
    locale,
    pageSize: url.pageSize,
    searchQuery: url.searchQuery,
    selectedDocumentId: url.selectedDocumentId,
    sortValue: url.sortValue,
    indexing: url.indexing,
    columnFilters: url.columnFilters,
    filtersKey: url.filtersKey,
    snapshotAt: url.snapshotAt,
    t,
    updateSearchParamState: url.updateSearchParamState,
  })
  const uploads = useUploadQueueController({
    activeLibrary,
    activateListPollGrace: documents.activateListPollGrace,
    errorMessage: documents.errorMessage,
    items: documents.items,
    loadFirstPage: documents.loadFirstPage,
    openExistingDocument: (documentId) => url.updateSearchParamState({ documentId }),
    t,
  })
  const web = useWebIngestController({
    activeLibrary,
    errorMessage: documents.errorMessage,
    loadFirstPage: documents.loadFirstPage,
    refreshWebRuns: documents.refreshWebRuns,
    t,
    webRuns: documents.webRuns,
  })
  const list = useDocumentsListController({
    activeLibrary,
    activateListPollGrace: documents.activateListPollGrace,
    errorMessage: documents.errorMessage,
    filteredTotal: documents.filteredTotal,
    hasMorePages: documents.pagination.canGoNext,
    items: documents.items,
    loadFirstPage: documents.loadFirstPage,
    pageSize: url.pageSize,
    selectionScope: JSON.stringify([url.searchQuery, url.filtersKey, url.indexingBucket]),
    sortBy: documents.sortBy,
    sortOrder: documents.sortOrder,
    indexing: url.indexing,
    columnFilters: url.columnFilters,
    search: documents.searchDerivation.search,
    searchStatus: documents.searchDerivation.searchStatus,
    normalizedSearch: documents.searchDerivation.normalizedSearch,
    searchRanges: documents.searchDerivation.searchRanges,
    snapshotAt: documents.snapshotAt,
    t,
  })
  const selectDoc = documents.selectDoc
  const selectedDocumentId = documents.selectedDoc?.id ?? null
  const openDocument = useCallback(
    (document: DocumentItem) => {
      if (document.id === selectedDocumentId) return
      const proceed = () => selectDoc(document)
      const guard = selectionGuardRef.current
      if (guard) guard(proceed)
      else proceed()
    },
    [selectDoc, selectedDocumentId],
  )
  const canUpload = can('content.upload')
  const canIngest = can('content.ingest')
  const onDocuments = tab === 'documents'
  const canAdd = onDocuments ? canUpload : canIngest
  const uploadReady = canUpload && activeLibrary.ingestionReady
  const canEdit = can('content.edit')
  const canDelete = can('library.delete')
  const hasExpenses = hasRecordedSpend({
    libraryCost: documents.libraryCost,
    workspaceCost: documents.workspaceCost,
    libraryUnpricedCalls: documents.libraryUnpricedCalls,
    workspaceUnpricedCalls: documents.workspaceUnpricedCalls,
  })
  const isEmptyLibrary = isLibraryEmpty({
    loading: documents.isLoading || documents.isScopePending,
    loadFailed: Boolean(documents.loadError),
    searchQuery: url.searchQuery,
    hasFilters: Boolean(url.columnFilters || url.indexing),
    totalCount: documents.filteredTotal,
    loadedCount: documents.items.length,
  })
  const pageClass = [
    'documents-page',
    onDocuments ? 'table-page' : '',
    documents.selectedDoc ? 'documents-page--inspector' : '',
  ]
    .filter(Boolean)
    .join(' ')

  return (
    <div ref={pageRef} className={pageClass} {...(uploadReady ? uploads.dropTargetProps : {})}>
      {uploadReady && uploads.dragOver && (
        <div className="drop-overlay">
          <FilePlus2 size={34} />
          <strong>{t('documents.dropToUpload')}</strong>
        </div>
      )}
      <PageHeader
        title={t('documents.title')}
        actions={
          <DocumentsPageActions
            refreshButton={refreshButton}
            canAdd={canAdd}
            ingestionReady={activeLibrary.ingestionReady}
            onAdd={onDocuments ? () => uploads.fileInputRef.current?.click() : web.openCreateDialog}
            onRefresh={
              onDocuments ? () => void documents.loadFirstPage() : () => void web.refreshWebRuns()
            }
            refreshing={onDocuments ? documents.isLoading : documents.webRunsRefreshing}
            tab={tab}
          />
        }
      />
      {!activeLibrary.ingestionReady && canAdd && (
        <DocumentsReadinessAlert canConfigure={canConfigure} libraryId={activeLibrary.id} />
      )}
      {/*
        The visible upload queue is the only status owner and lives here, on
        the page, so it exists before the first file of an empty library and
        survives the ScreenState/tab switch. `role="status"` implies atomic
        announcements; the explicit `aria-atomic="false"` keeps one replaced
        row (name, state, actionable guidance) as the announcement instead of
        re-reading the queue. Row keys include the state for the same reason: a
        state change swaps that row's node.
      */}
      <DocumentsUploadQueue pendingUploads={uploads.pendingUploads} />
      {list.batches.map((batch) => (
        <DocumentBatchProgress
          key={batch.id}
          batch={batch}
          dismiss={list.dismissBatch}
          fallbackFocus={fallbackFocus}
          refresh={documents.loadFirstPage}
        />
      ))}
      <Tabs
        id="documents"
        label={t('nav.documents')}
        value={tab}
        onChange={(next) =>
          url.updateSearchParamState({ tab: next === 'web' ? 'web' : null }, { replace: false })
        }
        items={[
          { value: 'documents', label: t('documents.tabs.documents') },
          { value: 'web', label: t('documents.tabs.webIngest') },
        ]}
      >
        <DocumentsTabContent
          canDelete={canDelete}
          canEdit={canEdit}
          canIngest={canIngest}
          columnPreferences={columnPreferences}
          documents={documents}
          fallbackFocus={fallbackFocus}
          hasExpenses={hasExpenses}
          ingestionReady={activeLibrary.ingestionReady}
          isEmptyLibrary={isEmptyLibrary}
          list={list}
          locale={locale}
          onColumnPreferencesChange={onColumnPreferencesChange}
          onDocuments={onDocuments}
          onOpenDocument={openDocument}
          uploadReady={uploadReady}
          url={url}
          web={web}
        />
      </Tabs>
      <DocumentInspector
        activateListPollGrace={documents.activateListPollGrace}
        canDelete={canDelete}
        canEdit={canEdit}
        document={documents.selectedDoc}
        detailPending={documents.inspectorDetailPending}
        errorMessage={documents.errorMessage}
        fallbackFocus={fallbackFocus}
        fetchSelectedDetail={documents.fetchSelectedDetail}
        focusDocumentRow={focusDocumentRow}
        lifecycle={documents.inspectorLifecycle}
        loadFirstPage={documents.loadFirstPage}
        locale={locale}
        navigation={documents.documentNavigation}
        onClose={documents.clearSelectedDoc}
        registerSelectionGuard={registerSelectionGuard}
      />
      <UploadDialog controller={uploads} />
    </div>
  )
}
