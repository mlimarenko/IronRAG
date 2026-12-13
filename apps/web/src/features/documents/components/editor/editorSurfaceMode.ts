import type { ContentDocumentDetailResponse } from '@/shared/api/generated'
import { getDocumentSourceFormat } from '../../model/documentAdapter'

export type EditorSurfaceMode = 'prose' | 'table' | 'code' | 'raw_text'

type ResolveEditorSurfaceModeOptions = {
  markdown: string
  sourceFormat?: string
}

const TABLE_SOURCE_FORMATS = new Set(['csv', 'tsv', 'xls', 'xlsx', 'xlsb', 'ods'])
const PLAIN_TEXT_SOURCE_FORMATS = new Set(['txt', 'text', 'log'])
const CODE_SOURCE_FORMATS = new Set([
  'rs',
  'ts',
  'tsx',
  'js',
  'jsx',
  'json',
  'jsonl',
  'ndjson',
  'xml',
  'html',
  'htm',
  'py',
  'go',
  'java',
  'c',
  'cc',
  'cpp',
  'cxx',
  'h',
  'hpp',
  'cs',
  'php',
  'rb',
  'sh',
  'bash',
  'zsh',
  'sql',
  'yaml',
  'yml',
  'toml',
])
const EDITABLE_TEXT_FORMATS = new Set([
  ...PLAIN_TEXT_SOURCE_FORMATS,
  ...CODE_SOURCE_FORMATS,
  'md',
  'markdown',
  'csv',
  'tsv',
])
const MIME_SOURCE_FORMATS = new Map<string, string>([
  ['application/pdf', 'pdf'],
  ['application/json', 'json'],
  ['application/x-ndjson', 'json'],
  ['application/x-yaml', 'yaml'],
  ['application/yaml', 'yaml'],
  ['application/xml', 'xml'],
  ['application/vnd.ms-excel', 'xls'],
  ['application/vnd.openxmlformats-officedocument.spreadsheetml.sheet', 'xlsx'],
  ['application/vnd.oasis.opendocument.spreadsheet', 'ods'],
  ['application/msword', 'doc'],
  ['application/vnd.openxmlformats-officedocument.wordprocessingml.document', 'docx'],
  ['text/markdown', 'md'],
  ['text/plain', 'txt'],
  ['text/csv', 'csv'],
  ['text/tab-separated-values', 'tsv'],
  ['text/x-rust', 'rs'],
  ['text/x-python', 'py'],
  ['text/javascript', 'js'],
  ['text/typescript', 'ts'],
  ['image/jpeg', 'jpg'],
])

function normalizeSourceFormat(sourceFormat?: string): string | undefined {
  const raw = sourceFormat?.trim().toLowerCase().replace(/^\./, '')
  if (!raw) {
    return undefined
  }

  const mapped = MIME_SOURCE_FORMATS.get(raw)
  if (mapped) {
    return mapped
  }

  const mimeMatch = /^([a-z0-9.+-]+)\/([a-z0-9.+-]+)$/u.exec(raw)
  if (mimeMatch?.[1] === 'image') {
    return mimeMatch[2] === 'jpeg' ? 'jpg' : mimeMatch[2]
  }

  return raw
}

function isTableLikeSourceFormat(sourceFormat?: string): boolean {
  const normalized = normalizeSourceFormat(sourceFormat)
  return normalized ? TABLE_SOURCE_FORMATS.has(normalized) : false
}

function isCodeLikeSourceFormat(sourceFormat?: string): boolean {
  const normalized = normalizeSourceFormat(sourceFormat)
  return normalized ? CODE_SOURCE_FORMATS.has(normalized) : false
}

export function editableRevision(detail: ContentDocumentDetailResponse | null) {
  if (!detail) return null
  const revision = detail.activeRevision
  if (
    !revision?.id ||
    detail.document.document_state !== 'active' ||
    detail.document.id !== revision.document_id ||
    detail.document.library_id !== revision.library_id ||
    detail.document.workspace_id !== revision.workspace_id ||
    detail.head?.readable_revision_id !== revision.id ||
    detail.head.document_id !== revision.document_id ||
    detail.head.visibility_intent_id
  )
    return null
  return revision
}

// A rendered Markdown preview is not a replacement for the original file.
export function editableSource(detail: ContentDocumentDetailResponse | null) {
  if (!detail) return null
  const revision = editableRevision(detail)
  const { fileName, sourceAccess: access } = detail
  if (
    !revision ||
    !fileName?.trim() ||
    detail.webPageProvenance ||
    !['upload', 'replace', 'append', 'edit'].includes(revision.content_source_kind) ||
    !revision.storage_key?.trim() ||
    access?.kind !== 'stored_document' ||
    access.href !== `/v1/content/documents/${revision.document_id}/source?revisionId=${revision.id}`
  )
    return null

  const mime = revision.mime_type.split(';')[0]?.trim().toLowerCase() ?? ''
  const format = getDocumentSourceFormat({ fileName, fileType: mime })
  if (
    !EDITABLE_TEXT_FORMATS.has(format) ||
    !(
      mime.startsWith('text/') ||
      mime === 'application/octet-stream' ||
      EDITABLE_TEXT_FORMATS.has(MIME_SOURCE_FORMATS.get(mime) ?? '')
    )
  )
    return null

  return { fileName, revision, href: access.href }
}

export function resolveEditorSurfaceMode({
  markdown,
  sourceFormat,
}: ResolveEditorSurfaceModeOptions): EditorSurfaceMode {
  if (PLAIN_TEXT_SOURCE_FORMATS.has(normalizeSourceFormat(sourceFormat) ?? '')) {
    return 'raw_text'
  }
  if (isTableLikeSourceFormat(sourceFormat)) {
    return 'table'
  }

  if (isCodeLikeSourceFormat(sourceFormat)) {
    return 'code'
  }

  const tableSignal = countTableSignals(markdown)
  const codeSignal = countCodeSignals(markdown)

  if (tableSignal > 0 && tableSignal >= codeSignal) {
    return 'table'
  }

  if (codeSignal > 0) {
    return 'code'
  }

  return 'prose'
}

function countTableSignals(markdown: string): number {
  const normalized = markdown.replace(/\r\n?/g, '\n')
  const lines = normalized.split('\n')
  const tableRows = lines.filter(isMarkdownTableLine)
  const separatorCount = tableRows.filter(isMarkdownTableSeparatorLine).length

  if (separatorCount === 0 || tableRows.length < 2) {
    return 0
  }

  return separatorCount + tableRows.length
}

function isMarkdownTableLine(line: string): boolean {
  return line.startsWith('|') && line.endsWith('|')
}

function isMarkdownTableSeparatorLine(line: string): boolean {
  if (!isMarkdownTableLine(line)) {
    return false
  }

  const cells = line.slice(1, -1).split('|')
  return cells.length > 0 && cells.every(isMarkdownSeparatorCell)
}

function isMarkdownSeparatorCell(cell: string): boolean {
  const normalized = cell.trim()
  const body = normalized.replace(/^:/, '').replace(/:$/, '')
  return body.length >= 3 && [...body].every((character) => character === '-')
}

function countCodeSignals(markdown: string): number {
  const normalized = markdown.replace(/\r\n?/gu, '\n')
  const fenceMatches = normalized.split('```').length - 1
  if (fenceMatches >= 2) {
    return fenceMatches
  }

  const lines = normalized.split('\n').map((line) => line.trim())
  const score = lines.reduce((total, line) => total + codeLineScore(line), 0)
  return score >= 3 ? score : 0
}

function codeLineScore(line: string): number {
  if (!line) {
    return 0
  }
  if (hasCodeDelimiterStructure(line)) {
    return 1
  }
  if (hasAssignmentStructure(line)) {
    return 2
  }
  if (line.startsWith('//') || line.startsWith('/*') || line.startsWith('#[')) {
    return 1
  }
  return 0
}

function hasCodeDelimiterStructure(line: string): boolean {
  const delimiters = new Set(['{', '}', '(', ')', '[', ']', ';', ','])
  if ([...line].every((character) => delimiters.has(character))) {
    return true
  }
  return ['{', '}', ';'].some((suffix) => line.endsWith(suffix))
}

function hasAssignmentStructure(line: string): boolean {
  const assignmentIndex = line.indexOf('=')
  if (assignmentIndex <= 0 || assignmentIndex >= line.length - 1) {
    return false
  }
  return line[assignmentIndex - 1] !== '=' && line[assignmentIndex + 1] !== '='
}
