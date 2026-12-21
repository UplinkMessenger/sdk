// Builds the drop-in chat and the owner's dashboard into dist/: `node build.mjs` (`--watch` to keep at it).
//   dist/uplink-chat-<version>-<hash>.js   one file for a <script> tag: defines <uplink-chat>. Named for what is in it, so
//                         it never changes: a page can pin it with the hash in dist/integrity.json, as the dashboard's lines do
//   dist/uplink-chat.js   the same, under a name that moves on with each release
//   dist/uplink-chat.mjs  the same as a module, for a bundler (import '@uplinkmessenger/uplink-chat')
//   dist/admin/           the dashboard: index.html, admin.css and admin.js, static, to host anywhere
import { build, context } from 'esbuild';
import { createHash } from 'node:crypto';
import { copyFile, mkdir, readFile, writeFile } from 'node:fs/promises';

const watch = process.argv.includes('--watch');
const common = { bundle: true, minify: !watch, sourcemap: watch ? 'inline' : false, target: ['es2020', 'safari15'], legalComments: 'eof', logLevel: 'info',
  banner: { js: '/* Uplink: https://github.com/UplinkMessenger/sdk (web/), MIT. */' } };
const chat = [
  { ...common, entryPoints: ['src/element.ts'], outfile: 'dist/uplink-chat.js', format: 'iife', globalName: 'UplinkChat' },
  { ...common, entryPoints: ['src/element.ts'], outfile: 'dist/uplink-chat.mjs', format: 'esm' },
];
// The dashboard names the chat's script in the lines it gives a site, so it is built after it and told its file and hash.
const admin = (file, integrity) => ({ ...common, entryPoints: ['src/admin.ts'], outfile: 'dist/admin/admin.js', format: 'iife',
  define: { CHAT_FILE: JSON.stringify(file), CHAT_INTEGRITY: JSON.stringify(integrity) } });

await mkdir('dist/admin', { recursive: true });
for (const f of ['index.html', 'admin.css']) await copyFile(`admin/${f}`, `dist/admin/${f}`);
if (watch) for (const j of [...chat, admin('uplink-chat.js', '')]) await (await context(j)).watch();
else {
  await Promise.all(chat.map((j) => build(j)));
  const script = await readFile('dist/uplink-chat.js');
  // A page that doesn't say it is UTF-8 reads the script as something else: every other character has to be an escape.
  if (script.some((b) => b > 126)) throw new Error('dist/uplink-chat.js has characters that are not ASCII: write them as \\u{…}');
  const { version } = JSON.parse(await readFile('package.json', 'utf8'));
  const file = `uplink-chat-${version}-${createHash('sha256').update(script).digest('hex').slice(0, 12)}.js`;
  const integrity = `sha384-${createHash('sha384').update(script).digest('base64')}`;
  await writeFile(`dist/${file}`, script);
  await writeFile('dist/integrity.json', `${JSON.stringify({ version, file, integrity }, null, 2)}\n`);
  await build(admin(file, integrity));
}
