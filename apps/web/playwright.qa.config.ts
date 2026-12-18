import { defineConfig, devices } from '@playwright/test'

const qaBaseURL = process.env.QA_BASE_URL ?? 'http://127.0.0.1:4173'
const qaStorageStatePath = process.env.QA_STORAGE_STATE_PATH ?? 'visual-qa/.storage/state.json'
const qaUsesExternalServer = process.env.QA_EXTERNAL === '1'

// Set QA_EXTERNAL=1 and QA_BASE_URL for a deployed frontend. Otherwise Vite proxies /v1.
// Inject QA_LOGIN and QA_PASSWORD for one session, revoked after the run.
export default defineConfig({
  testDir: './visual-qa',
  testMatch: '**/*.spec.ts',
  fullyParallel: false,
  workers: 1,
  retries: 0,
  reporter: [['list']],
  outputDir: 'visual-qa/.artifacts',
  globalSetup: './visual-qa/global-setup.ts',
  use: {
    baseURL: qaBaseURL,
    storageState: qaStorageStatePath,
    trace: 'off',
    screenshot: 'off',
    video: 'off',
    launchOptions: {
      args: ['--no-sandbox', '--disable-dev-shm-usage'],
    },
  },
  projects: [
    {
      name: 'desktop',
      use: {
        ...devices['Desktop Chrome'],
        viewport: { width: 1440, height: 900 },
      },
    },
    {
      name: 'mobile',
      // The live assistant test checks both widths with one billable turn.
      testIgnore: '**/assistant-real-smoke.spec.ts',
      use: {
        ...devices['Pixel 7'],
      },
    },
  ],
  ...(!qaUsesExternalServer && {
    webServer: {
      command: 'npm run dev -- --host 127.0.0.1 --port 4173 --strictPort',
      url: qaBaseURL,
      reuseExistingServer: true,
      timeout: 120_000,
      stdout: 'ignore',
      stderr: 'pipe',
    },
  }),
})
