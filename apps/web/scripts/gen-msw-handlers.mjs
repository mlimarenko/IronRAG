#!/usr/bin/env node

import { readFileSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import url from 'node:url'
import { load } from 'js-yaml'

const __filename = url.fileURLToPath(import.meta.url)
const __dirname = path.dirname(__filename)
const repoRoot = path.resolve(__dirname, '..', '..', '..')
const yamlPath = path.join(repoRoot, 'apps/api/contracts/openapi.gen.yaml')
const outPath = path.resolve(__dirname, '..', 'src/shared/api/mocks/handlers.ts')

const METHODS = ['get', 'post', 'put', 'patch', 'delete']

const doc = load(readFileSync(yamlPath, 'utf8'))
if (!doc || typeof doc !== 'object' || !doc.paths) {
  throw new Error(`No paths found in ${yamlPath}`)
}

function responseFor(operation) {
  // The OIDC endpoints return redirects instead of a 2xx response.
  const [status] = Object.keys(operation.responses)
    .filter((code) => /^[23]\d{2}$/.test(code))
    .sort((a, b) => a.localeCompare(b))
  if (!status) throw new Error(`Missing success or redirect status for ${operation.operationId}`)

  const { content } = operation.responses[status]
  const [mediaType] = Object.keys(content ?? {})
  if (!mediaType) return `new HttpResponse(null, { status: ${status} })`
  if (status === '204' || status === '205' || status === '304') {
    throw new Error(`${operation.operationId} declares a body for HTTP ${status}`)
  }
  if (mediaType === 'application/json') {
    const schema = content[mediaType].schema
    const ref = schema?.$ref
    const body = ref
      ? `jsonFixture(${JSON.stringify(ref.split('/').at(-1))})`
      : schema?.type === 'array'
        ? '[]'
        : '{}'
    return `HttpResponse.json(${body}, { status: ${status} })`
  }
  return `new HttpResponse(null, { status: ${status}, headers: { "Content-Type": ${JSON.stringify(mediaType)} } })`
}

const seen = new Set()
const lines = []
for (const [openapiPath, item] of Object.entries(doc.paths)) {
  // Convert `/v1/foo/{bar}` -> `/v1/foo/:bar` for MSW path syntax.
  const mswPath = openapiPath.replaceAll('{', ':').replaceAll('}', '')
  for (const method of METHODS) {
    const operation = item[method]
    if (!operation) continue
    const operationId = operation.operationId ?? `${method}_${openapiPath}`
    const key = `${method.toUpperCase()} ${mswPath}`
    if (seen.has(key)) continue
    seen.add(key)
    lines.push(
      `  http.${method}(${JSON.stringify(mswPath)}, () => ${responseFor(operation)}), // ${operationId}`,
    )
  }
}

const banner = `// Generated from apps/api/contracts/openapi.gen.yaml by make frontend-mocks-regen. Do not edit.

import { http, HttpResponse } from "msw";
import { jsonFixture } from "./fixtures/response";

export const handlers = [
${lines.join('\n')}
];
`

writeFileSync(outPath, banner)
console.log(`gen-msw-handlers: wrote ${lines.length} handlers to ${outPath}`)
