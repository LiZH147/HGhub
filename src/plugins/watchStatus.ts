import type { Playlist } from "./protocol";

export type WatchStatus = "watched" | "completed";
export interface EpisodeProgress {
  playlistId?: string | null;
  episodeId: string;
  completed?: boolean;
}

export interface WatchCatalogue {
  routes: { id: string; keys: string[]; pending: boolean }[];
  aliases: Record<string, string>;
  numbered: string[];
}

const episodeKey = (playlistId: string | undefined | null, episodeId: string) => JSON.stringify([playlistId, episodeId]);

export function observedPlaybackStatus(position: number, duration: number | undefined, ended: boolean): WatchStatus | undefined {
  if (ended || (duration && Number.isFinite(duration) && duration > 0 && position >= duration * 0.9)) return "completed";
  if (position > 0) return "watched";
}

export function buildCatalogue(playlists: Playlist[]): WatchCatalogue {
  const aliases: Record<string, string> = {};
  const regular = playlists.filter(p => !p.kind || p.kind === "main" || p.kind === "dub");
  const ids = new Map<string, Set<string>>();
  const numberedKeys = new Set<string>();
  const routes = regular.map(playlist => {
    const numbered = new Map<string, number>();
    for (const episode of playlist.episodes) {
      if (episode.episodeNumber === undefined) continue;
      const number = JSON.stringify([episode.season, episode.episodeNumber]);
      numbered.set(number, (numbered.get(number) ?? 0) + 1);
    }
    const keys = playlist.episodes.filter(e => e.season !== 0).map(episode => {
      const local = episodeKey(playlist.id, episode.id);
      const number = JSON.stringify([episode.season, episode.episodeNumber]);
      const identity = episode.episodeNumber !== undefined && numbered.get(number) === 1 ? number : local;
      if (identity !== local) numberedKeys.add(identity);
      aliases[local] = identity;
      let matches = ids.get(episode.id);
      if (!matches) ids.set(episode.id, matches = new Set());
      matches.add(identity);
      return identity;
    });
    return { id: playlist.id, keys, pending: !!playlist.next };
  });
  // The immersive feed can start with an episode ID and no playlist.
  for (const [id, matches] of ids) {
    if (matches.size === 1) aliases[episodeKey(undefined, id)] = [...matches][0];
  }
  return { routes, aliases, numbered: [...numberedKeys] };
}

export function progressByEpisode(catalogue: WatchCatalogue | undefined, progress: EpisodeProgress[]) {
  const states = new Map<string, WatchStatus>();
  for (const record of progress) {
    const local = episodeKey(record.playlistId, record.episodeId);
    const key = catalogue?.aliases[local] ?? local;
    if (states.get(key) !== "completed") states.set(key, record.completed ? "completed" : "watched");
  }
  return states;
}

export function episodeIdentity(catalogue: WatchCatalogue | undefined, playlistId: string, episodeId: string) {
  const local = episodeKey(playlistId, episodeId);
  return catalogue?.aliases[local] ?? local;
}

export function workStatus(catalogue: WatchCatalogue | undefined, progress: EpisodeProgress[], count = 0, single = true): WatchStatus | undefined {
  if (!progress.length) return;
  if (!catalogue) {
    return single && count <= 1 && progress.some(record => record.completed) ? "completed" : "watched";
  }
  const states = progressByEpisode(catalogue, progress);
  const { routes, numbered } = catalogue;
  const completeRoutes = routes.filter(route => !route.pending);
  const listed = new Set(completeRoutes.flatMap(route => route.keys));
  if (numbered.some(key => !listed.has(key) || states.get(key) !== "completed")) return "watched";

  // Clearly numbered episodes can span several lists. Unnumbered lists must
  // satisfy completion independently because their indices only describe order.
  if (numbered.length && listed.size === numbered.length && routes.every(route => !route.pending)) {
    return numbered.length >= count ? "completed" : "watched";
  }
  const expected = Math.max(count, ...routes.map(route => route.keys.length));
  const completed = completeRoutes.some(route => route.keys.length > 0 && route.keys.length >= expected
    && route.keys.every(key => states.get(key) === "completed"));
  return completed ? "completed" : "watched";
}
