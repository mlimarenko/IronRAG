import { useEffect, useMemo, useState, type KeyboardEvent } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Building2, Check, Library as LibraryIcon, LoaderCircle } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { Catalog } from '@/shared/api'
import { mapCatalogLibrary } from '@/shared/lib/library'
import { unwrap } from '@/shared/api/runtime'
import { useApp } from '@/shared/contexts/app-context'
import { Button, ErrorState, Modal, SearchBox } from '@/shared/ui'

const LIBRARY_PAGE_LIMIT = 20

function moveScopeFocus(event: KeyboardEvent<HTMLUListElement>) {
  if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return
  const options = [...event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="option"]')]
  const current = options.findIndex((option) => option === event.target)
  if (current < 0) return

  event.preventDefault()
  const last = options.length - 1
  switch (event.key) {
    case 'Home':
      options[0]?.focus()
      break
    case 'End':
      options[last]?.focus()
      break
    case 'ArrowDown':
      options[Math.min(current + 1, last)]?.focus()
      break
    case 'ArrowUp':
      options[Math.max(current - 1, 0)]?.focus()
      break
  }
}

function ScopeList<T extends { id: string }>({
  label,
  options,
  selectedId,
  optionLabel,
  onSelect,
}: Readonly<{
  label: string
  options: readonly T[]
  selectedId?: string | undefined
  optionLabel: (option: T) => string
  onSelect: (option: T) => void
}>) {
  const [focusedId, setFocusedId] = useState<string>()
  const tabStop =
    options.find(({ id }) => id === focusedId) ??
    options.find(({ id }) => id === selectedId) ??
    options[0]
  if (!tabStop) return null

  return (
    <ul className="scope-list" role="listbox" aria-label={label} onKeyDown={moveScopeFocus}>
      {options.map((option) => {
        const selected = option.id === selectedId
        return (
          <li key={option.id} role="presentation">
            <button
              type="button"
              role="option"
              aria-selected={selected}
              className={selected ? 'is-active' : undefined}
              tabIndex={option.id === tabStop.id ? 0 : -1}
              onFocus={() => setFocusedId(option.id)}
              onClick={() => onSelect(option)}
            >
              <span>{optionLabel(option)}</span>
              {selected && <Check size={15} aria-hidden="true" />}
            </button>
          </li>
        )
      })}
    </ul>
  )
}

// Workspace + library scope picker. Workspaces come from the resolved shell
// bootstrap (already in AppContext); libraries are searched server-side because
// the shell only carries a bounded sample.
export function ScopeSwitcher({
  open,
  onOpenChange,
}: Readonly<{
  open: boolean
  onOpenChange: (open: boolean) => void
}>) {
  const { t } = useTranslation()
  const {
    workspaces,
    activeWorkspace,
    activeLibrary,
    locale,
    setActiveWorkspace,
    setActiveLibrary,
  } = useApp()
  const [workspaceFilter, setWorkspaceFilter] = useState('')
  const [librarySearch, setLibrarySearch] = useState('')
  const [debounced, setDebounced] = useState('')
  const [libraryLimit, setLibraryLimit] = useState(LIBRARY_PAGE_LIMIT)

  const handleOpenChange = (next: boolean) => {
    if (!next) {
      setWorkspaceFilter('')
      setLibrarySearch('')
      setDebounced('')
      setLibraryLimit(LIBRARY_PAGE_LIMIT)
    }
    onOpenChange(next)
  }

  useEffect(() => {
    const id = window.setTimeout(() => setDebounced(librarySearch), 250)
    return () => window.clearTimeout(id)
  }, [librarySearch])

  const visibleWorkspaces = useMemo(
    () => workspaces.filter((ws) => ws.name.toLowerCase().includes(workspaceFilter.toLowerCase())),
    [workspaces, workspaceFilter],
  )

  const libraryQuery = useQuery({
    queryKey: ['scope', 'libraries', activeWorkspace?.id, debounced, libraryLimit],
    enabled: open && !!activeWorkspace,
    queryFn: async () => {
      const page = unwrap(
        await Catalog.listCatalogLibraries({
          path: { workspaceId: activeWorkspace!.id },
          query: debounced ? { search: debounced, limit: libraryLimit } : { limit: libraryLimit },
        }),
      )
      return { items: page.items, total: page.totalCount }
    },
  })

  const libraryPage = libraryQuery.data

  return (
    <Modal open={open} onOpenChange={handleOpenChange} title={t('shell.switchScope')} wide>
      <div className="scope-switcher">
        <section>
          <header>
            <Building2 size={15} aria-hidden="true" />
            <span>{t('common.workspace')}</span>
          </header>
          <SearchBox
            value={workspaceFilter}
            onChange={setWorkspaceFilter}
            placeholder={t('shell.searchWorkspaces')}
          />
          <ScopeList
            label={t('common.workspace')}
            options={visibleWorkspaces}
            selectedId={activeWorkspace?.id}
            optionLabel={(workspace) => workspace.name}
            onSelect={(workspace) => {
              if (workspace.id === activeWorkspace?.id) return
              setLibrarySearch('')
              setDebounced('')
              setLibraryLimit(LIBRARY_PAGE_LIMIT)
              // The scope context clears the previous library atomically.
              setActiveWorkspace(workspace)
            }}
          />
          {visibleWorkspaces.length === 0 && (
            <p className="scope-empty" role="status">
              {t('common.noMatches')}
            </p>
          )}
        </section>
        <section>
          <header>
            <LibraryIcon size={15} aria-hidden="true" />
            <span>{t('common.library')}</span>
          </header>
          <SearchBox
            value={librarySearch}
            onChange={(value) => {
              setLibrarySearch(value)
              setLibraryLimit(LIBRARY_PAGE_LIMIT)
            }}
            placeholder={t('shell.searchLibraries')}
            disabled={!activeWorkspace}
          />
          {libraryPage && (
            <div className="scope-list-summary" aria-live="polite">
              <span>
                {t('shell.libraryCount', {
                  shown: libraryPage.items.length,
                  total: libraryPage.total,
                })}
              </span>
              {libraryPage.total > libraryPage.items.length && (
                <span>{t('shell.refineLibrarySearch')}</span>
              )}
              {libraryQuery.isFetching && (
                <LoaderCircle className="spin" size={14} aria-label={t('common.loading')} />
              )}
            </div>
          )}
          {libraryQuery.isLoading && (
            <p className="scope-empty" role="status">
              {t('common.loading')}
            </p>
          )}
          {libraryQuery.isError && (
            <ErrorState
              title={t('shell.librariesUnavailable')}
              onRetry={() => void libraryQuery.refetch()}
              retrying={libraryQuery.isFetching}
            />
          )}
          {libraryPage && (
            <ScopeList
              label={t('common.library')}
              options={libraryPage.items}
              selectedId={activeLibrary?.id}
              optionLabel={(library) => library.displayName}
              onSelect={(library) => {
                void setActiveLibrary(mapCatalogLibrary(library, locale))
                handleOpenChange(false)
              }}
            />
          )}
          {libraryPage?.items.length === 0 && (
            <p className="scope-empty" role="status">
              {t('common.noMatches')}
            </p>
          )}
          {libraryPage && libraryPage.total > libraryPage.items.length && (
            <Button
              size="sm"
              disabled={libraryQuery.isFetching}
              onClick={() =>
                setLibraryLimit((limit) => Math.min(limit + LIBRARY_PAGE_LIMIT, libraryPage.total))
              }
            >
              {t('common.showMore')}
            </Button>
          )}
        </section>
      </div>
    </Modal>
  )
}
