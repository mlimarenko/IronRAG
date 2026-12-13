import { defineConfig } from 'vitest/config'
import react from '@vitejs/plugin-react'
import path from 'node:path'
import { availableParallelism } from 'node:os'
import { readFileSync } from 'node:fs'

const packageJson = JSON.parse(
  readFileSync(new URL('./package.json', import.meta.url), 'utf8'),
) as { version?: string }

// Vitest defaults to availableParallelism() - 1 workers, which follows the CPU
// count visible to Node rather than the CI runner's budget. Cap the CI pool so
// per-file jsdom environments share the runner instead of starving tests;
// per-file isolation stays on.
const ciMaxWorkers = Math.min(availableParallelism(), 4)

export default defineConfig({
  define: {
    __APP_VERSION__: JSON.stringify(packageJson.version ?? '0.0.0'),
  },
  plugins: [react()],
  test: {
    environment: 'jsdom',
    globals: true,
    maxWorkers: process.env.CI ? ciMaxWorkers : undefined,
    setupFiles: ['./src/shared/test/setup.ts'],
    include: [
      'src/**/*.{test,spec}.{ts,tsx}',
      'visual-qa/**/*.test.ts',
      // Gates that guard the build itself are tested here too: the e2e spec
      // gate has to fail on a suite that quietly stopped running, and a gate
      // nobody tests is the same trap one level up.
      'scripts/**/*.test.mjs',
    ],
    coverage: {
      provider: 'v8',
      reporter: [
        'text',
        'json-summary',
        'html',
        ['lcov', { projectRoot: path.resolve(import.meta.dirname, '../..') }],
      ],
      reportsDirectory: 'coverage',
      exclude: [
        'src/shared/api/generated/**',
        'src/shared/api/mocks/handlers.ts',
        '**/*.stories.tsx',
        '**/*.test.tsx',
        'tests/e2e/**',
      ],
      thresholds: {
        // Ratchet against the measured 2026-07 quality baseline. Keep a small
        // instrumentation margin, but do not allow broad coverage erosion.
        lines: 66.5,
        functions: 55.5,
        statements: 63.5,
        branches: 54.8,
      },
    },
  },
  resolve: {
    alias: { '@': path.resolve(import.meta.dirname, './src') },
  },
})
