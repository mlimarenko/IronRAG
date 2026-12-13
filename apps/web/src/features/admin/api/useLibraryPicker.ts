import { useQuery } from '@tanstack/react-query'
import { useMemo } from 'react'
import { Catalog, queries, unwrap } from '@/shared/api'
import type { CatalogLibraryPageResponse, CatalogLibraryResponse } from '@/shared/api/generated'

/**
 * The catalog endpoint clamps `limit` to its own maximum. Read by the
 * documented server maximum so `offset` and the response window agree.
 */
const LIBRARY_PAGE_LIMIT = 100

/**
 * Read the whole authorized catalog in one query. A page that breaks the
 * offset chain, changes the total, repeats an id or overruns the total aborts
 * the read; only a repeated id gets one local restart from offset 0.
 */
async function readCatalog(
  workspaceId: string,
  signal: AbortSignal,
): Promise<CatalogLibraryResponse[]> {
  let restarted = false
  outer: for (;;) {
    const items: CatalogLibraryResponse[] = []
    const ids = new Set<string>()
    let offset = 0
    let total: number | null = null
    for (;;) {
      if (signal.aborted) throw new DOMException('Aborted', 'AbortError')
      const result = await Catalog.listCatalogLibraries({
        path: { workspaceId },
        query: { limit: LIBRARY_PAGE_LIMIT, offset },
        signal,
      })
      const page = unwrap<CatalogLibraryPageResponse>(result)
      if (!page || !Array.isArray(page.items) || typeof page.totalCount !== 'number') {
        throw new Error('catalog page is malformed')
      }
      if (page.offset !== offset) throw new Error('catalog page offset is inconsistent')
      if (total === null) {
        total = page.totalCount
      } else if (page.totalCount !== total) {
        throw new Error('catalog total count changed between pages')
      }
      if (page.items.length > LIBRARY_PAGE_LIMIT) {
        throw new Error('catalog page exceeds the server page size')
      }
      if (offset + page.items.length > total) {
        throw new Error('catalog page exceeds its total count')
      }
      if (page.items.length === 0) {
        if (offset < total) throw new Error('catalog ended before its total count')
        return items
      }
      for (const library of page.items) {
        if (library.workspaceId !== workspaceId) {
          throw new Error('catalog returned another workspace')
        }
      }
      const pageIds = new Set(page.items.map((library) => library.id))
      const overlap =
        pageIds.size !== page.items.length || page.items.some((library) => ids.has(library.id))
      if (overlap) {
        if (restarted) throw new Error('catalog order kept moving between pages')
        restarted = true
        continue outer
      }
      for (const id of pageIds) ids.add(id)
      items.push(...page.items)
      offset += page.items.length
      if (offset >= total) return items
    }
  }
}

export function useLibraryPicker(workspaceId: string, enabled: boolean) {
  const query = useQuery({
    queryKey: [...queries.listCatalogLibrariesQueryKey({ path: { workspaceId } }), 'complete'],
    queryFn: ({ signal }) => readCatalog(workspaceId, signal),
    enabled: enabled && Boolean(workspaceId),
    staleTime: 30_000,
    retry: false,
    refetchOnWindowFocus: false,
  })
  const libraries = useMemo(() => query.data ?? [], [query.data])
  const options = useMemo(() => {
    const nameCounts = new Map<string, number>()
    for (const library of libraries) {
      nameCounts.set(library.displayName, (nameCounts.get(library.displayName) ?? 0) + 1)
    }
    const labels = new Set<string>()
    return libraries.map(({ displayName, id, slug }) => {
      const duplicated = (nameCounts.get(displayName) ?? 0) > 1
      let label = duplicated ? `${displayName} · ${slug || id}` : displayName
      // A duplicate slug would make two choices read the same; the id is the
      // stable scope identity and always separates them.
      if (labels.has(label)) label = `${displayName} · ${id}`
      labels.add(label)
      return { value: id, label }
    })
  }, [libraries])
  const details = useMemo(
    () => new Map(libraries.map(({ id, displayName, slug }) => [id, { displayName, slug }])),
    [libraries],
  )
  return {
    query,
    options,
    details,
    failed: query.isError,
    complete: query.isSuccess && query.fetchStatus === 'idle',
    ready: query.isSuccess && query.fetchStatus === 'idle' && !!options.length,
  }
}
