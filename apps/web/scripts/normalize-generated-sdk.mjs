import { readFile, writeFile } from 'node:fs/promises'
import path from 'node:path'

const outputPath = process.argv[2]
if (!outputPath) throw new Error('generated SDK output path is required')

// Keep the generated transport. Patch strict optional types and preserve the
// query-key and SSE behavior the app already relies on.
const fixes = {
  '@tanstack/react-query.gen.ts': [
    [
      'baseUrl: options?.baseUrl || (options?.client ?? client).getConfig().baseUrl',
      'baseUrl: options?.baseUrl ?? (options?.client ?? client).getConfig().baseUrl',
    ],
  ],
  'client/client.gen.ts': [
    [
      'body: opts.body as BodyInit | null | undefined,',
      'body: (opts.body as BodyInit | null | undefined) ?? null,',
    ],
  ],
  'client/types.gen.ts': [['serializedBody?: string;', 'serializedBody?: string | undefined;']],
  'core/params.gen.ts': [
    [
      'map: config.map,\n        });',
      '...(config.map !== undefined ? { map: config.map } : {}),\n        });',
    ],
  ],
  'core/pathSerializer.gen.ts': [
    ['allowReserved?: boolean;', 'allowReserved?: boolean | undefined;'],
  ],
  'core/serverSentEvents.gen.ts': [
    [
      'const headers =\n        options.headers instanceof Headers\n          ? options.headers\n          : new Headers(options.headers as Record<string, string> | undefined);',
      'const headers = new Headers(options.headers);',
    ],
    [
      'body: options.serializedBody,',
      '...(options.serializedBody !== undefined ? { body: options.serializedBody } : {}),',
    ],
    [
      'try {\n            reader.cancel();\n          } catch {\n            // noop\n          }',
      'void reader.cancel().catch(() => {});',
    ],
    ['event: eventName,', '...(eventName !== undefined ? { event: eventName } : {}),'],
    ['id: lastEventId,', '...(lastEventId !== undefined ? { id: lastEventId } : {}),'],
  ],
  'core/utils.gen.ts': [
    [
      'path?: Record<string, unknown>;\n  query?: Record<string, unknown>;',
      'path?: Record<string, unknown> | undefined;\n  query?: Record<string, unknown> | undefined;',
    ],
  ],
  'sdk.gen.ts': [],
}

for (const [file, replacements] of Object.entries(fixes)) {
  const filePath = path.join(outputPath, file)
  let source = await readFile(filePath, 'utf8')
  for (const [before, after] of replacements) {
    const offset = source.indexOf(before)
    if (offset === -1 || source.includes(before, offset + before.length)) {
      throw new Error(`unexpected @hey-api output in ${file}: ${before.trim()}`)
    }
    source = source.replace(before, after)
  }
  await writeFile(filePath, source.replace(/[ \t]+$/gm, ''), 'utf8')
}
