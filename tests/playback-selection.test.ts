import assert from "node:assert/strict";
import { initialPlaybackSelection, rememberPlaybackSelection } from "../src/plugins/playbackSelection.ts";
import type { PreparedMedia } from "../src/plugins/client.ts";

const storage = new Map<string, string>();
Object.defineProperty(globalThis, "localStorage", {
  value: {
    getItem: (k: string) => storage.get(k) ?? null,
    setItem: (k: string, v: string) => { storage.set(k, v); },
    removeItem: (k: string) => { storage.delete(k); },
    clear: () => { storage.clear(); },
  },
  configurable: true,
});

function makeMedia(sourceServerId?: string | null, resolverServerId?: string | null): PreparedMedia {
  return {
    version: 1,
    sessionId: "s1",
    url: "https://example.test/video.m3u8",
    format: "hls",
    providerId: "src-1",
    playback: {},
    choices: {
      source: { pluginId: "src-1", servers: [], serverId: sourceServerId, streamIndex: 0, streams: [] },
      resolver: { pluginId: "res-1", servers: [], serverId: resolverServerId, streamIndex: 0, streams: [] },
    },
  };
}

let selection = initialPlaybackSelection("src-1");
selection = rememberPlaybackSelection(makeMedia("line-a", "res-line-1"), selection);
assert.equal(selection.serverId, "line-a");
assert.deepEqual(selection.resolverServers, { "res-1": "res-line-1" });
assert.deepEqual(initialPlaybackSelection("src-1").resolverServers, { "res-1": "res-line-1" });

// Clearing resolver serverId must remove it from both localStorage and in-memory selection.
selection = rememberPlaybackSelection(makeMedia("line-a", null), selection);
assert.deepEqual(initialPlaybackSelection("src-1").resolverServers, {});
assert.deepEqual(selection.resolverServers, {});

// Empty string serverId must also clear the in-memory entry.
selection = rememberPlaybackSelection(makeMedia("line-a", "res-line-2"), selection);
selection = rememberPlaybackSelection(makeMedia("line-a", ""), selection);
assert.deepEqual(selection.resolverServers, {});
