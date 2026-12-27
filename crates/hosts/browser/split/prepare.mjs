// Explicit local build. Neither the staging xtask nor the browser downloads inputs.
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join, resolve, delimiter, dirname } from 'node:path';

const [inputs, work] = process.argv.slice(2, 4).map(p => resolve(p));
if (!work || process.argv.length > 5 || (process.argv[4] && process.argv[4] !== '--fetch'))
  throw Error('Usage: node prepare.mjs <local-inputs> <new-build-directory> [--fetch]');
const source = name => join(import.meta.dirname, name);
const pins = JSON.parse(readFileSync(source('pins.json')));
const adapter = join(work, 'adapter');
const assets = join(work, 'assets');
const target = 'wasm32-unknown-unknown';
const run = (cwd, tool, args, options = {}) =>
  execFileSync(tool, args, { cwd, stdio: 'inherit', ...options });
function checked(path, expected) {
  const bytes = readFileSync(path);
  const hash = createHash('sha256').update(bytes).digest('hex');
  const allowed = Array.isArray(expected) ? expected : [expected];
  if (!allowed.includes(hash)) throw Error('SHA-256 mismatch for ' + path + ': ' + hash);
  return bytes;
}

mkdirSync(work);
mkdirSync(adapter);
for (const [name, hash] of Object.entries(pins.inputs))
  writeFileSync(join(work, name), checked(join(inputs, name), hash));
const upstream = 'wasmsh-' + pins.wasmsh_version;
run(adapter, 'tar', ['-xzf', join(work, 'v' + pins.wasmsh_version), ...['Cargo.toml', 'Cargo.lock', 'crates', 'LICENSE'].map(p => upstream + '/' + p)]);
run(join(adapter, upstream), 'git', ['apply', '--no-index', source('adapter/wasmsh.patch')], {
  env: { ...process.env, GIT_CEILING_DIRECTORIES: work },
});
for (const file of ['Cargo.toml.in', 'Cargo.lock', 'lib.rs'])
  writeFileSync(join(adapter, file.replace(/\.in$/, '')), readFileSync(source('adapter/' + file)));
const rustc = args => execFileSync('rustc', args, {encoding: 'utf8'}).trim();
const version = rustc(['-vV']);
if (!version.startsWith('rustc 1.100.1 ')) throw Error('Expected rustc 1.100.1, got ' + version);
const host = version.match(/^host: (.+)$/m)[1].trim();
const commit = version.match(/^commit-hash: ([0-9a-f]{40})$/m)[1];
const sysroot = rustc(['--print', 'sysroot']);
const bin = join(sysroot, 'lib', 'rustlib', host, 'bin');
if (process.argv[4] === '--fetch') run(adapter, 'cargo', ['fetch','--locked','--target',target]);
const metadata = JSON.parse(run(adapter, 'cargo',
  ['metadata', '--locked', '--offline', '--filter-platform', target, '--format-version', '1'],
  {stdio: ['ignore','pipe','inherit']}));
const inventory = metadata.packages.filter(p => p.id !== metadata.resolve.root)
  .map(({name, version, license}) => [name,version,license]).sort();
for (const [name, , license] of inventory) {
  if (!['MIT','Apache-2.0','MIT OR Apache-2.0','Apache-2.0 OR MIT','Unicode-3.0',
    'Unlicense OR MIT','(MIT OR Apache-2.0) AND Unicode-3.0'].includes(license))
    throw Error('Review required for ' + name + ' license ' + license);
}
writeFileSync(join(work, 'licenses.json'), JSON.stringify(inventory, null, 2));
checked(join(work, 'licenses.json'), pins.licenses);
// Panic locations otherwise embed the build directory, rust-src sysroot and private Cargo home.
const registry = new Set(metadata.packages.filter(p => p.source)
  .map(p => dirname(dirname(p.manifest_path))));
const flags = [
  '--remap-path-prefix=' + work + '=/build',
  '--remap-path-prefix=' + join(sysroot, 'lib', 'rustlib', 'src', 'rust') + '=/rustc/' + commit,
  '--remap-path-prefix=' + sysroot + '=/sysroot',
  ...Array.from(registry, path => '--remap-path-prefix=' + path + '=/registry'),
];
run(adapter, 'cargo', ['build','--locked','--offline','--release','--target',target],
  {env: {...process.env, PATH: bin + delimiter + process.env.PATH, CARGO_ENCODED_RUSTFLAGS: flags.join('\x1f')}});
run(work, 'tar', ['-xzf','binaryen-132.0.0.tgz','package/bin/wasm-opt','package/bin/package.json','package/package.json']);
run(work, process.execPath, ['package/bin/wasm-opt', 'adapter/target/' + target + '/release/browser_shell.wasm',
  '--all-features','--asyncify','--pass-arg=asyncify-imports@broker.invoke','-Oz','-o','shell.wasm']);
const shell = checked(join(work, 'shell.wasm'), pins.shell);
mkdirSync(assets);
writeFileSync(join(assets, 'shell.wasm'), shell);
const python = join(work, 'python');
mkdirSync(python);
run(python, 'tar', ['-xzf',join(work, 'pyodide-' + pins.pyodide_version + '.tgz'),
  ...Object.keys(pins.python).filter(p => !p.endsWith('.whl')).map(p => 'package/' + p)]);
for (const [name, hash] of Object.entries(pins.python)) {
  const dir = name.endsWith('.whl') ? inputs : join(python, 'package');
  writeFileSync(join(assets, name), checked(join(dir, name), hash));
}
writeFileSync(join(assets, 'browser-host-assets.json'), JSON.stringify(pins) + '\n');
