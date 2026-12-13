import { readFileSync } from 'node:fs'
import { JSDOM } from 'jsdom'

const html = JSDOM.fragment(readFileSync(new URL('./dist/index.html', import.meta.url), 'utf8'))
const entries = Array.from(html.querySelectorAll('script[src]'), (script) =>
  script.getAttribute('src'),
).filter((src) => /^\/assets\/[\w.-]+\.js$/.test(src))

if (entries.length === 0) {
  throw new Error('No bundled JavaScript entry in dist/index.html')
}

export default [
  ...entries.map((src) => ({
    name: 'main entry chunk',
    path: `dist${src}`,
    limit: '150 KB',
    gzip: true,
  })),
  {
    name: 'application bootstrap chunk',
    path: 'dist/assets/App-*.js',
    limit: '150 KB',
    gzip: true,
  },
  {
    name: 'graph feature chunk',
    path: 'dist/assets/GraphPage-*.js',
    limit: '60 KB',
    gzip: true,
  },
]
