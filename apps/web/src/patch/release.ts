import { validateIndex, type PatchIndex } from './catalog.ts';
import { sdBootV2Firmware } from '../ota/release.ts';
import { releasePath, releaseTag, validateReleaseInfo, type ReleaseInfo } from './releases.ts';

export interface ReleaseFiles extends PatchIndex {
  /** Absolute same-origin /releases/<tag>/ URL, also passed to the patch worker. */
  assetBase: string;
  /** Release Markdown, read directly from editable source during development. */
  notesText?: string;
}
export type LoadedRelease = ReleaseFiles &
  ReleaseInfo & {
    firmwareTags: Record<string, string>;
    releaseBases: Record<string, string>;
  };

export function releaseAssetUrl(
  release: { assetBase: string; releaseBases?: Record<string, string> },
  name: string,
  releaseTag?: string,
): URL {
  const base = releaseTag === undefined ? undefined : release.releaseBases?.[releaseTag];
  return new URL(encodeURIComponent(name), base ?? release.assetBase);
}

interface ReleaseBodies {
  bodies: Record<string, { tag: string }>;
}

/** Fetch just the files for the requested version. Never fall back to a newer build. */
export async function loadReleaseFiles(
  base: string | URL,
  tag: string,
  fetcher: typeof fetch = fetch,
): Promise<ReleaseFiles> {
  if (!releaseTag.test(tag)) throw Error('Invalid release tag.');
  const assetBase = new URL(releasePath(tag), base).href;
  const response = await fetcher(new URL('patches.json', assetBase));
  if (!response.ok) throw Error('Release asset unavailable: patches.json');
  const index = validateIndex(await response.json());
  if (index.release !== tag) throw Error('The release index does not match its tag.');
  return { ...index, assetBase };
}

/** Fetch release metadata and Markdown; a missing release is normal. */
export async function loadRelease(
  base: string | URL,
  fetcher: typeof fetch = fetch,
): Promise<LoadedRelease | undefined> {
  const root = new URL('/releases/', base);
  const response = await fetcher(new URL('current', root));
  if (response.status === 404) return;
  if (!response.ok) throw Error('Current release unavailable.');
  const info = validateReleaseInfo(await response.json());
  const files = await loadReleaseFiles(base, info.tag, fetcher);
  let notesText: string | undefined;
  if (files.notes) {
    const notes = await fetcher(releaseAssetUrl(files, files.notes.name));
    if (!notes.ok) throw Error('Release asset unavailable: ' + files.notes.name);
    notesText = await notes.text();
  }
  const bodiesResponse = await fetcher(new URL('/releases/bodies', base));
  if (bodiesResponse.status === 404) {
    return {
      ...files,
      ...info,
      ...(notesText !== undefined && { notesText }),
      firmwareTags: Object.fromEntries(files.firmwares.map((firmware) => [firmware.id, info.tag])),
      releaseBases: { [info.tag]: files.assetBase },
    };
  }
  if (!bodiesResponse.ok) throw Error('Release bodies unavailable.');
  const { bodies } = (await bodiesResponse.json()) as ReleaseBodies;
  const tagFor = (id: string) => bodies[sdBootV2Firmware(id)]?.tag ?? info.tag;
  const tags = new Set<string>();
  for (const body of Object.values(bodies)) if (body.tag !== info.tag) tags.add(body.tag);
  const tagFiles = new Map<string, ReleaseFiles>();
  for (const tag of tags) tagFiles.set(tag, await loadReleaseFiles(base, tag, fetcher));
  const releaseBases: Record<string, string> = {
    [info.tag]: files.assetBase,
    ...Object.fromEntries([...tagFiles].map(([tag, filesForTag]) => [tag, filesForTag.assetBase])),
  };
  const retained = files.firmwares.filter((firmware) => tagFor(firmware.id) === info.tag);
  const added: PatchIndex['firmwares'] = [];
  for (const [tag, filesForTag] of tagFiles) {
    for (const firmware of filesForTag.firmwares) {
      if (bodies[sdBootV2Firmware(firmware.id)]?.tag === tag) added.push(firmware);
    }
  }
  const firmwares = [...retained, ...added];
  const firmwareTags = Object.fromEntries(
    firmwares.map((firmware) => [firmware.id, tagFor(firmware.id)]),
  );
  const patches = { ...files.patches };
  for (const [tag, filesForTag] of tagFiles) {
    for (const firmware of filesForTag.firmwares) {
      if (bodies[sdBootV2Firmware(firmware.id)]?.tag !== tag) continue;
      const name = filesForTag.patches[firmware.sha256];
      patches[firmware.sha256] = name;
    }
  }
  const commonCards = (files.sd_card_files ?? []).filter(
    (file) => file.processor !== undefined || file.firmware === undefined,
  );
  const firmwareCards: NonNullable<PatchIndex['sd_card_files']> = [];
  for (const firmware of firmwares) {
    const tag = firmwareTags[firmware.id];
    const filesForTag = tag === info.tag ? files : tagFiles.get(tag);
    if (!filesForTag?.sd_card_files) continue;
    for (const file of filesForTag.sd_card_files) {
      if (file.processor !== undefined || file.firmware === undefined) continue;
      if (sdBootV2Firmware(file.firmware) !== sdBootV2Firmware(firmware.id)) continue;
      firmwareCards.push(file);
    }
  }
  return {
    ...files,
    ...info,
    ...(notesText !== undefined && { notesText }),
    firmwares,
    patches,
    ...(files.sd_card_files || firmwareCards.length
      ? { sd_card_files: [...commonCards, ...firmwareCards] }
      : {}),
    firmwareTags,
    releaseBases,
  };
}
