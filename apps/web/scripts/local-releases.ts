import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';
import type { Plugin, Connect } from 'vite';
import { validateIndex, type SdCardFile } from '../src/patch/catalog.ts';
import { releasePageTag, releaseRoute } from '../src/patch/releases.ts';
import { sdBootV2Firmware, storeName, validateOtaRelease } from '../src/ota/release.ts';

interface LocalReleaseOptions {
  artifacts?: string;
  notes?: string;
  /** A directory holding `card.json` and its assets; its card files join the local release. */
  card?: string;
}

type LocalRequest = Parameters<Connect.NextHandleFunction>[0];
type LocalResponse = Parameters<Connect.NextHandleFunction>[1];

async function readLocalRelease(options: LocalReleaseOptions) {
  const card: SdCardFile[] | undefined = options.card
    ? JSON.parse(await readFile(resolve(options.card, 'card.json'), 'utf8'))
    : undefined;
  const raw = {
    ...JSON.parse(await readFile(resolve(options.artifacts!, 'patches.json'), 'utf8')),
    ...(card ? { sd_card_files: card } : {}),
  };
  const index = validateIndex(raw);
  const cardAssets = new Set(card?.map((file) => file.asset));
  const assets = new Set([
    'patches.json',
    ...Object.values(index.patches),
    ...(index.sd_card_files ?? []).map((file) => file.asset),
    ...(index.notes ? [index.notes.name] : []),
  ]);
  return { card, raw, index, cardAssets, assets };
}

async function addLocalManifests(
  options: LocalReleaseOptions,
  index: ReturnType<typeof validateIndex>,
  assets: Set<string>,
) {
  const bodies = new Set<string>();
  for (const camera of index.firmwares) {
    const firmware = sdBootV2Firmware(camera.id);
    const name = `${firmware}-latest.json`;
    let manifest: unknown;
    try {
      manifest = JSON.parse(await readFile(resolve(options.artifacts!, name), 'utf8'));
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === 'ENOENT') continue;
      throw error;
    }
    const release = validateOtaRelease(manifest, firmware);
    bodies.add(firmware);
    assets.add(name);
    for (const file of Object.values(release.fs)) assets.add(storeName(file.sha256));
  }
  return bodies;
}

function localReleaseMetadata(index: ReturnType<typeof validateIndex>) {
  return {
    tag: index.release,
    name: index.release,
    published_at: index.built_utc || '1970-01-01T00:00:00Z',
  };
}

async function readLocalAsset(
  options: LocalReleaseOptions,
  local: Awaited<ReturnType<typeof readLocalRelease>>,
  file: string,
) {
  if (file === 'patches.json' && local.card) return Buffer.from(JSON.stringify(local.raw));
  if (local.cardAssets.has(file)) return readFile(resolve(options.card!, file));
  if (options.notes && file === local.index.notes?.name) {
    try {
      return await readFile(resolve(options.notes, `${local.index.release}.md`));
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT') throw error;
      return readFile(resolve(options.artifacts!, file));
    }
  }
  return readFile(resolve(options.artifacts!, file));
}

function sendLocalAsset(
  request: LocalRequest,
  response: LocalResponse,
  file: string,
  data: Buffer,
) {
  response.setHeader(
    'Content-Type',
    file.endsWith('.json')
      ? 'application/json'
      : file.endsWith('.md')
        ? 'text/markdown; charset=utf-8'
        : 'application/octet-stream',
  );
  response.setHeader('Content-Length', data.length);
  response.end(request.method === 'HEAD' ? undefined : data);
}

function otaRoute(path: string) {
  const latest = /^\/ota\/([^/]+)\/latest\.json$/.exec(path);
  if (latest) return { kind: 'latest' as const, firmware: latest[1] };
  const store = /^\/ota\/store\/([^/]+)$/.exec(path);
  if (store) return { kind: 'store' as const, name: store[1] };
  return undefined;
}

/** Editable notes are served directly from source on every request. */
export function localReleaseMiddleware(options: LocalReleaseOptions): Connect.NextHandleFunction {
  return async (request, response, next) => {
    const path = new URL(request.url || '/', 'http://localhost').pathname;
    const releasePath =
      path.startsWith('/releases/') && path !== '/releases/' && !releasePageTag(path);
    const otaPath = options.artifacts && (path === '/ota' || path.startsWith('/ota/'));
    if (!releasePath && !otaPath) return next();
    response.setHeader('Cache-Control', 'no-store');
    if (request.method !== 'GET' && request.method !== 'HEAD') {
      response.statusCode = 405;
      response.setHeader('Allow', 'GET, HEAD');
      response.end();
      return;
    }
    const route = releasePath ? releaseRoute(path) : undefined;
    const ota = otaPath ? otaRoute(path) : undefined;
    if (
      !options.artifacts ||
      (releasePath && (!route || route.kind === 'list')) ||
      (otaPath && !ota)
    ) {
      response.statusCode = 404;
      response.end();
      return;
    }
    try {
      const local = await readLocalRelease(options);
      let data: Buffer;
      if (route?.kind === 'current') {
        data = Buffer.from(
          JSON.stringify({ ...localReleaseMetadata(local.index), prerelease: true }),
        );
        response.setHeader('Content-Type', 'application/json');
      } else if (route?.kind === 'bodies') {
        const bodies = await addLocalManifests(options, local.index, local.assets);
        const metadata = localReleaseMetadata(local.index);
        data = Buffer.from(
          JSON.stringify({
            bodies: Object.fromEntries(
              [...bodies].map((firmware) => [firmware, { ...metadata, prerelease: false }]),
            ),
            assets: Object.fromEntries([...local.assets].map((name) => [name, metadata.tag])),
          }),
        );
        response.setHeader('Content-Type', 'application/json');
      } else {
        let file: string;
        if (route) {
          if (route.kind !== 'asset' || route.tag !== local.index.release) {
            response.statusCode = 404;
            response.end();
            return;
          }
          file = route.file;
          if (!local.assets.has(file)) await addLocalManifests(options, local.index, local.assets);
        } else if (ota?.kind === 'latest') {
          const bodies = await addLocalManifests(options, local.index, local.assets);
          file = `${ota.firmware}-latest.json`;
          if (!bodies.has(ota.firmware)) {
            response.statusCode = 404;
            response.end();
            return;
          }
        } else {
          file = ota!.name;
          if (!local.assets.has(file)) await addLocalManifests(options, local.index, local.assets);
        }
        // Only serve manifests and store files named by this release's camera entries.
        if (!local.assets.has(file)) {
          response.statusCode = 404;
          response.end();
          return;
        }
        data = await readLocalAsset(options, local, file);
        sendLocalAsset(request, response, file, data);
        return;
      }
      response.setHeader('Content-Length', data.length);
      response.end(request.method === 'HEAD' ? undefined : data);
    } catch (error) {
      response.statusCode = (error as NodeJS.ErrnoException).code === 'ENOENT' ? 404 : 500;
      response.end();
    }
  };
}
export function localReleases(options: LocalReleaseOptions): Plugin {
  const configure = (middlewares: Connect.Server) => {
    middlewares.use(localReleaseMiddleware(options));
  };
  return {
    name: 'local-releases',
    apply: 'serve',
    configureServer: (server) => configure(server.middlewares),
    configurePreviewServer: (server) => configure(server.middlewares),
  };
}
