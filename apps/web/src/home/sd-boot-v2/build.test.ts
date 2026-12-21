import { expect, test } from 'vite-plus/test';
import { execFileSync } from 'node:child_process';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { sha256 } from '../../patch/patcher';
import { storeName } from '../../ota/release';
import { buildCard, cardFiles } from './build';
import { sdBootV2Plan } from './plan';

test('the card ZIP holds every checked file and a clean Git repository of FUJIMOD', async () => {
  const encode = (text: string) => new TextEncoder().encode(text);
  const boot = encode('stage 2'),
    recipe = encode('{"name":"A"}\n'),
    patch = encode('patch bytes');
  const bootSha = await sha256(boot),
    recipeSha = await sha256(recipe),
    patchSha = await sha256(patch);
  const served = new Map<string, Uint8Array>([
    ['/releases/1.0/STAGE2.BIN', boot],
    ['/releases/1.0/RECIPE.JSN', recipe],
    [`/releases/1.0/${storeName(patchSha)}`, patch],
  ]);
  const requested: string[] = [];
  const fetcher = (async (input: URL | RequestInfo) => {
    const url = new URL(input instanceof Request ? input.url : input);
    requested.push(url.href);
    const data = served.get(url.pathname);
    return data ? new Response(data.slice()) : new Response(null, { status: 404 });
  }) as typeof fetch;
  const processor = 'EXR Processor II';
  const plan = sdBootV2Plan({
    cameras: [
      {
        id: 'X70-110',
        model: 'X70',
        version: '1.10',
        processor,
        mods: ['recipes'],
        download_url: 'https://example.org/',
      },
    ],
    card: [
      ...['FFBOOT.BIN', 'FFSYS.BIN', 'FM_EXR2.BIN'].map((path) => ({
        path,
        asset: 'STAGE2.BIN',
        sha256: bootSha,
        bytes: boot.length,
        processor,
      })),
      {
        path: 'FUJIMOD/RECIPES/A.JSN',
        asset: 'RECIPE.JSN',
        sha256: recipeSha,
        bytes: recipe.length,
      },
    ],
    releases: new Map([
      [
        'X70-110',
        {
          firmware: 'X70-110',
          version: '1.0',
          fs: { '/firmware.patch': { sha256: patchSha, size: patch.length } },
        },
      ],
    ]),
    excluded: new Set(),
  });
  expect(plan.problems).toEqual([]);
  const zip = await buildCard(plan.files, {
    assetBase: 'https://fujimod.test/releases/1.0/',
    fetcher,
  });
  expect(requested).toContain(`https://fujimod.test/releases/1.0/${storeName(patchSha)}`);
  const directory = await mkdtemp(join(tmpdir(), 'sd-card-zip-'));
  try {
    await writeFile(join(directory, 'card.zip'), new Uint8Array(await zip.arrayBuffer()));
    execFileSync('unzip', ['-q', 'card.zip', '-d', 'card'], { cwd: directory });
    const card = join(directory, 'card');
    expect(await readFile(join(card, 'FM_EXR2.BIN'), 'utf8')).toBe('stage 2');
    expect(await readFile(join(card, 'FUJIMOD/SYSTEM/STORE', storeName(patchSha)), 'utf8')).toBe(
      'patch bytes',
    );
    expect(JSON.parse(await readFile(join(card, 'FUJIMOD/SYSTEM/X70-110/A.JSN'), 'utf8'))).toEqual({
      gen: 1,
      version: '1.0',
      fs: { '/firmware.patch': patchSha },
    });
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test('cardFiles resolves release and store assets through their owning release', async () => {
  const releaseV1 = new TextEncoder().encode('release v1 asset');
  const releaseV2 = new TextEncoder().encode('release v2 asset');
  const storeData = new TextEncoder().encode('store asset');
  const storeSha = await sha256(storeData);
  const urls: string[] = [];
  const fetcher = (async (input: URL | RequestInfo) => {
    const url = new URL(input instanceof Request ? input.url : input);
    urls.push(url.href);
    if (url.pathname === '/releases/v1/STAGE2.BIN') return new Response(releaseV1.slice());
    if (url.pathname === '/releases/v2/STAGE2.BIN') return new Response(releaseV2.slice());
    if (url.pathname === `/releases/v1/${storeName(storeSha)}`)
      return new Response(storeData.slice());
    return new Response(null, { status: 404 });
  }) as typeof fetch;
  const files = await cardFiles(
    [
      {
        path: 'FFBOOT.BIN',
        from: 'release',
        asset: 'STAGE2.BIN',
        releaseTag: 'v1',
        sha256: await sha256(releaseV1),
        bytes: releaseV1.length,
      },
      {
        path: 'FFSYS.BIN',
        from: 'release',
        asset: 'STAGE2.BIN',
        releaseTag: 'v2',
        sha256: await sha256(releaseV2),
        bytes: releaseV2.length,
      },
      {
        path: `FUJIMOD/SYSTEM/STORE/${storeName(storeSha)}`,
        from: 'store',
        name: storeName(storeSha),
        releaseTag: 'v1',
        sha256: storeSha,
        bytes: storeData.length,
      },
    ],
    {
      assetBase: 'https://fujimod.test/releases/v2/',
      releaseBases: {
        v1: 'https://fujimod.test/releases/v1/',
        v2: 'https://fujimod.test/releases/v2/',
      },
      fetcher,
    },
  );
  expect(urls.sort()).toEqual(
    [
      'https://fujimod.test/releases/v1/STAGE2.BIN',
      'https://fujimod.test/releases/v2/STAGE2.BIN',
      `https://fujimod.test/releases/v1/${storeName(storeSha)}`,
    ].sort(),
  );
  expect(files.map((file) => [file.path, new TextDecoder().decode(file.bytes)])).toEqual([
    ['FFBOOT.BIN', 'release v1 asset'],
    ['FFSYS.BIN', 'release v2 asset'],
    [`FUJIMOD/SYSTEM/STORE/${storeName(storeSha)}`, 'store asset'],
  ]);
});

test('a file whose bytes differ from the release is refused', async () => {
  const fetcher = (async () => new Response('tampered')) as typeof fetch;
  await expect(
    buildCard(
      [{ path: 'FFBOOT.BIN', from: 'release', asset: 'A.BIN', sha256: 'a'.repeat(64), bytes: 8 }],
      {
        assetBase: 'https://fujimod.test/releases/1/',
        fetcher,
      },
    ),
  ).rejects.toThrow(/integrity/);
});

test('a response body without async iteration, as in Safari, still downloads', async () => {
  const data = new TextEncoder().encode('stage 2');
  const fetcher = (async () => {
    const response = new Response(data.slice());
    Object.defineProperty(response.body, Symbol.asyncIterator, { value: undefined });
    return response;
  }) as typeof fetch;
  const zip = await buildCard(
    [
      {
        path: 'FFBOOT.BIN',
        from: 'release',
        asset: 'A.BIN',
        sha256: await sha256(data),
        bytes: data.length,
      },
    ],
    { assetBase: 'https://fujimod.test/releases/1/', fetcher },
  );
  expect(zip.size).toBeGreaterThan(data.length);
});
