import { expect, test, vi } from 'vite-plus/test';
import { loadRelease, loadReleaseFiles, releaseAssetUrl } from './release.ts';
import { validateIndex, verifyPatch } from './catalog.ts';
import { sha256 } from './patcher.ts';
const source = 'a'.repeat(64);
async function encodePatch(sourceSha: string, firmware: string, release: string, fpupdate = false) {
  const program = new Uint8Array(20);
  const identity = { bytes: 1, sha256: sourceSha };
  const metadata = new TextEncoder().encode(
    JSON.stringify({
      schema: 1,
      source: { bytes: 10, sha256: sourceSha },
      outputs: {
        ffboot: identity,
        ffsys: identity,
        ...(fpupdate ? { fpupdate: identity } : {}),
      },
      commands: 1,
      program_sha256: await sha256(program),
      firmware,
      release,
      mods: [],
    }),
  );
  const patch = new Uint8Array(12 + metadata.length + program.length);
  patch.set(new TextEncoder().encode('FJMODP01'));
  new DataView(patch.buffer).setUint32(8, metadata.length, true);
  patch.set(metadata, 12);
  patch.set(program, 12 + metadata.length);
  return patch;
}
async function fixture(sd_boot_v1_installable = false, fpupdate = false) {
  const notes = '# Release\n\nRelease notes.';
  const patch = await encodePatch(source, 'test-100', 'v2', fpupdate);
  const index = {
    schema: 2 as const,
    release: 'v2',
    patches: { [source]: 'test.fmpatch' },
    notes: { name: 'notes.md' },
    firmwares: [
      {
        id: 'test-100',
        model: 'Test',
        version: '1.00',
        sha256: source,
        bytes: 10,
        release_date: '2026-01-01',
        download_url: 'https://example.org/',
        patch_sha256: await sha256(patch),
        patch_bytes: patch.length,
        boot_instructions: ['Copy files.'],
        update_filename: 'FWUP0009.DAT',
        mods: [],
        downloads: { sd_boot_v1: true, sd_boot_v1_installable },
      },
    ],
  };
  const files = new Map<string, Response>([
    [
      '/releases/current',
      Response.json({
        tag: 'v2',
        name: 'Release 2',
        published_at: '2026-10-26T00:00:00Z',
        prerelease: true,
      }),
    ],
    ['/releases/v2/patches.json', Response.json(index)],
    ['/releases/v2/notes.md', new Response(notes)],
    ['/releases/v2/test.fmpatch', new Response(patch)],
  ]);
  const fetcher = vi.fn<typeof fetch>(
    async (input) =>
      files.get(new URL(input instanceof Request ? input.url : input).pathname)?.clone() ??
      new Response(null, { status: 404 }),
  );
  return { notes, index, patch, fetcher, files };
}

test('release asset URLs resolve names by release tag and encode them', () => {
  expect(
    releaseAssetUrl({ assetBase: 'https://fujimod.com/releases/v2/' }, 'A B/fmpatch').href,
  ).toBe('https://fujimod.com/releases/v2/A%20B%2Ffmpatch');
  const release = {
    assetBase: 'https://fujimod.com/releases/v2/',
    releaseBases: {
      v1: 'https://fujimod.com/releases/v1/',
      v2: 'https://fujimod.com/releases/v2/',
    },
  };
  expect(releaseAssetUrl(release, 'shared.fmpatch', 'v1').href).toBe(
    'https://fujimod.com/releases/v1/shared.fmpatch',
  );
  expect(releaseAssetUrl(release, 'shared.fmpatch', 'v2').href).toBe(
    'https://fujimod.com/releases/v2/shared.fmpatch',
  );
});

test('runtime release fetches metadata and Markdown at same-origin URLs', async () => {
  const f = await fixture();
  const release = await loadRelease('https://fujimod.com/recovery/', f.fetcher);
  expect(release).toMatchObject({
    tag: 'v2',
    name: 'Release 2',
    prerelease: true,
    assetBase: 'https://fujimod.com/releases/v2/',
    notesText: '# Release\n\nRelease notes.',
    firmwares: [{ downloads: { sd_boot_v1: true, sd_boot_v1_installable: false } }],
    firmwareTags: { 'test-100': 'v2' },
    releaseBases: { v2: 'https://fujimod.com/releases/v2/' },
  });
  expect(
    f.fetcher.mock.calls.map(([url]) => (url instanceof Request ? url.url : url.toString())),
  ).toEqual([
    'https://fujimod.com/releases/current',
    'https://fujimod.com/releases/v2/patches.json',
    'https://fujimod.com/releases/v2/notes.md',
    'https://fujimod.com/releases/bodies',
  ]);
});

test('a missing bodies map keeps the single newest release', async () => {
  const f = await fixture();
  f.files.set('/releases/bodies', new Response(null, { status: 404 }));
  const release = await loadRelease('https://fujimod.com/', f.fetcher);
  expect(release).toMatchObject({
    assetBase: 'https://fujimod.com/releases/v2/',
    firmwares: [{ id: 'test-100' }],
    patches: f.index.patches,
    firmwareTags: { 'test-100': 'v2' },
    releaseBases: { v2: 'https://fujimod.com/releases/v2/' },
  });
});

test('each firmware uses the release named for its body even when asset names repeat', async () => {
  const f = await fixture();
  const x70Sha = f.index.firmwares[0].sha256;
  const xe2sSha = 'b'.repeat(64);
  const x70Patch = await encodePatch(x70Sha, 'x70-110', 'v2');
  const xe2sPatch = await encodePatch(xe2sSha, 'xe2s-111', 'v1');
  const firmware = async (id: string, version: string, digest: string, patch: Uint8Array) => ({
    ...f.index.firmwares[0],
    id,
    version,
    sha256: digest,
    patch_sha256: await sha256(patch),
    patch_bytes: patch.length,
  });
  const commonCard = {
    path: 'FFBOOT.BIN',
    asset: 'STAGE2.BIN',
    sha256: 'c'.repeat(64),
    bytes: 12,
    processor: 'EXR Processor II',
  };
  const x70Card = {
    path: 'FUJIMOD/SYSTEM/X70-110/FILE.BIN',
    asset: 'BODY.BIN',
    sha256: 'd'.repeat(64),
    bytes: 12,
    firmware: 'x70-110',
  };
  const xe2sCard = {
    path: 'FUJIMOD/SYSTEM/XE2S-111/FILE.BIN',
    asset: 'BODY.BIN',
    sha256: 'e'.repeat(64),
    bytes: 12,
    firmware: 'xe2s-111',
  };
  const v2 = {
    ...f.index,
    release: 'v2',
    patches: { [x70Sha]: 'shared.fmpatch' },
    firmwares: [await firmware('x70-110', '1.10', x70Sha, x70Patch)],
    sd_card_files: [commonCard, x70Card],
  };
  const v1 = {
    ...f.index,
    release: 'v1',
    patches: { [x70Sha]: 'shared.fmpatch', [xe2sSha]: 'shared.fmpatch' },
    firmwares: [
      await firmware('x70-110', '1.00', x70Sha, x70Patch),
      await firmware('xe2s-111', '1.11', xe2sSha, xe2sPatch),
    ],
    sd_card_files: [{ ...commonCard, asset: 'OLD-COMMON.BIN' }, x70Card, xe2sCard],
  };
  f.files.set('/releases/v2/patches.json', Response.json(v2));
  f.files.set('/releases/v1/patches.json', Response.json(v1));
  f.files.set(
    '/releases/bodies',
    Response.json({
      bodies: {
        'X70-110': {
          tag: 'v2',
          name: 'Release 2',
          published_at: '2026-10-26T00:00:00Z',
          prerelease: true,
        },
        'XE2S-111': {
          tag: 'v1',
          name: 'Release 1',
          published_at: '2026-09-26T00:00:00Z',
          prerelease: false,
        },
      },
      assets: {
        'notes.md': 'v1',
        'shared.fmpatch': 'v1',
        'STAGE2.BIN': 'v1',
        'BODY.BIN': 'v2',
        'OLD-COMMON.BIN': 'v1',
      },
    }),
  );
  const release = await loadRelease('https://fujimod.com/recovery/', f.fetcher);
  if (!release) throw Error('Release unavailable');
  expect(() => validateIndex(release)).not.toThrow();
  expect(release.firmwares.map(({ id, version }) => ({ id, version }))).toEqual([
    { id: 'x70-110', version: '1.10' },
    { id: 'xe2s-111', version: '1.11' },
  ]);
  expect(release.firmwareTags).toEqual({ 'x70-110': 'v2', 'xe2s-111': 'v1' });
  expect(release.patches).toEqual({
    [x70Sha]: 'shared.fmpatch',
    [xe2sSha]: 'shared.fmpatch',
  });
  expect(release.sd_card_files).toEqual([commonCard, x70Card, xe2sCard]);
  expect(release.releaseBases).toEqual({
    v2: 'https://fujimod.com/releases/v2/',
    v1: 'https://fujimod.com/releases/v1/',
  });
  expect(
    releaseAssetUrl(release, release.patches[x70Sha], release.firmwareTags['x70-110']).href,
  ).toBe('https://fujimod.com/releases/v2/shared.fmpatch');
  expect(
    releaseAssetUrl(release, release.patches[xe2sSha], release.firmwareTags['xe2s-111']).href,
  ).toBe('https://fujimod.com/releases/v1/shared.fmpatch');
  expect(
    release.sd_card_files?.map(
      (file) =>
        releaseAssetUrl(
          release,
          file.asset,
          file.firmware === undefined ? undefined : release.firmwareTags[file.firmware],
        ).href,
    ),
  ).toEqual([
    'https://fujimod.com/releases/v2/STAGE2.BIN',
    'https://fujimod.com/releases/v2/BODY.BIN',
    'https://fujimod.com/releases/v1/BODY.BIN',
  ]);
  expect(releaseAssetUrl(release, release.notes!.name).href).toBe(
    'https://fujimod.com/releases/v2/notes.md',
  );
  const xe2s = release.firmwares.find((entry) => entry.id === 'xe2s-111')!;
  await expect(
    verifyPatch(release, xe2s, xe2sPatch, 'boot', release.firmwareTags[xe2s.id]),
  ).resolves.toMatchObject({ firmware: 'xe2s-111', release: 'v1' });
  await expect(verifyPatch(release, xe2s, xe2sPatch)).rejects.toThrow(/release index/);
});
test('missing notes produces no text, and omitted download switches default to false without mutation', async () => {
  const f = await fixture();
  const raw = JSON.parse(JSON.stringify(f.index));
  delete raw.notes;
  delete raw.firmwares[0].downloads;
  const validated = validateIndex(raw);
  expect(validated.firmwares[0].downloads).toEqual({
    sd_boot_v1: false,
    sd_boot_v1_installable: false,
  });
  expect(raw.firmwares[0].downloads).toBeUndefined();
  f.files.set('/releases/v2/patches.json', Response.json(raw));
  expect((await loadRelease('https://fujimod.com/', f.fetcher))?.notesText).toBeUndefined();
});
test('rejects old schemas, unsafe notes filenames and malformed download switches', async () => {
  const { index } = await fixture();
  for (const notes of [
    null,
    { ...index.notes, name: '../notes.md' },
    { ...index.notes, name: 'patches.json' },
  ])
    expect(() => validateIndex({ ...index, notes })).toThrow();
  expect(() => validateIndex({ ...index, schema: 1 })).toThrow();
  for (const downloads of [null, [], { sd_boot_v1: 'yes' }, { sd_boot_v1_installable: 1 }])
    expect(() =>
      validateIndex({ ...index, firmwares: [{ ...index.firmwares[0], downloads }] }),
    ).toThrow();
});
test('a firmware card file names its install, rescue or remove card', async () => {
  const { index } = await fixture();
  const file = (card: string) => ({
    path: 'FUJIMOD/SETTINGS.JSN',
    asset: 'SETTINGS.JSN',
    sha256: 'f'.repeat(64),
    bytes: 2,
    firmware: index.firmwares[0].id,
    card,
  });
  for (const card of ['install', 'rescue', 'remove'])
    expect(() => validateIndex({ ...index, sd_card_files: [file(card)] })).not.toThrow();
  expect(() => validateIndex({ ...index, sd_card_files: [file('other')] })).toThrow();
});
test('edited Markdown is fetched as text without a checksum or byte count', async () => {
  const { files, fetcher } = await fixture();
  files.set('/releases/v2/notes.md', new Response('Updated notes, with a different length.'));
  expect((await loadRelease('https://fujimod.com/', fetcher))?.notesText).toBe(
    'Updated notes, with a different length.',
  );
});
test('displaying a release never downloads firmware patches; patch use verifies its outputs', async () => {
  const bad = await fixture(true);
  await expect(
    verifyPatch(validateIndex(bad.index), bad.index.firmwares[0], bad.patch),
  ).rejects.toThrow(/index/);
  expect(
    (await loadRelease('https://fujimod.com/', bad.fetcher))?.firmwares[0].downloads
      .sd_boot_v1_installable,
  ).toBe(true);
  expect(bad.fetcher.mock.calls).toHaveLength(4);
  expect(
    bad.fetcher.mock.calls.some(([url]) =>
      (url instanceof Request ? url.url : url.toString()).endsWith('.fmpatch'),
    ),
  ).toBe(false);
  const good = await fixture(true, true);
  await expect(
    verifyPatch(validateIndex(good.index), good.index.firmwares[0], good.patch),
  ).resolves.toMatchObject({ outputs: { fpupdate: { bytes: 1 } } });
});
test('no current release is allowed, but upstream errors and tag mismatches fail', async () => {
  const f = await fixture();
  f.files.set('/releases/current', new Response(null, { status: 404 }));
  expect(await loadRelease('https://fujimod.com/', f.fetcher)).toBeUndefined();
  f.files.set('/releases/current', new Response(null, { status: 502 }));
  await expect(loadRelease('https://fujimod.com/', f.fetcher)).rejects.toThrow(/unavailable/);
  f.files.set(
    '/releases/current',
    Response.json({ tag: 'v2', name: 'New', published_at: '2026-10-26', prerelease: false }),
  );
  f.files.set('/releases/v2/patches.json', Response.json({ ...f.index, release: 'different' }));
  await expect(loadRelease('https://fujimod.com/', f.fetcher)).rejects.toThrow(/tag/);
});

test('numbered releases load their own assets without consulting current or falling back', async () => {
  const { fetcher, files, index } = await fixture();
  files.delete('/releases/current');
  const base = 'https://fujimod.com/releases/v2/';
  expect(await loadReleaseFiles(base, 'v2', fetcher)).toMatchObject({
    assetBase: base,
    release: 'v2',
  });
  expect(fetcher).toHaveBeenCalledTimes(1);
  await expect(loadReleaseFiles(base, 'v1', fetcher)).rejects.toThrow(/unavailable/);
  files.set('/releases/v1/patches.json', Response.json(index));
  await expect(loadReleaseFiles(base, 'v1', fetcher)).rejects.toThrow(/tag/);
  await expect(loadReleaseFiles(base, '..', fetcher)).rejects.toThrow(/Invalid/);
});
