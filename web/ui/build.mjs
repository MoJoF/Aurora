// Сборка страницы: файлы оболочки и версия сборки (COMMUNICATION_V1.md §8.1).
//
// Порядок: этот скрипт копирует статические файлы в dist и подставляет версию в sw.js, затем `tsc` кладёт рядом
// app.js. Версия — хеш исходников: оболочка в кэше service worker обновляется вместе со сборкой.

import { createHash } from 'node:crypto';
import { cp, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.dirname(fileURLToPath(import.meta.url));
const dist = path.join(root, 'dist');

const staticFiles = ['index.html', 'styles.css', 'manifest.webmanifest', 'sw.js'];
const sources = ['index.html', 'styles.css', 'manifest.webmanifest', 'sw.js', 'src/app.ts', 'src/api.ts'];

async function buildVersion() {
  const hash = createHash('sha256');
  for (const file of sources) {
    hash.update(await readFile(path.join(root, file)));
  }
  return hash.digest('hex').slice(0, 12);
}

const version = await buildVersion();
await rm(dist, { recursive: true, force: true });
await mkdir(dist, { recursive: true });
for (const file of staticFiles) {
  await cp(path.join(root, file), path.join(dist, file));
}
await cp(path.join(root, 'icons'), path.join(dist, 'icons'), {
  recursive: true,
  filter: (source) => !source.endsWith('generate.ps1'),
});

const sw = await readFile(path.join(root, 'sw.js'), 'utf8');
await writeFile(path.join(dist, 'sw.js'), sw.replace('__BUILD_VERSION__', version));
console.log(`страница собрана: версия ${version}`);
