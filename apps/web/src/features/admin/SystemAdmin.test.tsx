import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter } from 'react-router-dom'
import { expect, it, vi } from 'vitest'
import SystemAdmin from './SystemAdmin'

const readHealth = vi.hoisted(() => vi.fn())
vi.mock('@/shared/contexts/app-context', () => ({ useApp: () => ({ locale: 'en' }) }))
vi.mock('@/shared/api/version', () => ({
  versionApi: { getLatestVersion: async () => ({ status: 'current' }) },
}))
vi.mock('@/shared/api', () => ({
  queries: {
    getReadinessOptions: () => ({ queryKey: ['health'], queryFn: readHealth }),
    getLatestVersionQueryKey: () => ['version'],
    getMcpCapabilitiesOptions: () => ({
      queryKey: ['mcp'],
      queryFn: async () => ({
        tokenKind: 'system',
        visibleLibraryCount: 1,
        visibleWorkspaceCount: 1,
        tools: [],
      }),
    }),
    getAssistantSystemPromptOptions: () => ({
      queryKey: ['prompt'],
      queryFn: async () => ({ template: 'Use the supplied context.' }),
    }),
  },
}))

it('replaces stale health on failure, keeps the MCP guide and retries just the failed check', async () => {
  const user = userEvent.setup()
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const healthy = { status: 'ok', mode: 'external' }
  const snapshot = {
    status: 'ready',
    dependencies: { postgres: healthy, redis: healthy, knowledgePlane: healthy },
    storage: { status: 'ok', provider: 'filesystem', topology: 'single_node' },
  }
  client.setQueryData(['health'], snapshot)
  readHealth.mockRejectedValueOnce(new Error('internal detail')).mockResolvedValueOnce({
    ...snapshot,
    status: 'degraded',
    dependencies: {
      ...snapshot.dependencies,
      knowledgePlane: { mode: 'postgres', status: 'down' },
    },
  })
  render(
    <MemoryRouter initialEntries={['/admin/system']}>
      <QueryClientProvider client={client}>
        <SystemAdmin />
      </QueryClientProvider>
    </MemoryRouter>,
  )

  const alert = await screen.findByRole('alert')
  expect(alert).toHaveTextContent('Failed to load system readiness.')
  expect(alert).not.toHaveTextContent('internal detail')
  expect(screen.queryByText('System is ready')).toBeNull()
  expect(screen.queryByText('Loading')).toBeNull()
  const clientToggle = screen.getByRole('button', { name: 'Claude Code' })
  await user.click(clientToggle)
  await user.click(screen.getByRole('button', { name: 'Try again' }))
  expect(await screen.findByText('System readiness is degraded')).toBeVisible()
  const dependency = screen.getByText('Knowledge base').parentElement!.parentElement!
  expect(within(dependency).getByText('PostgreSQL')).toBeVisible()
  expect(within(dependency).queryByText('Healthy')).toBeNull()
  expect(clientToggle).toHaveAttribute('aria-expanded', 'true')
  expect(readHealth).toHaveBeenCalledTimes(2)
})
