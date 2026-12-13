import { AlertTriangle, FilePlus2 } from 'lucide-react'
import { useTranslation } from 'react-i18next'

import { LibraryBindingsLink, LibraryRequired } from '@/app/LibraryState'
import { useCan } from '@/shared/auth/useCan'
import { useApp } from '@/shared/contexts/app-context'
import { uploadStateLabel } from '@/shared/lib/enumLabels'
import { Badge, PageHeader, ScreenState, Tabs } from '@/shared/ui'
import type { Library, Locale, Workspace } from '@/shared/types'

import { DocumentInspector } from './DocumentInspector'
import { DocumentList } from './DocumentList'
import { UploadDialog } from './UploadDialog'
import { WebIngestPanel } from './WebIngestPanel'
import { DocumentsPageActions } from './components/documents-page/DocumentsPageActions'
import {
  hasRecordedSpend,
  isLibraryEmpty,
  useDocumentsPageUrlState,
  useDocumentsTableState,
} from './components/documents-page/documentsPageState'
import { useDocumentsListController } from './components/documents-page/useDocumentsListController'
import { useDocumentsQueries } from './components/documents-page/useDocumentsQueries'
import { useUploadQueueController } from './components/documents-page/useUploadQueueController'
import { useWebIngestController } from './components/documents-page/useWebIngestController'

export default function DocumentsPage() {
  const { t } = useTranslation()
  const { activeLibrary, activeWorkspace, locale } = useApp()
  const [tableState, setTableState] = useDocumentsTableState()
  const url = useDocumentsPageUrlState({
    libraryId: activeLibrary?.id ?? null,
    tableState,
    setTableState,
  })
  if (!activeLibrary) return <LibraryRequired title={t('documents.title')} />
  return (
    <DocumentsLibraryPage
      key={activeLibrary.id}
      activeLibrary={activeLibrary}
      activeWorkspace={activeWorkspace}
      locale={locale}
      url={url}
    />
  )
}

function DocumentsLibraryPage({
  activeLibrary,
  activeWorkspace,
  locale,
  url,
}: Readonly<{
  activeLibrary: Library
  activeWorkspace: Workspace | null
  locale: Locale
  url: ReturnType<typeof useDocumentsPageUrlState>
}>) {
  const { t } = useTranslation()
  const { can } = useCan()
  const canConfigure = can('ai.configure')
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

  return (
    <div
      className={`documents-page${onDocuments ? ' table-page' : ''}${documents.selectedDoc ? ' documents-page--inspector' : ''}`}
      {...(uploadReady ? uploads.dropTargetProps : {})}
    >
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
        <div className="documents-readiness" role="alert">
          <AlertTriangle size={18} />
          <div>
            <strong>{t('documents.ingestionNotReady')}</strong>
            <p>
              {t(
                canConfigure ? 'documents.ingestionNotReadyDetail' : 'documents.askAdminForUpload',
              )}
            </p>
          </div>
          {canConfigure && <LibraryBindingsLink libraryId={activeLibrary.id} />}
        </div>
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
      <div className="upload-file-list" role="status" aria-live="polite" aria-atomic="false">
        {uploads.pendingUploads.map((upload) => (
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
        {onDocuments ? (
          <ScreenState
            scenario={isEmptyLibrary ? 'empty' : 'ready'}
            emptyText={t('documents.noDocs')}
            emptyHint={uploadReady ? t('documents.emptyUploadHint') : undefined}
          >
            <div className={`table-page__body${hasExpenses ? '' : ' [&>.cost-strip]:hidden'}`}>
              <DocumentList
                canWrite={canEdit || canDelete}
                documents={documents}
                list={list}
                locale={locale}
                url={url}
              />
            </div>
          </ScreenState>
        ) : (
          <WebIngestPanel
            controller={web}
            canWrite={canIngest && activeLibrary.ingestionReady}
            refreshing={documents.webRunsRefreshing}
            failed={documents.webRunsFailed}
          />
        )}
      </Tabs>
      <DocumentInspector
        activateListPollGrace={documents.activateListPollGrace}
        canDelete={canDelete}
        canEdit={canEdit}
        document={documents.selectedDoc}
        detailPending={documents.inspectorDetailPending}
        errorMessage={documents.errorMessage}
        fetchSelectedDetail={documents.fetchSelectedDetail}
        lifecycle={documents.inspectorLifecycle}
        loadFirstPage={documents.loadFirstPage}
        locale={locale}
        onClose={documents.clearSelectedDoc}
      />
      <UploadDialog controller={uploads} />
    </div>
  )
}
