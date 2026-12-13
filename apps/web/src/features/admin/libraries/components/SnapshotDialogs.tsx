import { getBranding } from '@/app/branding'
import { CheckboxField, Field, Select } from '@/components/ui'
import { AlertTriangle, LoaderCircle, Upload } from 'lucide-react'
import { useId, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { Button, Modal } from '@/shared/ui'
import { formatBytes } from '@/shared/format'
import {
  downloadLibrarySnapshot,
  downloadWorkspaceSnapshot,
  type RestoreSnapshotInput,
} from '@/features/admin/libraries/api/useLibrariesAdmin'
import type { AdminLibraryRow } from '@/features/admin/libraries/model/librariesAdapter'

type SnapshotDialogProps = {
  row: AdminLibraryRow
  open: boolean
  onOpenChange: (open: boolean) => void
}

export function SnapshotExportDialog({ row, open, onOpenChange }: Readonly<SnapshotDialogProps>) {
  const { t } = useTranslation()
  const [includeBlobs, setIncludeBlobs] = useState(true)
  const [includeWorkspace, setIncludeWorkspace] = useState(false)
  const [includeAiConfig, setIncludeAiConfig] = useState(false)

  const includedKinds = () => {
    const include: Array<'library_data' | 'blobs' | 'workspace' | 'ai_config'> = ['library_data']
    if (includeBlobs) include.push('blobs')
    if (includeWorkspace) include.push('workspace')
    if (includeAiConfig) include.push('ai_config')
    return include
  }

  const exportLibrary = () => {
    downloadLibrarySnapshot(row.id, includedKinds())
    toast.success(t('admin.snapshot.exportSuccess'))
    onOpenChange(false)
  }

  const exportWorkspace = () => {
    downloadWorkspaceSnapshot(row.workspace.id, includedKinds())
    toast.success(t('admin.libraries.snapshot.workspaceExportSuccess'))
    onOpenChange(false)
  }

  return (
    <Modal
      open={open}
      onOpenChange={onOpenChange}
      title={t('admin.snapshot.export')}
      description={t('admin.snapshot.exportDesc', {
        library: row.displayName,
        workspace: row.workspace.displayName,
      })}
      footer={
        <>
          <Button onClick={() => onOpenChange(false)}>{t('common.cancel')}</Button>
          <Button onClick={exportWorkspace}>{t('admin.libraries.snapshot.exportWorkspace')}</Button>
          <Button variant="default" onClick={exportLibrary}>
            {t('admin.libraries.snapshot.exportLibrary')}
          </Button>
        </>
      }
    >
      <div className="snapshot-options">
        <p>{t('admin.snapshot.libraryDataDesc')}</p>
        <CheckboxField
          checked={includeBlobs}
          label={t('admin.snapshot.includeBlobsLabel')}
          description={t('admin.snapshot.includeBlobsDesc')}
          onChange={setIncludeBlobs}
        />
        <CheckboxField
          checked={includeWorkspace}
          label={t('admin.snapshot.includeWorkspaceLabel')}
          description={t('admin.snapshot.includeWorkspaceDesc')}
          onChange={setIncludeWorkspace}
        />
        <CheckboxField
          checked={includeAiConfig}
          label={t('admin.snapshot.includeAiConfigLabel')}
          description={t('admin.snapshot.includeAiConfigDesc')}
          onChange={setIncludeAiConfig}
        />
      </div>
    </Modal>
  )
}

type SnapshotRestoreDialogProps = SnapshotDialogProps & {
  busy: boolean
  onRestore: (input: RestoreSnapshotInput) => Promise<void>
}

export function SnapshotRestoreDialog({
  row,
  open,
  onOpenChange,
  busy,
  onRestore,
}: Readonly<SnapshotRestoreDialogProps>) {
  const { t } = useTranslation()
  const [file, setFile] = useState<File | null>(null)
  const [scope, setScope] = useState<RestoreSnapshotInput['scope']>('library')
  const [overwrite, setOverwrite] = useState<RestoreSnapshotInput['overwrite']>('reject')
  const warningId = useId()
  const fileInfoId = useId()
  const replacing = overwrite === 'replace'

  const runRestore = async () => {
    if (!file || busy) return
    try {
      await onRestore({
        scope,
        libraryId: row.id,
        workspaceId: row.workspace.id,
        file,
        overwrite,
      })
      toast.success(
        scope === 'library'
          ? t('admin.snapshot.importReady')
          : t('admin.libraries.snapshot.workspaceImportReady'),
      )
      onOpenChange(false)
    } catch {
      toast.error(t('admin.snapshot.importFailed'))
    }
  }

  return (
    <Modal
      open={open}
      onOpenChange={onOpenChange}
      dismissible={!busy}
      title={t('admin.snapshot.import')}
      description={t('admin.snapshot.importDesc', { productName: getBranding().displayName })}
      footer={
        <>
          <Button disabled={busy} onClick={() => onOpenChange(false)}>
            {t('common.cancel')}
          </Button>
          <Button
            variant={replacing ? 'destructive' : 'default'}
            disabled={!file || busy}
            onClick={runRestore}
          >
            {busy && <LoaderCircle className="spin" size={14} aria-hidden="true" />}
            {t('admin.snapshot.import')}
          </Button>
        </>
      }
    >
      <label className="file-drop">
        <Upload size={20} aria-hidden="true" />
        <strong>{file?.name ?? t('admin.libraries.snapshot.chooseArchive')}</strong>
        <span id={fileInfoId}>
          {file
            ? t('admin.libraries.snapshot.archiveSize', { size: formatBytes(file.size) })
            : t('admin.libraries.snapshot.archiveHint')}
        </span>
        <input
          type="file"
          disabled={busy}
          aria-label={t('admin.libraries.snapshot.chooseArchive')}
          aria-describedby={fileInfoId}
          accept=".tar.zst,.zst,.tar,application/zstd,application/x-tar"
          onChange={(event) => setFile(event.target.files?.[0] ?? null)}
        />
      </label>
      <div className="grid gap-4">
        <Field label={t('admin.libraries.snapshot.restoreScope')}>
          {(control) => (
            <Select<RestoreSnapshotInput['scope']>
              {...control}
              value={scope}
              pending={busy}
              options={[
                {
                  value: 'library',
                  label: t('admin.libraries.snapshot.scopeLibrary', { name: row.displayName }),
                },
                {
                  value: 'workspace',
                  label: t('admin.libraries.snapshot.scopeWorkspace', {
                    name: row.workspace.displayName,
                  }),
                },
              ]}
              onValueChange={(next) => {
                if (scope !== next) setOverwrite('reject')
                setScope(next)
              }}
            />
          )}
        </Field>
        <Field
          label={t('admin.snapshot.overwriteTitle')}
          aria-describedby={replacing ? warningId : undefined}
        >
          {(control) => (
            <Select<RestoreSnapshotInput['overwrite']>
              {...control}
              value={overwrite}
              pending={busy}
              options={[
                { value: 'reject', label: t('admin.snapshot.overwriteReject') },
                { value: 'replace', label: t('admin.snapshot.overwriteReplace') },
              ]}
              onValueChange={setOverwrite}
            />
          )}
        </Field>
      </div>
      {replacing && (
        <div className="snapshot-warning" id={warningId} role="alert">
          <AlertTriangle size={16} aria-hidden="true" />
          <span>
            {t('admin.snapshot.overwriteReplaceWarn', {
              name: scope === 'library' ? row.displayName : row.workspace.displayName,
            })}
          </span>
        </div>
      )}
    </Modal>
  )
}
